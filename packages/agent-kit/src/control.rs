//! Typed native thread control requests and delivery evidence.
use serde::{Deserialize, Serialize};
#[cfg(unix)]
mod codex;
#[cfg(unix)]
mod proxy;
#[cfg(unix)]
pub use codex::{CodexHost, Observation};
#[cfg(unix)]
pub use proxy::{Error, Proxy, Result};
#[cfg(target_os = "macos")]
pub mod hooks;
#[cfg(target_os = "macos")]
pub mod snapshot;

/// Normalized host status of an agent's thread.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Unknown,
    Idle,
    Working,
    WaitingUser,
    WaitingApproval,
    Interrupted,
    Failed,
    Archived,
    Missing,
}

impl Status {
    /// Whether a message to this agent goes to its active turn.
    #[must_use]
    pub fn active(self) -> bool {
        matches!(
            self,
            Self::Working | Self::WaitingUser | Self::WaitingApproval
        )
    }
}

pub enum Request {
    Inspect {
        thread_id: String,
    },
    LookupTurn {
        thread_id: String,
        turn_id: String,
    },
    Start {
        workspace: std::path::PathBuf,
        context: String,
        model: Option<String>,
    },
    Send {
        thread_id: String,
        prompt: String,
        model: Option<String>,
        turn_id: Option<String>,
    },
    Archive {
        thread_id: String,
    },
}

pub enum Reply<T> {
    TurnFound {
        thread_id: String,
        turn_id: String,
        found: bool,
    },
    Observation(T),
    Turn {
        thread_id: String,
        turn_id: String,
        delivery: String,
    },
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureEvidence {
    NotSent,
    Rejected,
}
