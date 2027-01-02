//! Steps that open a browser or an app on a phone, act on what it shows and
//! check it.

use crate::browser::contract::Engine;
use crate::browser::keyboard;

pub(super) const NARROW: &str = "Narrow the selector with `within` or `nth`";
pub(crate) use canonic_driver_kit::element::{Direction, State};
pub(crate) use canonic_workflow_kit::runner::drivers::page::FAILURE_SCREENSHOT;
pub(crate) type PageStep = canonic_workflow_kit::runner::drivers::page::PageStep<Engine>;
pub(crate) type Opened = canonic_workflow_kit::runner::drivers::page::Opened<Engine>;

/// A `press` key as a browser spells it. The names and `Ctrl-` prefixes a
/// terminal takes work for both; a browser also takes its own spelling, such
/// as `Meta+K`.
pub(crate) fn browser_key(key: &str) -> Result<String, String> {
    let spelled = canonic_driver_kit_core::input::key_name(key);
    keyboard::press_keys(&spelled)
        .map(|_| spelled)
        .map_err(|_| {
            format!("a browser has no key `{key}`; use a name such as Enter, Escape or Down, or one character, with optional Ctrl-, Alt-, Shift- or Meta-")
        })
}

pub(crate) use canonic_driver_kit::device::mobile_key;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_terminal_key_names() {
        for (key, want) in [
            ("Esc", "Escape"),
            ("Down", "ArrowDown"),
            ("ctrl-a", "Control+a"),
            ("Ctrl-Shift-Left", "Control+Shift+ArrowLeft"),
            ("Meta+K", "Meta+K"),
            ("-", "-"),
            ("+", "+"),
            ("Ctrl-+", "Control++"),
            ("F5", "F5"),
            ("ArrowUp", "ArrowUp"),
        ] {
            assert_eq!(browser_key(key).as_deref(), Ok(want), "{key}");
        }
        assert!(browser_key("Hyper-Q").is_err());
    }

    #[test]
    fn translates_key_names_for_a_phone() {
        for (key, want, modifiers) in [
            ("Enter", "enter", vec![]),
            ("Esc", "escape", vec![]),
            ("Down", "arrow_down", vec![]),
            ("PageUp", "page_up", vec![]),
            ("back", "back", vec![]),
            ("home_screen", "home_screen", vec![]),
            ("Meta-H", "h", vec!["meta"]),
            ("Ctrl-Shift-A", "a", vec!["control", "shift"]),
        ] {
            assert_eq!(mobile_key(key), Ok((want.to_owned(), modifiers)), "{key}");
        }
        assert!(mobile_key("F5").is_err());
        assert!(mobile_key("1").is_err());
    }
}
