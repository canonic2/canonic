//! Public terminal observations with arbitrary chunking and reconnects.
#![cfg(feature = "terminal")]

use canonic_agent_kit::terminal::output::{Error, History, Retention, Window};

#[test]
fn a_stale_cursor_reports_loss_and_cannot_cross_a_gap_or_generation() {
    let settings = Retention {
        bytes: 32,
        lines: 2,
    };
    let mut history = History::new(settings);
    history.append(b"one\n").unwrap();
    let cursor = history.read(None, 4).unwrap().next.unwrap();
    history.append(b"two\nthree\nfour").unwrap();
    let latest = history.read(Some(&cursor), usize::MAX).unwrap();
    assert_eq!(latest.text, "three\nfour");
    assert!(latest.truncated);
    let end = latest.next.as_ref().unwrap();
    assert!(!history.read(Some(end), 4).unwrap().truncated);
    assert!(matches!(
        History::new(settings).read(Some(end), 4),
        Err(Error::InvalidCursor)
    ));
    history.close();
    assert!(history.read(Some(end), 4).unwrap().next.is_none());
    assert_eq!(history.append(b"late"), Err(Error::Closed));
    history.reset();
    history.append(b"new").unwrap();
    assert!(matches!(
        history.read(Some(end), 4),
        Err(Error::InvalidCursor)
    ));
    let first = history.read(None, 4).unwrap();
    assert_eq!(first.text, "new");
    assert!(!first.truncated);
}

#[test]
fn shared_eviction_keeps_cursors_and_future_line_limits() {
    let mut history = History::new(Retention {
        bytes: 40,
        lines: 2,
    });
    history.append(b"left\nright\n").unwrap();
    let cursor = history.read(None, 4).unwrap().next.unwrap();
    assert_eq!(history.discard_prefix(6), 6);
    let page = history.read(Some(&cursor), 40).unwrap();
    assert_eq!(page.text, "ight\n");
    assert!(page.truncated);
    history.append(b"new\nlast").unwrap();
    assert_eq!(history.tail(), ("new\nlast".into(), true));
    assert_eq!(history.discard_prefix(usize::MAX), 8);
    history.append(b"full budget").unwrap();
    assert_eq!(history.retained_bytes(), 11);
}

#[test]
fn a_live_page_keeps_the_split_character_until_completion_or_close() {
    let mut history = History::new(Retention {
        bytes: 31,
        lines: 9,
    });
    history.append(b"a\xff\xf0\x9f").unwrap();
    let page = history.read(None, 4).unwrap();
    assert_eq!(page.text, "a�");
    assert_eq!(history.read(page.next.as_ref(), 4).unwrap().text, "");
    history.append(b"\x92\xa1x\xe2").unwrap();
    let next = history.read(page.next.as_ref(), 4).unwrap();
    assert_eq!(next.text, "💡");
    assert_eq!(history.read(next.next.as_ref(), 4).unwrap().text, "x");
    history.close();
    let rest = history.read(next.next.as_ref(), 4).unwrap();
    assert_eq!(rest.text, "x�");
    assert!(rest.next.is_none());
}

#[test]
fn invalid_offsets_short_reads_and_binary_input_are_bounded() {
    let active = Window {
        bytes: &[0x80; 9],
        start: 100,
        closed: false,
    };
    assert!(matches!(
        active.page(Some(110), 4),
        Err(Error::InvalidCursor)
    ));
    assert!(matches!(active.page(None, 3), Err(Error::InvalidLimit)));
    let page = active.page(Some(80), 4).unwrap();
    assert_eq!(page.next, Some(104));
    assert!(page.truncated);
    assert_eq!(active.page(page.next, usize::MAX).unwrap().next, Some(109));
    assert!(matches!(
        Window {
            start: u64::MAX,
            ..active
        }
        .page(None, 4),
        Err(Error::Overflow)
    ));
}

#[test]
fn line_and_byte_caps_hold_across_wraparound_and_different_chunk_sizes() {
    let text = "a\nbcdef\n\n12345678901234567890\nnew\ntail".repeat(31);
    for lines in [0, 1, 2, 10] {
        for bytes in [0, 6, 19, 700] {
            let start = text
                .split_inclusive('\n')
                .rev()
                .take(lines)
                .map(str::len)
                .sum::<usize>();
            let kept = start.min(bytes);
            for chunk in [1, 4, 33, text.len()] {
                let mut history = History::new(Retention { bytes, lines });
                for data in text.as_bytes().chunks(chunk) {
                    history.append(data).unwrap();
                }
                history.close();
                let mut actual = String::new();
                let mut cursor = None;
                loop {
                    let page = history.read(cursor.as_ref(), 7).unwrap();
                    assert_eq!(page.truncated, cursor.is_none() && kept < text.len());
                    actual.push_str(&page.text);
                    let Some(next) = page.next else { break };
                    assert_ne!(page.text, "");
                    cursor = Some(next);
                }
                assert_eq!(actual, text[text.len() - kept..]);
            }
        }
    }
}

#[cfg(all(feature = "runtime", unix))]
#[test]
fn plain_output_retains_complete_rows_and_resets_partial_escape_sequences() {
    use canonic_agent_kit::terminal::display::Display;
    use std::num::NonZeroU16;

    let rows = NonZeroU16::new(2);
    let cols = NonZeroU16::new(32);
    let mut display = Display::new(rows, cols, 20);
    display.process(b"alpha\r\nbravo\r\ncharlie\r\ndelta\r\n\x1b[1mstatus\x1b[0m");
    let grid = display.screen();
    assert_eq!(grid, "delta\nstatus");
    let all = display.text(Some(20), 100);
    assert!(!all.truncated);
    assert_eq!(all.text, "alpha\nbravo\ncharlie\ndelta\nstatus");
    let last = display.text(Some(4), 13);
    assert!(last.truncated);
    assert_eq!(last.text, "delta\nstatus");
    assert_eq!(display.screen(), grid);
    display.process(b"\x1b]0;unobserved");
    display.restart(rows, cols);
    display.process(b"resumed");
    let current = display.text(Some(20), 100);
    assert_eq!(current.text, "resumed");
    assert!(current.truncated);
}

#[cfg(all(feature = "runtime", unix))]
#[test]
fn redraws_keep_faint_hints_distinct_from_input_after_wide_cells() {
    use canonic_agent_kit::terminal::display::Display;
    use std::num::NonZeroU16;

    let mut display = Display::new(NonZeroU16::new(1), NonZeroU16::new(32), 0);
    display.process("界> \x1b[2mhint\x1b[0m".as_bytes());
    assert_eq!(display.rendered().text, "界> hint\n");
    assert_eq!(display.rendered().bright, "界>\n");
    display.process(b"\x1b[4Dedit");
    assert_eq!(display.rendered().bright, "界> edit\n");
}
