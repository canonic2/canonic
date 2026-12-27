//! Writes each component's runnable gallery scenarios as styled terminal frames,
//! so design tools can show the shipped rendering without a terminal.
//!
//! Each component gets `<component>.json`:
//!
//! ```json
//! {"component":"dialog","columns":100,"rows":32,"version":1,
//!  "styles":[{"fg":null,"bg":null,"m":""},{"fg":"#5fd7d7","bg":null,"m":"b"}],
//!  "scenarios":[{"id":"main","light":false,"cursor":[12,4],
//!                "lines":[[["rename branch",1],[" ── ",0]]],"wide":[]}]}
//! ```
//!
//! A line is a list of `[text, style]` runs, with trailing unstyled blanks
//! dropped. A color is `null` for the terminal's default, `#rrggbb`, or
//! `ansi-<0..15>` for a palette color the viewer's terminal scheme decides.
//! Modifier letters: `b` bold, `d` dim, `i` italic, `u` underline,
//! `r` reversed, `s` crossed out, `h` hidden, `k` blinking. `cursor` is present
//! only when the scenario shows the terminal cursor. The row-major positions
//! in `wide` each start a two-cell character.

pub(super) mod presets;

use super::{Component, Gallery, scenarios};
use crate::theme::{Presentation, Theme};
use anyhow::{Context, Result};
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::Buffer,
    style::{Color, Modifier},
};
use std::{fmt::Write as _, fs, path::Path};
use unicode_width::UnicodeWidthStr;

/// Export every component into `dir`, printing each written path.
pub(super) fn run(dir: &Path, presentation: Presentation, columns: u16, rows: u16) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    for component in scenarios::COMPONENTS {
        let path = dir.join(format!("{}.json", scenarios::name(component)));
        let json = component_json(component, presentation, columns, rows)?;
        fs::write(&path, json).with_context(|| format!("writing {}", path.display()))?;
        println!("{}", path.display());
    }
    Ok(())
}

/// Runnable scenarios in registry order, then the main-view profiles. An entry
/// that shares a profile's name opens as that profile, so it is listed once.
fn scenario_ids(component: Component) -> Vec<&'static str> {
    let mut ids: Vec<_> = scenarios::entries(component)
        .iter()
        .filter(|entry| entry.fixture.is_some())
        .map(|entry| entry.id)
        .collect();
    for profile in scenarios::PROFILES {
        if !ids.contains(&profile) {
            ids.push(profile);
        }
    }
    ids
}

fn component_json(
    component: Component,
    presentation: Presentation,
    columns: u16,
    rows: u16,
) -> Result<String> {
    let mut styles = Styles::default();
    let mut frames = Vec::new();
    let mut gallery = Gallery::new();
    for id in scenario_ids(component) {
        // Opening a scenario resets its component; profiles also change the
        // shared presentation, so restore that first.
        gallery.theme = presentation;
        gallery.open_scenario(component, id)?;
        let mut terminal = Terminal::new(TestBackend::new(columns, rows))?;
        terminal.draw(|frame| gallery.render_component(frame))?;
        let backend = terminal.backend();
        let mut frame = format!(
            "{{\"id\":{},\"light\":{}",
            quote(id),
            matches!(gallery.theme.theme, Theme::Light)
        );
        if backend.cursor_visible() {
            let at = backend.cursor_position();
            write!(frame, ",\"cursor\":[{},{}]", at.x, at.y)?;
        }
        frame.push_str(",\"lines\":[");
        let wide = write_lines(backend.buffer(), &mut styles, &mut frame)?;
        write!(frame, "],\"wide\":[{}]}}", wide.join(","))?;
        frames.push(frame);
    }
    Ok(format!(
        "{{\"component\":{},\"columns\":{columns},\"rows\":{rows},\"version\":1,\"styles\":[{}],\"scenarios\":[\n{}\n]}}\n",
        quote(scenarios::name(component)),
        styles.json(),
        frames.join(",\n")
    ))
}

fn write_lines(buffer: &Buffer, styles: &mut Styles, out: &mut String) -> Result<Vec<String>> {
    let area = buffer.area;
    let mut wide = Vec::new();
    for y in area.top()..area.bottom() {
        let mut runs: Vec<(usize, String)> = Vec::new();
        let mut x = area.left();
        while x < area.right() {
            let cell = &buffer[(x, y)];
            let symbol = cell.symbol();
            let style = styles.index(cell.fg, cell.bg, cell.modifier);
            match runs.last_mut() {
                Some((last, text)) if *last == style => text.push_str(symbol),
                _ => runs.push((style, symbol.to_owned())),
            }
            // A wide grapheme covers the cell after it.
            let width = u16::try_from(symbol.width().max(1)).unwrap_or(1);
            if width == 2 {
                let index =
                    u32::from(y - area.top()) * u32::from(area.width) + u32::from(x - area.left());
                wide.push(index.to_string());
            }
            x = x.saturating_add(width);
        }
        if let Some((style, text)) = runs.last_mut()
            && styles.blank_is_invisible(*style)
        {
            text.truncate(text.trim_end().len());
            if text.is_empty() {
                runs.pop();
            }
        }
        if y > area.top() {
            out.push(',');
        }
        out.push('[');
        for (index, (style, text)) in runs.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            write!(out, "[{},{style}]", quote(text))?;
        }
        out.push(']');
    }
    Ok(wide)
}

/// Distinct cell styles of one component file, indexed in first-use order.
/// A file uses a few dozen styles, so a linear search is enough.
#[derive(Default)]
struct Styles {
    keys: Vec<(Color, Color, Modifier)>,
}

impl Styles {
    fn index(&mut self, fg: Color, bg: Color, modifier: Modifier) -> usize {
        let key = (fg, bg, modifier);
        self.keys.iter().position(|k| *k == key).unwrap_or_else(|| {
            self.keys.push(key);
            self.keys.len() - 1
        })
    }

    /// Whether a blank cell in this style looks like the terminal background.
    fn blank_is_invisible(&self, index: usize) -> bool {
        let (_, bg, modifier) = self.keys[index];
        bg == Color::Reset
            && !modifier
                .intersects(Modifier::REVERSED | Modifier::UNDERLINED | Modifier::CROSSED_OUT)
    }

    fn json(&self) -> String {
        self.keys
            .iter()
            .map(|&(fg, bg, modifier)| {
                format!(
                    "{{\"fg\":{},\"bg\":{},\"m\":\"{}\"}}",
                    color(fg),
                    color(bg),
                    modifiers(modifier)
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn color(color: Color) -> String {
    let ansi = |n: u8| format!("\"ansi-{n}\"");
    let hex = |r: u8, g: u8, b: u8| format!("\"#{r:02x}{g:02x}{b:02x}\"");
    match color {
        Color::Reset => "null".into(),
        Color::Black => ansi(0),
        Color::Red => ansi(1),
        Color::Green => ansi(2),
        Color::Yellow => ansi(3),
        Color::Blue => ansi(4),
        Color::Magenta => ansi(5),
        Color::Cyan => ansi(6),
        Color::Gray => ansi(7),
        Color::DarkGray => ansi(8),
        Color::LightRed => ansi(9),
        Color::LightGreen => ansi(10),
        Color::LightYellow => ansi(11),
        Color::LightBlue => ansi(12),
        Color::LightMagenta => ansi(13),
        Color::LightCyan => ansi(14),
        Color::White => ansi(15),
        Color::Indexed(n) if n < 16 => ansi(n),
        // The xterm 6×6×6 color cube.
        Color::Indexed(n) if n < 232 => {
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            let n = n - 16;
            hex(level(n / 36), level(n / 6 % 6), level(n % 6))
        }
        // The xterm grayscale ramp.
        Color::Indexed(n) => {
            let v = 8 + (n - 232) * 10;
            hex(v, v, v)
        }
        Color::Rgb(r, g, b) => hex(r, g, b),
    }
}

fn modifiers(modifier: Modifier) -> String {
    [
        (Modifier::BOLD, 'b'),
        (Modifier::DIM, 'd'),
        (Modifier::ITALIC, 'i'),
        (Modifier::UNDERLINED, 'u'),
        (Modifier::REVERSED, 'r'),
        (Modifier::CROSSED_OUT, 's'),
        (Modifier::HIDDEN, 'h'),
        (Modifier::SLOW_BLINK | Modifier::RAPID_BLINK, 'k'),
    ]
    .into_iter()
    .filter(|(flag, _)| modifier.intersects(*flag))
    .map(|(_, letter)| letter)
    .collect()
}

fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            ch if u32::from(ch) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(ch));
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}
