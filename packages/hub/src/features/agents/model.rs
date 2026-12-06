//! Durable agent records and request outcomes, independent of transport.

use crate::workspaces::model::Binding;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Whether host metadata proves an agent's thread is rooted in its checkout.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verification {
    #[default]
    Unverified,
    Verified,
    Mismatch,
    Unavailable,
}

/// Normalized host status of an agent's thread.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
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
    pub(crate) fn active(self) -> bool {
        matches!(
            self,
            Self::Working | Self::WaitingUser | Self::WaitingApproval
        )
    }
}

/// Hub's own state of an agent record.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    /// Reserved by an admitted start that has not verified its thread yet.
    Starting,
    Active,
    Stopped,
}

/// One agent working in a workspace. It references a host thread; it never
/// owns the workspace's lifecycle.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Agent {
    pub(crate) id: String,
    pub(crate) workspace_id: String,
    /// The adapter ID: `codex`, `claude` or another CLI agent's ID.
    pub(crate) kind: String,
    /// The non-secret host locator the agent was started through.
    pub(crate) host: Option<String>,
    pub(crate) host_id: String,
    /// Empty only while a start reserves this record.
    pub(crate) thread_id: String,
    pub(crate) session_id: Option<String>,
    /// The checkout, stored relative to the project.
    pub(crate) checkout: Binding,
    pub(crate) model: Option<String>,
    pub(crate) state: State,
    pub(crate) verification: Verification,
    pub(crate) operation_sequence: u64,
    pub(crate) started_at: u64,
    pub(crate) updated_at: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Accepted,
    Connecting,
    AgentReady,
    TurnAccepted,
    Succeeded,
    Failed,
    Cancelled,
    OutcomeUnknown,
}

impl Phase {
    pub(crate) fn active(self) -> bool {
        matches!(
            self,
            Self::Accepted | Self::Connecting | Self::AgentReady | Self::TurnAccepted
        )
    }
}

/// Who acknowledged an unknown outcome, when and why.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Acknowledgement {
    pub(crate) reason: String,
    pub(crate) origin: crate::workspaces::model::Origin,
    pub(crate) at: u64,
}

/// One durable agent request: `agent_start`, `agent_message` or `agent_stop`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    pub(crate) id: String,
    pub(crate) request_id: String,
    pub(crate) digest: String,
    pub(crate) agent_id: String,
    pub(crate) kind: String,
    pub(crate) manager_id: String,
    pub(crate) phase: Phase,
    pub(crate) sending: bool,
    pub(crate) cancellation_requested: bool,
    pub(crate) pending_effect: Option<String>,
    pub(crate) thread_id: Option<String>,
    pub(crate) turn_id: Option<String>,
    pub(crate) delivery: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) acknowledged_unknown: Option<Acknowledgement>,
    pub(crate) created_at: u64,
    pub(crate) updated_at: u64,
    pub(crate) context_revision: u64,
    pub(crate) context_digest: String,
    pub(crate) prompt_digest: Option<String>,
    pub(crate) prompt_bytes: usize,
}

impl Operation {
    /// Whether this operation still blocks another outward request on its agent.
    pub(crate) fn blocking(&self) -> bool {
        self.sending
            || self.phase.active()
            || (self.phase == Phase::OutcomeUnknown && self.acknowledged_unknown.is_none())
    }

    /// Whether it still reserves its agent record: active or with an unknown outcome.
    pub(crate) fn reserving(&self) -> bool {
        self.phase.active() || self.phase == Phase::OutcomeUnknown
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    pub(crate) agent_id: String,
    pub(crate) observed_at: u64,
    pub(crate) status: Status,
    pub(crate) original_status: String,
    pub(crate) verification: Verification,
    pub(crate) host_id: String,
    pub(crate) thread_id: String,
    pub(crate) session_id: Option<String>,
    pub(crate) workspace: Option<std::path::PathBuf>,
    pub(crate) turn_id: Option<String>,
}

/// Replaceable host observations with their own sequence, apart from records.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Observations {
    pub(crate) sequence: u64,
    pub(crate) evictions: u64,
    pub(crate) records: BTreeMap<String, Observation>,
}

/// One agent request as the CLI and MCP tools supply it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Input {
    #[serde(flatten)]
    pub(crate) page: crate::features::pagination::Arguments,
    /// Empty selects the workspace whose checkout contains the current directory.
    pub(crate) workspace: String,
    /// The agent for show, message and stop.
    pub(crate) id: Option<String>,
    /// The adapter ID for start.
    pub(crate) kind: Option<String>,
    pub(crate) host: Option<String>,
    pub(crate) prompt: Option<String>,
    pub(crate) model: Option<String>,
    /// The caller's Shield mode choice. Omission is resolved at launch time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) shield_mode: Option<String>,
    pub(crate) if_operation_sequence: Option<u64>,
    pub(crate) request_id: Option<String>,
    pub(crate) refresh: bool,
    pub(crate) project: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Capability {
    pub(crate) status: &'static str,
    pub(crate) reason: &'static str,
}
pub(crate) type Capabilities = BTreeMap<&'static str, Capability>;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HostInfo {
    pub(crate) id: String,
    pub(crate) user_agent: String,
    pub(crate) capabilities: Capabilities,
    pub(crate) details: Value,
}
