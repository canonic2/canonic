//! Structured goal/workflow action decoding for browser and device steps.
pub mod page;
use canonic_driver_kit_selectors::element::{Direction, Selector, State};
use canonic_workflow_kit_engine::Driver;
use serde::Deserialize;
use serde_json::{Value, json};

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

/// A decoded goal/workflow step operation.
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

/// Placeholder values for checking partially computed driver arguments.
/// Never dispatch these values.
#[must_use]
pub fn sample(key: &str, item: bool) -> Value {
    if item {
        return if key == "within" {
            json!({"role":"row"})
        } else {
            json!("x")
        };
    }
    match key {
        "argv" | "keys" | "paths" => json!(["x"]),
        "cols" | "rows" => json!(24),
        "nth" => json!(1),
        "code" => json!(0),
        "target" => json!("simulator:sample"),
        "engine" => json!("chrome"),
        "element" => json!({"role":"button"}),
        "role" => json!("button"),
        "direction" => json!("down"),
        "state" => json!("visible"),
        "within" => json!([]),
        "frame" => Value::Null,
        "accept" | "output" => json!(true),
        _ => json!("x"),
    }
}

/// Whether the workflow vocabulary defines the operation on this target.
#[must_use]
pub fn supports(driver: Driver, operation: &str) -> bool {
    match driver {
        Driver::Browser => Surface::Browser.supports(operation),
        Driver::Device => Surface::Device.supports(operation),
        Driver::Desktop => matches!(
            operation,
            "read"
                | "press"
                | "set_value"
                | "select"
                | "increment"
                | "decrement"
                | "show_menu"
                | "screenshot"
        ),
        Driver::Terminal => TERMINAL_OPERATIONS.contains(&operation),
    }
}

pub const TERMINAL_OPERATIONS: &[&str] = &[
    "open",
    "type",
    "paste",
    "press",
    "click",
    "resize",
    "expect",
    "wait_exit",
    "screenshot",
    "read",
    "close",
];

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Terminal {
    Open {
        argv: Vec<String>,
        cols: Option<u16>,
        rows: Option<u16>,
    },
    Type {
        text: String,
    },
    Paste {
        text: String,
    },
    Press {
        keys: Vec<String>,
    },
    Click {
        text: String,
        nth: Option<u32>,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Expect {
        text: String,
    },
    WaitExit {
        code: i32,
    },
    Screenshot {
        name: String,
        #[serde(default)]
        output: bool,
    },
    Read {},
    Close {},
}

/// Decode a terminal operation under the host's screenshot naming policy.
///
/// # Errors
/// Rejects unsupported operations, malformed input and invalid terminal sizes.
pub fn terminal_command(
    operation: &str,
    args: Value,
    screenshot_name: impl FnOnce(&str) -> bool,
) -> Result<Terminal, String> {
    let invalid = || "Invalid terminal operation or arguments".to_owned();
    let command: Terminal = serde_json::from_value(Value::Object(
        [(operation.to_owned(), args)].into_iter().collect(),
    ))
    .map_err(|_| invalid())?;
    let valid = match &command {
        Terminal::Open { argv, cols, rows } => {
            matches!(
                (cols, rows),
                (None, None) | (Some(2..=1000), Some(2..=1000))
            ) && argv.first().is_some_and(|s| !s.is_empty())
                && !argv.iter().any(|arg| arg.contains('\0'))
        }
        Terminal::Resize { cols, rows } => (2..=1000).contains(cols) && (2..=1000).contains(rows),
        Terminal::Click { text, nth } => !text.is_empty() && *nth != Some(0),
        Terminal::Expect { text } => !text.is_empty(),
        Terminal::Press { keys } => !keys.is_empty(),
        Terminal::Screenshot { name, .. } => screenshot_name(name),
        _ => true,
    };
    valid.then_some(command).ok_or_else(invalid)
}

impl Terminal {
    /// Driver Kit session input. Hosts own session lifecycle, evidence and waits.
    #[must_use]
    pub fn input(self) -> Option<Value> {
        Some(match self {
            Self::Type { text } => json!({"action":"type","text":text}),
            Self::Paste { text } => json!({"action":"paste","text":text}),
            Self::Press { keys } => json!({"action":"press","keys":keys}),
            Self::Click { text, nth } => {
                json!({"action":"click","text":text,"nth":nth})
            }
            Self::Resize { cols, rows } => json!({"action":"resize","cols":cols,"rows":rows}),
            _ => return None,
        })
    }
}
