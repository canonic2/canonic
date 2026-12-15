//! Hub's version-preserving command and adapter failures.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Retain bounded diagnostic context plus a 1,024-character Git stderr excerpt.
/// Provider wrapping and operation persistence use the same character limit.
pub const MAX_FAILURE_MESSAGE_CHARS: usize = 8 * 1024;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("{code}: {message}")]
pub struct Error {
    pub code: String,
    pub message: String,
    #[serde(default, flatten)]
    pub context: BTreeMap<String, serde_json::Value>,
    /// A local manager exchange failed with an OS permission denial before delivery.
    #[serde(skip)]
    pub manager_access_denied: bool,
}

impl Error {
    /// 2 for arguments the caller must change; 1 for every other failure,
    /// including an invalid recipe.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        if matches!(
            self.code.as_str(),
            "invocation"
                | "invalid_arguments"
                | "invalid_cursor"
                | "agent_setup_confirmation_required"
                | "agent_setup_invalid_selection"
                | "request_id"
                | "workspace_name"
                | "target_graph"
                | "runtime_environment"
                | "command_timeout"
                | "creation_arguments"
                | "preparation_arguments"
                | "cleanup_selection"
                | "target_missing"
        ) {
            2
        } else {
            1
        }
    }

    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            context: BTreeMap::new(),
            manager_access_denied: false,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::new("io_error", error.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::new("content_invalid", error.to_string())
    }
}

/// Hub enables MCP pagination conversion; standalone providers need no MCP dependency.
#[cfg(feature = "mcp-errors")]
impl From<canonic_mcp_kit::page::Error> for Error {
    fn from(error: canonic_mcp_kit::page::Error) -> Self {
        Self::new(error.code(), error.to_string())
    }
}
