//! Host-specific skill rendering and portable bundle admission.
mod destinations;
mod output;
mod render;

pub use canonic_agent_kit_core::{HostIdentity, Scope};
pub use destinations::{destination, readers};
pub use output::{File, Output, insert, path_key, safe_path};
pub use render::validate_extensions;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{file}{}: {message}", if field.is_empty() { String::new() } else { format!(" at {field}") })]
    Invalid {
        file: String,
        field: String,
        message: String,
    },
    #[error("{0}")]
    CapabilityUnavailable(String),
}
impl Error {
    pub fn invalid(
        file: impl Into<String>,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Invalid {
            file: file.into(),
            field: field.into(),
            message: message.into(),
        }
    }
}
pub type Result<T> = std::result::Result<T, Error>;

#[must_use]
pub fn invalid(id: &str, field: &str, message: &str) -> Error {
    Error::invalid(format!("skill {id}"), field, message)
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    #[serde(default = "yes")]
    pub automatic: bool,
    #[serde(default = "yes")]
    pub user: bool,
}

impl Default for Invocation {
    fn default() -> Self {
        Self {
            automatic: true,
            user: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ArgumentMode {
    #[default]
    Native,
    Context,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Arguments {
    #[serde(default)]
    pub mode: ArgumentMode,
    #[serde(default)]
    pub items: Vec<Argument>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Argument {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    #[serde(default = "yes")]
    pub required: bool,
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Argument(String),
}

/// Resolved fields required to encode a skill. Source resolution belongs to the caller.
pub struct Metadata<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub license: Option<&'a str>,
    pub compatibility: Option<&'a str>,
    pub metadata: &'a BTreeMap<String, String>,
    pub invocation: &'a Invocation,
    pub arguments: &'a Arguments,
    pub extensions: &'a BTreeMap<String, Extension>,
}

#[derive(Clone, Copy)]
pub enum Adapter {
    Claude,
    Codex,
    Gemini,
    Agy,
    CopilotCli,
    Opencode,
    Cursor,
}

impl Adapter {
    /// Look up the skill adapter for a host.
    ///
    /// # Errors
    /// Returns an error if the host has no supported skill format.
    pub fn get(host: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|adapter| adapter.id() == host)
            .ok_or_else(|| {
                Error::CapabilityUnavailable(format!("{host}: no skill adapter for this host"))
            })
    }

    /// The hosts with reviewed skill rendering.
    pub const ALL: [Self; 7] = [
        Self::Claude,
        Self::Codex,
        Self::Gemini,
        Self::Agy,
        Self::CopilotCli,
        Self::Opencode,
        Self::Cursor,
    ];

    /// Shared identity of the host that reads this skill format.
    #[must_use]
    pub const fn host(self) -> &'static HostIdentity {
        match self {
            Self::Claude => &HostIdentity::CLAUDE,
            Self::Codex => &HostIdentity::CODEX,
            Self::Gemini => &HostIdentity::GEMINI,
            Self::Agy => &HostIdentity::AGY,
            Self::CopilotCli => &HostIdentity::COPILOT_CLI,
            Self::Opencode => &HostIdentity::OPENCODE,
            Self::Cursor => &HostIdentity::CURSOR,
        }
    }

    /// The canonical host ID for registration and discovery.
    #[must_use]
    pub const fn id(self) -> &'static str {
        self.host().id
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        self.host().name
    }

    fn supports_automatic_invocation(self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::CopilotCli | Self::Cursor
        )
    }

    fn supports_user_invocation(self) -> bool {
        matches!(self, Self::Claude | Self::CopilotCli)
    }

    #[must_use]
    pub fn supports_package_scope(self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::Opencode | Self::Cursor
        )
    }

    #[must_use]
    pub fn capabilities(self) -> Value {
        json!({
            "automatic_invocation": self.supports_automatic_invocation(),
            "user_invocation": self.supports_user_invocation(),
            "argument_substitution": matches!(self, Self::Claude),
            "supporting_file_arguments": false,
            "package_scope": self.supports_package_scope(),
        })
    }
}
