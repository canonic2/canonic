//! Steps that open a browser, act on a page and check it.

use super::element::{Element, Kind, check_pattern};
use super::syntax::{Word, parse_duration};
use crate::browser::contract::Engine;
use crate::browser::keyboard;
use std::time::Duration;

/// Names `on` gives the program, so a page cannot take them.
pub(super) const PROGRAMS: &[&str] = &["terminal", "mcp"];
/// The name of a page opened without `as`.
const DEFAULT_NAME: &str = "browser";
/// The longest one browser request can wait.
const MAX_WITHIN: Duration = Duration::from_secs(15 * 60);
/// The screenshot a failing step leaves.
pub(crate) const FAILURE_SCREENSHOT: &str = "failure";

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PageStep {
    Open {
        engine: Engine,
        url: String,
        name: String,
    },
    /// Makes a page, or the program, the one later steps act on.
    On(String),
    Goto(String),
    Reload,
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
}

/// What `expect` waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Visible,
    Gone,
    Enabled,
    Disabled,
    On,
    Off,
    Value(String),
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
        "fill" => match args {
            [element @ .., value] if !element.is_empty() => PageStep::Fill {
                element: Element::parse(element, Kind::Field)?,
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

fn parse_open(args: &[Word]) -> Result<PageStep, String> {
    let (target, url, name) = match args {
        [target, url] => (target, url, DEFAULT_NAME),
        [target, url, keyword, name] if keyword.is("as") => (target, url, name.text.as_str()),
        _ => {
            return Err(
                "`open` takes a browser and a URL, such as `open browser.chrome http://127.0.0.1:4317`, then optional `as NAME`"
                    .to_owned(),
            );
        }
    };
    let engine = match target.text.as_str() {
        "browser.chrome" => Engine::Chrome,
        "browser.firefox" => Engine::Firefox,
        "browser.webkit" => Engine::Webkit,
        other => {
            return Err(format!(
                "`open` cannot open `{other}`; use browser.chrome, browser.firefox or browser.webkit"
            ));
        }
    };
    if !simple_name(name) || PROGRAMS.contains(&name) {
        return Err(format!(
            "a page cannot be named `{name}`; use letters, digits, `-` and `_`, and not terminal or mcp"
        ));
    }
    Ok(PageStep::Open {
        engine,
        url: url.text.clone(),
        name: name.to_owned(),
    })
}

fn parse_expect(args: &[Word]) -> Result<PageStep, String> {
    let (body, within) = match args {
        [body @ .., keyword, value] if keyword.is("within") => {
            let within = parse_duration(&value.text)?;
            if within > MAX_WITHIN {
                return Err("`within` on a page takes at most 15 minutes".to_owned());
            }
            (body, Some(within))
        }
        _ => (args, None),
    };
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
        element: Element::parse(element, Kind::Own)?,
        state,
        within,
    })
}

fn simple_name(name: &str) -> bool {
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
                engine: Engine::Firefox,
                url: "http://127.0.0.1:4317".into(),
                name: "admin".into()
            }
        );
        let element = |text: &str, kind| Element::parse(&words(text), kind).unwrap();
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
    fn refuses_page_steps_it_cannot_read() {
        for (line, needle) in [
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
}
