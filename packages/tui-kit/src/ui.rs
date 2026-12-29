//! Owns shared presentation primitives, independent of editor state and hosts.

use crate::theme::Presentation;
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Widget,
};

/// Copy-safe horizontal rule with optional heading and metadata.
pub struct Rule<'a> {
    /// Heading.
    pub left: Line<'a>,
    /// Metadata; takes priority at narrow widths.
    pub right: Line<'a>,
    /// One-cell glyph from symbol tokens.
    pub glyph: char,
    /// Rule style.
    pub style: Style,
}

impl Widget for Rule<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let right = u16::try_from(self.right.width())
            .unwrap_or(u16::MAX)
            .min(area.width);
        let left_budget = area
            .width
            .saturating_sub(right.saturating_add(u16::from(right > 0)));
        let left = u16::try_from(self.left.width())
            .unwrap_or(u16::MAX)
            .min(left_budget);
        let symbol = self.glyph.to_string();
        for x in area.x..area.right() {
            buffer[(x, area.y)]
                .set_symbol(&symbol)
                .set_style(self.style);
        }
        if left > 0 {
            self.left.render(Rect::new(area.x, area.y, left, 1), buffer);
            if left < left_budget {
                buffer[(area.x + left, area.y)].set_symbol(" ");
            }
        }
        if right > 0 {
            let x = area.right() - right;
            if x > area.x {
                buffer[(x - 1, area.y)].set_symbol(" ");
            }
            self.right.render(Rect::new(x, area.y, right, 1), buffer);
        }
    }
}

/// The cursor has its own cell. A mark, shortcut or file status remains visible beside it.
pub(crate) fn cursor(p: Presentation, active: bool) -> Span<'static> {
    if active {
        Span::styled(p.symbols.cursor(), p.cursor())
    } else {
        Span::raw(" ")
    }
}

/// Emphasize key names without changing the wording or measured cell widths.
pub(crate) fn hints(text: &str, p: Presentation) -> Line<'static> {
    key_hints(text, p, false)
}

pub(crate) fn key_hints(text: &str, p: Presentation, guided: bool) -> Line<'static> {
    let mut spans = Vec::new();
    let mut first = true;
    for pair in text.split_inclusive(['·', '|']) {
        let word = pair.split_whitespace().next().unwrap_or_default();
        if pair.contains(" more") {
            spans.push(Span::styled(pair.to_owned(), p.muted()));
            continue;
        }
        let shortcut = pair.trim_end_matches(['·', '|']).trim();
        if guided
            && !shortcut.is_empty()
            && shortcut
                .chars()
                .all(|ch| ch.is_ascii_digit() || matches!(ch, ' ' | '-' | '–'))
        {
            let end = pair.len() - pair.trim_start().len() + shortcut.len();
            spans.push(Span::styled(pair[..end].to_owned(), p.shortcut()));
            spans.push(Span::styled(pair[end..].to_owned(), p.muted()));
            continue;
        }
        if !matches!(
            word,
            "↑↓" | "up/down"
                | "↑"
                | "↓"
                | "space"
                | "esc"
                | "enter"
                | "tab"
                | "F1"
                | "F3"
                | "alt-a"
                | "ctrl+c"
                | "ctrl+g"
                | "ctrl+enter"
                | "shift+enter"
                | "shift+↑↓"
                | "1–9"
                | "1-9"
                | "y"
                | "c"
                | "o"
                | "m"
                | "r"
        ) {
            spans.push(Span::styled(pair.to_owned(), p.muted()));
            continue;
        }
        let indent = pair.len() - pair.trim_start().len();
        let ink = if guided {
            p.shortcut()
        } else if first {
            first = false;
            p.accent().add_modifier(ratatui::style::Modifier::BOLD)
        } else {
            p.heading()
        };
        spans.push(Span::styled(pair[..indent + word.len()].to_owned(), ink));
        spans.push(Span::styled(
            pair[indent + word.len()..].to_owned(),
            p.muted(),
        ));
    }
    Line::from(spans)
}

/// Shared choice geometry for forms and permission prompts. The cursor and
/// mark have independent columns, including when the detail wraps below.
pub(crate) struct ChoiceRow {
    pub marker: String,
    pub marked: bool,
    pub active: bool,
    pub label: String,
    pub detail: String,
    pub ink: Style,
}

impl ChoiceRow {
    pub(crate) fn render(
        rows: Vec<Self>,
        p: Presentation,
        width: u16,
        stacked: bool,
    ) -> Vec<Line<'static>> {
        use unicode_width::UnicodeWidthStr;
        let column = rows
            .iter()
            .map(|r| r.label.width() + 2)
            .max()
            .unwrap_or(0)
            .max(28);
        let mark = rows.iter().map(|r| r.marker.width()).max().unwrap_or(0);
        rows.into_iter()
            .flat_map(|row| {
                let active = row.active;
                let mut lines = row.lines(p, width, stacked, column, mark);
                if active {
                    for line in &mut lines {
                        let gap = usize::from(width).saturating_sub(line.width());
                        line.spans.push(Span::raw(" ".repeat(gap)));
                    }
                }
                lines
            })
            .collect()
    }

    fn lines(
        self,
        p: Presentation,
        width: u16,
        stacked: bool,
        column: usize,
        mark_width: usize,
    ) -> Vec<Line<'static>> {
        use crate::text::elide;
        use unicode_width::UnicodeWidthStr;

        let band = if self.active { p.selection() } else { p.base() };
        let detail = p.detail(self.active);
        let mark = if self.active {
            p.cursor()
        } else if self.marked {
            p.accent()
        } else {
            p.muted()
        };
        let padding = " ".repeat(mark_width - self.marker.width());
        let prefix = mark_width + 3;
        let available = usize::from(width).saturating_sub(prefix);
        let column = if stacked || self.detail.is_empty() {
            available
        } else {
            column.min(available)
        };
        let budget =
            u16::try_from(column.saturating_sub(usize::from(column < available))).unwrap_or(0);
        let label = elide(&self.label, budget, p.symbols);
        let gap = column.saturating_sub(label.width());
        let ink = if self.active {
            self.ink
                .add_modifier(ratatui::style::Modifier::BOLD)
                .remove_modifier(ratatui::style::Modifier::DIM)
        } else {
            self.ink
        };
        let mut row = Line::from(vec![
            cursor(p, self.active),
            Span::styled(format!(" {}{padding} ", self.marker), mark),
            Span::styled(label, ink),
        ])
        .style(band);
        if stacked && !self.detail.is_empty() {
            return vec![
                row,
                Line::styled(
                    format!(
                        "{}{}",
                        " ".repeat(prefix),
                        elide(
                            &self.detail,
                            u16::try_from(available).unwrap_or(0),
                            p.symbols
                        )
                    ),
                    band.patch(detail),
                ),
            ];
        }
        if available > column {
            row.spans.push(Span::styled(
                format!(
                    "{}{}",
                    " ".repeat(gap),
                    elide(
                        &self.detail,
                        u16::try_from(available - column).unwrap_or(0),
                        p.symbols
                    )
                ),
                detail,
            ));
        }
        vec![row]
    }
}
