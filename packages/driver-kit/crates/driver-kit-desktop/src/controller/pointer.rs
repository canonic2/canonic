//! How a controller's pointer moves and looks. Neither changes what it can reach.
use canonic_driver_kit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const LABEL_MAX: usize = 40;
/// A movement and the action after it share one request.
const NATURAL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Pointer {
    pub motion: Motion,
    /// Draw a cursor where the controller works. It never receives input.
    pub cursor: Option<Cursor>,
}

/// How the pointer reaches the next target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    /// Appear there at once.
    #[default]
    Direct,
    /// Travel there as a person's hand would, in up to
    /// [`LONGEST`](canonic_driver_kit_core::motion::LONGEST).
    Natural,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cursor {
    /// Red, green and blue.
    pub color: [u8; 3],
    /// Up to 40 characters beside the cursor, such as an agent's name.
    pub label: String,
    /// Show the cursor when this controller captures a display. A capture of one
    /// window never includes it, nor does an application-scoped one with system sound.
    pub captured: bool,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            color: [10, 132, 255],
            label: String::new(),
            captured: true,
        }
    }
}

impl Pointer {
    pub(super) fn validate(&self, timeout: Duration) -> Result<()> {
        if self.motion == Motion::Natural && timeout < NATURAL_TIMEOUT {
            return Err(Error::invalid(
                "natural movement needs a native timeout of at least 5 seconds",
            ));
        }
        if let Some(Cursor { label, .. }) = &self.cursor
            && (label.chars().count() > LABEL_MAX || label.contains(char::is_control))
        {
            return Err(Error::invalid(
                "expected a cursor label of up to 40 printable characters",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_natural_movement_needs_time_for_it() {
        let mut pointer = Pointer::default();
        let short = Duration::from_millis(4999);
        assert!(pointer.validate(short).is_ok());
        pointer.motion = Motion::Natural;
        assert!(pointer.validate(short).is_err());
        assert!(pointer.validate(NATURAL_TIMEOUT).is_ok());
    }
}
