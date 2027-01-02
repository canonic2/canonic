//! Steps that open a browser or an app on a phone, act on what it shows and
//! check it.

use crate::browser::contract::Engine;
use crate::browser::keyboard;
use canonic_driver_kit::element::Element;

pub(super) const NARROW: &str = "Narrow the selector with `within` or `nth`";
/// The name of a page opened without `name`.
const DEFAULT_NAME: &str = "browser";
/// The name of an app opened without `name`.
const DEFAULT_DEVICE_NAME: &str = "app";
/// Target ID prefixes of phones, tablets, simulators and emulators.
pub(crate) const DEVICE_PREFIXES: &[&str] = &["simulator:", "device:", "android:"];
/// The screenshot a failing step leaves.
pub(crate) const FAILURE_SCREENSHOT: &str = "failure";

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PageStep {
    Close,
    Press(Vec<String>),
    Click(Element),
    Read(Element),
    Url,
    Open {
        opened: Opened,
        name: String,
    },
    /// Opens a browser that is signed in with a saved login.
    SignIn {
        login: String,
        engine: Engine,
        name: String,
    },
    /// Makes a page or app the one later steps act on.
    On(String),
    Goto(String),
    Reload,
    /// Quits the app and starts it again.
    Relaunch,
    /// Moves a finger across a phone's screen.
    Swipe(Direction),
    /// Swipes a phone's screen until one match is shown.
    ScrollTo {
        direction: Direction,
        element: Element,
    },
    Fill {
        element: Element,
        value: String,
    },
    Expect {
        element: Element,
        state: State,
    },
    ExpectUrl {
        url: String,
    },
    Screenshot(String),
    /// Follows the page the current page opened.
    Popup {
        name: String,
    },
    /// Answers the current page's JavaScript dialog.
    Dialog {
        message: Option<String>,
        accept: bool,
        prompt: Option<String>,
    },
    /// Attaches files from the working directory to a file input.
    Upload {
        element: Element,
        paths: Vec<String>,
    },
    /// Clicks an element and keeps the file it downloads.
    Download {
        element: Element,
        path: String,
    },
}

/// What `open` starts.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Opened {
    Browser {
        engine: Engine,
        url: String,
    },
    /// An app on a phone, tablet, simulator or emulator, by its target ID.
    Device {
        target: String,
        app: String,
        /// An app file installed first, with no saved data.
        install: Option<String>,
    },
}

pub(crate) use canonic_driver_kit::element::{Direction, State};

pub(super) fn open(opened: Opened, name: Option<&str>) -> Result<PageStep, String> {
    let name = if matches!(opened, Opened::Device { .. }) {
        page_name(name.unwrap_or(DEFAULT_DEVICE_NAME))?
    } else {
        browser_name(name)?
    };
    Ok(PageStep::Open {
        opened,
        name: name.to_owned(),
    })
}

/// The name of a browser page that a step opens.
pub(super) fn browser_name(name: Option<&str>) -> Result<&str, String> {
    page_name(name.unwrap_or(DEFAULT_NAME))
}

pub(super) fn page_name(name: &str) -> Result<&str, String> {
    if !simple_name(name) {
        return Err(format!(
            "a page cannot be named `{name}`; use letters, digits, `-` and `_`"
        ));
    }
    Ok(name)
}

pub(super) fn simple_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn screenshot_name(name: &str) -> bool {
    simple_name(name) && !name.eq_ignore_ascii_case(FAILURE_SCREENSHOT)
}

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
