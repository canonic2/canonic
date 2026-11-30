//! Typed task records and mutation envelopes, independent of filesystem or processes.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

macro_rules! states {
    ($name:ident, $default:ident, $($other:ident),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
        #[serde(rename_all = "snake_case")]
        pub(crate) enum $name { #[default] $default, $($other),+ }
    };
}
states!(WorkStatus, Planned, Active, Complete, Cancelled);
states!(StepStatus, Todo, InProgress, Done, Cancelled);
states!(CheckState, Pending, Met, Waived);
states!(Priority, Normal, Low, High, Urgent);
states!(Direction, FromAgent, ToAgent);
states!(MessageKind, Progress, Question, Blocked, Done, Message);
states!(Identity, Unknown, Verified);

impl WorkStatus {
    pub(crate) fn terminal(self) -> bool {
        matches!(self, Self::Complete | Self::Cancelled)
    }
}
impl StepStatus {
    pub(crate) fn terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

/// The task, or one of its steps, that a check belongs to.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Scope {
    #[default]
    Task,
    Step {
        step_id: String,
    },
}

macro_rules! record {
    ($name:ident { $($field:ident: $ty:ty),* $(,)? }) => {
        #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
        #[serde(default, deny_unknown_fields)]
        pub(crate) struct $name {
            pub(crate) id: String,
            pub(crate) created_at: u64,
            pub(crate) updated_at: u64,
            pub(crate) updated_revision: u64,
            $(pub(crate) $field: $ty,)*
        }
    };
}

record!(Step {
    title: String, description: String, status: StepStatus,
    parent_id: Option<String>, depends_on: Vec<String>, result: String, reason: String,
});
record!(Check {
    scope: Scope, text: String, state: CheckState, result: String,
    reason: String, evidence: Vec<Evidence>,
});
record!(Note { text: String, related: Vec<String> });

/// What proves a check: a summary and at most one reference, never verified by Hub.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Evidence {
    pub(crate) id: String,
    pub(crate) summary: String,
    pub(crate) recorded_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) execution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) operation_id: Option<String>,
}

/// One report from a workspace agent, or a message delivered to it. Only
/// agent coordination writes these, and they carry no authority.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Message {
    pub(crate) id: String,
    pub(crate) recorded_at: u64,
    pub(crate) revision: u64,
    pub(crate) direction: Direction,
    pub(crate) kind: MessageKind,
    /// A report's text. Delivered messages retain the prompt's byte count.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) text: String,
    pub(crate) bytes: u64,
    /// Report digest. Older snapshots may also carry a delivery digest.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) digest: Option<String>,
    /// The terminal execution that sent or received it, when Hub verified one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) execution_id: Option<String>,
    pub(crate) identity: Identity,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct History {
    pub(crate) revision: u64,
    pub(crate) recorded_at: u64,
    pub(crate) origin: String,
    pub(crate) changed_ids: Vec<String>,
    pub(crate) changes: Vec<Change>,
    pub(crate) before: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retry {
    pub(crate) request_id: String,
    pub(crate) digest: String,
    pub(crate) outcome: Value,
}

/// One workspace's task. `schema_version` versions the exchange schema.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Document {
    pub(crate) schema_version: u32,
    pub(crate) workspace_id: String,
    pub(crate) revision: u64,
    pub(crate) goal: Option<String>,
    pub(crate) description: String,
    pub(crate) work_status: WorkStatus,
    pub(crate) priority: Priority,
    pub(crate) labels: Vec<String>,
    pub(crate) result: String,
    pub(crate) reason: String,
    pub(crate) completed_at: Option<u64>,
    pub(crate) steps: BTreeMap<String, Step>,
    pub(crate) order: Vec<String>,
    /// Checks in insertion order.
    pub(crate) checks: Vec<Check>,
    /// Notes in insertion order; reads list them newest first.
    pub(crate) notes: Vec<Note>,
    /// The newest agent reports and delivered messages, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) messages: Vec<Message>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) workflow_bindings: BTreeMap<String, crate::features::plugins::Binding>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) workflow_operations: BTreeMap<String, crate::features::plugins::Operation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) workflow_expired: Vec<String>,
    pub(crate) history: Vec<History>,
    pub(crate) retries: Vec<Retry>,
    pub(crate) expired_requests: Vec<String>,
    /// The agents working in the workspace, stored beside its task. Changing
    /// them never raises the task revision or records task history.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) agents: BTreeMap<String, crate::features::agents::model::Agent>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) agent_operations: BTreeMap<String, crate::features::agents::model::Operation>,
    /// Request IDs of agent operations retention evicted.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) agent_expired: Vec<String>,
}

/// The exchange schema version of task documents.
pub(crate) const SCHEMA_VERSION: u32 = 2;

impl Default for Document {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            workspace_id: String::new(),
            revision: 0,
            goal: None,
            description: String::new(),
            work_status: WorkStatus::Planned,
            priority: Priority::Normal,
            labels: Vec::new(),
            result: String::new(),
            reason: String::new(),
            completed_at: None,
            steps: BTreeMap::new(),
            order: Vec::new(),
            checks: Vec::new(),
            notes: Vec::new(),
            messages: Vec::new(),
            workflow_bindings: BTreeMap::new(),
            workflow_operations: BTreeMap::new(),
            workflow_expired: Vec::new(),
            history: Vec::new(),
            retries: Vec::new(),
            expired_requests: Vec::new(),
            agents: BTreeMap::new(),
            agent_operations: BTreeMap::new(),
            agent_expired: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub(crate) op: String,
    #[serde(default)]
    pub(crate) fields: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) key: Option<String>,
}

impl Document {
    pub(crate) fn check(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|check| check.id == id)
    }

    pub(crate) fn note(&self, id: &str) -> Option<&Note> {
        self.notes.iter().find(|note| note.id == id)
    }

    pub(crate) fn message(&self, id: &str) -> Option<&Message> {
        self.messages.iter().find(|message| message.id == id)
    }

    /// Notes, newest first.
    pub(crate) fn newest_notes(&self) -> impl Iterator<Item = &Note> {
        self.notes.iter().rev()
    }

    /// Checks of one scope, in insertion order.
    pub(crate) fn scoped_checks<'a>(&'a self, scope: &'a Scope) -> impl Iterator<Item = &'a Check> {
        self.checks
            .iter()
            .filter(move |check| &check.scope == scope)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Input {
    pub(crate) output: Option<std::path::PathBuf>,
    pub(crate) overwrite: bool,
    pub(crate) workspace: String,
    pub(crate) if_revision: Option<u64>,
    pub(crate) request_id: Option<String>,
    pub(crate) preview: bool,
    pub(crate) preview_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) inspect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) offset: Option<usize>,
    pub(crate) changes: Vec<Change>,
    pub(crate) section: String,
    pub(crate) cursor: Option<String>,
    pub(crate) limit: Option<usize>,
    pub(crate) format: String,
    pub(crate) document: Option<Value>,
    pub(crate) mode: String,
    pub(crate) all: bool,
    pub(crate) project: Option<std::path::PathBuf>,
}
