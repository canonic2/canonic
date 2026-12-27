//! Sample a single decision with and without its evidence at each color depth.

use crate::{
    picker::{Choice, ChoicePicker, Filter, SelectionMode},
    theme::Presentation,
    ui::{Rule, hints},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::Paragraph,
};

pub(super) fn choices() -> ChoicePicker {
    let options = [
        ("apply", "Apply now", "Write settings.ts"),
        ("log", "Keep it logged", "Keep the patch for review"),
        ("skip", "Skip", "Discard this patch"),
    ]
    .map(|(id, label, detail)| {
        let mut row = Choice::new(id, label);
        row.detail = detail.into();
        row
    });
    ChoicePicker::new(
        options.into(),
        Some("log"),
        SelectionMode::Single,
        Filter::Off,
    )
    .unwrap_or_else(|_| unreachable!("distinct sample choices"))
}

fn evidence(p: Presentation, styles: bool) -> Vec<Line<'static>> {
    let mut lines = if styles {
        vec![
            Line::styled("Schedule a daily digest", p.heading()),
            Line::from("Send at 09:00 in the reader’s time zone."),
            Line::styled("Updated 2 minutes ago", p.muted()),
            Line::from(vec![
                Span::styled("src/digest/settings.ts", p.info()),
                Span::styled("  line 42", p.base().add_modifier(Modifier::UNDERLINED)),
            ]),
            Line::default(),
            Line::styled("State", p.heading()),
            Line::styled("Passed   6 tests", p.success()),
            Line::styled("! Waiting  Review the patch", p.warning()),
            Line::styled("x Failed   Time zone is missing", p.error()),
            Line::default(),
            Line::styled("Surface", p.heading()),
            Line::from(vec![
                Span::styled("  Draft   ", p.base().add_modifier(Modifier::ITALIC)),
                Span::styled("09:00 UTC", p.base().add_modifier(Modifier::CROSSED_OUT)),
                Span::styled("   09:00 local", p.heading()),
            ])
            .style(p.field()),
        ]
    } else {
        vec![
            Line::styled("All checks passed", p.success()),
            Line::styled("src/digest/settings.ts  +1 -1", p.info()),
            Line::default(),
        ]
    };
    for (added, sign, change) in [(false, "-", "{code}"), (true, "+", "{code, timezone}")] {
        lines.push(
            Line::from(vec![
                Span::styled(
                    format!("  42 {sign} "),
                    if added { p.success() } else { p.error() },
                ),
                Span::raw("JSON.stringify("),
                Span::styled(change, p.diff_word(added)),
                Span::raw("),"),
            ])
            .style(p.diff_line(added)),
        );
    }
    lines.push(Line::default());
    if styles {
        lines.push(Line::styled("Focus", p.heading()));
    } else {
        lines.push(Line::styled("! Actions off", p.warning()));
        lines.push(Line::styled(
            "Saved for review. No files changed.",
            p.muted(),
        ));
    }
    lines
}

pub(super) fn render(
    demo: &mut super::PickerDemo,
    frame: &mut Frame<'_>,
    area: Rect,
    p: Presentation,
) {
    if area.is_empty() {
        return;
    }
    let (title, meta, lines) = match demo.scenario {
        16 => (
            "Review change",
            "orbit-api #276",
            vec![
                Line::from(vec![
                    Span::styled("Acme", p.cursor()),
                    Span::styled("  20:14", p.muted()),
                ]),
                Line::from("The digest can use the same time zone as profile sync."),
                Line::from(vec![
                    Span::styled("src/digest/settings.ts", p.info()),
                    Span::styled("  +1", p.success()),
                    Span::styled(" -1", p.error()),
                ]),
                Line::default(),
                Line::styled("! Waiting for a decision", p.warning()),
                Line::styled("Apply the edit to settings.ts?", p.heading()),
            ],
        ),
        17 => ("Digest tests", "6 passed", evidence(p, false)),
        _ => ("Reading order", "Text", evidence(p, true)),
    };
    let row = |n: u16| Rect::new(area.x, area.y + n, area.width, 1);
    frame.render_widget(
        Rule {
            left: Line::styled(title, p.heading()),
            right: Line::styled(meta, p.muted()),
            glyph: p.symbols.rule(),
            style: p.message_line(),
        },
        row(0),
    );
    if area.height < 2 {
        return;
    }
    let lines: Vec<_> = lines
        .into_iter()
        .flat_map(|line| {
            if line.width() <= usize::from(area.width) {
                vec![line]
            } else {
                crate::text::wrapped(&line.to_string(), area.width)
                    .into_iter()
                    .map(|text| Line::styled(text, line.style))
                    .collect()
            }
        })
        .collect();
    let count = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .min(area.height.saturating_sub(6));
    let start = lines.len().saturating_sub(usize::from(count));
    frame.render_widget(
        Paragraph::new(lines[start..].to_vec()),
        Rect::new(area.x, area.y + 1, area.width, count),
    );
    let height = 3.min(area.height.saturating_sub(count + 2));
    let list = Rect::new(area.x, area.y + 1 + count, area.width, height);
    if let Some(result) = &demo.result {
        frame.render_widget(Paragraph::new(result.as_str()).style(p.heading()), list);
    } else {
        demo.picker.render_list(frame, list, p, true);
    }
    let y = (count + height + 2).min(area.height - 1);
    let keys = if demo.result.is_some() {
        "esc back"
    } else if area.width < 40 {
        "enter choose · esc cancel"
    } else {
        "enter choose · ↑↓ move · esc cancel"
    };
    let keys = if p.symbols == crate::theme::Symbols::Ascii {
        keys.replace("↑↓", "up/down").replace('·', "|")
    } else {
        keys.into()
    };
    frame.render_widget(Paragraph::new(hints(&keys, p)), row(y));
    if demo.scenario == 16 && y + 2 < area.height {
        frame.render_widget(
            Paragraph::new("Draft saved for later").style(p.muted()),
            row(y + 2),
        );
    }
}
