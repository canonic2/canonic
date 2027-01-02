//! Mobile device actions, observations, key mapping and semantic accessibility matching.

use crate::{
    pointer::Mouse,
    ui::{Point, Query},
};
use canonic_driver_kit_core::element::Direction;
use serde_json::Value;
use std::fmt::Write as _;
use std::time::Duration;

mod matching;
mod session;
pub use matching::{
    Prepared, center, checked, describe, edit_query, enabled, find, nodes, read_value, satisfies,
};
pub use session::{Backend, Session};

/// Replacement is never emulated by appending text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replacement {
    Unsupported,
    Focused,
    FreshQuery,
}

/// Native input. Hosts translate only after preflight, including the text
/// and the exact target that will be used after the field is focused.
#[derive(Clone, Debug)]
pub enum Action {
    Tap(Point),
    LongPress {
        point: Point,
        duration_ms: u64,
    },
    Swipe {
        from: Point,
        to: Point,
        duration_ms: u64,
        /// Bend and speed up as a person's finger does, in the same time. See
        /// [`crate::pointer::natural_swipe`].
        natural: bool,
    },
    /// Not every device takes a mouse. An iPhone doesn't.
    Mouse(Mouse),
    Key {
        key: String,
        modifiers: Vec<String>,
    },
    Text {
        text: String,
        replace: bool,
        query: Option<Query>,
    },
    OpenUrl(String),
    Launch(String),
    Restart(String),
    Terminate(String),
    Delay(Duration),
}

impl Action {
    /// # Errors
    /// Reject invalid input before platform-specific admission.
    pub fn validate(&self) -> Result<(), Refusal> {
        let bad = |message| Refusal::new("INVALID_ARGUMENT", message);
        match self {
            Self::Tap(point) => {
                point.validate().map_err(invalid)?;
            }
            Self::LongPress { point, duration_ms } => {
                point.validate().map_err(invalid)?;
                crate::ui::validate_gesture_duration(*duration_ms).map_err(invalid)?;
            }
            Self::Swipe {
                from,
                to,
                duration_ms,
                ..
            } => {
                from.validate().map_err(invalid)?;
                to.validate().map_err(invalid)?;
                crate::ui::validate_gesture_duration(*duration_ms).map_err(invalid)?;
            }
            Self::Mouse(mouse) => {
                mouse.validate().map_err(invalid)?;
            }
            Self::Text { text, query, .. } => {
                if text.len() > 65_536 || text.contains('\0') {
                    return Err(bad("invalid text input"));
                }
                if let Some(query) = query {
                    query.validate().map_err(invalid)?;
                }
            }
            Self::Key { key, modifiers }
                if key.is_empty()
                    || canonic_driver_kit_core::keyboard::modifier_bits(modifiers).is_err() =>
            {
                return Err(bad("invalid key or modifiers"));
            }
            Self::OpenUrl(url) => {
                crate::batch::url(url).map_err(invalid)?;
            }
            Self::Launch(id) | Self::Restart(id) | Self::Terminate(id) if id.trim().is_empty() => {
                return Err(bad("missing app identity"));
            }
            Self::Delay(duration)
                if *duration > Duration::from_millis(crate::batch::DELAY_MAX_MS) =>
            {
                return Err(bad("invalid delay"));
            }
            _ => {}
        }
        Ok(())
    }
}

/// A connection is owned only when the backend positively reports it.
pub struct Connection {
    pub target: String,
    pub borrowed: bool,
}

/// A device request that did not succeed.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Refusal {
    pub code: String,
    pub message: String,
    /// Whether the device may have received the input.
    pub uncertain: bool,
}

impl Refusal {
    #[must_use]
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            uncertain: false,
        }
    }

    #[must_use]
    pub fn uncertain_disconnect() -> Self {
        Self {
            code: "DISCONNECT_UNKNOWN".into(),
            message: "the device did not confirm disconnection".into(),
            uncertain: true,
        }
    }

    #[must_use]
    pub fn qualify(&self, mut message: String) -> String {
        if self.uncertain {
            message.push_str("; the device may have received part of the input");
        }
        message
    }
}

/// What the screen showed in one look.
pub struct Screen {
    pub root: Value,
    pub display: Value,
    /// Partial scope can prove presence, but never absence.
    pub complete: bool,
    /// Interrupted traversal cannot establish uniqueness or position.
    pub truncated: bool,
}

fn invalid(error: canonic_driver_kit_core::error::Error) -> Refusal {
    Refusal::new(&error.code, error.message)
}

/// Where a swipe starts and ends, as display fractions. `Up` moves the
/// finger up, which shows what is further down.
#[must_use]
pub fn swipe_points(direction: Direction) -> (Point, Point) {
    let (from, to) = match direction {
        Direction::Up => ((0.5, 0.75), (0.5, 0.3)),
        Direction::Down => ((0.5, 0.3), (0.5, 0.75)),
        Direction::Left => ((0.8, 0.5), (0.2, 0.5)),
        Direction::Right => ((0.2, 0.5), (0.8, 0.5)),
    };
    (
        Point {
            x: from.0,
            y: from.1,
        },
        Point { x: to.0, y: to.1 },
    )
}

/// The swipe that moves content in `direction` into view: scrolling down
/// swipes up.
#[must_use]
pub fn scroll_swipe(direction: Direction) -> Direction {
    match direction {
        Direction::Up => Direction::Down,
        Direction::Down => Direction::Up,
        Direction::Left => Direction::Right,
        Direction::Right => Direction::Left,
    }
}

/// A `press` key as a phone takes it: the key and its modifiers. The names a
/// terminal and a browser take work too, such as `Enter`, `Down` and
/// `Ctrl-A`, and so do a phone's own, such as `back` and `home_screen`.
/// # Errors
/// Returns an error for an unknown key.
pub fn mobile_key(key: &str) -> Result<(String, Vec<&'static str>), String> {
    let mut modifiers = Vec::new();
    let mut rest = key;
    while let Some((prefix, after)) = rest.split_once(['-', '+']) {
        let modifier = match prefix.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "control",
            "alt" => "alt",
            "shift" => "shift",
            "meta" | "cmd" => "meta",
            _ => break,
        };
        if after.is_empty() {
            break;
        }
        if modifiers.contains(&modifier) {
            return Err(format!("duplicate key modifier `{modifier}`"));
        }
        modifiers.push(modifier);
        rest = after;
    }
    let lower = rest.to_ascii_lowercase();
    let name = match lower.as_str() {
        "esc" | "escape" => "escape",
        "enter" | "return" => "enter",
        "up" | "arrowup" | "arrow_up" => "arrow_up",
        "down" | "arrowdown" | "arrow_down" => "arrow_down",
        "left" | "arrowleft" | "arrow_left" => "arrow_left",
        "right" | "arrowright" | "arrow_right" => "arrow_right",
        "pageup" | "page_up" => "page_up",
        "pagedown" | "page_down" => "page_down",
        "homescreen" | "home_screen" => "home_screen",
        "appswitch" | "app_switch" => "app_switch",
        "volumeup" | "volume_up" => "volume_up",
        "volumedown" | "volume_down" => "volume_down",
        name @ ("tab" | "space" | "backspace" | "delete" | "home" | "end" | "back" | "power") => {
            name
        }
        letter if letter.len() == 1 && letter.as_bytes()[0].is_ascii_lowercase() => letter,
        _ => {
            return Err(format!(
                "a phone has no key `{key}`; use a name such as Enter, Escape, Down, back or home_screen, or a letter, with optional Ctrl-, Alt-, Shift- or Meta-"
            ));
        }
    };
    Ok((name.to_owned(), modifiers))
}

/// Number and describe only a bounded sample.
#[must_use]
pub fn describe_matches(nodes: &[Value]) -> String {
    const LIMIT: usize = 5;
    let mut message = format!("matches {} elements", nodes.len());
    for (index, node) in nodes.iter().take(LIMIT).enumerate() {
        let _ = write!(message, "\n  {}. {}", index + 1, describe(node));
    }
    if nodes.len() > LIMIT {
        let _ = write!(message, "\n  … and {} more", nodes.len() - LIMIT);
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scrolling_down_swipes_up() {
        assert_eq!(scroll_swipe(Direction::Down), Direction::Up);
        let (from, to) = swipe_points(Direction::Up);
        assert!(from.y > to.y);
    }
}
