//! Owns prepared policy-file snapshots, exact request evidence and locked revision handoff.
use super::{Context, Error};
use crate::review::{
    Checkpoint, registry_trust,
    session_grants::{HostSession, NativeSession, PolicyCandidate},
    storage::Store,
};
use crate::{
    configuration::{CandidateEvaluation, Evaluator},
    policy,
};
use policy::resolution::compiled::ExpirationWindow;
use serde::Serialize;
#[cfg(test)]
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
mod authorization;
pub(crate) use authorization::EvaluatedAuthority;

/// Failure to load, evaluate or revalidate local active policy evidence.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// An authenticated, previously observed exact artifact revocation prevents
    /// use of the affected policy until its source is removed or updated.
    #[error(
        "policy artifact {pack}@{version} from {source_identity} is known revoked; remove or update the affected pack"
    )]
    RevokedPolicy {
        source_identity: String,
        pack: String,
        version: String,
    },
    /// Filesystem failure with its original cause.
    #[error("runtime storage I/O failed: {0}")]
    Io(#[source] std::io::Error),
    /// Shared policy validation/evaluation failure.
    #[error(transparent)]
    Policy(policy::Error),
    /// Invalid project, request or retained state.
    #[error("invalid runtime input or state: {0}")]
    Invalid(&'static str),
    /// An owning writer prevented bounded lock acquisition.
    #[error("runtime state is locked; retry after the owning writer finishes")]
    Locked,
    /// Local enrollment was not found.
    #[error("runtime enrollment was not found")]
    Missing,
    /// The policy files changed since the request was evaluated.
    #[error("policy files changed; reload and evaluate the request again")]
    StaleSnapshot,
    /// Derived policy is unavailable; operator preparation restores committed data.
    #[error("compiled policy folder unusable; run shield doctor to find the cause")]
    CacheUnavailable,
    /// The project's policy files are invalid, so there is no policy to apply.
    #[error("the policy files in .shield/ are invalid: {0}")]
    PolicyFiles(String),
}
impl From<Error> for RuntimeError {
    fn from(error: Error) -> Self {
        // Hooks name the versions and the way to run an accepted Shield.
        if let Some(mismatch) = error.engine_mismatch() {
            return Self::PolicyFiles(format!(
                "{}; the files need no repair. {}",
                mismatch.error,
                mismatch.recovery()
            ));
        }
        match error {
            Error::RegistryRevoked {
                source_identity,
                pack,
                version,
                ..
            } => Self::RevokedPolicy {
                source_identity,
                pack,
                version,
            },
            Error::Cancelled => Self::Policy(crate::policy::Error::Interrupted),
            Error::Io(error) => Self::Io(error),
            Error::Policy(error) => Self::Policy(error),
            Error::Invalid(reason)
            | Error::HookOwnership(reason)
            | Error::Ambiguous { reason, .. }
            | Error::Grouped { reason, .. } => Self::Invalid(reason),
            Error::CommandCoverage { .. } => {
                Self::Invalid("proposed command coverage did not match")
            }
            Error::RuleLayer { .. } => {
                Self::Invalid("the requested rule is not in the selected layer")
            }
            Error::McpAliasConflict { .. } => {
                Self::Invalid("MCP alias conflict. Run shield setup to identify the entry")
            }
            Error::McpBinding { problem, .. } => Self::Invalid(problem.reason()),
            Error::McpConfiguration { .. } => {
                Self::Invalid("an agent's MCP configuration file cannot be read")
            }
            Error::Superseded { .. } => Self::Invalid("a newer proposal replaced this one"),
            Error::ApprovalFormTooLong { .. } => Self::Invalid("approval form is too long"),
            Error::StateFormat { .. } => {
                Self::Invalid("unsupported Shield checkpoint format; original bytes preserved")
            }
            Error::StateCorrupt { .. } => {
                Self::Invalid("corrupt review state; preserve it for recovery")
            }
            Error::Dependency(_) => Self::Invalid("dependency closure is invalid"),
            Error::RequiredPack { .. } => Self::Invalid("pack is required by another selection"),
            Error::RegistryRead(_) => Self::Invalid("a registry could not be read"),
            Error::Update(_) => Self::Invalid("Shield update failed"),
            Error::UnsupportedReleases(_) => {
                Self::Invalid("no pack release supports this Shield version")
            }
            Error::Locked | Error::Overloaded => Self::Locked,
            Error::Capacity { .. } => Self::Policy(crate::policy::Error::Limit),
            Error::Missing => Self::Missing,
            Error::ProjectMissing { .. } => Self::Invalid("the project folder does not exist"),
            Error::StaleSnapshot | Error::StaleSetup => Self::StaleSnapshot,
            Error::StateRecreated => Self::Invalid("project state was recreated; reconnect Shield"),
            Error::CacheUnavailable => Self::CacheUnavailable,
            Error::PolicyFiles(cause) => {
                // Keep policy recovery available without exposing the path
                // or OS text that a source read error can include.
                let message = if let Some(Error::Io(error)) = cause.downcast_ref::<Error>() {
                    crate::failure_cause::Cause::new(
                        crate::failure_cause::Stage::PolicyFiles,
                        Some(error),
                    )
                    .message()
                } else {
                    cause.to_string()
                };
                Self::PolicyFiles(message)
            }
            // Both name the failing files; keeping that text is their purpose.
            error @ (Error::PolicyFileConflict(_) | Error::PolicyRule { .. }) => {
                Self::PolicyFiles(error.to_string())
            }
            Error::ApprovalRequired => Self::Invalid("operator approval is required"),
            Error::EnforcementDisabled => {
                Self::Invalid("Shield enforcement is disabled in this project")
            }
            Error::WebReviewOffered => {
                Self::Invalid("site save review already offered in this session")
            }
            Error::AgentNotConnected => {
                Self::Invalid("this agent is not connected to Shield in this project")
            }
            Error::CandidateUnavailable | Error::InvalidCursor => {
                Self::Invalid("diagnostic view is unavailable")
            }
            Error::PageItemTooLarge(_) => Self::Invalid("page item exceeds the transport limit"),
        }
    }
}

/// Immutable identity of the policy files a request was decided by, not an
/// authenticated grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SnapshotIdentity {
    project_id: String,
    project_root: String,
    activation_id: String,
    previous_activation_id: Option<String>,
    policy_revision: String,
    candidate_digest: String,
    registry_revision: String,
}
impl SnapshotIdentity {
    /// Enrolled project identity, retained across candidate changes.
    #[must_use]
    pub fn project_id(&self) -> &str {
        &self.project_id
    }
    /// Canonical owning project directory; request cwd does not change it.
    #[must_use]
    pub fn project_root(&self) -> &Path {
        Path::new(&self.project_root)
    }
    /// The policy files' revision; kept under this name for request records.
    #[must_use]
    pub fn activation_id(&self) -> &str {
        &self.activation_id
    }
    /// Effective retained policy revision.
    #[must_use]
    pub fn policy_revision(&self) -> &str {
        &self.policy_revision
    }
    /// Digest of every captured scope's source bytes.
    #[must_use]
    pub fn candidate_digest(&self) -> &str {
        &self.candidate_digest
    }

    fn check_project(&self, state: &super::State) -> Result<(), Error> {
        if state.project_id != self.project_id || state.project_root != self.project_root {
            return Err(Error::StaleSnapshot);
        }
        Ok(())
    }
}

/// A registered local project handle; it never silently follows reenrollment.
pub struct Project {
    context: Context,
}
impl Project {
    /// Bind an explicit existing local review enrollment to its canonical root and ID.
    /// A folder with policy files and no review state gets its runtime state;
    /// no authenticated scope enrollment or host registration occurs.
    ///
    /// # Errors
    /// Fails for missing/invalid enrollment, corrupt aggregate state or filesystem errors.
    pub fn open(root: &Path) -> Result<Self, RuntimeError> {
        Ok(Self {
            context: crate::review::open(root)?,
        })
    }

    /// Read-only enrollment binding for previews and prepared reviews that
    /// must not run launcher or agent-output maintenance before confirmation.
    pub(crate) fn open_without_maintenance(root: &Path) -> Result<Self, RuntimeError> {
        Ok(Self {
            context: crate::review::open_authorization(root)?,
        })
    }

    /// Load and prepare the policy files' plan for repeated evaluation.
    /// Old snapshots remain immutable; candidate changes do not mutate them.
    ///
    /// # Errors
    /// Fails for inactive, changed project identity, invalid state or filesystem errors.
    pub fn snapshot(&self) -> Result<Snapshot, RuntimeError> {
        self.snapshot_controlled(&|| Ok(()))
    }

    pub(crate) fn snapshot_controlled(
        &self,
        checkpoint: Checkpoint<'_>,
    ) -> Result<Snapshot, RuntimeError> {
        Ok(load(&self.context, checkpoint)?)
    }

    /// Revalidate exact request evidence and hold the writer lock through a short callback.
    /// The callback receives the owned original request and its original evaluation.
    /// It must not wait for command completion or acquire another review/runtime writer lock.
    /// This revision guard does not authorize execution, consume an ask grant, resolve
    /// an executable, or block agent access to operator/state paths. Any decision may
    /// reach the callback; enforcement consumers still own allow/ask/deny handling.
    /// [`crate::enforcement::handoff`] adds decision handling and mandatory classified
    /// access restrictions for a trusted host that independently verifies operations.
    ///
    /// # Errors
    /// Refuses another project or changed policy files before invoking the callback.
    /// Invalid state, filesystem and lock/release failures are reported.
    /// A lock release failure can occur after the callback has run; it cannot undo it.
    pub fn with_current<T>(
        &self,
        evaluated: &EvaluatedRequest,
        operation: impl FnOnce(&policy::Request, &CandidateEvaluation) -> T,
    ) -> Result<T, RuntimeError> {
        let authority = evaluated.authorization(&self.context, &|| Ok(()))?;
        Ok(
            Store::open(Path::new(&self.context.project_root))?.inspect_checkpoint(
                &self.context,
                &|| Ok(()),
                |state| {
                    authority.check_locked(state, evaluated, &|| Ok(()))?;
                    Ok(operation(&evaluated.request, &evaluated.evaluation))
                },
            )?,
        )
    }
}

/// An owned prepared evaluator over one read of the policy files.
pub struct Snapshot {
    identity: SnapshotIdentity,
    evaluator: Arc<Evaluator>,
    working_files: Option<crate::location::WorkingFiles>,
    session: Option<Arc<SessionPolicy>>,
}

struct SessionPolicy {
    binding: NativeSession,
    reference: Option<String>,
    base: Arc<Evaluator>,
    candidate: Option<PolicyCandidate>,
    evidence: Option<serde_json::Value>,
}

fn guard_policy(
    identity: &SnapshotIdentity,
    evaluator: &Evaluator,
    session: Option<&SessionPolicy>,
    state: &super::State,
    checkpoint: Checkpoint<'_>,
) -> Result<(registry_trust::Guard, Option<registry_trust::Guard>), Error> {
    let base = session.map_or(evaluator, |session| session.base.as_ref());
    let registry = registry_trust::guard_effective(&state.operator, base.effective(), checkpoint)?;
    if registry.revision != identity.registry_revision {
        return Err(Error::StaleSnapshot);
    }
    let grant = session
        .and_then(|session| session.candidate.as_ref())
        .map(|candidate| candidate.guard(evaluator))
        .transpose()?;
    Ok((registry, grant))
}

/// Exact authenticated source retained across the native adapter's final
/// override boundary. JSON receipts and optional installed descriptions cannot
/// construct this proof or replace the prepared effective artifact lock.
pub(crate) struct NativeSource {
    identity: SnapshotIdentity,
    evaluator: Arc<Evaluator>,
    expiration: [Option<ExpirationWindow>; 2],
    session: Option<Arc<SessionPolicy>>,
}

/// Keeps acknowledged registry authority stable until vendor disposition is
/// finalized. It does not hold project authority or cover external host work.
pub(crate) struct NativeAuthority {
    identity: SnapshotIdentity,
    expiration: [Option<ExpirationWindow>; 2],
    modes: serde_json::Value,
    installed: serde_json::Value,
    explicit_access: bool,
    retained_prefixes: crate::review::integrations::RetainedCodexPrefixes,
    _registry: crate::review::registry_trust::Guard,
    _grant_registry: Option<crate::review::registry_trust::Guard>,
    session: Option<NativeSession>,
}
impl NativeAuthority {
    pub(crate) fn retained_prefixes(&self) -> &crate::review::integrations::RetainedCodexPrefixes {
        &self.retained_prefixes
    }

    pub(crate) fn is_passive(&self) -> bool {
        self.explicit_access
    }

    pub(crate) fn same_source(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.expiration == other.expiration
            && self.session == other.session
    }

    /// Recheck after queueing for an exact grant or the final vendor reply.
    pub(crate) fn check_locked(&self, state: &super::State) -> Result<(), Error> {
        self.identity.check_project(state)?;
        if state.operator["registry_trust"] != self.modes
            || state.operator["installed"] != self.installed
            || self.explicit_access
                && self.retained_prefixes
                    != crate::review::integrations::RetainedCodexPrefixes::read(
                        self.identity.project_root(),
                        &state.operator,
                    )
        {
            return Err(Error::StaleSnapshot);
        }
        // The cache key binds the retained plan to the exact policy inputs.
        // Check the files themselves because the checkpoint carries no rules.
        let root = self.identity.project_root();
        if crate::review::files::plan_key(root)? != self.identity.candidate_digest {
            return Err(Error::StaleSnapshot);
        }
        if let Some(session) = &self.session {
            session.check(state, &self.identity.candidate_digest)?;
        }
        for expiration in self.expiration.iter().flatten() {
            if !expiration.contains_now()? {
                return Err(Error::StaleSnapshot);
            }
        }
        Ok(())
    }

    pub(crate) fn with_current<T>(&self, disposition: impl FnOnce() -> T) -> Result<T, Error> {
        let store = Store::open(self.identity.project_root())?;
        let context = Context::new(
            self.identity.project_id.clone(),
            self.identity.project_root.clone(),
            "hook",
        );
        store.inspect_checkpoint(&context, &|| Ok(()), |state| {
            self.check_locked(state)?;
            Ok(disposition())
        })
    }
}
impl NativeSource {
    fn base(&self) -> &Evaluator {
        self.session
            .as_ref()
            .map_or(&self.evaluator, |session| &session.base)
    }

    pub(crate) fn codex_prefixes(&self) -> &[policy::rules::agent_outputs::CodexPrefix] {
        self.base().codex_prefixes()
    }

    pub(crate) fn declared_codex_prefixes(&self) -> &[policy::rules::agent_outputs::CodexPrefix] {
        self.base().declared_codex_prefixes()
    }

    pub(crate) fn access_paths(&self) -> &crate::configuration::AccessPaths {
        self.evaluator.effective().access_paths()
    }
    pub(crate) fn explicit_access(&self) -> bool {
        self.evaluator.effective().explicit_access()
    }

    pub(crate) fn session_mode(&self) -> crate::review::session_modes::Mode {
        self.session
            .as_ref()
            .map_or_default(|session| session.binding.mode())
    }

    pub(crate) fn session_evidence(&self) -> Option<&serde_json::Value> {
        self.session.as_ref()?.evidence.as_ref()
    }

    pub(crate) fn session_reference(&self) -> Option<&str> {
        self.session.as_ref()?.reference.as_deref()
    }

    /// Acquire shared registry trust. The native handoff revalidates source
    /// bytes and expiration after waiting, immediately before it grants access.
    pub(crate) fn acquire(&self, root: &Path) -> Result<NativeAuthority, Error> {
        let root = root.canonicalize()?;
        if root != Path::new(&self.identity.project_root) {
            return Err(Error::StaleSnapshot);
        }
        let store = Store::open(&root)?;
        let state = store.read_checkpoint()?;
        self.identity.check_project(&state)?;
        let (registry, grant_registry) = guard_policy(
            &self.identity,
            &self.evaluator,
            self.session.as_deref(),
            &state,
            &|| Ok(()),
        )?;
        Ok(NativeAuthority {
            expiration: self.expiration,
            modes: state.operator["registry_trust"].clone(),
            installed: state.operator["installed"].clone(),
            explicit_access: self.explicit_access(),
            retained_prefixes: if self.explicit_access() {
                crate::review::integrations::RetainedCodexPrefixes::read(&root, &state.operator)
            } else {
                crate::review::integrations::RetainedCodexPrefixes::default()
            },
            identity: self.identity.clone(),
            _registry: registry,
            _grant_registry: grant_registry,
            session: self.session.as_ref().map(|session| session.binding.clone()),
        })
    }
}
/// Check the submitted script's outermost commands against Shield's prefixes:
/// commands inside another command's span (a wrapper's target) or in an
/// embedded script (`bash -c`) are not parts. Operations sharing one span are
/// one part, covered when any of them is. Operations without an argv request
/// are skipped, which errs toward reporting coverage.
pub(crate) fn codex_prefix_matches(
    operations: &serde_json::Value,
    matches: impl Fn(&str, &[&str]) -> bool,
) -> impl Iterator<Item = bool> {
    let span = |operation: &serde_json::Value| {
        Some((
            operation["span"]["start"].as_u64()?,
            operation["span"]["end"].as_u64()?,
        ))
    };
    let submitted: Vec<_> = operations
        .as_array()
        .into_iter()
        .flatten()
        .filter(|operation| operation["source_unit"] == 0)
        .filter_map(|operation| Some((span(operation)?, operation)))
        .collect();
    let mut parts = std::collections::BTreeMap::<(u64, u64), bool>::new();
    for &((start, end), operation) in &submitted {
        let nested = submitted
            .iter()
            .any(|&((s, e), _)| s <= start && end <= e && (s, e) != (start, end));
        let request = &operation["request"];
        let Some(executable) = request["executable"].as_str() else {
            continue;
        };
        if nested {
            continue;
        }
        let arguments: Vec<&str> = request["arguments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect();
        let covered = matches(executable, &arguments);
        *parts.entry((start, end)).or_default() |= covered;
    }
    parts.into_values()
}

impl Snapshot {
    pub(crate) fn apply_native_session(&mut self, agent: &str, session: &str) -> Result<(), Error> {
        if !self.explicit_access() || self.session.is_some() || session.is_empty() {
            return Ok(());
        }
        let state = Store::open(self.identity.project_root())?.read_checkpoint()?;
        self.identity.check_project(&state)?;
        let HostSession {
            binding,
            reference,
            overlay,
        } = NativeSession::from_host(&state, agent, session, &self.identity.candidate_digest)?;
        let base = Arc::clone(&self.evaluator);
        let (candidate, evidence) = overlay.map_or((None, None), |overlay| {
            self.evaluator = Arc::new(overlay.evaluator);
            (Some(overlay.candidate), Some(overlay.evidence))
        });
        self.session = Some(Arc::new(SessionPolicy {
            binding,
            reference,
            base,
            candidate,
            evidence,
        }));
        Ok(())
    }

    pub(crate) fn native_source(&self) -> Result<NativeSource, policy::Error> {
        Ok(NativeSource {
            identity: self.identity.clone(),
            evaluator: Arc::clone(&self.evaluator),
            expiration: [
                self.evaluator.expiration_window()?,
                self.session
                    .as_ref()
                    .filter(|session| session.candidate.is_some())
                    .map(|session| session.base.expiration_window())
                    .transpose()?
                    .flatten(),
            ],
            session: self.session.clone(),
        })
    }
    /// The policy that decides this session's requests.
    pub(crate) fn evaluator(&self) -> &Evaluator {
        &self.evaluator
    }
    pub(crate) fn resolve_mcp(
        &self,
        server: &str,
        connections: &crate::mcp_connections::Connections,
        source: &str,
    ) -> Result<policy::resolution::compiled::ResolvedMcp, RuntimeError> {
        let mut resolved = self
            .evaluator
            .resolve_mcp(server, connections, source)
            .map_err(RuntimeError::Policy)?;
        resolved.project_id = Some(self.identity.project_id.clone());
        Ok(resolved)
    }
    pub(crate) fn mcp_connections(&self) -> &crate::mcp_connections::Connections {
        self.evaluator.effective().mcp_connections()
    }
    pub(crate) fn mcp_connection(
        &self,
        agent: &str,
        alias: &str,
    ) -> Option<(&str, &crate::mcp_connections::Connection)> {
        self.evaluator
            .effective()
            .mcp_connections()
            .iter()
            .find(|(_, c)| {
                c.enabled
                    && c.agents.get(agent).is_some_and(|a| {
                        crate::agents::mcp_namespace(agent, a).is_ok_and(|encoded| encoded == alias)
                    })
            })
            .map(|(id, c)| (id.as_str(), c))
    }
    pub(crate) fn observe_working_files(&mut self, root: Option<&crate::location::WorkingFiles>) {
        self.working_files = root.cloned();
    }

    /// Compare a request against project policy only when a temporary batch
    /// changed the evaluator. Working-file observations are shared by both sides.
    pub(crate) fn project_policy(&self) -> Option<Self> {
        let session = self.session.as_ref()?;
        session.candidate.as_ref()?;
        Some(Self {
            identity: self.identity.clone(),
            evaluator: Arc::clone(&session.base),
            working_files: self.working_files.clone(),
            session: None,
        })
    }
    pub(crate) fn access_paths(&self) -> &crate::configuration::AccessPaths {
        self.evaluator.effective().access_paths()
    }
    pub(crate) fn allows_external_cwd(&self, cwd: &Path, reads_only: bool) -> bool {
        in_access_root(
            self.identity.project_root(),
            cwd,
            self.access_paths(),
            reads_only,
        )
    }

    pub(crate) fn explicit_access(&self) -> bool {
        self.evaluator.effective().explicit_access()
    }
    pub(crate) fn time_sensitive(&self) -> bool {
        self.evaluator.time_sensitive()
    }
    /// Codex prefixes of this policy's active rules that allow.
    pub(crate) fn codex_prefixes(&self) -> &[policy::rules::agent_outputs::CodexPrefix] {
        self.evaluator.codex_prefixes()
    }
    /// Whether Codex would run the analyzed command outside its sandbox
    /// without asking: every top-level command matches one of its prefixes.
    pub(crate) fn codex_covers(&self, operations: &serde_json::Value) -> bool {
        let mut covered = codex_prefix_matches(operations, |executable, arguments| {
            self.codex_prefixes()
                .iter()
                .any(|prefix| prefix.covers(executable, arguments))
        });
        covered.next() == Some(true) && covered.all(|part| part)
    }

    pub(crate) fn analyze_shell(
        &self,
        source: &str,
        dialect: crate::shell::Dialect,
        dialect_version: Option<&str>,
        cwd: &str,
        original: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, RuntimeError> {
        let input = policy::resolution::normalized::Input::Shell {
            source: source.into(),
            dialect: serde_json::json!(dialect)
                .as_str()
                .expect("dialect string")
                .into(),
            dialect_version: dialect_version.map(str::to_owned),
            original_input: original.cloned().unwrap_or_else(|| serde_json::json!({})),
        };
        let mut working_files = self.working_files.clone();
        if let Some(files) = &mut working_files {
            files.node_options =
                std::env::var_os("NODE_OPTIONS").is_some_and(|value| !value.is_empty());
            let names = |empty: bool| {
                std::env::vars_os().filter_map(move |(name, value)| {
                    (value.is_empty() == empty)
                        .then(|| name.into_string().ok())
                        .flatten()
                })
            };
            files.observe_environment(names(false));
            files.empty_environment = names(true).collect();
        }
        let context = policy::resolution::normalized::Context {
            cwd: cwd.into(),
            environment: None,
            working_files,
        };
        input
            .validate(&context, &self.identity.project_root)
            .map_err(RuntimeError::Policy)?;
        self.evaluator
            .evaluate_normalized(
                &input,
                &context,
                &self.identity.project_root,
                None,
                &crate::evidence::policy_now(),
                &|| Ok(()),
            )
            .map_err(RuntimeError::Policy)
    }

    pub(crate) fn project_shell_decision(
        &self,
        source: &str,
        dialect: crate::shell::Dialect,
        dialect_version: Option<&str>,
        cwd: &Path,
        original: Option<&serde_json::Value>,
    ) -> Option<serde_json::Value> {
        let base = self.project_policy()?;
        if !cwd.starts_with(self.identity.project_root()) && !base.allows_external_cwd(cwd, false) {
            return Some(serde_json::json!("deny"));
        }
        base.analyze_shell(source, dialect, dialect_version, cwd.to_str()?, original)
            .ok()?
            .get("decision")
            .cloned()
    }

    /// Identity of the files this snapshot read; it does not assert they are unchanged.
    #[must_use]
    pub fn identity(&self) -> &SnapshotIdentity {
        &self.identity
    }

    /// Evaluate and retain the exact literal request through the shared policy core.
    /// No files are reread; changed policy files require a fresh project snapshot.
    /// This evidence alone is not execution permission.
    ///
    /// # Errors
    /// Rejects another owning project, malformed requests or shared evaluator failures.
    pub fn evaluate(&self, request: policy::Request) -> Result<EvaluatedRequest, RuntimeError> {
        Ok(self.evaluate_controlled(request, &|| Ok(()))?)
    }

    pub(crate) fn evaluate_resource(
        &self,
        request: policy::Request,
        resource: ResourceRequest,
    ) -> Result<EvaluatedRequest, RuntimeError> {
        self.evaluate_resource_controlled(request, resource, &|| Ok(()))
    }

    pub(crate) fn evaluate_resource_controlled(
        &self,
        request: policy::Request,
        mut resource: ResourceRequest,
        checkpoint: Checkpoint<'_>,
    ) -> Result<EvaluatedRequest, RuntimeError> {
        checkpoint().map_err(RuntimeError::Policy)?;
        if request.project != self.identity.project_root || request.cwd != resource.context.cwd {
            return Err(RuntimeError::Invalid(
                "resource context differs from runtime request",
            ));
        }
        if resource
            .mcp
            .as_ref()
            .is_some_and(|mcp| mcp.project_id.as_deref() != Some(self.identity.project_id.as_str()))
        {
            return Err(RuntimeError::Invalid(
                "MCP observation belongs to another project",
            ));
        }
        // Only the snapshot supplies working-file roots. The native file
        // adapter also records whether this particular search lists names.
        let names_only = resource
            .context
            .working_files
            .as_ref()
            .is_some_and(|files| files.file_search == crate::location::FileSearch::NamesOnly);
        resource
            .context
            .working_files
            .clone_from(&self.working_files);
        if names_only {
            resource
                .context
                .working_files
                .get_or_insert_with(Default::default)
                .file_search = crate::location::FileSearch::NamesOnly;
        }
        let evaluation = self
            .evaluator
            .evaluate_resource_mcp(
                &request,
                &resource.input,
                &resource.context,
                resource.mcp.as_deref(),
                checkpoint,
            )
            .map_err(RuntimeError::Policy)?;
        Ok(EvaluatedRequest {
            identity: self.identity.clone(),
            request,
            evaluation,
            evaluator: Arc::clone(&self.evaluator),
            resource: Some(resource),
            session: self.session.clone(),
        })
    }

    pub(super) fn evaluate_controlled(
        &self,
        request: policy::Request,
        checkpoint: Checkpoint<'_>,
    ) -> Result<EvaluatedRequest, Error> {
        if request.project != self.identity.project_root {
            return Err(Error::Invalid("runtime request project differs"));
        }
        let evaluation = self.evaluator.evaluate_controlled(&request, checkpoint)?;
        Ok(EvaluatedRequest {
            identity: self.identity.clone(),
            request,
            evaluation,
            evaluator: Arc::clone(&self.evaluator),
            session: self.session.clone(),
            resource: None,
        })
    }

    #[cfg(test)]
    pub(super) fn metadata(&self) -> Value {
        let identity = &self.identity;
        json!({"activation_id":identity.activation_id,"previous_activation_id":identity.previous_activation_id,
            "policy_revision":identity.policy_revision,"candidate_digest":identity.candidate_digest})
    }
}

/// Immutable exact request and evaluation, bound to the policy files' revision.
/// It cannot be deserialized from caller-provided authorization claims.
///
/// ```compile_fail
/// let evidence: shield_app::runtime::EvaluatedRequest = serde_json::from_str("{}").unwrap();
/// ```
pub struct EvaluatedRequest {
    identity: SnapshotIdentity,
    request: policy::Request,
    evaluation: CandidateEvaluation,
    evaluator: Arc<Evaluator>,
    session: Option<Arc<SessionPolicy>>,
    resource: Option<ResourceRequest>,
}
#[derive(Clone, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceRequest {
    pub(crate) input: policy::resolution::normalized::Input,
    pub(crate) context: policy::resolution::normalized::Context,
    /// Adapter-derived matching authority, never decoded from a request or grant.
    #[serde(skip)]
    pub(crate) mcp: Option<Arc<policy::resolution::compiled::ResolvedMcp>>,
}
impl EvaluatedRequest {
    pub(crate) fn project_decision(
        &self,
        mcp: Option<&policy::resolution::compiled::ResolvedMcp>,
    ) -> Option<policy::Decision> {
        let session = self.session.as_ref()?;
        session.candidate.as_ref()?;
        let resource = self.resource.as_ref()?;
        let cwd = Path::new(&self.request.cwd);
        if !cwd.starts_with(self.identity.project_root())
            && !in_access_root(
                self.identity.project_root(),
                cwd,
                session.base.effective().access_paths(),
                true,
            )
        {
            return Some(policy::Decision::Deny);
        }
        session
            .base
            .evaluate_resource_mcp(
                &self.request,
                &resource.input,
                &resource.context,
                mcp,
                &|| Ok(()),
            )
            .ok()
            .map(|evaluation| evaluation.decision)
    }

    pub(crate) fn resource(&self) -> Option<&ResourceRequest> {
        self.resource.as_ref()
    }
    /// Policy files that produced this evidence.
    #[must_use]
    pub fn identity(&self) -> &SnapshotIdentity {
        &self.identity
    }
    /// Original literal request. Access is intentional and unredacted.
    #[must_use]
    pub fn request(&self) -> &policy::Request {
        &self.request
    }
    /// Original core evaluation. Access is intentional and unredacted.
    #[must_use]
    pub fn evaluation(&self) -> &CandidateEvaluation {
        &self.evaluation
    }
}

/// Whether an approved or verified folder other than the project holds `cwd`.
pub(crate) fn in_access_root(
    root: &Path,
    cwd: &Path,
    paths: &crate::configuration::AccessPaths,
    reads_only: bool,
) -> bool {
    crate::location::Observer::approved_roots(root, cwd, paths, reads_only)
        // The implicit project root must not admit an unapproved nested
        // enrollment. Only an additional or verified workspace root can do so.
        .is_some_and(|roots| {
            roots
                .iter()
                .any(|path| path != root && cwd.starts_with(path))
        })
}

/// Load the policy the project's files say now. The review state supplies only
/// the project's identity and registry trust; it holds no policy.
pub(in crate::review) fn load(
    context: &Context,
    checkpoint: Checkpoint<'_>,
) -> Result<Snapshot, Error> {
    checkpoint()?;
    let state = Store::open(Path::new(&context.project_root))?.read_checkpoint()?;
    state.check(context)?;
    let cache = crate::review::files::cache_for(&state.operator).ok();
    let policy = crate::review::files::load_in(Path::new(&context.project_root), cache.as_deref())
        .map_err(|error| match error {
            Error::PolicyFileConflict(_) => error,
            error => Error::PolicyFiles(error.into()),
        })?;
    let registry_guard = crate::review::registry_trust::guard_runtime(
        &state.operator,
        policy.evaluator.effective(),
        checkpoint,
    )?;
    let revision = policy.evaluator.revision().to_owned();
    checkpoint()?;
    Ok(Snapshot {
        working_files: None,
        session: None,
        identity: SnapshotIdentity {
            project_id: state.project_id.clone(),
            project_root: state.project_root.clone(),
            activation_id: revision.clone(),
            previous_activation_id: None,
            policy_revision: revision,
            // The files' key leaves out settings, so a settings change edits
            // a policy file but leaves pending approvals valid.
            candidate_digest: policy.digest,
            registry_revision: registry_guard.revision.clone(),
        },
        evaluator: Arc::new(policy.evaluator),
    })
}

#[cfg(test)]
mod tests;
