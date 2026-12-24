//! Translate Hub's resize frames and reply budgets for the shared screen.
use crate::features::agents::api::TERMINAL_TAIL_MAX;
use canonic_agent_kit::terminal::{Rendered, display};
use std::num::NonZeroU16;

const TEXT_BYTES: usize = 24 * 1024;
const MAX_SIDE: u16 = 1000;

pub(super) struct Display(display::Display);

fn dimensions(size: Option<[u8; 4]>) -> (Option<NonZeroU16>, Option<NonZeroU16>) {
    let [a, b, c, d] = size.unwrap_or_default();
    let cells = |bytes| NonZeroU16::new(u16::from_be_bytes(bytes).min(MAX_SIDE));
    (cells([a, b]), cells([c, d]))
}

impl Default for Display {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Display {
    pub(super) fn new(size: Option<[u8; 4]>) -> Self {
        let (rows, cols) = dimensions(size);
        Self(display::Display::new(rows, cols, TERMINAL_TAIL_MAX))
    }

    pub(super) fn restart(&mut self, size: Option<[u8; 4]>) {
        let (rows, cols) = dimensions(size);
        self.0.restart(rows, cols);
    }

    pub(super) fn process(&mut self, bytes: &[u8]) {
        self.0.process(bytes);
    }

    /// The visible screen, for Agent Kit to judge.
    pub(super) fn rendered(&self) -> Rendered {
        self.0.rendered()
    }

    pub(super) fn text(&mut self, tail: Option<usize>) -> (String, bool) {
        let view = self.0.text(tail, TEXT_BYTES);
        (view.text, view.truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(rows: u16, cols: u16) -> Display {
        let ([a, b], [c, d]) = (rows.to_be_bytes(), cols.to_be_bytes());
        Display::new(Some([a, b, c, d]))
    }

    #[test]
    fn redraws_leave_only_the_current_screen_as_plain_text() {
        let mut display = display(4, 20);
        display.process(b"\x1b[1;32mWorking\x1b[0m\r\n\x1b[2m1s\x1b[0m");
        for tick in 2..5 {
            display.process(format!("\r\x1b[2K{tick}s").as_bytes());
        }
        assert_eq!(display.text(None), ("Working\n4s".into(), false));
        display.process(b"\x1b[2J\x1b[HDone \xe2\x9c");
        display.process(b"\x93");
        assert_eq!(display.text(None).0, "Done ✓");
    }

    #[test]
    fn a_tail_continues_from_the_screen_into_the_scrollback() {
        let mut display = display(3, 20);
        for line in 1..=10 {
            display.process(format!("line {line}\r\n").as_bytes());
        }
        assert_eq!(display.text(None), ("line 9\nline 10".into(), true));
        assert_eq!(display.text(Some(1)), ("line 10".into(), true));
        assert_eq!(
            display.text(Some(7)),
            (
                "line 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10".into(),
                true
            )
        );
        let (all, truncated) = display.text(Some(TERMINAL_TAIL_MAX));
        assert_eq!((all.lines().count(), truncated), (10, false));
        // Reading the scrollback leaves the screen where it was.
        assert_eq!(display.text(None).0, "line 9\nline 10");
    }

    #[test]
    fn long_text_keeps_its_latest_lines_within_the_bound() {
        let mut display = display(24, 200);
        for line in 0..400 {
            display.process(format!("{line:0>199}\r\n").as_bytes());
        }
        let (text, truncated) = display.text(Some(TERMINAL_TAIL_MAX));
        assert!(text.len() <= TEXT_BYTES && truncated);
        assert!(text.ends_with("399"));
    }

    #[test]
    fn rows_dropped_from_a_full_scrollback_are_reported_missing() {
        let mut display = display(3, 20);
        for line in 0..600 {
            display.process(format!("{line}\r\n").as_bytes());
        }
        display.process(b"\x1b[2J");
        let (text, truncated) = display.text(Some(TERMINAL_TAIL_MAX));
        assert_eq!((text.lines().count(), truncated), (500, true));
    }

    #[test]
    fn a_long_unterminated_sequence_leaves_later_text_readable() {
        let mut display = display(3, 20);
        display.process(b"\x1b]0;");
        for _ in 0..64 {
            display.process(&[b'x'; 1024]);
        }
        display.process(b"\x07visible");
        assert_eq!(display.text(None).0, "visible");
    }

    #[test]
    fn a_restart_forgets_the_text_and_reports_the_gap() {
        let mut display = display(4, 20);
        display.process(b"before");
        display.restart(Some([0, 0, 0xff, 0xff]));
        assert_eq!(display.text(None), (String::new(), true));
        display.process(b"after");
        assert_eq!(display.text(None), ("after".into(), true));
    }
}
