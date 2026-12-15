//! Serializable execution and node identities; the workspace summary is not an owner.

use canonic_hub_configuration::graph::TargetKind;
use canonic_hub_configuration::model::Condition;
use canonic_hub_foundation::records::{Indexed, Records, Tag};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Book {
    pub executions: Records<Execution>,
    pub instances: Records<Instance>,
    #[serde(default)]
    pub draining_workspaces: BTreeSet<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Execution {
    pub id: String,
    pub operation_id: String,
    pub workspace_id: String,
    pub manager_id: String,
    pub request_digest: String,
    pub detached: bool,
    pub phase: ExecutionPhase,
    pub roots: BTreeMap<String, String>,
    pub nodes: BTreeSet<String>,
    pub service_references: BTreeSet<String>,
    pub references_released: bool,
    pub reason: Option<String>,
    pub failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<String>,
    /// The agent kind (`claude`, `codex`, ...) when this execution is an agent
    /// terminal. Records written before the field existed omit it: they are
    /// not listed as agent terminals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    /// The registry sequence of the commit that first recorded a terminal
    /// execution; retention keeps each workspace's newest finished commands by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionPhase {
    Accepted,
    Planning,
    Waiting,
    Running,
    Stopping,
    Succeeded,
    Failed,
    Cancelled,
    RecoveryRequired,
}

impl ExecutionPhase {
    #[must_use]
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::RecoveryRequired
        )
    }

    /// Ended on its own: terminal and not waiting on recovery.
    #[must_use]
    pub fn finished(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

impl Execution {
    /// A finite command, as retention counts it: every node is a command
    /// instance this execution created. `instance` looks up a generation.
    #[must_use]
    pub fn finite_command<'a>(&self, instance: impl Fn(&str) -> Option<&'a Instance>) -> bool {
        !self.nodes.is_empty()
            && self.nodes.iter().all(|generation| {
                instance(generation).is_some_and(|instance| {
                    instance.kind == TargetKind::Command && instance.creator_execution == self.id
                })
            })
    }
}

/// An execution is live until it finished and released its references; it
/// belongs to its workspace and its operation, and refers to the service
/// generations it borrowed.
impl Indexed for Execution {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        if !self.phase.finished() || !self.references_released {
            add(Tag::Live, "");
            add(Tag::LiveWorkspace, &self.workspace_id);
        }
        add(Tag::Workspace, &self.workspace_id);
        add(Tag::Operation, &self.operation_id);
        for generation in &self.service_references {
            add(Tag::Target, generation);
        }
    }
}

/// An instance is live until it stopped; it belongs to its workspace and
/// depends on its dependencies and the service generations it references.
impl Indexed for Instance {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        if self.phase != InstancePhase::Stopped {
            add(Tag::Live, "");
            add(Tag::LiveWorkspace, &self.workspace_id);
        }
        add(Tag::Workspace, &self.workspace_id);
        for dependency in self.dependencies.keys().chain(&self.service_references) {
            add(Tag::Dependency, dependency);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstancePhase {
    Preparing,
    Starting,
    Ready,
    Running,
    Degraded,
    Stopping,
    Stopped,
    RecoveryRequired,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    /// Startup completed once; readiness recovery must not erase this evidence.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub started: bool,
    pub id: String,
    pub creator_execution: String,
    pub workspace_id: String,
    pub manager_id: String,
    pub target: String,
    pub kind: TargetKind,
    pub fingerprint: String,
    pub dependencies: BTreeMap<String, Condition>,
    pub service_references: BTreeSet<String>,
    pub phase: InstancePhase,
    pub exit_code: Option<i32>,
    pub failure: Option<String>,
    pub cleanup_errors: Vec<String>,
}
