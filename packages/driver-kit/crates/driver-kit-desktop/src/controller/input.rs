//! Pointer and keyboard actions, validated before they reach a helper.
use super::SurfaceId;
use canonic_driver_kit_core::{
    error::{Error, Result},
    keyboard::{self, Stroke},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

const SCROLL_MAX: u32 = 10_000;
const DRAG_MAX_MS: u64 = 10_000;
/// Typing takes time. Callers split longer text so each request fits its deadline.
const TEXT_MAX: usize = 8192;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

/// One complete action. Points are fractions of the surface, from its top left.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Move {
        surface: SurfaceId,
        at: [f64; 2],
    },
    Click {
        surface: SurfaceId,
        at: [f64; 2],
        #[serde(default)]
        button: Button,
        /// Two for a double click, three for a triple click.
        #[serde(default = "once")]
        count: u8,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    /// Press the control under a point through accessibility. Uses no pointer
    /// with either delivery, and reaches applications that ignore a `Click`
    /// while they are in the background.
    Press {
        surface: SurfaceId,
        at: [f64; 2],
    },
    Drag {
        surface: SurfaceId,
        from: [f64; 2],
        to: [f64; 2],
        #[serde(default)]
        button: Button,
        duration_ms: u64,
    },
    /// Positive distances move toward the right and the end of the content.
    Scroll {
        surface: SurfaceId,
        at: [f64; 2],
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    /// Press one key at its US keyboard position: a named key, a printable
    /// ASCII character or `f1` to `f12`.
    Key {
        name: String,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    /// Type text, including characters outside the current keyboard layout.
    Text {
        text: String,
    },
    /// Bring a window and its application to the front. Requires shared delivery.
    Focus {
        surface: SurfaceId,
    },
}

fn once() -> u8 {
    1
}

impl Input {
    /// Where the pointer goes first.
    pub(super) fn target(&self) -> Option<(SurfaceId, [f64; 2])> {
        match self {
            Self::Move { surface, at }
            | Self::Click { surface, at, .. }
            | Self::Press { surface, at }
            | Self::Scroll { surface, at, .. }
            | Self::Drag {
                surface, from: at, ..
            } => Some((*surface, *at)),
            Self::Key { .. } | Self::Text { .. } | Self::Focus { .. } => None,
        }
    }

    /// Resolve key names and refuse invalid values.
    pub(super) fn encode(&self, timeout: Duration) -> Result<Value> {
        match self {
            Self::Move { at, .. } | Self::Press { at, .. } => point(*at)?,
            Self::Click {
                surface,
                at,
                button,
                count,
                modifiers,
            } => {
                point(*at)?;
                if !(1..=3).contains(count) {
                    return Err(Error::invalid("click count must be between 1 and 3"));
                }
                let modifiers = keyboard::modifier_bits(modifiers)?;
                return Ok(json!({
                    "kind":"click", "surface":surface, "at":at, "button":button,
                    "count":count, "modifiers":modifiers
                }));
            }
            Self::Drag {
                from,
                to,
                duration_ms,
                ..
            } => {
                point(*from)?;
                point(*to)?;
                // Leave time to release the button before the request expires.
                if *duration_ms > DRAG_MAX_MS || Duration::from_millis(*duration_ms) > timeout / 2 {
                    return Err(Error::invalid(
                        "drag must last at most 10 seconds and half the native timeout",
                    ));
                }
            }
            Self::Scroll { at, dx, dy, .. } => {
                point(*at)?;
                if dx.unsigned_abs() > SCROLL_MAX || dy.unsigned_abs() > SCROLL_MAX {
                    return Err(Error::invalid("scroll distance exceeds 10000"));
                }
            }
            Self::Key { name, modifiers } => {
                let Stroke { usage, modifiers } = stroke(name, modifiers)?;
                return Ok(json!({"kind":"key","usage":usage,"modifiers":modifiers}));
            }
            Self::Text { text } => {
                if text.is_empty() || text.len() > TEXT_MAX || text.contains('\0') {
                    return Err(Error::invalid("expected 1 byte to 8 KiB of text"));
                }
            }
            Self::Focus { surface } => {
                if matches!(surface, SurfaceId::Display(_)) {
                    return Err(Error::invalid("focus requires a window"));
                }
            }
        }
        Ok(json!(self))
    }
}

fn point(at: [f64; 2]) -> Result<()> {
    if at.iter().any(|n| !(0.0..=1.0).contains(n)) {
        return Err(Error::invalid("point must be between 0 and 1"));
    }
    Ok(())
}

/// Desktop shortcuts also use digits, punctuation and function keys.
fn stroke(name: &str, modifiers: &[String]) -> Result<Stroke> {
    let function = name
        .strip_prefix('f')
        .filter(|n| !n.starts_with(['0', '+']))
        .and_then(|n| n.parse::<u32>().ok())
        .filter(|n| (1..=12).contains(n));
    if let Some(number) = function {
        return Ok(Stroke {
            usage: 57 + number,
            modifiers: keyboard::modifier_bits(modifiers)?,
        });
    }
    if name.len() == 1 && name.bytes().all(|b| b.is_ascii_graphic()) {
        let mut stroke = keyboard::text(name)?.remove(0);
        stroke.modifiers |= keyboard::modifier_bits(modifiers)?;
        return Ok(stroke);
    }
    keyboard::key(name, modifiers)
}
