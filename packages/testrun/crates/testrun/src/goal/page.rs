//! Steps that open a browser or an app on a phone, act on what it shows and
//! check it.

use super::element::{Element, Kind, check_pattern};
use super::syntax::{Word, parse_duration, safe_relative_path};
use crate::browser::contract::Engine;
use crate::browser::keyboard;
use std::time::Duration;

/// Names `on` gives the program, so a page cannot take them.
pub(super) const PROGRAMS: &[&str] = &["terminal", "mcp"];
/// The name of a page opened without `as`.
const DEFAULT_NAME: &str = "browser";
/// The name of an app opened without `as`.
const DEFAULT_DEVICE_NAME: &str = "app";
/// The name of a popup followed without `as`.
const DEFAULT_POPUP_NAME: &str = "popup";
/// Target ID prefixes of phones, tablets, simulators and emulators.
pub(crate) const DEVICE_PREFIXES: &[&str] = &["simulator:", "device:", "android:"];
/// Run variables a saved value cannot replace.
const RESERVED_VARIABLES: &[&str] = &["WORK", "ROOT", "CWD"];
/// The longest one browser request can wait.
const MAX_WITHIN: Duration = Duration::from_secs(15 * 60);
/// The screenshot a failing step leaves.
pub(crate) const FAILURE_SCREENSHOT: &str = "failure";

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PageStep {
    Open {
        opened: Opened,
        name: String,
    },
    /// Makes a page, an app or the program the one later steps act on.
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
        within: Option<Duration>,
    },
    ExpectUrl {
        url: Address,
        within: Option<Duration>,
    },
    Screenshot(String),
    /// Keeps a value for later steps, which read it as `${NAME}`.
    Save {
        what: Saved,
        name: String,
    },
    /// Follows the page the current page opened.
    Popup {
        name: String,
        within: Option<Duration>,
    },
    /// Answers the current page's JavaScript dialog.
    Dialog {
        message: Option<Message>,
        accept: bool,
        prompt: Option<String>,
        within: Option<Duration>,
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

pub(crate) use canonic_driver_kit::command::{Direction, State};

/// What `save` keeps.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Saved {
    /// A field's value, or else an element's text.
    Element(Element),
    Url,
}

/// The text a dialog's message must contain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    /// Any part of the message, ignoring case.
    Contains(String),
    Pattern(String),
}

/// The address `expect url` waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Address {
    Exact(String),
    Pattern(String),
}

/// Parses a page step, or returns `None` for any other command.
pub(super) fn parse(command: &str, args: &[Word]) -> Result<Option<PageStep>, String> {
    let step = match command {
        "open" => parse_open(args)?,
        "on" => match args {
            [name] => PageStep::On(name.text.clone()),
            _ => return Err("`on` takes the name of an opened page, or `terminal`".to_owned()),
        },
        "goto" => match args {
            [url] => PageStep::Goto(url.text.clone()),
            _ => return Err("`goto` takes a URL".to_owned()),
        },
        "reload" if args.is_empty() => PageStep::Reload,
        "reload" => return Err("`reload` takes nothing after it".to_owned()),
        "relaunch" if args.is_empty() => PageStep::Relaunch,
        "relaunch" => return Err("`relaunch` takes nothing after it".to_owned()),
        "swipe" => match args {
            [direction] => PageStep::Swipe(parse_direction(direction)?),
            _ => return Err("`swipe` takes up, down, left or right".to_owned()),
        },
        "scroll" => parse_scroll(args)?,
        "save" => match args {
            [what @ .., keyword, name] if keyword.is("as") && !what.is_empty() => {
                let what = match what {
                    [url] if url.is("url") => Saved::Url,
                    element => Saved::Element(crate::goal::element::parse(element, Kind::Own)?),
                };
                PageStep::Save {
                    what,
                    name: variable_name(&name.text)?,
                }
            }
            _ => {
                return Err(
                    "`save` takes an element or `url`, then `as NAME`, such as `save field 'Order' as ORDER`"
                        .to_owned(),
                );
            }
        },
        "popup" => parse_popup(args)?,
        "dialog" => parse_dialog(args)?,
        "upload" => parse_upload(args)?,
        "download" => match args {
            [element @ .., keyword, path] if keyword.is("to") && !element.is_empty() => {
                if !safe_relative_path(&path.text) {
                    return Err(format!(
                        "`{}` must be a relative path inside the working directory",
                        path.text
                    ));
                }
                PageStep::Download {
                    element: crate::goal::element::parse(element, Kind::Own)?,
                    path: path.text.clone(),
                }
            }
            _ => {
                return Err(
                    "`download` takes what to click, then `to PATH`, such as `download link 'Export' to export.csv`"
                        .to_owned(),
                );
            }
        },
        "fill" => match args {
            [element @ .., value] if !element.is_empty() => PageStep::Fill {
                element: crate::goal::element::parse(element, Kind::Field)?,
                value: value.text.clone(),
            },
            _ => {
                return Err(
                    "`fill` takes a field and its value, such as `fill 'Email' 'jo@example.com'`"
                        .to_owned(),
                );
            }
        },
        "expect" if args.first().is_some_and(|word| word.is("notification")) => return Ok(None),
        "expect" => parse_expect(args)?,
        "screenshot" => match args {
            [name]
                if simple_name(&name.text)
                    && !name.text.eq_ignore_ascii_case(FAILURE_SCREENSHOT) =>
            {
                PageStep::Screenshot(name.text.clone())
            }
            _ => {
                return Err(format!(
                    "`screenshot` takes a name of letters, digits, `-` and `_`, other than `{FAILURE_SCREENSHOT}`"
                ));
            }
        },
        _ => return Ok(None),
    };
    Ok(Some(step))
}

const OPEN_USAGE: &str = "`open` takes a browser and a URL, such as `open browser.chrome http://127.0.0.1:4317`, or a device's target ID and an app ID, such as `open simulator:UDID com.acme.app`, then optional `install PATH` for an app and `as NAME`";

fn parse_scroll(args: &[Word]) -> Result<PageStep, String> {
    let (direction, element) = match args {
        [keyword, element @ ..] if keyword.is("to") => (Direction::Down, element),
        [direction, keyword, element @ ..] if keyword.is("to") => {
            (parse_direction(direction)?, element)
        }
        _ => {
            return Err(
                "`scroll` takes `to ELEMENT`, or a direction first: `scroll up to text 'Help'`"
                    .to_owned(),
            );
        }
    };
    Ok(PageStep::ScrollTo {
        direction,
        element: crate::goal::element::parse(element, Kind::Own)?,
    })
}

fn parse_popup(args: &[Word]) -> Result<PageStep, String> {
    let (body, within) = split_within(args)?;
    let name = match body {
        [] => DEFAULT_POPUP_NAME,
        [keyword, name] if keyword.is("as") => page_name(&name.text)?,
        _ => {
            return Err("`popup` takes an optional `as NAME`, then `within DURATION`".to_owned());
        }
    };
    Ok(PageStep::Popup {
        name: name.to_owned(),
        within,
    })
}

fn parse_upload(args: &[Word]) -> Result<PageStep, String> {
    let split = args
        .iter()
        .position(|word| word.is("file") || word.is("files"));
    let (element, paths) = match split {
        Some(at) if at > 0 && at + 1 < args.len() => (&args[..at], &args[at + 1..]),
        _ => {
            return Err(
                "`upload` takes a file input, then `file PATH…`, such as `upload 'Avatar' file avatar.png`"
                    .to_owned(),
            );
        }
    };
    let paths: Vec<String> = paths.iter().map(|word| word.text.clone()).collect();
    if let Some(path) = paths.iter().find(|path| !safe_relative_path(path)) {
        return Err(format!(
            "`{path}` must be a relative path inside the working directory"
        ));
    }
    Ok(PageStep::Upload {
        element: crate::goal::element::parse(element, Kind::Field)?,
        paths,
    })
}

fn parse_open(args: &[Word]) -> Result<PageStep, String> {
    let (body, name) = match args {
        [body @ .., keyword, name] if keyword.is("as") => (body, Some(name.text.as_str())),
        _ => (args, None),
    };
    let [target, rest @ ..] = body else {
        return Err(OPEN_USAGE.to_owned());
    };
    let device = DEVICE_PREFIXES
        .iter()
        .any(|prefix| target.text.starts_with(prefix));
    let opened = match rest {
        [url] if !device => Opened::Browser {
            engine: match target.text.as_str() {
                "browser.chrome" => Engine::Chrome,
                "browser.firefox" => Engine::Firefox,
                "browser.webkit" => Engine::Webkit,
                other => {
                    return Err(format!(
                        "`open` cannot open `{other}`; use browser.chrome, browser.firefox, browser.webkit or a device's target ID, such as simulator:UDID"
                    ));
                }
            },
            url: url.text.clone(),
        },
        [app] if device => Opened::Device {
            target: target.text.clone(),
            app: app.text.clone(),
            install: None,
        },
        // A build can land outside the project, such as in Xcode's derived data.
        [app, keyword, path] if device && keyword.is("install") => Opened::Device {
            target: target.text.clone(),
            app: app.text.clone(),
            install: Some(path.text.clone()),
        },
        _ => return Err(OPEN_USAGE.to_owned()),
    };
    open(opened, name)
}

/// Apply the same page naming rules to structured requests and goal lines.
pub(super) fn open(opened: Opened, name: Option<&str>) -> Result<PageStep, String> {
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

pub(super) fn page_name(name: &str) -> Result<&str, String> {
    if !simple_name(name) || PROGRAMS.contains(&name) {
        return Err(format!(
            "a page cannot be named `{name}`; use letters, digits, `-` and `_`, and not terminal or mcp"
        ));
    }
    Ok(name)
}

fn parse_direction(word: &Word) -> Result<Direction, String> {
    Ok(match word.text.as_str() {
        "up" => Direction::Up,
        "down" => Direction::Down,
        "left" => Direction::Left,
        "right" => Direction::Right,
        other => {
            return Err(format!(
                "`{other}` is not a direction; use up, down, left or right"
            ));
        }
    })
}

/// A name `save` can give a value: an environment-variable name that does not
/// replace one of the run's own.
fn variable_name(name: &str) -> Result<String, String> {
    let valid = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid || RESERVED_VARIABLES.contains(&name) {
        return Err(format!(
            "`save` cannot name a value `{name}`; use letters, digits and `_`, starting with a letter, other than WORK, ROOT or CWD"
        ));
    }
    Ok(name.to_owned())
}

/// Splits a trailing `within DURATION` off a step's words.
fn split_within(args: &[Word]) -> Result<(&[Word], Option<Duration>), String> {
    match args {
        [body @ .., keyword, value] if keyword.is("within") => {
            let within = parse_duration(&value.text)?;
            if within > MAX_WITHIN {
                return Err("`within` on a page takes at most 15 minutes".to_owned());
            }
            Ok((body, Some(within)))
        }
        _ => Ok((args, None)),
    }
}

fn parse_dialog(args: &[Word]) -> Result<PageStep, String> {
    let (body, within) = split_within(args)?;
    let answer = body
        .iter()
        .position(|word| word.is("accept") || word.is("dismiss"));
    let (message, accept, prompt) = match answer {
        Some(at) if at <= 1 && body.len() - at <= 2 => {
            let accept = body[at].is("accept");
            let prompt = body.get(at + 1).map(|word| word.text.clone());
            if prompt.is_some() && !accept {
                return Err("`dismiss` takes nothing after it".to_owned());
            }
            let message = body[..at].first().map(|word| match word.pattern() {
                Some(source) => check_pattern(source).map(|()| Message::Pattern(source.to_owned())),
                None => Ok(Message::Contains(word.text.clone())),
            });
            (message.transpose()?, accept, prompt)
        }
        _ => {
            return Err(
                "`dialog` takes an optional message, then `accept` with optional text to enter, or `dismiss`, such as `dialog 'Delete?' accept`"
                    .to_owned(),
            );
        }
    };
    Ok(PageStep::Dialog {
        message,
        accept,
        prompt,
        within,
    })
}

fn parse_expect(args: &[Word]) -> Result<PageStep, String> {
    let (body, within) = split_within(args)?;
    if let [keyword, rest @ ..] = body
        && keyword.is("url")
    {
        let [url] = rest else {
            return Err("`expect url` takes a URL or a `/…/` pattern".to_owned());
        };
        let url = match url.pattern() {
            Some(source) => {
                check_pattern(source)?;
                Address::Pattern(source.to_owned())
            }
            None => Address::Exact(url.text.clone()),
        };
        return Ok(PageStep::ExpectUrl { url, within });
    }
    let (element, state) = match body {
        [element @ .., keyword, state] if keyword.is("is") => {
            let state = match state.text.as_str() {
                "visible" => State::Visible,
                "gone" => State::Gone,
                "enabled" => State::Enabled,
                "disabled" => State::Disabled,
                "on" => State::On,
                "off" => State::Off,
                other => {
                    return Err(format!(
                        "`expect` cannot check `is {other}`; use visible, gone, enabled, disabled, on or off"
                    ));
                }
            };
            (element, state)
        }
        [element @ .., keyword, value] if keyword.is("has") => {
            (element, State::Value(value.text.clone()))
        }
        _ => (body, State::Visible),
    };
    if element.is_empty() {
        return Err(
            "`expect` takes an element, such as `expect button 'Save' is disabled`, `url URL` or `notification METHOD`"
                .to_owned(),
        );
    }
    Ok(PageStep::Expect {
        element: crate::goal::element::parse(element, Kind::Own)?,
        state,
        within,
    })
}

pub(super) fn simple_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// A `press` key as a browser spells it. The names and `Ctrl-` prefixes a
/// terminal takes work for both; a browser also takes its own spelling, such
/// as `Meta+K`.
pub(crate) fn browser_key(key: &str) -> Result<String, String> {
    let mut modifiers = Vec::new();
    let mut rest = key;
    while let Some((prefix, after)) = rest.split_once(['-', '+']) {
        let modifier = match prefix.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Control",
            "alt" => "Alt",
            "shift" => "Shift",
            "meta" | "cmd" => "Meta",
            "controlormeta" => "ControlOrMeta",
            _ => break,
        };
        if after.is_empty() {
            break;
        }
        modifiers.push(modifier);
        rest = after;
    }
    let name = match rest.to_ascii_lowercase().as_str() {
        "esc" | "escape" => "Escape",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "space" => "Space",
        "enter" => "Enter",
        "tab" => "Tab",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        _ => rest,
    };
    modifiers.push(name);
    let spelled = modifiers.join("+");
    keyboard::press_keys(&spelled)
        .map(|_| spelled)
        .map_err(|_| {
            format!("a browser has no key `{key}`; use a name such as Enter, Escape or Down, or one character, with optional Ctrl-, Alt-, Shift- or Meta-")
        })
}

/// A `press` key as a phone takes it: the key and its modifiers. The names a
/// terminal and a browser take work too, such as `Enter`, `Down` and
/// `Ctrl-A`, and so do a phone's own, such as `back` and `home_screen`.
pub(crate) fn mobile_key(key: &str) -> Result<(String, Vec<&'static str>), String> {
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

#[cfg(test)]
mod tests {
    use super::super::syntax::words;
    use super::*;

    fn step(line: &str) -> Result<PageStep, String> {
        let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
        parse(command, &words(rest)).map(|step| step.expect("a page step"))
    }

    #[test]
    fn parses_page_steps() {
        assert_eq!(
            step("open browser.firefox http://127.0.0.1:4317 as admin").unwrap(),
            PageStep::Open {
                opened: Opened::Browser {
                    engine: Engine::Firefox,
                    url: "http://127.0.0.1:4317".into(),
                },
                name: "admin".into()
            }
        );
        assert_eq!(
            step("open simulator:ACME-UDID com.acme.app install build/Acme.app").unwrap(),
            PageStep::Open {
                opened: Opened::Device {
                    target: "simulator:ACME-UDID".into(),
                    app: "com.acme.app".into(),
                    install: Some("build/Acme.app".into()),
                },
                name: "app".into()
            }
        );
        // `${{ device }}` is replaced before steps are read; `${device}` only
        // when the step runs, too late to tell a device from a browser.
        let error = step("open ${device} ${app} as phone").unwrap_err();
        assert!(error.contains("cannot open `${device}`"), "{error}");
        let element = |text: &str, kind| crate::goal::element::parse(&words(text), kind).unwrap();
        assert_eq!(
            step("fill Email in form Billing jo@example.com").unwrap(),
            PageStep::Fill {
                element: element("field Email in form Billing", Kind::Own),
                value: "jo@example.com".into()
            }
        );
        for (line, want, state) in [
            ("expect button Save", "button Save", State::Visible),
            (
                "expect button Save is visible",
                "button Save",
                State::Visible,
            ),
            ("expect dialog is gone within 2s", "dialog", State::Gone),
            ("expect switch Alerts is on", "switch Alerts", State::On),
            (
                "expect field Email has 'is gone'",
                "field Email",
                State::Value("is gone".into()),
            ),
        ] {
            assert_eq!(
                step(line).unwrap(),
                PageStep::Expect {
                    element: element(want, Kind::Own),
                    state,
                    within: line.ends_with("2s").then(|| Duration::from_secs(2)),
                },
                "{line}"
            );
        }
        assert_eq!(
            step("expect url '/members$/' within 1s").unwrap(),
            PageStep::ExpectUrl {
                url: Address::Pattern("members$".into()),
                within: Some(Duration::from_secs(1))
            }
        );
    }

    #[test]
    fn parses_phone_and_browser_event_steps() {
        let element = |text: &str, kind| crate::goal::element::parse(&words(text), kind).unwrap();
        for (line, want) in [
            ("relaunch", PageStep::Relaunch),
            ("swipe left", PageStep::Swipe(Direction::Left)),
            (
                "scroll to text Help",
                PageStep::ScrollTo {
                    direction: Direction::Down,
                    element: element("text Help", Kind::Own),
                },
            ),
            (
                "scroll up to button Top",
                PageStep::ScrollTo {
                    direction: Direction::Up,
                    element: element("button Top", Kind::Own),
                },
            ),
            (
                "save field Order as ORDER",
                PageStep::Save {
                    what: Saved::Element(element("field Order", Kind::Own)),
                    name: "ORDER".into(),
                },
            ),
            (
                "save url as RECEIPT_URL",
                PageStep::Save {
                    what: Saved::Url,
                    name: "RECEIPT_URL".into(),
                },
            ),
            (
                "popup",
                PageStep::Popup {
                    name: "popup".into(),
                    within: None,
                },
            ),
            (
                "popup as receipt within 10s",
                PageStep::Popup {
                    name: "receipt".into(),
                    within: Some(Duration::from_secs(10)),
                },
            ),
            (
                "dialog accept",
                PageStep::Dialog {
                    message: None,
                    accept: true,
                    prompt: None,
                    within: None,
                },
            ),
            (
                "dialog 'Delete Acme?' dismiss within 2s",
                PageStep::Dialog {
                    message: Some(Message::Contains("Delete Acme?".into())),
                    accept: false,
                    prompt: None,
                    within: Some(Duration::from_secs(2)),
                },
            ),
            (
                "dialog '/^Rename/' accept 'Acme 2'",
                PageStep::Dialog {
                    message: Some(Message::Pattern("^Rename".into())),
                    accept: true,
                    prompt: Some("Acme 2".into()),
                    within: None,
                },
            ),
            (
                "upload Avatar file avatar.png",
                PageStep::Upload {
                    element: element("field Avatar", Kind::Own),
                    paths: vec!["avatar.png".into()],
                },
            ),
            (
                "upload 'Attachments' files a.txt docs/b.pdf",
                PageStep::Upload {
                    element: element("field Attachments", Kind::Own),
                    paths: vec!["a.txt".into(), "docs/b.pdf".into()],
                },
            ),
            (
                "download link Export to out/members.csv",
                PageStep::Download {
                    element: element("link Export", Kind::Own),
                    path: "out/members.csv".into(),
                },
            ),
        ] {
            assert_eq!(step(line).as_ref(), Ok(&want), "{line}");
        }
    }

    #[test]
    fn refuses_page_steps_it_cannot_read() {
        for (line, needle) in [
            ("open simulator:ACME", "takes a browser"),
            (
                "open simulator:ACME com.acme.app install",
                "takes a browser",
            ),
            (
                "open browser.chrome http://acme.test install x",
                "takes a browser",
            ),
            ("relaunch now", "nothing after"),
            ("swipe sideways", "not a direction"),
            ("scroll button Top", "`to ELEMENT`"),
            ("save field Order", "`as NAME`"),
            ("save field Order as 1ST", "cannot name"),
            ("save url as ROOT", "cannot name"),
            ("popup as terminal", "cannot be named"),
            ("popup receipt", "optional `as NAME`"),
            ("dialog", "`accept`"),
            ("dialog dismiss 'text'", "nothing after"),
            ("dialog '/(/' accept", "regular expression"),
            ("upload Avatar", "`file PATH"),
            (
                "upload Avatar file ../secret",
                "inside the working directory",
            ),
            ("download link Export", "`to PATH`"),
            (
                "download link Export to /etc/out",
                "inside the working directory",
            ),
            ("open chrome http://acme.test", "browser.chrome"),
            ("open browser.chrome", "takes a browser"),
            (
                "open browser.chrome http://acme.test as terminal",
                "cannot be named",
            ),
            ("fill Email", "takes a field"),
            ("expect button Save is ready", "use visible"),
            ("expect button Save within 20m", "15 minutes"),
            ("expect is gone", "takes an element"),
            ("expect url '/(/'", "regular expression"),
            ("screenshot ../x", "letters"),
            ("screenshot Failure", "other than"),
        ] {
            let error = step(line).unwrap_err();
            assert!(error.contains(needle), "{line}: {error}");
        }
    }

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
