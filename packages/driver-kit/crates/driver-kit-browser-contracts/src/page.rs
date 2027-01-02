//! Portable page actions, waits, reads and screenshot bounds.
use crate::locator::Locator;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Read {
    Text,
    Dom,
    Aria,
    Form,
    Count,
    State,
    Geometry,
    Messages,
    Snapshot,
    Styles,
    Readable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action<Location> {
    AtSource {
        source: Location,
        action: Box<Action<Location>>,
    },
    Click {},
    DoubleClick {},
    Hover {},
    Fill {
        value: String,
    },
    Clear {},
    Focus {},
    Blur {},
    Check {
        checked: bool,
    },
    Select {
        values: Vec<String>,
    },
    Press {
        key: String,
    },
    Type {
        text: String,
    },
    Drag {
        target: Locator,
    },
    /// Explicit DOM event dispatch has different semantics from user input.
    Dispatch {
        event: String,
    },
}
impl<Location> Action<Location> {
    /// Whether the mouse goes to the element for this action.
    #[must_use]
    pub fn uses_pointer(&self) -> bool {
        match self {
            Self::AtSource { action, .. } => action.uses_pointer(),
            Self::Click {}
            | Self::DoubleClick {}
            | Self::Hover {}
            | Self::Check { .. }
            | Self::Drag { .. } => true,
            _ => false,
        }
    }
    /// # Errors
    /// Reject malformed or out-of-bounds requests before dispatch.
    pub fn validate(
        &self,
        force: bool,
        source_check: fn(&Location) -> Result<(), &'static str>,
        key_check: fn(&str) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        match self {
            Self::AtSource { source, action } => {
                source_check(source)?;
                if matches!(**action, Self::AtSource { .. }) {
                    return Err("CALL_SOURCE_NESTING");
                }
                action.validate(force, source_check, key_check)
            }
            Self::Fill { value } | Self::Type { text: value } if value.len() > 16_384 => {
                Err("INPUT_BOUNDS")
            }
            Self::Press { key } if key.is_empty() || key.len() > 128 => Err("INPUT_BOUNDS"),
            Self::Select { values }
                if values.len() > 100 || values.iter().any(|v| v.len() > 1024) =>
            {
                Err("INPUT_BOUNDS")
            }
            Self::Dispatch { event }
                if force
                    || event.is_empty()
                    || event.len() > 128
                    || !event
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-') =>
            {
                Err("INVALID_EVENT")
            }
            Self::Drag { target } => target.selector().map(|_| ()),
            Self::Press { .. } | Self::Type { .. } | Self::Focus {} | Self::Blur {} if force => {
                Err("FORCE_UNAVAILABLE")
            }
            Self::Press { key } => key_check(key),
            _ => Ok(()),
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Load {
    Commit,
    Domcontentloaded,
    #[default]
    Load,
    Networkidle,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Navigation {
    Goto {
        url: String,
        #[serde(default, rename = "waitUntil")]
        wait_until: Load,
    },
    SetContent {
        html: String,
        #[serde(default, rename = "waitUntil")]
        wait_until: Load,
    },
    Reload {
        #[serde(default, rename = "waitUntil")]
        wait_until: Load,
    },
    Back {
        #[serde(default, rename = "waitUntil")]
        wait_until: Load,
    },
    Forward {
        #[serde(default, rename = "waitUntil")]
        wait_until: Load,
    },
}
impl Navigation {
    /// # Errors
    /// Reject malformed or out-of-bounds requests before dispatch.
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Goto { url, .. }
                if url.len() > 8192
                    || !(url.starts_with("https://")
                        || url.starts_with("http://")
                        || url == "about:blank"
                        || url.starts_with("data:text/html")) =>
            {
                Err("INVALID_NAVIGATION_URL")
            }
            Self::SetContent { html, wait_until }
                if html.len() > 262_144 || matches!(wait_until, Load::Commit) =>
            {
                Err("INVALID_CONTENT")
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition<M, C: Default> {
    Attached {},
    Detached {},
    Visible {},
    Hidden {},
    Enabled {},
    Disabled {},
    Editable {},
    Checked {},
    Unchecked {},
    Text {
        value: String,
        #[serde(default)]
        contains: bool,
    },
    Value {
        value: String,
    },
    Count {
        value: u32,
    },
    Url {
        value: String,
    },
    /// `waitForURL` glob/regex matching of the frame's current URL, then
    /// its document reaching `waitUntil` (default `load`).
    UrlMatch {
        matcher: M,
        #[serde(default, rename = "waitUntil")]
        wait_until: Load,
        #[serde(skip)]
        compiled: C,
    },
}

/// A host can compile a URL matcher once per wait.
pub trait UrlCache<M>: Default {
    /// # Errors
    /// Reject a matcher the backend cannot compile.
    fn validate(&self, matcher: &M) -> Result<(), &'static str>;
    fn matches(&self, matcher: &M, href: &str) -> bool;
}
impl<M, C: UrlCache<M>> Condition<M, C> {
    /// Turn a `url_match` page report (`href` and the document's `loadState`)
    /// into the shared `satisfied` shape.
    #[must_use]
    pub fn settle(&self, value: Value) -> Value {
        let Self::UrlMatch {
            matcher,
            wait_until,
            compiled,
        } = self
        else {
            return value;
        };
        let rank = |state: &str| match state {
            "load" => 2,
            "domcontentloaded" => 1,
            _ => 0,
        };
        let required = match wait_until {
            Load::Commit => 0,
            Load::Domcontentloaded => 1,
            Load::Load | Load::Networkidle => 2,
        };
        // `networkIdle` is the backend's lifecycle witness, added by the caller.
        let idle = !matches!(wait_until, Load::Networkidle) || value["networkIdle"] == true;
        let satisfied = value["href"]
            .as_str()
            .is_some_and(|href| compiled.matches(matcher, href))
            && value["loadState"].as_str().map_or(0, rank) >= required
            && idle;
        serde_json::json!({"satisfied":satisfied})
    }
    /// Whether settling needs the backend's network-idle witness.
    #[must_use]
    pub fn needs_network_idle(&self) -> bool {
        matches!(
            self,
            Self::UrlMatch {
                wait_until: Load::Networkidle,
                ..
            }
        )
    }
    /// # Errors
    /// Reject malformed or out-of-bounds requests before dispatch.
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::UrlMatch {
                matcher, compiled, ..
            } => compiled.validate(matcher),
            Self::Text { value, .. } | Self::Value { value } | Self::Url { value }
                if value.len() > 8192 =>
            {
                Err("CONDITION_BOUNDS")
            }
            Self::Count { value } if *value > 10_000 => Err("CONDITION_BOUNDS"),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Png,
    Jpeg,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scale {
    #[default]
    Css,
    Device,
}
/// Policy for a screenshot whose destination already exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum ExistingFile {
    #[default]
    Keep,
    Replace,
}

impl From<bool> for ExistingFile {
    fn from(overwrite: bool) -> Self {
        if overwrite { Self::Replace } else { Self::Keep }
    }
}

impl From<ExistingFile> for bool {
    fn from(policy: ExistingFile) -> Self {
        policy == ExistingFile::Replace
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Screenshot {
    #[serde(default)]
    pub format: Format,
    #[serde(default)]
    pub quality: Option<u8>,
    #[serde(default)]
    pub full_page: bool,
    #[serde(default)]
    pub clip: Option<Clip>,
    #[serde(default)]
    pub element: Option<Locator>,
    #[serde(default)]
    pub masks: Vec<Locator>,
    #[serde(default)]
    pub scale: Scale,
    #[serde(default)]
    pub transparent: bool,
    #[serde(default)]
    pub disable_animations: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
    #[serde(default, rename = "overwrite", skip_serializing_if = "is_default")]
    pub existing_file: ExistingFile,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    value == &T::default()
}

impl Screenshot {
    #[must_use]
    pub fn is_viewport(&self) -> bool {
        !self.full_page && self.element.is_none() && self.clip.is_none()
    }

    /// # Errors
    /// Reject malformed or out-of-bounds requests before dispatch.
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(path) = &self.output_path {
            let destination = std::path::Path::new(path);
            if path.len() > 4096
                || path.chars().any(char::is_control)
                || !destination.is_absolute()
                || destination.file_name().is_none()
                || destination
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
            {
                return Err("CAPTURE_OUTPUT_PATH_INVALID");
            }
        }
        if self.quality.is_some_and(|q| q > 100)
            || self.quality.is_some() && matches!(self.format, Format::Png)
            || self.transparent && matches!(self.format, Format::Jpeg)
            || self.full_page && (self.clip.is_some() || self.element.is_some())
            || self.clip.is_some() && self.element.is_some()
            || self.masks.len() > 32
            || self.existing_file == ExistingFile::Replace && self.output_path.is_none()
        {
            return Err("INVALID_CAPTURE_OPTIONS");
        }
        if let Some(clip) = self.clip
            && (![clip.x, clip.y, clip.width, clip.height]
                .iter()
                .all(|n| n.is_finite())
                || clip.x < 0.0
                || clip.y < 0.0
                || clip.width <= 0.0
                || clip.height <= 0.0
                || clip.width * clip.height > 32_000_000.0)
        {
            return Err("CAPTURE_BOUNDS");
        }
        for locator in self.masks.iter().chain(self.element.iter()) {
            locator.selector()?;
        }
        Ok(())
    }
}
