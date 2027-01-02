//! What desktops and devices share about a mouse.
use serde::{Deserialize, Serialize};

/// How far one scroll can go in either direction.
pub const SCROLL_MAX: u32 = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    Left,
    Right,
    Middle,
}
