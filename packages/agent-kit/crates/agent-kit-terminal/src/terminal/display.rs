//! Plain-text screen reads from observed PTY bytes. The host supplies
//! trusted size and retention limits. Never feed private intervals.
use super::Rendered;
use std::{collections::VecDeque, num::NonZeroU16};

/// A live terminal emulator. Keep one per terminal incarnation.
pub struct Display {
    parser: vt100::Parser,
    history: usize,
    partial: bool,
}

/// Plain screen rows without trailing whitespace. Earlier content may
/// be unavailable after a reset, eviction or a bounded read.
pub struct Text {
    pub text: String,
    pub truncated: bool,
}

impl Display {
    /// Supply bounded dimensions and scrollback capacity in rows.
    /// Absent dimensions use the emulator defaults.
    #[must_use]
    pub fn new(rows: Option<NonZeroU16>, columns: Option<NonZeroU16>, history: usize) -> Self {
        Self {
            parser: vt100::Parser::new(
                rows.unwrap_or(vt100::Parser::DEFAULT_ROWS),
                columns.unwrap_or(vt100::Parser::DEFAULT_COLS),
                history,
            ),
            history,
            partial: false,
        }
    }

    /// Forget the screen and any pending control sequence after an observation gap.
    pub fn restart(&mut self, rows: Option<NonZeroU16>, columns: Option<NonZeroU16>) {
        *self = Self {
            partial: true,
            ..Self::new(rows, columns, self.history)
        };
    }

    pub fn process(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
    }

    /// The visible grid, including trailing blank rows.
    #[must_use]
    pub fn screen(&self) -> String {
        rows(self.parser.screen()).collect::<Vec<_>>().join("\n")
    }

    /// Preserve faint cells for distinguishing editable input from hints.
    #[must_use]
    pub fn rendered(&self) -> Rendered {
        let screen = self.parser.screen();
        let (rows, columns) = screen.size();
        Rendered::from_rows((0..rows.get()).map(|row| {
            (0..columns.get())
                .filter_map(move |column| screen.cell(row, column))
                .filter(|cell| !cell.is_wide_continuation())
                .map(|cell| (cell.contents(), cell.dim()))
        }))
    }

    /// Read the current screen or a tail extending into scrollback. Ignore
    /// trailing empty screen rows. Reserve one byte per row for a delimiter.
    /// A full history is conservatively reported as truncated.
    pub fn text(&mut self, tail: Option<usize>, mut bytes: usize) -> Text {
        let screen = self.parser.screen_mut();
        let scrolled = screen.scrollback_len();
        let mut truncated = self.partial || (self.history > 0 && scrolled >= self.history);
        let mut output = VecDeque::new();
        let mut offset = 0;
        let mut page: Vec<_> = rows(screen).collect();
        while page.last().is_some_and(String::is_empty) {
            page.pop();
        }
        'pages: loop {
            for row in page.drain(..).rev() {
                let cost = row.len() + 1;
                if cost > bytes || tail.is_some_and(|limit| output.len() == limit) {
                    truncated = true;
                    break 'pages;
                }
                bytes -= cost;
                output.push_front(row);
            }
            if offset == scrolled {
                break;
            }
            if tail.is_none_or(|limit| output.len() == limit) || bytes == 0 {
                truncated = true;
                break;
            }
            let count = usize::from(screen.size().0.get()).min(scrolled - offset);
            offset += count;
            screen.set_scrollback(offset);
            page.extend(rows(screen).take(count));
        }
        if offset > 0 {
            screen.set_scrollback(0);
        }
        Text {
            text: output.make_contiguous().join("\n"),
            truncated,
        }
    }
}

fn rows(screen: &vt100::Screen) -> impl Iterator<Item = String> + '_ {
    let (_, cols) = screen.size();
    screen.rows(0, cols.get()).map(|mut row| {
        row.truncate(row.trim_end().len());
        row
    })
}
