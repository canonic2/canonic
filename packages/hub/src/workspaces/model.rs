//! Pure identities, request contracts and durable registration state.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

mod records;
#[cfg(debug_assertions)]
pub(crate) use records::unscanned;
pub(crate) use records::{Indexed, Records, Tag};
#[cfg(test)]
pub(crate) use records::{index_reads, scanned};

pub(crate) const STATE_VERSION: u32 = 19;
pub(crate) const IPC_VERSION: u32 = 23;
/// Existing receipt bytes retain an independent codec across registry revisions.
pub(crate) const RECEIPT_VERSION: u32 = 3;
pub(crate) const MAX_STATE: usize = 64 * 1024 * 1024;
/// Retain bounded diagnostic context plus a 1,024-character Git stderr excerpt.
/// Provider wrapping and operation persistence use the same character limit.
pub(crate) const MAX_FAILURE_MESSAGE_CHARS: usize = 8 * 1024;
pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize, PartialEq, Eq)]
#[error("{code}: {message}")]
pub(crate) struct Error {
    pub(crate) code: String,
    pub(crate) message: String,
    #[serde(default, flatten)]
    pub(crate) context: BTreeMap<String, serde_json::Value>,
}

impl Error {
    /// 2 for arguments the caller must change; 1 for every other failure,
    /// including an invalid recipe.
    pub(crate) fn exit_code(&self) -> u8 {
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

    pub(crate) fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            context: BTreeMap::new(),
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

pub(crate) fn id() -> Result<String> {
    use std::fmt::Write;
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| Error::new("identity", "system randomness unavailable"))?;
    Ok(bytes
        .iter()
        .fold(String::with_capacity(32), |mut text, byte| {
            write!(text, "{byte:02x}").expect("writing a string cannot fail");
            text
        }))
}

pub(crate) fn valid_id(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Validate user input before discovery or manager startup, and again at admission.
pub(crate) fn creation_arguments(name: &str, request: &str) -> Result<()> {
    workspace_name(name)?;
    if !valid_id(request) {
        return Err(Error::new(
            "request_id",
            "request IDs must be 32 lowercase hex digits; omit request_id to generate one automatically",
        ));
    }
    Ok(())
}

pub(crate) fn workspace_name(name: &str) -> Result<()> {
    let count = name.chars().count();
    if name.trim().is_empty() || count > 255 || name.chars().any(char::is_control) {
        let mut error = Error::new(
            "workspace_name",
            format!(
                "workspace names require 1–255 characters without control characters; received {count} characters"
            ),
        );
        error.context.insert("field".into(), "name".into());
        error.context.insert("max_characters".into(), 255.into());
        return Err(error);
    }
    Ok(())
}

/// `text` on one line, control characters replaced by spaces, cut to `limit` characters.
pub(crate) fn one_line(text: &str, limit: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A directory's native identity, observed at runtime to guard one operation
/// against a concurrent swap. Persisted records carry none: state format 10
/// stores bindings as paths, and older records' identities are cleared when
/// their state is converted. An unset identity constrains nothing.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    pub(crate) device: u64,
    pub(crate) inode: u64,
    /// Persistent macOS volume identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) volume: Option<[u8; 16]>,
}

impl Identity {
    pub(crate) fn is_unset(&self) -> bool {
        self.device == 0 && self.inode == 0 && self.volume.is_none()
    }

    /// Whether both observations name the same directory. An unset side,
    /// such as one read from persisted state, constrains nothing.
    pub(crate) fn matches(&self, other: &Self) -> bool {
        if self.is_unset() || other.is_unset() {
            return true;
        }
        self.inode == other.inode
            && match (self.volume, other.volume) {
                (Some(left), Some(right)) => left == right,
                (None, None) => self.device == other.device,
                _ => false,
            }
    }
}

/// The state a manager opened and the random capability it wrote for this
/// start, so a client never reaches another manager at a reused socket.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct StateBinding {
    pub(crate) root_id: String,
    pub(crate) capability: String,
}

impl StateBinding {
    /// A required runtime capability fences requests before product dispatch.
    pub(crate) fn capability(&self) -> String {
        self.capability.clone()
    }
}

/// A directory named by its path. The identity is a runtime observation for
/// race guards; persisted bindings omit it (see [`Identity`]), so equality
/// compares paths only.
#[derive(Debug, Clone, Serialize, Deserialize, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub(crate) path: PathBuf,
    #[serde(default, skip_serializing_if = "Identity::is_unset")]
    pub(crate) identity: Identity,
}

impl PartialEq for Binding {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl Binding {
    /// The same location; identity guards belong to the operation using it.
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.path == other.path && self.identity.matches(&other.identity)
    }

    /// The path alone, as persisted state records it.
    pub(crate) fn stored(&mut self) {
        self.identity = Identity::default();
    }

    pub(crate) fn same_map(left: &BTreeMap<String, Self>, right: &BTreeMap<String, Self>) -> bool {
        left.len() == right.len()
            && left
                .iter()
                .all(|(key, binding)| right.get(key).is_some_and(|other| binding.same(other)))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Project {
    pub(crate) id: String,
    pub(crate) source: Binding,
    /// The name shown in workspace addresses, kept by relocation; the source
    /// folder name when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) label: Option<String>,
}

impl Project {
    /// The project's part of a `project#workspace` address.
    pub(crate) fn name(&self) -> String {
        self.label
            .clone()
            .unwrap_or_else(|| project_label(&self.source.path))
    }
}

/// Refuses a project name that could not appear before `#` in an address.
pub(crate) fn project_name(name: &str) -> Result<()> {
    let count = name.chars().count();
    if name.trim() != name
        || name.is_empty()
        || count > 255
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '#' | '/'))
    {
        return Err(Error::new(
            "project_name",
            "project names need 1–255 characters without #, /, control characters or surrounding spaces",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuntimeState {
    Preparing,
    Stopped,
    Starting,
    Running,
    Degraded,
    Stopping,
    RecoveryRequired,
}

pub(crate) fn transition(
    from: RuntimeState,
    to: RuntimeState,
    current: &str,
    observed: &str,
) -> Result<()> {
    use RuntimeState::{
        Degraded, Preparing, RecoveryRequired, Running, Starting, Stopped, Stopping,
    };
    if current != observed {
        return Err(Error::new(
            "stale_generation",
            "observation belongs to another operation generation",
        ));
    }
    let allowed = matches!(
        (from, to),
        (Preparing | RecoveryRequired | Stopping, Stopped)
            | (Stopped, Starting)
            | (Starting, Running | Stopping)
            | (Running, Degraded | Stopping)
            | (Degraded, Stopping)
            | (_, RecoveryRequired)
    );
    if !allowed {
        return Err(Error::new(
            "invalid_transition",
            "lifecycle transition is not allowed",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Workspace {
    pub(crate) id: String,
    pub(crate) project_id: String,
    pub(crate) name: String,
    pub(crate) checkout: Binding,
    pub(crate) provider: String,
    pub(crate) state: RuntimeState,
    pub(crate) operation_id: String,
    pub(crate) data_id: String,
    pub(crate) data_receipt: Option<Identity>,
    pub(crate) created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) git_receipt: Option<crate::checkout::git::Receipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) git_directory: Option<Binding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gate_receipt: Option<crate::checkout::gate::Receipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) runtime_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) paths: BTreeMap<String, Binding>,
    /// Present once the registration is retired; the record stays as a tombstone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) removal: Option<Tombstone>,
    /// Named volumes a data reset deleted; their receipts no longer carry authority.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) released_volumes: Vec<crate::execution::compose::Released>,
    /// Copied checkout paths and their outcomes, checkpointed during creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) copies: Option<Vec<crate::checkout::copy::run::Copy>>,
}

/// A retired registration. Retained resources stay bound to the old workspace ID.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Tombstone {
    pub(crate) operation_id: String,
    pub(crate) removed_at: u64,
    /// retained or deleted.
    pub(crate) checkout: String,
}

/// Explicit resource choices shared by cleanup planning and its durable inventory.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Cleanup resources are independently selectable, with no mutually exclusive state"
)]
pub(crate) struct CleanupSelection {
    #[serde(default)]
    pub(crate) discard_changes: bool,
    pub(crate) worktree: bool,
    pub(crate) branches: bool,
    pub(crate) data: bool,
    pub(crate) history: bool,
}

impl CleanupSelection {
    pub(crate) fn is_empty(&self) -> bool {
        !self.worktree && !self.branches && !self.data && !self.history
    }
}

/// A registration removal or data reset. Destructive kinds carry the confirmed
/// inventory digest and its private file; results summarize each target group.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cleanup {
    /// remove, reset or selected cleanup.
    pub(crate) kind: String,
    pub(crate) delete_checkout: bool,
    #[serde(default)]
    pub(crate) discard_changes: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) inventory: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) results: BTreeMap<String, Outcome>,
}

/// Counted results for one target group; failures keep their error codes.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    pub(crate) deleted: u64,
    pub(crate) absent: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) failed: Vec<String>,
    /// The provider's report of a removed checkout folder that a process still
    /// running in it kept writing to: path, entry count and first names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) remaining: Option<serde_json::Value>,
    /// Why a resource the removal planned to keep was kept, such as an unmerged branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) kept: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Accepted,
    EffectPending,
    Succeeded,
    Cancelled,
    RecoveryRequired,
    Failed,
}

impl Phase {
    pub(crate) fn terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Cancelled | Self::RecoveryRequired | Self::Failed
        )
    }

    /// Still live work: not terminal, or waiting on recovery.
    pub(crate) fn unsettled(self) -> bool {
        !self.terminal() || self == Self::RecoveryRequired
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attach {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) selection: Option<crate::checkout::base::Selection>,
    /// A revised selection is a new attempt, never an edit to its predecessor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) continuation: Option<PreparationRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) initial: Option<crate::features::task::initial::Initial>,
    pub(crate) name: String,
    pub(crate) project: Binding,
    pub(crate) checkout: Binding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) git: Option<crate::checkout::git::Intent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gate: Option<crate::checkout::gate::Intent>,
    /// Copy patterns frozen at acceptance; later recipe edits never change them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) copy: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreparationRequest {
    pub(crate) operation: String,
    pub(crate) generation: String,
    pub(crate) from: Option<String>,
    pub(crate) repo_from: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    pub(crate) id: String,
    pub(crate) workspace_id: String,
    pub(crate) generation_id: String,
    pub(crate) manager_id: String,
    /// Registration and cleanup operations keep the workspace's arguments. Command
    /// operations reference their workspace by `workspace_id`; older records may still
    /// hold a copy, which keeps its serialized form until the record is retired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) arguments: Option<Attach>,
    pub(crate) phase: Phase,
    pub(crate) cancellation_requested: bool,
    pub(crate) detail: Option<String>,
    /// The failure's bounded, single-line explanation, such as a provider's
    /// own refusal, kept beside its stable `detail` code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) message: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) failure_context: BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) checkout_hooks: Option<crate::checkout::hooks::Progress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) checkout_agent_setup:
        Option<crate::integrations::agent_config::publication::checkout::Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) runtime_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) runtime_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cleanup: Option<Cleanup>,
    /// Root activation accepted with this registration; retained for retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) root_workspace: Option<RootWorkspace>,
}

/// The root registration outcome, separate from the requested workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootWorkspace {
    pub(crate) workspace_id: Option<String>,
    pub(crate) outcome: String,
}

impl Operation {
    /// The registration arguments of a registration or cleanup operation.
    /// Registry validation requires them on every workspace's registration.
    pub(crate) fn attach(&self) -> &Attach {
        self.arguments
            .as_ref()
            .expect("registration and cleanup operations keep their arguments")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registry {
    pub(crate) version: u32,
    pub(crate) sequence: u64,
    /// Durable barrier interpreted before any writer's startup reconciliation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) handover: Option<super::manager::handover::Record>,
    /// Explicit root retirement survives workspace history cleanup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) root_registration_suppressed: bool,
    pub(crate) projects: Records<Project>,
    pub(crate) workspaces: Records<Workspace>,
    pub(crate) operations: Records<Operation>,
    pub(crate) requests: Records<String>,
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) planning: Records<crate::features::task::storage::Reference>,
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) runs: Records<crate::execution::process::model::Run>,
    #[serde(
        default,
        skip_serializing_if = "crate::execution::graph::Book::is_empty"
    )]
    pub(crate) executions: crate::execution::graph::Book,
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) node_plans: Records<Arc<crate::execution::process::model::Plan>>,
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) controls: Records<super::manager::control::Record>,
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) stop_sets: Records<Vec<String>>,
    /// Finishing commit of settled workspace-wide stops; absent legacy stamps sort oldest.
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) stop_finished: Records<u64>,
    /// Stop request IDs that explicitly acknowledged terminating their caller.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub(crate) stop_acknowledgements: std::collections::BTreeSet<String>,
    /// Verified enclosing executions of a foreground execution's original owner.
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) execution_hosts: Records<Vec<ExecutionHost>>,
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) closures: Records<super::closure::Record>,
    /// Where each ID of retained history lives: settled executions, their
    /// operations, request aliases and generations, and settled stops, moved
    /// to their workspace's history segment.
    #[serde(default, skip_serializing_if = "Records::is_empty")]
    pub(crate) history: Records<HistoryRef>,
    /// The project's gateway listener port, when the optional gateway is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gateway_port: Option<u16>,
}

/// A record moved to retained history: the workspace whose history segment
/// holds it, and what kind of record it is.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryRef {
    pub(crate) workspace_id: String,
    pub(crate) kind: HistoryKind,
    /// The execution whose bundle holds this record; the stop's own ID for a
    /// settled stop.
    pub(crate) bundle: String,
    /// For an execution: the generations it created.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) nodes: u32,
    /// For an execution: whether it is a finite command.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) command: bool,
    /// For an execution or a stop: the commit that finished it, which orders
    /// retention; 0 for legacy records without a stamp.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(crate) finished: u64,
}

fn is_zero<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HistoryKind {
    Execution,
    Operation,
    Alias,
    Generation,
    Stop,
    /// A finished stop or recovery control of an execution in history.
    Control,
}

/// What a workspace's retained history holds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Retained {
    pub(crate) executions: usize,
    pub(crate) instances: usize,
    pub(crate) commands: usize,
}

/// History belongs to its workspace.
impl Indexed for HistoryRef {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        add(Tag::Workspace, &self.workspace_id);
    }
}

/// A foreground owner's enclosing execution and the actual containing node.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutionHost {
    pub(crate) execution_id: String,
    pub(crate) generation_id: String,
}

impl Indexed for Project {}
/// A tombstone is counted, so budgets can leave workspace records out
/// without reading them.
impl Indexed for Workspace {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        if self.removal.is_some() {
            add(Tag::Removed, "");
        }
    }
}
impl Indexed for crate::features::task::storage::Reference {}
impl Indexed for Arc<crate::execution::process::model::Plan> {}

/// An unsettled operation is live: commits reserve its outcome and the
/// manager that owns it stays running.
impl Indexed for Operation {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        if self.phase.unsettled() {
            add(Tag::Live, "");
        }
        add(Tag::Workspace, &self.workspace_id);
        if self.runtime_command.as_deref() == Some("restart_target") {
            add(Tag::Target, &self.generation_id);
        }
    }
}

/// A run that has not stopped is live; one that has not released its ports
/// is unreleased. Runs belong to their workspace.
impl Indexed for crate::execution::process::model::Run {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        if self.state != RuntimeState::Stopped {
            add(Tag::Live, "");
            add(Tag::LiveWorkspace, &self.workspace_id);
        }
        if !self.ports_released {
            add(Tag::Unreleased, "");
        }
        add(Tag::Workspace, &self.workspace_id);
    }
}

/// A caller host refers to its enclosing executions.
impl Indexed for Vec<ExecutionHost> {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        for host in self {
            add(Tag::Target, &host.execution_id);
        }
    }
}

/// An unsettled control is live; stop and recovery controls refer to their
/// execution or generation.
impl Indexed for super::manager::control::Record {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        use super::manager::control::Action;
        if self.phase.unsettled() {
            add(Tag::Live, "");
        }
        match &self.action {
            Action::StopExecution { execution, .. } => add(Tag::Target, execution),
            Action::RecoverGeneration { generation, .. } => add(Tag::Target, generation),
            _ => {}
        }
    }
}

/// A closure that still bars admission to its family is live.
impl Indexed for super::closure::Record {
    fn entries(&self, add: &mut dyn FnMut(Tag, &str)) {
        if self.barrier() {
            add(Tag::Live, "");
        }
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            sequence: 0,
            handover: None,
            root_registration_suppressed: false,
            projects: Records::new(),
            workspaces: Records::new(),
            operations: Records::new(),
            requests: Records::new(),
            planning: Records::new(),
            runs: Records::new(),
            executions: crate::execution::graph::Book::default(),
            node_plans: Records::new(),
            controls: Records::new(),
            stop_sets: Records::new(),
            stop_finished: Records::new(),
            stop_acknowledgements: std::collections::BTreeSet::new(),
            execution_hosts: Records::new(),
            closures: Records::new(),
            history: Records::new(),
            gateway_port: None,
        }
    }
}

impl Registry {
    /// What `workspace`'s history retains, from the directory alone.
    pub(crate) fn retained(&self, workspace: &str) -> Retained {
        let mut retained = Retained::default();
        for (_, entry) in self.history.find(Tag::Workspace, workspace) {
            if entry.kind == HistoryKind::Execution {
                retained.executions += 1;
                retained.instances += entry.nodes as usize;
                retained.commands += usize::from(entry.command);
            }
        }
        retained
    }

    /// Whether a request or operation ID is taken, by a live record or by
    /// retained history.
    pub(crate) fn request_known(&self, id: &str) -> bool {
        self.requests.contains_key(id) || self.history.contains_key(id)
    }

    /// Refuses a request ID retained history already holds: it named a
    /// settled execution or stop, never a registration or preparation.
    pub(crate) fn refuse_retained_request(&self, request: &str) -> Result<()> {
        if self.history.contains_key(request) {
            return Err(Error::new(
                "request_conflict",
                "request ID already belongs to another operation",
            ));
        }
        Ok(())
    }

    pub(crate) fn requested_operation(&self, request: &str) -> Option<&Operation> {
        self.requests
            .get(request)
            .and_then(|id| self.operations.get(id))
    }
}

/// Calls `$each!(field path, record type)` for every keyed record family.
macro_rules! record_families {
    ($each:ident) => {
        $each!(projects, Project);
        $each!(workspaces, Workspace);
        $each!(operations, Operation);
        $each!(requests, String);
        $each!(planning, crate::features::task::storage::Reference);
        $each!(runs, crate::execution::process::model::Run);
        $each!(executions.executions, crate::execution::graph::Execution);
        $each!(executions.instances, crate::execution::graph::Instance);
        $each!(node_plans, Arc<crate::execution::process::model::Plan>);
        $each!(controls, super::manager::control::Record);
        $each!(stop_sets, Vec<String>);
        $each!(stop_finished, u64);
        $each!(execution_hosts, Vec<ExecutionHost>);
        $each!(closures, super::closure::Record);
        $each!(history, HistoryRef);
    };
}

/// The registry's small whole-value fields, compared whole by each commit.
#[derive(Clone)]
pub(crate) struct Fields {
    pub(crate) version: u32,
    pub(crate) sequence: u64,
    pub(crate) handover: Option<super::manager::handover::Record>,
    pub(crate) root_registration_suppressed: bool,
    pub(crate) stop_acknowledgements: std::collections::BTreeSet<String>,
    pub(crate) gateway_port: Option<u16>,
    pub(crate) draining_workspaces: std::collections::BTreeSet<String>,
}

/// The original value of every record a tracked change touched; `None` for a
/// record it created.
#[derive(Default)]
pub(crate) struct Originals {
    pub(crate) projects: BTreeMap<String, Option<Project>>,
    pub(crate) workspaces: BTreeMap<String, Option<Workspace>>,
    pub(crate) operations: BTreeMap<String, Option<Operation>>,
    pub(crate) requests: BTreeMap<String, Option<String>>,
    pub(crate) planning: BTreeMap<String, Option<crate::features::task::storage::Reference>>,
    pub(crate) runs: BTreeMap<String, Option<crate::execution::process::model::Run>>,
    pub(crate) executions: BTreeMap<String, Option<crate::execution::graph::Execution>>,
    pub(crate) instances: BTreeMap<String, Option<crate::execution::graph::Instance>>,
    pub(crate) node_plans: BTreeMap<String, Option<Arc<crate::execution::process::model::Plan>>>,
    pub(crate) controls: BTreeMap<String, Option<super::manager::control::Record>>,
    pub(crate) stop_sets: BTreeMap<String, Option<Vec<String>>>,
    pub(crate) stop_finished: BTreeMap<String, Option<u64>>,
    pub(crate) execution_hosts: BTreeMap<String, Option<Vec<ExecutionHost>>>,
    pub(crate) closures: BTreeMap<String, Option<super::closure::Record>>,
    pub(crate) history: BTreeMap<String, Option<HistoryRef>>,
}

impl Registry {
    pub(crate) fn fields(&self) -> Fields {
        Fields {
            version: self.version,
            sequence: self.sequence,
            handover: self.handover.clone(),
            root_registration_suppressed: self.root_registration_suppressed,
            stop_acknowledgements: self.stop_acknowledgements.clone(),
            gateway_port: self.gateway_port,
            draining_workspaces: self.executions.draining_workspaces.clone(),
        }
    }

    fn set_fields(&mut self, fields: Fields) {
        self.version = fields.version;
        self.sequence = fields.sequence;
        self.handover = fields.handover;
        self.root_registration_suppressed = fields.root_registration_suppressed;
        self.stop_acknowledgements = fields.stop_acknowledgements;
        self.gateway_port = fields.gateway_port;
        self.executions.draining_workspaces = fields.draining_workspaces;
    }

    /// Whether every family's index names exactly what a rebuild would.
    #[cfg(debug_assertions)]
    pub(crate) fn indexes_exact(&self) -> bool {
        let mut exact = true;
        macro_rules! exact {
            ($($field:ident).+, $type:ty) => {
                exact &= self.$($field).+.index_exact();
            };
        }
        record_families!(exact);
        exact
    }

    /// Starts recording the original of every record changed in place.
    pub(crate) fn track(&mut self) {
        macro_rules! track {
            ($($field:ident).+, $type:ty) => {
                self.$($field).+.track();
            };
        }
        record_families!(track);
    }

    /// Ends tracking and returns the originals of the touched records. A
    /// family replaced whole during tracking lost its originals: the change
    /// can then be neither committed nor reverted, so this refuses.
    pub(crate) fn take_originals(&mut self) -> Result<Originals> {
        let mut replaced = false;
        macro_rules! tracked {
            ($($field:ident).+, $type:ty) => {
                replaced |= self.$($field).+.originals().is_none();
            };
        }
        record_families!(tracked);
        let originals = self.originals();
        if replaced {
            return Err(Error::new(
                "state_tracking",
                "a registry record family was replaced during a tracked change",
            ));
        }
        Ok(originals)
    }

    fn originals(&mut self) -> Originals {
        Originals {
            projects: self.projects.take_originals(),
            workspaces: self.workspaces.take_originals(),
            operations: self.operations.take_originals(),
            requests: self.requests.take_originals(),
            planning: self.planning.take_originals(),
            runs: self.runs.take_originals(),
            executions: self.executions.executions.take_originals(),
            instances: self.executions.instances.take_originals(),
            node_plans: self.node_plans.take_originals(),
            controls: self.controls.take_originals(),
            stop_sets: self.stop_sets.take_originals(),
            stop_finished: self.stop_finished.take_originals(),
            execution_hosts: self.execution_hosts.take_originals(),
            closures: self.closures.take_originals(),
            history: self.history.take_originals(),
        }
    }

    /// Makes this registry equal to `next`, except its sequence, by changing
    /// only the records that differ; records compare by their encoded bytes,
    /// so a change of free-form JSON object order counts.
    #[cfg(test)]
    pub(crate) fn assign(&mut self, next: Registry) {
        fn records<V: Clone + Indexed + Serialize>(current: &mut Records<V>, next: Records<V>) {
            let encoded = |value: &V| serde_json::to_vec(value).expect("record encodes");
            current.retain(|key, _| next.contains_key(key));
            for (key, value) in next {
                if current
                    .get(&key)
                    .is_none_or(|old| encoded(old) != encoded(&value))
                {
                    current.insert(key, value);
                }
            }
        }
        let Registry {
            version,
            sequence: _,
            handover,
            root_registration_suppressed,
            projects,
            workspaces,
            operations,
            requests,
            planning,
            runs,
            executions,
            node_plans,
            controls,
            stop_sets,
            stop_finished,
            stop_acknowledgements,
            execution_hosts,
            closures,
            history,
            gateway_port,
        } = next;
        self.version = version;
        self.handover = handover;
        self.root_registration_suppressed = root_registration_suppressed;
        records(&mut self.projects, projects);
        records(&mut self.workspaces, workspaces);
        records(&mut self.operations, operations);
        records(&mut self.requests, requests);
        records(&mut self.planning, planning);
        records(&mut self.runs, runs);
        records(&mut self.executions.executions, executions.executions);
        records(&mut self.executions.instances, executions.instances);
        self.executions.draining_workspaces = executions.draining_workspaces;
        records(&mut self.node_plans, node_plans);
        records(&mut self.controls, controls);
        records(&mut self.stop_sets, stop_sets);
        records(&mut self.stop_finished, stop_finished);
        self.stop_acknowledgements = stop_acknowledgements;
        records(&mut self.execution_hosts, execution_hosts);
        records(&mut self.closures, closures);
        records(&mut self.history, history);
        self.gateway_port = gateway_port;
    }

    /// Puts back the touched records and the whole-value fields as they were.
    pub(crate) fn revert(&mut self, originals: Originals, fields: Fields) {
        self.projects.revert(originals.projects);
        self.workspaces.revert(originals.workspaces);
        self.operations.revert(originals.operations);
        self.requests.revert(originals.requests);
        self.planning.revert(originals.planning);
        self.runs.revert(originals.runs);
        self.executions.executions.revert(originals.executions);
        self.executions.instances.revert(originals.instances);
        self.node_plans.revert(originals.node_plans);
        self.controls.revert(originals.controls);
        self.stop_sets.revert(originals.stop_sets);
        self.stop_finished.revert(originals.stop_finished);
        self.execution_hosts.revert(originals.execution_hosts);
        self.closures.revert(originals.closures);
        self.history.revert(originals.history);
        self.set_fields(fields);
    }
}

/// The display name of a project: its source folder, or the folder holding a
/// Git common directory.
pub(crate) fn project_label(source: &std::path::Path) -> String {
    let folder = if source.file_name().is_some_and(|name| name == ".git") {
        source.parent().unwrap_or(source)
    } else {
        source
    };
    folder.file_name().map_or_else(
        || "project".into(),
        |name| name.to_string_lossy().into_owned(),
    )
}

impl Registry {
    /// Each live execution and unresolved instance retains one frozen-control
    /// outcome slot until its exact stop/recovery request has been recorded.
    pub(crate) fn reserved_controls(&self) -> usize {
        use super::manager::control::Action;
        let controlled = |id: &str, stop: bool| {
            self.controls.find(Tag::Target, id).any(|(_, record)| {
                matches!(
                    (&record.action, stop),
                    (Action::StopExecution { .. }, true)
                        | (Action::RecoverGeneration { .. }, false)
                )
            })
        };
        self.executions
            .executions
            .live()
            .filter(|(id, execution)| !execution.phase.terminal() && !controlled(id, true))
            .count()
            + self
                .executions
                .instances
                .live()
                .filter(|(id, _)| !controlled(id, false))
                .count()
    }

    /// An operation's workspace arguments: its own copy, or for a command operation
    /// that references its workspace, the workspace registration's.
    pub(crate) fn arguments<'a>(&'a self, operation: &'a Operation) -> Option<&'a Attach> {
        operation.arguments.as_ref().or_else(|| {
            self.workspaces
                .get(&operation.workspace_id)
                .and_then(|workspace| self.operations.get(&workspace.operation_id))
                .and_then(|registration| registration.arguments.as_ref())
        })
    }

    /// A workspace's copyable address, `project#name`.
    pub(crate) fn address(&self, workspace: &Workspace) -> String {
        let project = self
            .projects
            .get(&workspace.project_id)
            .map_or_else(|| "project".into(), Project::name);
        format!("{project}#{}", workspace.name)
    }

    /// Whether a selector names this workspace by ID, name or address.
    pub(crate) fn selects(&self, workspace: &Workspace, selector: &str) -> bool {
        workspace.id == selector
            || workspace.name == selector
            || (selector.contains('#') && self.address(workspace) == selector)
    }

    /// Resolve an ID previously selected from this project as a registry key.
    pub(crate) fn workspace_by_id(&self, id: &str) -> Result<&Workspace> {
        self.workspaces
            .get(id)
            .ok_or_else(|| Error::new("workspace_selection", "workspace is no longer registered"))
    }

    /// Records kept with their workspace for as long as it is registered or
    /// retained as a tombstone: each workspace's registration and each
    /// tombstone's removal, and the request alias of each. Workspace count is
    /// not limited, so the runtime budgets below leave these out.
    fn workspace_records(&self) -> usize {
        self.workspaces.len() + self.workspaces.count(Tag::Removed)
    }

    /// Whether operation `id` is its workspace's registration or the removal
    /// that retired it, kept with the workspace rather than in [`Self::outcomes`].
    pub(crate) fn workspace_operation(&self, id: &str) -> bool {
        self.operations
            .get(id)
            .and_then(|operation| self.workspaces.get(&operation.workspace_id))
            .is_some_and(|workspace| {
                workspace.operation_id == id
                    || workspace
                        .removal
                        .as_ref()
                        .is_some_and(|removal| removal.operation_id == id)
            })
    }

    /// Retained operations that count toward the 4096 runtime and
    /// administrative outcome budget: every operation except
    /// [`Self::workspace_operation`]s. Settled runtime work retires to history.
    pub(crate) fn outcomes(&self) -> usize {
        self.operations
            .len()
            .saturating_sub(self.workspace_records())
    }

    /// Refuses a new request alias for an existing workspace operation once
    /// the request budget is full, keeping room for a removal's operation and
    /// alias; a repeated request ID adds no alias.
    pub(crate) fn alias_room(&self, request: &str) -> Result<()> {
        if !self.requests.contains_key(request) && self.request_slots() >= 4094 {
            return Err(Error::new(
                "operation_capacity",
                "request capacity reached; repeat an earlier request ID to reuse this workspace",
            ));
        }
        Ok(())
    }

    /// Request aliases and live runs that count toward the request budget,
    /// leaving out the aliases of [`Self::workspace_operation`]s.
    pub(crate) fn request_slots(&self) -> usize {
        self.requests.len().saturating_sub(self.workspace_records())
            + self
                .runs
                .live()
                .filter(|(_, run)| !run.stop_requested)
                .count()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdHoc {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) compose: Option<crate::execution::compose::MemberRequest>,
    pub(crate) workspace: String,
    pub(crate) request_id: String,
    pub(crate) kind: String,
    pub(crate) argv: Vec<String>,
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) execution: Option<String>,
    pub(crate) environment: BTreeMap<String, String>,
    pub(crate) terminal: Option<crate::execution::process::model::Terminal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) secret_profile: Option<String>,
    /// The `--config` file, absolute; the checkout's default location otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) config: Option<PathBuf>,
}

/// The interface a content edit came through, recorded in its history.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    #[default]
    Cli,
    Mcp,
}

#[cfg(test)]
impl Action {
    /// A CLI cancellation of `operation`, at `generation` when given.
    pub(crate) fn cancel(operation: impl Into<String>, generation: Option<String>) -> Self {
        Self::Cancel {
            operation: operation.into(),
            generation,
            reason: None,
            origin: Origin::Cli,
        }
    }
}

impl Origin {
    /// This process's interface: the MCP server, or one CLI command.
    pub(crate) fn current() -> Self {
        if crate::serving() {
            Self::Mcp
        } else {
            Self::Cli
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Mcp => "mcp",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Prepare {
        workspace: String,
        selection: PreparationRequest,
        request_id: String,
    },
    WorkflowContext {
        workspace: Option<String>,
        directory: PathBuf,
    },
    Agent {
        name: String,
        input: Box<crate::features::agents::model::Input>,
    },
    Planning {
        name: String,
        input: crate::features::task::model::Input,
        /// The interface the edit came through, set by the requesting
        /// process: a manager serves both and cannot tell them apart.
        #[serde(default)]
        origin: Origin,
    },
    Ping,
    AdHoc {
        input: AdHoc,
    },
    RestartTarget {
        workspace: String,
        execution: String,
        target: String,
        request_id: String,
    },
    ComposeRead {
        selection: crate::execution::compose::Selection,
        query: crate::execution::compose::Query,
    },
    TargetInputs {
        workspace: String,
        targets: Vec<String>,
        /// The `--config` file, absolute; the checkout's default location otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config: Option<PathBuf>,
    },
    RunTargets {
        workspace: String,
        targets: Vec<String>,
        request_id: String,
        detach: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        show_private: bool,
        environment: BTreeMap<String, String>,
        /// Invocation `--set-env` values for the recipe's top-level env.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        overrides: BTreeMap<String, String>,
        /// The `--config` file, absolute; the checkout's default location otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewed_startup: Option<String>,
    },
    Execution {
        execution: String,
    },
    CheckReplacement {
        execution: String,
        /// Omit to discover the selected caller environment keys before assessment.
        environment: Option<BTreeMap<String, String>>,
        config: Option<PathBuf>,
    },
    StopExecution {
        execution: String,
        #[serde(default)]
        reason: Option<String>,
    },
    ForgetExecution {
        execution: String,
        confirm: Option<String>,
    },
    StopWorkspace {
        workspace: String,
        request_id: String,
    },
    Logs {
        workspace: String,
        service: String,
        stream: String,
    },
    LogPage {
        workspace: String,
        operation: Option<String>,
        service: Option<String>,
        stream: String,
        cursor: Option<String>,
        limit: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tail: Option<u64>,
    },
    Create {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection: Option<crate::checkout::base::Request>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initial: Option<crate::features::task::initial::Initial>,
        name: String,
        project: PathBuf,
        destination: PathBuf,
        branch: String,
        new_branch: bool,
        revision: Option<String>,
        repo_from: Vec<String>,
        request_id: String,
        #[serde(default)]
        gate: bool,
        /// Enabled `checkout.copy` patterns read from the source's recipe.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        copy: Vec<String>,
    },
    /// Retires a registration; with `delete_checkout`, plans or confirms Git worktree deletion.
    Remove {
        workspace: String,
        #[serde(default)]
        discard_changes: bool,
        delete_checkout: bool,
        confirm: Option<String>,
        request_id: String,
    },
    /// Plans or confirms a selection of workspace resources through the lifecycle owner.
    Cleanup {
        workspace: String,
        selection: CleanupSelection,
        confirm: Option<String>,
        request_id: String,
    },
    /// Deletes a retired workspace's record and private folder once its data is reset.
    Forget {
        workspace: String,
    },
    /// Plans or confirms a reset of a workspace's exact owned data inventory.
    DataReset {
        workspace: String,
        confirm: Option<String>,
        request_id: String,
    },
    Attach {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initial: Option<crate::features::task::initial::Initial>,
        name: String,
        project: PathBuf,
        checkout: PathBuf,
        request_id: String,
        #[serde(default)]
        gate: bool,
    },
    /// Live workspaces, and removed-workspace records only when `removed` asks for them.
    /// `removed` is sent only when true, so a plain list is the same request
    /// for managers of every version.
    List {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        removed: bool,
    },
    /// A public collection query, with the same paging contract online and offline.
    Collection {
        name: String,
        workspace: Option<String>,
        page: crate::features::pagination::Arguments,
        filters: crate::features::task::filter::Filters,
        removed: bool,
    },
    /// Select from committed paths without repository observations or full reports.
    SelectWorkspace {
        directory: PathBuf,
        /// Include the address and gateway setting needed by workspace MCP.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        routing: bool,
    },
    Status {
        workspace: String,
    },
    /// Runtime-only observation for an already selected workspace ID.
    WorkspaceRuntime {
        workspace: String,
    },
    Operation {
        operation: String,
    },
    /// Progress polling reads saved provenance without running repository tools.
    OperationProgress {
        operation: String,
    },
    Cancel {
        operation: String,
        /// The exact generation; the operation's current one when absent.
        #[serde(default)]
        generation: Option<String>,
        /// Acknowledges an agent request whose outcome is unknown.
        #[serde(default)]
        reason: Option<String>,
        /// The interface the cancellation came through, set by the requesting process.
        #[serde(default)]
        origin: Origin,
    },
    Recover {
        operation: String,
        generation: String,
        #[serde(default)]
        settle_compose_creation: bool,
    },
    Recovery,
    GatewayEnable {
        /// Without a port, the project's saved port or the first free one.
        #[serde(default)]
        port: Option<u16>,
    },
    GatewayDisable,
    GatewayStatus,
    Urls {
        workspace: String,
    },
    WorkspaceUrls {
        workspace: Option<String>,
        checkout: PathBuf,
    },
    CommandInputs {
        workspace: String,
        named_command: Option<String>,
        /// The `--config` file, absolute; the checkout's default location otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config: Option<PathBuf>,
    },
    Read {
        workspace: String,
        operation: Option<String>,
        service: Option<String>,
        stream: String,
        offset: u64,
    },
    ReadTail {
        workspace: String,
        operation: Option<String>,
        service: Option<String>,
        stream: String,
        limit: u64,
    },
}
