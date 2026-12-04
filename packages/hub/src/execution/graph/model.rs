//! Serializable execution and node identities; the workspace summary is not an owner.

use crate::features::configuration::graph::TargetKind;
use crate::features::configuration::model::Condition;
use crate::workspaces::model::{Indexed, Records, Tag};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Book {
    pub(crate) executions: Records<Execution>,
    pub(crate) instances: Records<Instance>,
    #[serde(default)]
    pub(crate) draining_workspaces: BTreeSet<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Execution {
    pub(crate) id: String,
    pub(crate) operation_id: String,
    pub(crate) workspace_id: String,
    pub(crate) manager_id: String,
    pub(crate) request_digest: String,
    pub(crate) detached: bool,
    pub(crate) phase: ExecutionPhase,
    pub(crate) roots: BTreeMap<String, String>,
    pub(crate) nodes: BTreeSet<String>,
    pub(crate) service_references: BTreeSet<String>,
    pub(crate) references_released: bool,
    pub(crate) reason: Option<String>,
    pub(crate) failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) configuration_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) command_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) binding: Option<String>,
    /// The agent kind (`claude`, `codex`, ...) when this execution is an agent
    /// terminal. Records written before the field existed omit it: they are
    /// not listed as agent terminals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) agent_kind: Option<String>,
    /// The registry sequence of the commit that first recorded a terminal
    /// execution; retention keeps each workspace's newest finished commands by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) finished: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExecutionPhase {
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
    pub(crate) fn terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::RecoveryRequired
        )
    }

    /// Ended on its own: terminal and not waiting on recovery.
    pub(crate) fn finished(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

impl Execution {
    /// A finite command, as retention counts it: every node is a command
    /// instance this execution created. `instance` looks up a generation.
    pub(crate) fn finite_command<'a>(
        &self,
        instance: impl Fn(&str) -> Option<&'a Instance>,
    ) -> bool {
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
pub(crate) enum InstancePhase {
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
pub(crate) struct Instance {
    /// Startup completed once; readiness recovery must not erase this evidence.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) started: bool,
    pub(crate) id: String,
    pub(crate) creator_execution: String,
    pub(crate) workspace_id: String,
    pub(crate) manager_id: String,
    pub(crate) target: String,
    pub(crate) kind: TargetKind,
    pub(crate) fingerprint: String,
    pub(crate) dependencies: BTreeMap<String, Condition>,
    pub(crate) service_references: BTreeSet<String>,
    pub(crate) phase: InstancePhase,
    pub(crate) exit_code: Option<i32>,
    pub(crate) failure: Option<String>,
    pub(crate) cleanup_errors: Vec<String>,
}
