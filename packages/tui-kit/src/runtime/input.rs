//! Reads terminal events for every lease. Windows consoles report typed symbols
//! and pastes as plain key events, so they pass through a decoder first.

use crate::event::{self, Event};
use std::{io, time::Duration};

#[cfg(not(windows))]
pub(super) fn poll(timeout: Duration) -> io::Result<Option<Event>> {
    read(timeout)
}

#[cfg(windows)]
pub(super) fn poll(timeout: Duration) -> io::Result<Option<Event>> {
    decoder().poll(timeout, &mut read)
}

/// Forget held keys when a lease starts: another program may have read their
/// releases since the last one.
#[cfg(windows)]
pub(super) fn forget_held_keys() {
    decoder().forget_held_keys();
}

/// Shared by every lease, like the console queue it reads: a paste that closes one
/// prompt continues in the next.
#[cfg(windows)]
fn decoder() -> std::sync::MutexGuard<'static, decoder::Decoder> {
    use std::sync::{Mutex, PoisonError};
    static DECODER: Mutex<decoder::Decoder> = Mutex::new(decoder::Decoder::new());
    DECODER.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read(timeout: Duration) -> io::Result<Option<Event>> {
    if event::poll(timeout)? {
        event::read().map(Some)
    } else {
        Ok(None)
    }
}

#[cfg(any(windows, test))]
mod decoder {
    use crate::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use std::{
        collections::VecDeque,
        io,
        time::{Duration, Instant},
    };

    /// Pasted keys are queued together; typed keys are further apart than this.
    const GAP: Duration = Duration::from_millis(8);
    /// Once several keys arrived together, a busy host may delay the rest. A line
    /// break always waits this long: alone, it would confirm a prompt.
    const PASTE_GAP: Duration = Duration::from_millis(30);

    pub(super) struct Decoder {
        /// Characters pressed and not yet released, in lowercase.
        held: Vec<char>,
        /// Events that arrived together and may still continue on the next poll, and
        /// whether each counts only as part of a paste.
        burst: Vec<(Event, bool)>,
        /// Decoded events waiting for the next poll.
        ready: VecDeque<Event>,
    }

    impl Decoder {
        pub(super) const fn new() -> Self {
            Self {
                held: Vec::new(),
                burst: Vec::new(),
                ready: VecDeque::new(),
            }
        }

        pub(super) fn forget_held_keys(&mut self) {
            self.held.clear();
        }

        pub(super) fn poll(
            &mut self,
            timeout: Duration,
            read: &mut impl FnMut(Duration) -> io::Result<Option<Event>>,
        ) -> io::Result<Option<Event>> {
            if let Some(event) = self.ready.pop_front() {
                return Ok(Some(event));
            }
            let started = Instant::now();
            if self.burst.is_empty() {
                let Some(event) = read(timeout)? else {
                    return Ok(None);
                };
                let (event, ambiguous) = self.symbol(event);
                if character(&event).is_none() {
                    return Ok(Some(event));
                }
                self.burst.push((event, ambiguous));
            }
            let mut end = None;
            loop {
                let line_break =
                    |(event, _): &(Event, bool)| matches!(character(event), Some('\r' | '\n'));
                let pasting = self.burst.len() > 2 || self.burst.iter().any(line_break);
                let gap = if pasting { PASTE_GAP } else { GAP };
                // Dropped on failure: a pasted line break must not reach the next
                // prompt as Enter.
                let Some(event) = read(gap).inspect_err(|_| self.burst.clear())? else {
                    break;
                };
                let (event, ambiguous) = self.symbol(event);
                if matches!(event, Event::Key(_))
                    && character(&event).is_none()
                    && !released(&event)
                {
                    end = Some(event);
                    break;
                }
                self.burst.push((event, ambiguous));
                // A long paste continues on the next poll, so the host can redraw.
                if started.elapsed() >= timeout {
                    return Ok(None);
                }
            }
            let mut burst = std::mem::take(&mut self.burst);
            let text: String = burst
                .iter()
                .filter_map(|(event, _)| character(event))
                .collect();
            let length = text.chars().count();
            // A line break that arrives with other text was pasted, so it must not
            // confirm anything. Two or three characters alone stay ordinary keys.
            if length >= 4 || (length >= 2 && text.contains(['\r', '\n'])) {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                self.ready.push_back(Event::Paste(text));
                burst.retain(|(event, _)| !matches!(event, Event::Key(_)));
            }
            burst.retain(|(_, ambiguous)| !ambiguous);
            self.ready.extend(burst.into_iter().map(|(event, _)| event));
            self.ready.extend(end);
            Ok(self.ready.pop_front())
        }

        /// Turn a symbol typed as an Alt code into a key press. Windows delivers it
        /// only when Alt is released, which Crossterm reports as the release of a
        /// character that was never pressed.
        ///
        /// Ordinary keys can also be released without a matching press: Shift let go
        /// first changes the character, and an input method swallows the press. So a
        /// release that finds other held keys is one of theirs, and letters, digits
        /// and Space, which every layout types directly, are never Alt codes. Other
        /// characters that such a key can release are marked ambiguous.
        fn symbol(&mut self, event: Event) -> (Event, bool) {
            let key = match event {
                Event::Key(key) => key,
                Event::FocusGained | Event::FocusLost => {
                    self.held.clear();
                    return (event, false);
                }
                _ => return (event, false),
            };
            let KeyCode::Char(character) = key.code else {
                return (event, false);
            };
            let lower = character.to_lowercase().next().unwrap_or(character);
            let held = self.held.iter().position(|held| *held == lower);
            if key.kind != KeyEventKind::Release {
                // Characters beyond one UTF-16 unit are reported without a release.
                if held.is_none() && character.len_utf16() == 1 {
                    self.held.push(lower);
                }
                return (event, false);
            }
            if !self.held.is_empty() {
                // Shift and AltGr change symbols, so an unknown release is a held
                // symbol's. Failing that, only a letter can be a held letter's.
                let symbol = || self.held.iter().position(|held| !held.is_alphabetic());
                let letter = character.is_alphabetic().then_some(0);
                if let Some(index) = held.or_else(symbol).or(letter) {
                    self.held.remove(index);
                }
                return (event, false);
            }
            if character.is_ascii_alphanumeric() || character == ' ' || character.is_control() {
                return (event, false);
            }
            let press = Event::Key(KeyEvent::new(key.code, KeyModifiers::NONE));
            (press, ambiguous(character))
        }
    }

    /// The character a key press adds to pasted text.
    fn character(event: &Event) -> Option<char> {
        let Event::Key(key) = event else {
            return None;
        };
        if key.kind != KeyEventKind::Press {
            return None;
        }
        let modifiers = key.modifiers.difference(KeyModifiers::SHIFT);
        match key.code {
            // A pasted line feed arrives as Ctrl-Enter, or as Ctrl-J.
            KeyCode::Char('j') | KeyCode::Enter if modifiers == KeyModifiers::CONTROL => Some('\n'),
            KeyCode::Enter if key.modifiers.is_empty() => Some('\r'),
            KeyCode::Tab if key.modifiers.is_empty() => Some('\t'),
            // Windows reports AltGr as Ctrl+Alt.
            KeyCode::Char(character)
                if !character.is_control()
                    && (modifiers.is_empty()
                        || modifiers == KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                Some(character)
            }
            _ => None,
        }
    }

    /// Whether an unmatched release may come from a key that an input method or a
    /// dead key used, rather than from an Alt code.
    fn ambiguous(character: char) -> bool {
        character.is_ascii()
            || matches!(
                character,
                '´' | '¨' | '¸' | '\u{2c6}'..='\u{2dd}' | '\u{384}' | '\u{385}'
            )
    }

    fn released(event: &Event) -> bool {
        matches!(event, Event::Key(key) if key.kind == KeyEventKind::Release)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn press(code: KeyCode) -> Event {
            Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
        }
        fn release(code: KeyCode) -> Event {
            Event::Key(KeyEvent::new_with_kind(
                code,
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ))
        }
        /// Key events as the console queues them for `text`.
        fn queued(text: &str) -> Vec<Event> {
            text.chars()
                .flat_map(|character| {
                    let (code, modifiers) = match character {
                        '\r' => (KeyCode::Enter, KeyModifiers::NONE),
                        '\n' => (KeyCode::Enter, KeyModifiers::CONTROL),
                        _ => (KeyCode::Char(character), KeyModifiers::NONE),
                    };
                    [KeyEventKind::Press, KeyEventKind::Release]
                        .map(|kind| Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
                })
                .collect()
        }
        /// Decode groups of events separated by a pause, without key releases.
        fn decode(groups: Vec<Vec<Event>>) -> Vec<Event> {
            let mut queue: VecDeque<Option<Event>> = VecDeque::new();
            for group in groups {
                queue.extend(group.into_iter().map(Some));
                queue.push_back(None);
            }
            let mut decoder = Decoder::new();
            let mut events = Vec::new();
            loop {
                let waiting = !queue.is_empty();
                let event = decoder
                    .poll(Duration::ZERO, &mut |_| {
                        Ok(queue.pop_front().unwrap_or_default())
                    })
                    .unwrap();
                match event {
                    Some(event) if released(&event) => {}
                    Some(event) => events.push(event),
                    None if waiting => {}
                    None => return events,
                }
            }
        }

        #[test]
        fn alt_code_symbols_are_typed_once() {
            let euro = || release(KeyCode::Char('€'));
            assert_eq!(
                decode(vec![vec![euro()]]),
                [press(KeyCode::Char('€'))],
                "alone"
            );
            assert_eq!(
                decode(vec![queued("a"), vec![euro()], vec![euro()], queued("b")]),
                ['a', '€', '€', 'b'].map(|c| press(KeyCode::Char(c)))
            );
            let mut text = queued("[\"");
            text.push(euro());
            text.extend(queued("\"]"));
            assert_eq!(decode(vec![text]), [Event::Paste("[\"€\"]".into())]);
        }

        #[test]
        fn ordinary_releases_never_type() {
            // Shift released before the key changes the released character.
            let shifted = vec![press(KeyCode::Char('"')), release(KeyCode::Char('\''))];
            assert_eq!(decode(vec![shifted]), [press(KeyCode::Char('"'))]);
            // Overlapping keys, and a key held across repeats.
            let overlapping = ['é', 'ж', 'é']
                .map(|c| press(KeyCode::Char(c)))
                .into_iter()
                .chain(['é', 'ж'].map(|c| release(KeyCode::Char(c))))
                .collect();
            assert_eq!(decode(vec![overlapping]).len(), 3);
            // An input method swallowed the presses.
            for character in ['a', '7', ' ', '.', '^', '´'] {
                assert_eq!(decode(vec![vec![release(KeyCode::Char(character))]]), []);
            }
            // The same releases queued around ordinary typing.
            let mut keys = vec![release(KeyCode::Char('^'))];
            keys.extend(queued("ê"));
            keys.push(release(KeyCode::Char('.')));
            assert_eq!(decode(vec![keys]), [press(KeyCode::Char('ê'))]);
            // A dead key released while the accented letter is still down.
            let accented = vec![
                press(KeyCode::Char('ê')),
                release(KeyCode::Char('^')),
                release(KeyCode::Char('ê')),
            ];
            assert_eq!(decode(vec![accented]), [press(KeyCode::Char('ê'))]);
        }

        #[test]
        fn pasted_symbols_missing_from_the_layout_are_kept() {
            let mut keys = vec![release(KeyCode::Char('['))];
            keys.extend(queued("да"));
            keys.push(release(KeyCode::Char(']')));
            assert_eq!(decode(vec![keys]), [Event::Paste("[да]".into())]);
        }

        #[test]
        fn a_release_read_by_another_program_does_not_hide_a_symbol() {
            let mut queue = VecDeque::from([press(KeyCode::Char('e'))]);
            let mut decoder = Decoder::new();
            let poll = |decoder: &mut Decoder, queue: &mut VecDeque<Event>| {
                decoder.poll(Duration::ZERO, &mut |_| Ok(queue.pop_front()))
            };
            assert!(poll(&mut decoder, &mut queue).unwrap().is_some());
            decoder.forget_held_keys();
            queue.push_back(release(KeyCode::Char('€')));
            assert_eq!(
                poll(&mut decoder, &mut queue).unwrap(),
                Some(press(KeyCode::Char('€')))
            );
        }

        #[test]
        fn a_short_stall_does_not_split_a_paste() {
            let stall = Duration::from_millis(20);
            for (before, after, text) in [
                (queued("first"), KeyCode::Enter, "first\n"),
                (vec![press(KeyCode::Enter)], KeyCode::Char('y'), "\ny"),
            ] {
                let mut queue: VecDeque<_> = before.into_iter().map(Some).collect();
                queue.extend([None, Some(press(after))]);
                let mut read = |wait| {
                    if queue.front() == Some(&None) {
                        if wait < stall {
                            return Ok(None);
                        }
                        queue.pop_front();
                    }
                    Ok(queue.pop_front().flatten())
                };
                assert_eq!(
                    Decoder::new().poll(Duration::MAX, &mut read).unwrap(),
                    Some(Event::Paste(text.into()))
                );
            }
        }

        #[test]
        fn a_long_paste_lets_the_host_run_between_polls() {
            let mut queue = VecDeque::from(queued("one\r"));
            let mut decoder = Decoder::new();
            let mut idle = 0;
            let paste = loop {
                match decoder.poll(Duration::ZERO, &mut |_| Ok(queue.pop_front())) {
                    Ok(None) => idle += 1,
                    other => break other.unwrap(),
                }
            };
            assert_eq!(paste, Some(Event::Paste("one\n".into())));
            assert_eq!(idle, 7);
        }

        #[test]
        fn pasted_line_breaks_stay_text_whatever_their_encoding() {
            for (keys, text) in [
                ("one\rtwo", "one\ntwo"),
                ("one\ntwo", "one\ntwo"),
                ("one\r\ntwo\r\n", "one\ntwo\n"),
                ("y\r", "y\n"),
                ("\r\n", "\n"),
            ] {
                assert_eq!(
                    decode(vec![queued(keys)]),
                    [Event::Paste(text.into())],
                    "{keys:?}"
                );
            }
        }

        #[test]
        fn typed_keys_keep_their_meaning() {
            let typed = |text: &str| text.chars().map(|c| queued(&c.to_string())).collect();
            assert_eq!(
                decode(typed("yes\r")),
                [
                    press(KeyCode::Char('y')),
                    press(KeyCode::Char('e')),
                    press(KeyCode::Char('s')),
                    press(KeyCode::Enter)
                ]
            );
            // Two characters without a line break are quick typing.
            assert_eq!(
                decode(vec![queued("ab")]),
                [press(KeyCode::Char('a')), press(KeyCode::Char('b'))]
            );
        }

        #[test]
        fn failed_reads_never_leave_a_pasted_line_break_behind() {
            let mut queue: VecDeque<_> = queued("y\r").into_iter().map(|e| Ok(Some(e))).collect();
            queue.push_back(Err(io::Error::other("lost console")));
            let mut read = |_| queue.pop_front().unwrap_or(Ok(None));
            let mut decoder = Decoder::new();
            assert!(decoder.poll(Duration::MAX, &mut read).is_err());
            assert_eq!(decoder.poll(Duration::ZERO, &mut read).unwrap(), None);
        }

        #[test]
        fn only_other_keys_end_a_paste() {
            let mut keys = queued("one");
            keys.push(Event::Resize(80, 24));
            keys.extend(queued("\r"));
            assert_eq!(
                decode(vec![keys]),
                [Event::Paste("one\n".into()), Event::Resize(80, 24)]
            );
            let mut keys = queued("long");
            keys.push(press(KeyCode::Up));
            keys.extend(queued("\r"));
            assert_eq!(
                decode(vec![keys]),
                [
                    Event::Paste("long".into()),
                    press(KeyCode::Up),
                    press(KeyCode::Enter)
                ]
            );
        }
    }
}
