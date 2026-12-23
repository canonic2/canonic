//! A stable action vocabulary for hosts with structured arguments.
//!
//! Operation names are literal. Selectors and their names are data, even
//! when they look like a regular expression, shell syntax or a template.
use crate::element::{Element, Kind, Name, Part};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    Browser,
    Device,
}

impl Surface {
    /// Check the operation even when its arguments depend on earlier results.
    #[must_use]
    pub fn supports(self, operation: &str) -> bool {
        match operation {
            "open" | "on" | "close" | "goto" | "press" | "fill" | "expect" | "read"
            | "screenshot" => true,
            "click" | "reload" | "url" | "expect_url" | "popup" | "dialog" | "upload"
            | "download" => self == Self::Browser,
            "tap" | "relaunch" | "swipe" | "scroll_to" => self == Self::Device,
            _ => false,
        }
    }

    /// # Errors
    /// Rejects cross-surface operations, missing arguments and unknown fields.
    /// Hosts validate platform engine names, file access and session ownership.
    pub fn decode(self, operation: &str, arguments: Value) -> Result<Command, String> {
        if !self.supports(operation) || !arguments.is_object() {
            return Err("unsupported operation or missing argument object".into());
        }
        let key = match (self, operation) {
            (Self::Device, "open") => "launch",
            (Self::Device, "tap") => "click",
            _ => operation,
        };
        serde_json::from_value(Value::Object(
            [(key.to_owned(), arguments)].into_iter().collect(),
        ))
        .map_err(|_| format!("invalid arguments for {operation}"))
    }
}

/// A literal selector. `role` also accepts `text`, `field` and `testid`.
/// The first container is nearest the element. Positions start at one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    role: String,
    name: Option<String>,
    #[serde(default)]
    within: Vec<Container>,
    frame: Option<String>,
    nth: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Container {
    role: String,
    name: Option<String>,
}

fn part(role: &str, name: Option<&str>) -> Result<Part, String> {
    let kind = Kind::keyword(role).ok_or("unknown role")?;
    Ok(Part {
        kind,
        name: name.map(Name::literal).transpose()?,
    })
}

impl Selector {
    /// # Errors
    /// Checks the names, roles, position and the resulting locator.
    pub fn element(self) -> Result<Element, String> {
        let target = part(&self.role, self.name.as_deref())?;
        let within = self
            .within
            .iter()
            .map(|c| part(&c.role, c.name.as_deref()))
            .collect::<Result<_, _>>()?;
        Element::new(target, within, self.frame, self.nth)
    }
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Visible,
    Gone,
    Enabled,
    Disabled,
    On,
    Off,
    Value(String),
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// A decoded operation. Browser navigation and device links both use `Goto`.
/// `Launch` and `Click` are the device operations `open` and `tap`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Open {
        url: String,
        engine: Option<String>,
        name: Option<String>,
    },
    Launch {
        target: String,
        app: String,
        install: Option<String>,
        name: Option<String>,
    },
    On {
        name: String,
    },
    Close {},
    Goto {
        url: String,
    },
    Press {
        keys: Vec<String>,
    },
    Click {
        element: Selector,
    },
    Fill {
        element: Selector,
        value: String,
    },
    Expect {
        element: Selector,
        #[serde(default)]
        state: State,
    },
    Read {
        element: Selector,
    },
    Screenshot {
        name: String,
    },
    Reload {},
    Url {},
    ExpectUrl {
        url: String,
    },
    Popup {
        name: String,
    },
    Dialog {
        accept: bool,
        contains: Option<String>,
        prompt: Option<String>,
    },
    Upload {
        element: Selector,
        paths: Vec<String>,
    },
    Download {
        element: Selector,
        path: String,
    },
    Relaunch {},
    Swipe {
        direction: Direction,
    },
    ScrollTo {
        direction: Direction,
        element: Selector,
    },
}
