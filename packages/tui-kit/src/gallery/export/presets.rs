//! Deterministic visual regression fixtures. Each frame comes from the same
//! component, scenario and `TestBackend` path as an ordinary gallery export.
//! Equal grids and style tables share storage across terminal profiles.

use super::{Component, Gallery, Styles, scenarios, write_lines};
use crate::theme::{ColorMode, Presentation, Symbols, Theme};
use anyhow::{Context, Result};
use ratatui::{Terminal, backend::TestBackend};
use std::{fmt::Write as _, fs, path::Path};
use unicode_width::UnicodeWidthStr;

const SCENES: &[(Component, &str, u16)] = &[
    (Component::Picker, "review-change", 16),
    (Component::Picker, "styles", 24),
    (Component::Picker, "color-fallbacks", 17),
    (Component::Picker, "details", 19),
    (Component::Picker, "main", 32),
    (Component::Picker, "multi", 32),
    (Component::Chat, "answer", 27),
    (Component::Chat, "welcome", 22),
    (Component::Chat, "streaming", 28),
    (Component::Chat, "actions-off", 28),
    (Component::Chat, "pane", 32),
    (Component::Editor, "main", 20),
    (Component::Dialog, "main", 26),
    (Component::Commands, "main", 25),
    (Component::Composer, "queued", 24),
    (Component::CompletionMenu, "main", 23),
    (Component::ToolCallCard, "failed", 26),
    (Component::QuestionForm, "multiple", 28),
    (Component::PermissionReview, "safe-default", 26),
    (Component::SessionBrowser, "main", 24),
    (Component::TreeBrowser, "files", 24),
    (Component::CodeDiffInspection, "diff", 23),
    (Component::StatusPanelsAndNotices, "main", 26),
    (Component::InlineComposition, "main", 25),
];

pub(in crate::gallery) fn run(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    for &(component, id, rows) in SCENES {
        let path = dir.join(filename(component, id));
        fs::write(&path, render(component, id, rows)?)
            .with_context(|| format!("writing {}", path.display()))?;
        println!("{}", path.display());
    }
    Ok(())
}

fn filename(component: Component, id: &str) -> String {
    format!("{}-{id}.json", scenarios::name(component))
}

fn intern(entries: &mut Vec<String>, value: String) -> usize {
    if let Some(i) = entries.iter().position(|entry| *entry == value) {
        return i;
    }
    entries.push(value);
    entries.len() - 1
}

fn render(component: Component, id: &str, rows: u16) -> Result<String> {
    let mut gallery = Gallery::new();
    let name = scenarios::name(component);
    render_profiles(name, id, rows, |frame, profile| {
        gallery.theme = profile;
        gallery.open_scenario(component, id)?;
        gallery.render_component(frame);
        Ok(())
    })
}

/// Render a deterministic view for all gallery widths, symbols and ink profiles.
/// The returned JSON uses the same versioned grid format as the preset export.
/// # Errors
/// Returns invalid identifiers, drawing errors or a failure from the view.
pub fn render_profiles(
    name: &str,
    id: &str,
    rows: u16,
    mut draw: impl FnMut(&mut ratatui::Frame<'_>, Presentation) -> Result<()>,
) -> Result<String> {
    for key in [name, id] {
        anyhow::ensure!(
            !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid fixture identifier"
        );
    }
    anyhow::ensure!((1..=1000).contains(&rows), "invalid row count");
    let mut frames = Vec::new();
    let mut palettes = Vec::new();
    let mut profiles = Vec::new();
    for columns in [40, 64, 100, 120] {
        for (name, colors) in [
            ("truecolor", ColorMode::TrueColor),
            ("ansi256", ColorMode::Ansi256),
            ("ansi16", ColorMode::Ansi16),
            ("none", ColorMode::NoColor),
        ] {
            for (alphabet, symbols) in [("unicode", Symbols::Unicode), ("ascii", Symbols::Ascii)] {
                for (paper, theme) in [("dark", Theme::Dark), ("light", Theme::Light)] {
                    let profile = Presentation {
                        theme,
                        colors,
                        symbols,
                    };
                    let mut terminal = Terminal::new(TestBackend::new(columns, rows))?;
                    let mut result = Ok(());
                    terminal.draw(|frame| result = draw(frame, profile))?;
                    result?;
                    let (grid, styles) = encode(terminal.backend())?;
                    let grid = intern(&mut frames, grid);
                    let palette = intern(&mut palettes, styles);
                    profiles.push(format!(
                        r#""{columns}/{paper}/{name}/{alphabet}":[{grid},{palette}]"#
                    ));
                }
            }
        }
    }
    Ok(format!(
        "{{\"version\":1,\"component\":\"{name}\",\"scenario\":\"{id}\",\"rows\":{rows},\n\"grids\":[\n{}\n],\n\"palettes\":[\n{}\n],\n\"profiles\":{{\n{}\n}}}}\n",
        frames.join(",\n"),
        palettes.join(",\n"),
        profiles.join(",\n")
    ))
}

fn encode(backend: &TestBackend) -> Result<(String, String)> {
    let mut grid = String::from("{");
    if backend.cursor_visible() {
        let pos = backend.cursor_position();
        write!(grid, "\"cursor\":[{},{}],", pos.x, pos.y)?;
    }
    let buffer = backend.buffer();
    let mut styles = Styles::default();
    let wide: Vec<_> = buffer
        .content
        .iter()
        .enumerate()
        .filter_map(|(i, cell)| (cell.symbol().width() == 2).then_some(i))
        .collect();
    write!(grid, "\"wide\":{wide:?},\"lines\":[")?;
    write_lines(buffer, &mut styles, &mut grid)?;
    grid.push_str("]}");
    Ok((grid, format!("[{}]", styles.json())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_profiles_match_gallery() -> Result<()> {
        for &(component, id, rows) in SCENES {
            let path = Path::new("tests/fixtures/rendered").join(filename(component, id));
            let expected = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
            let actual = render(component, id, rows)?;
            anyhow::ensure!(
                actual == expected,
                "Rendered cells changed for {}. Review the output of cargo gallery --export-presets tests/fixtures/rendered",
                path.display()
            );
        }
        Ok(())
    }
}
