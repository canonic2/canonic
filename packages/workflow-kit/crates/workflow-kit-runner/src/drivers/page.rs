//! Browser and mobile commands ready for host session dispatch.
use super::{Command, Surface};
use canonic_driver_kit_selectors::element::{Direction, Element, Selector, State};
use canonic_workflow_kit_engine::safe_relative_path;
use serde_json::Value;

/// The name of a page opened without `name`.
const DEFAULT_NAME: &str = "browser";
/// The name of an app opened without `name`.
const DEFAULT_DEVICE_NAME: &str = "app";
/// Target ID prefixes of phones, tablets, simulators and emulators.
const DEVICE_PREFIXES: &[&str] = &["simulator:", "device:", "android:"];
/// The screenshot a failing step leaves.
pub const FAILURE_SCREENSHOT: &str = "failure";

#[derive(Clone, Debug, PartialEq)]
pub enum PageStep<Engine> {
    Close,
    Press(Vec<String>),
    Click(Element),
    Read(Element),
    Url,
    Open {
        opened: Opened<Engine>,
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
pub enum Opened<Engine> {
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

fn open<Engine>(opened: Opened<Engine>, name: Option<&str>) -> Result<PageStep<Engine>, String> {
    let fallback = if matches!(opened, Opened::Device { .. }) {
        DEFAULT_DEVICE_NAME
    } else {
        DEFAULT_NAME
    };
    Ok(PageStep::Open {
        opened,
        name: page_name(name.unwrap_or(fallback))?.to_owned(),
    })
}

fn page_name(name: &str) -> Result<&str, String> {
    if !simple_name(name) {
        return Err(format!(
            "a page cannot be named `{name}`; use letters, digits, `-` and `_`"
        ));
    }
    Ok(name)
}

fn simple_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[must_use]
pub fn screenshot_name(name: &str) -> bool {
    simple_name(name) && !name.eq_ignore_ascii_case(FAILURE_SCREENSHOT)
}

fn launch<Engine>(
    target: String,
    app: String,
    install: Option<String>,
    name: Option<&str>,
) -> Result<PageStep<Engine>, String> {
    if !DEVICE_PREFIXES.iter().any(|p| target.starts_with(p)) || app.is_empty() {
        return Err("Give a mobile target ID and an app identifier".into());
    }
    open(
        Opened::Device {
            target,
            app,
            install,
        },
        name,
    )
}

/// Validate a resolved command before any session access.
///
/// # Errors
/// Refuses invalid selectors, surface operations, names and transfer paths.
pub fn decode<Engine>(
    surface: Surface,
    operation: &str,
    args: Value,
    resolve_engine: impl FnOnce(Option<String>) -> Option<Engine>,
) -> Result<PageStep<Engine>, String> {
    let element = |s: Selector| {
        let element = s.element()?;
        if surface == Surface::Device {
            element.mobile()?;
        }
        Ok::<_, String>(element)
    };
    let step = match surface.decode(operation, args)? {
        Command::On { name } => {
            page_name(&name)?;
            PageStep::On(name)
        }
        Command::Close {} => PageStep::Close,
        Command::Press { keys } if !keys.is_empty() => PageStep::Press(keys),
        Command::Click { element: s } => PageStep::Click(element(s)?),
        Command::Read { element: s } => PageStep::Read(element(s)?),
        Command::Url {} => PageStep::Url,
        Command::Open { url, engine, name } if !url.trim().is_empty() => {
            let engine = resolve_engine(engine).ok_or("Unknown browser engine")?;
            open(Opened::Browser { engine, url }, name.as_deref())?
        }
        Command::Launch {
            target,
            app,
            install,
            name,
        } => launch(target, app, install, name.as_deref())?,
        Command::Fill { element: s, value } => PageStep::Fill {
            element: element(s)?,
            value,
        },
        Command::Expect { element: s, state } => PageStep::Expect {
            element: element(s)?,
            state,
        },
        Command::ExpectUrl { url } => PageStep::ExpectUrl { url },
        Command::Screenshot { name } if screenshot_name(&name) => PageStep::Screenshot(name),
        Command::Goto { url } => PageStep::Goto(url),
        Command::Reload {} => PageStep::Reload,
        Command::Relaunch {} => PageStep::Relaunch,
        Command::Swipe { direction } => PageStep::Swipe(direction),
        Command::ScrollTo {
            direction,
            element: s,
        } => PageStep::ScrollTo {
            direction,
            element: element(s)?,
        },
        Command::Popup { name } => {
            page_name(&name)?;
            PageStep::Popup { name }
        }
        Command::Dialog {
            accept,
            contains,
            prompt,
        } => PageStep::Dialog {
            accept,
            message: contains,
            prompt,
        },
        Command::Upload { element: s, paths }
            if !paths.is_empty() && paths.iter().all(|path| safe_relative_path(path)) =>
        {
            PageStep::Upload {
                element: element(s)?,
                paths,
            }
        }
        Command::Download { element: s, path } if safe_relative_path(&path) => PageStep::Download {
            element: element(s)?,
            path,
        },
        _ => return Err("Invalid URL, screenshot name, keys or transfer path".into()),
    };
    Ok(step)
}
