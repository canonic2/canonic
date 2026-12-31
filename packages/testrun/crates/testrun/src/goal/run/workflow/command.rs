//! Structured goal/workflow action decoding for browser and device steps.
use canonic_driver_kit_core::element::{Direction, Selector, State};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::goal) enum Surface {
    Browser,
    Device,
}

impl Surface {
    /// Check the operation even when its arguments depend on earlier results.
    #[must_use]
    pub(in crate::goal) fn supports(self, operation: &str) -> bool {
        match operation {
            "open" | "on" | "close" | "goto" | "press" | "fill" | "expect" | "read"
            | "screenshot" => true,
            "click" | "reload" | "url" | "expect_url" | "popup" | "dialog" | "upload"
            | "download" => self == Self::Browser,
            "tap" | "relaunch" | "swipe" | "scroll_to" => self == Self::Device,
            _ => false,
        }
    }

    /// Rejects cross-surface operations, missing arguments and unknown fields.
    pub(in crate::goal) fn decode(
        self,
        operation: &str,
        arguments: Value,
    ) -> Result<Command, String> {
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
pub(in crate::goal) enum Command {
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
