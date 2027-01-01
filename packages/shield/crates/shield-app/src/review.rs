//! Project-owned proposals and observational history, shared by CLI and MCP.
pub(crate) mod admin;
pub(crate) mod approvals;
mod authorization_receipts;
pub(crate) mod batch;
pub(crate) mod bootstrap;
mod cache;
mod changes;
pub(crate) mod cli;
mod clock;
mod files;
mod history;
pub(crate) mod hook_approval;
pub(crate) mod initialization;
mod inspection;
pub(crate) mod integrations;
#[cfg(test)]
mod layout_tests;
pub(crate) mod mcp;
pub(crate) mod mcp_binding;
pub(crate) mod mode;
mod model;
pub(crate) mod observations;
pub(crate) mod operator;
pub(crate) mod pack_updates;
mod packs;
mod page;
pub(crate) mod path_access;
pub(crate) mod preparation_tasks;
pub(crate) mod progress;
mod project;
pub(crate) mod proposal_lifecycle;
mod publication;
pub(crate) mod read_approval;
mod registries;
pub(in crate::review) mod registry_trust;
pub(crate) mod reports;
pub(crate) mod run_approval;
pub(crate) mod runtime;
pub(crate) mod sdk_read;
pub(crate) mod session_grants;
pub(crate) mod session_modes;
mod settings;
pub(crate) mod setup;
mod storage;
#[cfg(debug_assertions)]
pub(crate) mod test_init;
#[cfg(test)]
mod tests;
pub(crate) mod web_reviews;

use crate::{configuration, policy};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(crate) use cli::context as cli_context;
pub(crate) use model::{Context, EventInput, McpWorkerIssue};
use serde_json::{Value, json};
pub(crate) use settings::approvals as configured_approvals;
#[cfg(test)]
pub(crate) use settings::claude_auto_mode_review_fixture;
pub(crate) use settings::configured_reviewer;
use std::{collections::BTreeMap, path::Path};
use storage::Store;
#[cfg(all(test, unix))]
pub(crate) use tests::enrolled as enrolled_fixture;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{0}")]
    Update(String),
    #[error("cancelled; no change confirmed")]
    Cancelled,
    #[error("review storage I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Policy(#[from] policy::Error),
    #[error("dependency resolution refused: {0}")]
    Dependency(#[from] canonic_registry_kit::resolution::Error),
    #[error("pack {pack} is required by {dependents:?}")]
    RequiredPack {
        pack: String,
        dependents: Vec<String>,
    },
    /// An HTTPS registry could not be reached or answered unusably. The same
    /// request can succeed later.
    #[error("{0}")]
    RegistryRead(String),
    #[error("no release of {0} supports this Shield version")]
    UnsupportedReleases(String),
    #[error("invalid review input or state: {0}")]
    Invalid(&'static str),
    #[error(
        "rule {rule} is not present in the {layer} layer{location}; list current rules and select their layer"
    )]
    RuleLayer {
        rule: String,
        layer: &'static str,
        location: String,
    },
    /// A newer proposal from the same interaction replaced this one; earlier
    /// releases did not record which.
    #[error("{}", superseded_text(.by.as_deref()))]
    Superseded { by: Option<String> },
    #[error(
        "command check {index} expected {expected:?}, but the proposed policy returns {actual:?}. {evidence} Revise the rule or its stated scope before asking for approval"
    )]
    CommandCoverage {
        index: usize,
        expected: policy::Decision,
        actual: policy::Decision,
        evidence: String,
    },
    #[error("{0}")]
    HookOwnership(&'static str),
    #[error("MCP alias '{alias}' conflicts with an existing entry in {path}{}{}",
        mcp_binding::differing(.fields), mcp_binding::declared_in(.declared.as_deref()))]
    McpAliasConflict {
        alias: String,
        path: &'static str,
        /// Setting names only; their values can be private.
        fields: Vec<&'static str>,
        /// The policy file that declares Shield's connection for the alias.
        declared: Option<String>,
    },
    #[error("MCP alias '{alias}' {problem}")]
    McpBinding {
        alias: String,
        problem: mcp_binding::Problem,
    },
    /// The operating system refused one of an agent's MCP configuration files.
    #[error("cannot read MCP configuration {}: {source}", path.display())]
    McpConfiguration {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    #[error(
        "policy artifact {pack}@{version} from {source_identity} is known revoked; remove or update the affected pack"
    )]
    RegistryRevoked {
        source_identity: String,
        pack: String,
        version: String,
        digest: String,
    },
    #[error(
        "unsupported Shield checkpoint at \"{}\": observed schema {observed}; supported schemas 1 and 2 with retained historical codecs. Original bytes are unchanged. Use a Shield version that supports this format; do not delete or re-enroll the project",
        path.display()
    )]
    StateFormat {
        path: std::path::PathBuf,
        observed: String,
    },
    #[error("corrupt review state at \"{}\"; preserve it for recovery", path.display())]
    StateCorrupt { path: std::path::PathBuf },
    /// A reference names several packs; `alternatives` holds at most
    /// [`MAX_ALTERNATIVES`] of the `total` references that name exactly one.
    #[error("{reason}; use one of {}", alternatives_text(.alternatives, *.total))]
    Ambiguous {
        reason: &'static str,
        alternatives: Vec<String>,
        total: usize,
    },
    /// One request of an in-session approval group cannot be approved, so
    /// none is. `request` is a Shield-issued ID or the position of an unknown
    /// one; `recovery` is the next step for that reason.
    #[error(
        "request {request} cannot be approved together with the others: {reason}. Nothing was approved. {recovery}"
    )]
    Grouped {
        request: String,
        reason: &'static str,
        recovery: &'static str,
    },
    /// A validated group's form exceeds the display bound. The suggested
    /// prefix fits; the remaining IDs still need their own review.
    #[error(
        "these requests are too long to show together. Nothing was approved. Call request_approve with {{\"request_ids\":{retry:?}}}; remaining request_ids: {remaining:?}. Approve only requests still needed; every call requires confirmation"
    )]
    ApprovalFormTooLong {
        retry: Vec<String>,
        remaining: Vec<String>,
    },
    #[error("review state is locked; retry after the owning writer finishes")]
    Locked,
    #[error("review object was not found")]
    Missing,
    /// The caller selected a project folder that isn't there. The path is as
    /// the caller gave it.
    #[error("project folder \"{}\" does not exist", path.display())]
    ProjectMissing { path: std::path::PathBuf },
    /// The connection's agent made the request, but the project records no
    /// integration for that agent, so this connection cannot ask the person.
    #[error("this agent is not connected to Shield in this project")]
    AgentNotConnected,
    #[error("proposal requires operator approval")]
    ApprovalRequired,
    /// Session modes have no effect while the project's enforcement is
    /// disabled, so no launch token is issued for one.
    #[error(
        "Shield enforcement is disabled in this project, so session modes have no effect; run shield enable first"
    )]
    EnforcementDisabled,
    #[error("this site's save review was already offered in this session; do not repeat it")]
    WebReviewOffered,
    #[error("policy or review state changed; reload and evaluate the request again")]
    StaleSnapshot,
    /// The saved plan itself cannot be reviewed against the current project.
    #[error("the interrupted setup no longer matches this project")]
    StaleSetup,
    /// The folder's review state was recreated after this context was opened.
    #[error("this project's Shield state was recreated; reconnect Shield")]
    StateRecreated,
    #[error("diagnostic candidate is unavailable in this connection")]
    CandidateUnavailable,
    #[error("invalid_cursor: restart without a cursor")]
    InvalidCursor,
    #[error("item exceeds the transport limit; read it alone with {0}")]
    PageItemTooLarge(String),
    #[error("connection capacity reached; reconnect to continue")]
    Overloaded,
    #[error("compiled policy folder unusable; run shield doctor to find the cause")]
    CacheUnavailable,
    /// The project's policy files cannot be read, parsed or resolved, so there
    /// is no policy to apply. The message names the problem.
    #[error("the policy files in .shield/ are invalid: {0}")]
    PolicyFiles(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// An invalid policy load with unresolved markers in named policy files.
    #[error("{0}: Unresolved Git conflict markers. Resolve the conflict and retry.")]
    PolicyFileConflict(String),
    /// An invalid policy load located in a named file and layer, with the
    /// rule or pack identity when known. Paths stay inside the project.
    #[error("{file} ({layer} layer){}{}: {source}", pack.as_ref().map_or_default(|id| format!(", pack {id}")), rule.as_ref().map_or_default(|id| format!(", rule {id}")))]
    PolicyRule {
        file: String,
        layer: &'static str,
        rule: Option<String>,
        pack: Option<String>,
        source: Box<policy::Error>,
    },
    /// Live review capacity is full. The counts say how many objects wait for
    /// the operator and which bound was reached.
    #[error(
        "{} capacity reached: {pending} pending, {retained} retained, limit {limit}; {}",
        kind.noun(),
        kind.recovery()
    )]
    Capacity {
        kind: CapacityKind,
        pending: usize,
        retained: usize,
        limit: usize,
    },
}

/// The review store whose capacity was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CapacityKind {
    /// Pending policy proposals.
    Proposals,
    /// Policy proposals retained in every status. Terminal proposals are not
    /// reclaimed, so review does not free this bound.
    RetainedProposals,
    /// Text-read action requests of one consumer kind.
    ReadRequests,
    /// Checked-run action requests of one consumer kind.
    RunRequests,
}

impl CapacityKind {
    pub(crate) fn noun(self) -> &'static str {
        match self {
            Self::Proposals | Self::RetainedProposals => "policy proposal",
            Self::ReadRequests => "read request",
            Self::RunRequests => "run request",
        }
    }
    /// What the operator does to free capacity.
    pub(crate) fn recovery(self) -> &'static str {
        match self {
            Self::Proposals => {
                "finish or withdraw your live review in this session, or wait for other live interactions to finish or expire"
            }
            Self::RetainedProposals => {
                "the retained outcome recovery window is full; retry after older closed outcomes leave their 24-hour recovery window"
            }
            Self::ReadRequests | Self::RunRequests => {
                "review pending requests with shield request list or deny them with shield request deny, then retry"
            }
        }
    }
    /// The operator command that frees capacity, or `None` when no command can.
    pub(crate) fn operator_route(self) -> Option<&'static str> {
        match self {
            Self::Proposals | Self::RetainedProposals => None,
            Self::ReadRequests | Self::RunRequests => Some("shield request list"),
        }
    }
}

impl Error {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::RegistryRevoked { .. } => "revoked-policy",
            Self::Update(_) => "update_failed",
            Self::Io(_) | Self::RegistryRead(_) => "io",
            Self::Policy(policy::Error::Interrupted) => "interrupted",
            Self::Policy(policy::Error::Limit)
            | Self::Dependency(canonic_registry_kit::resolution::Error::Limit) => "resource-limit",
            Self::Dependency(_)
            | Self::Policy(_)
            | Self::Invalid(_)
            | Self::RuleLayer { .. }
            | Self::Superseded { .. }
            | Self::CommandCoverage { .. }
            | Self::HookOwnership(_)
            | Self::McpAliasConflict { .. }
            | Self::McpBinding { .. }
            | Self::McpConfiguration { .. }
            | Self::StateFormat { .. }
            | Self::StateCorrupt { .. }
            | Self::Ambiguous { .. }
            | Self::Grouped { .. }
            | Self::ApprovalFormTooLong { .. }
            | Self::UnsupportedReleases(_)
            | Self::RequiredPack { .. } => "invalid-review",
            Self::Locked => "review-locked",
            Self::Missing => "not-found",
            Self::ProjectMissing { .. } => "project-not-found",
            Self::AgentNotConnected => "agent-not-connected",
            Self::ApprovalRequired => "approval-required",
            Self::EnforcementDisabled => "enforcement-disabled",
            Self::WebReviewOffered => "web-review-offered",
            Self::StaleSnapshot | Self::StaleSetup => "stale-snapshot",
            Self::StateRecreated => "state-recreated",
            Self::CandidateUnavailable => "candidate_unavailable",
            Self::InvalidCursor => "invalid_cursor",
            Self::PageItemTooLarge(_) => "item_too_large",
            Self::Overloaded => "overloaded",
            Self::CacheUnavailable => "cache-unavailable",
            Self::PolicyFiles(_) | Self::PolicyFileConflict(_) | Self::PolicyRule { .. } => {
                "policy-files-invalid"
            }
            Self::Capacity { .. } => "capacity-reached",
        }
    }
}

impl Error {
    /// The pack engine mismatch behind a policy files load refusal, when
    /// that is its cause: the files are valid for another Shield version. A
    /// registry artifact's mismatch is not wrapped and is not matched here.
    pub(crate) fn engine_mismatch(&self) -> Option<EngineMismatch<'_>> {
        match self {
            Self::PolicyFiles(cause) => cause.downcast_ref::<Self>()?.engine_mismatch_in_files(),
            _ => None,
        }
    }

    /// A refusal of project state saved before pack format 2: an old pack,
    /// lock or pack selection, which only re-adding the packs recovers.
    pub(crate) fn pack_format(&self) -> Option<&policy::Error> {
        let error = match self {
            Self::PolicyFiles(cause) => cause.downcast_ref::<Self>()?,
            other => other,
        };
        match error {
            Self::Policy(
                error @ (policy::Error::Format { .. }
                | policy::Error::Contract(crate::configuration::PROFILE_SELECTIONS)),
            ) => Some(error),
            _ => None,
        }
    }

    /// The engine mismatch of an error from loading the project's policy
    /// files, for callers that load only those files.
    pub(crate) fn engine_mismatch_in_files(&self) -> Option<EngineMismatch<'_>> {
        match self {
            Self::Policy(
                error @ policy::Error::Engine {
                    pack,
                    required,
                    running,
                    ..
                },
            ) => Some(EngineMismatch {
                error,
                pack,
                required,
                running,
            }),
            _ => None,
        }
    }
}

/// A pack whose `engines.shield` requirement excludes the running Shield.
pub(crate) struct EngineMismatch<'a> {
    /// Names the pack, its requirement and the running version.
    pub(crate) error: &'a policy::Error,
    pub(crate) pack: &'a str,
    pub(crate) required: &'a str,
    pub(crate) running: &'a str,
}

impl EngineMismatch<'_> {
    /// How to run a Shield the pack accepts, for every surface.
    pub(crate) fn recovery(&self) -> String {
        format!(
            "Restart or reconnect the Shield MCP server or the agent session so it runs the installed Shield, or install a Shield that satisfies {}",
            self.required
        )
    }
}

/// The most alternatives an ambiguity error lists.
pub(crate) const MAX_ALTERNATIVES: usize = 8;

impl Error {
    /// An ambiguity refusal listing the first [`MAX_ALTERNATIVES`] references.
    pub(crate) fn ambiguous(reason: &'static str, alternatives: Vec<String>) -> Self {
        let total = alternatives.len();
        Self::Ambiguous {
            reason,
            alternatives: alternatives.into_iter().take(MAX_ALTERNATIVES).collect(),
            total,
        }
    }
}

fn alternatives_text(alternatives: &[String], total: usize) -> String {
    let mut text = alternatives.join(", ");
    if total > alternatives.len() {
        use std::fmt::Write;
        let _ = write!(text, " and {} more", total - alternatives.len());
    }
    text
}

/// The superseded refusal and its next call: inspect the replacement, which
/// returns its `apply_arguments` while the caller's interaction owns it.
fn superseded_text(by: Option<&str>) -> String {
    match by {
        Some(id) => format!(
            "proposal {id} from this interaction replaced this one. Call policy_show with proposal_id {id} and apply its apply_arguments if it is still pending"
        ),
        None => "a newer proposal from this interaction replaced this one. Find it with policy_show and apply its apply_arguments if it is still pending".into(),
    }
}

pub(crate) type Checkpoint<'a> = &'a dyn Fn() -> Result<(), policy::Error>;

#[cfg(test)]
pub(crate) fn initialize(
    project: &Path,
    candidates: BTreeMap<String, Value>,
) -> Result<Value, Error> {
    let snapshots = snapshots(&candidates)?;
    let evaluator = configuration::Evaluator::new(snapshots)?;
    Store::initialize(project, candidates, evaluator.revision())
}

fn snapshots(
    candidates: &BTreeMap<String, Value>,
) -> Result<Vec<(policy::Scope, configuration::Snapshot)>, Error> {
    Ok(vec![(
        policy::Scope::Project,
        configuration::Bundle::snapshot_from_json(&project_bundle_bytes(candidates)?)?,
    )])
}

/// The identity of a captured candidate: the digest of its canonical JSON.
pub(crate) fn candidate_identity(candidate: &Value) -> String {
    let _trace = crate::diagnostics::trace::span("source.identity");
    crate::diagnostics::trace::count("source.identity_encodings", 1);
    crate::json::fingerprint(candidate).expect("candidate JSON serializes")
}

/// The identity of a set of captured candidates.
pub(crate) fn map_digest(candidates: &BTreeMap<String, Value>) -> String {
    crate::diagnostics::trace::count("source.map_identity_encodings", 1);
    crate::json::fingerprint(candidates).expect("candidate JSON serializes")
}

/// Compare captured sources and retain the next plan for publication. Prefix
/// changes use that plan and the already validated base.
pub(in crate::review) fn compare_prepared(
    root: &Path,
    state: &model::State,
    after: &BTreeMap<String, Value>,
    base: &configuration::Evaluator,
) -> Result<(Value, configuration::Evaluator), Error> {
    let before = &state.candidates;
    changes::historical::validate(&before["project"], &after["project"])?;
    let before = snapshots(before)?;
    let after = snapshots(after)?;
    let mut comparison = json!(configuration::compare_policy(&before, &after)?);
    let next_plan = configuration::Evaluator::new(after)?;
    changes::compare_prefixes(root, state, base, &next_plan, &mut comparison);
    Ok((comparison, next_plan))
}

/// Review lines for project files a change rewrites in full or whose comments
/// it drops, or None when every file keeps its formatting.
pub(crate) fn formatting_changes(before: &Value, after: &Value) -> Option<Value> {
    let local_rules = configuration::layers::merged(after)
        .ok()
        .and_then(|config| config["local_rules"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "rules.local.yml".into());
    let lines: Vec<String> = [
        ("config.yml", "config"),
        ("config.local.yml", "local_config"),
        ("rules.yml", "rules"),
        (local_rules.as_str(), "local_rules"),
    ]
    .into_iter()
    .filter_map(|(name, field)| {
        crate::policy_files::notice(name, before[field].as_str(), after[field].as_str())
    })
    .collect();
    (!lines.is_empty()).then(|| json!(lines))
}

fn project_bundle_bytes(candidates: &BTreeMap<String, Value>) -> Result<Vec<u8>, Error> {
    let candidate = candidates
        .get("project")
        .filter(|_| candidates.len() == 1)
        .ok_or(Error::Invalid("project candidate is required"))?;
    serde_json::to_vec(candidate).map_err(|_| Error::Invalid("candidate encoding"))
}

/// Remove a batch of this user's records earlier releases kept and this one
/// never reads. The CLI and MCP server call it; hooks never do.
pub(crate) fn retire_user_records() {
    storage::retired::retire_user_records();
}

fn open_checkpoint(store: &Store) -> Result<(Context, model::State), Error> {
    let state = store.read_checkpoint()?;
    let context = Context::new(state.project_id.clone(), state.project_root.clone(), "cli");
    Ok((context, state))
}

/// Current checkout identity for recovery and exact approval bookkeeping.
pub(crate) fn open_authorization(project: &Path) -> Result<Context, Error> {
    open_checkpoint(&Store::open(project)?).map(|(context, _)| context)
}

pub(crate) fn open(project: &Path) -> Result<Context, Error> {
    let (context, state) = open_checkpoint(&Store::open(project)?)?;
    integrations::rebind_launchers(&context, &state);
    Ok(context)
}

/// The canonical path of a project folder the caller selected. A folder that
/// isn't there is the caller's selector to correct, so its error names it.
pub(crate) fn selected_folder(path: &Path) -> Result<std::path::PathBuf, Error> {
    path.canonicalize().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Error::ProjectMissing {
            path: path.to_owned(),
        },
        _ => Error::Io(error),
    })
}

pub(crate) fn open_diagnostics(project: &Path) -> Result<Context, Error> {
    let store = Store::inspect(project)?;
    let (state, _) = store.read_diagnostic_checkpoint()?;
    Ok(Context::new(
        state.project_id,
        store.root().to_owned(),
        "cli",
    ))
}

/// A connection needs a current checkout epoch before it can own operations.
/// Supported historical formats otherwise stay inspectable until actual use.
pub(crate) fn open_connection(project: &Path) -> Result<Context, Error> {
    let store = Store::open(project)?;
    let (state, pending) = store.read_diagnostic_checkpoint()?;
    if state.project_root != store.root() {
        return open(project);
    }
    let context = Context::new(state.project_id.clone(), state.project_root.clone(), "cli");
    // Fresh runtime state already names this folder, but has no registration
    // yet. Complete the same launcher maintenance as a hook before the MCP
    // connection freezes its adapter. Historical state stays diagnostic until use.
    if !pending {
        integrations::rebind_connection(&context, &state);
    }
    Ok(context)
}

/// A proposal's recorded status, closing reason, receipt and origin, read from
/// review state as diagnostics read it.
#[cfg(test)]
pub(crate) fn proposal_outcome(project: &Path, id: &str) -> Value {
    let (state, _) = Store::inspect(project)
        .and_then(|store| store.read_diagnostic_checkpoint())
        .expect("review state");
    let row = state
        .proposals
        .iter()
        .find(|row| row.id == id)
        .expect("proposal");
    json!({"proposal_id":row.id,"status":row.status,"closed_reason":row.closed_reason,
        "receipt":row.receipt,"operator":row.operator,"provenance":row.provenance})
}

#[cfg(test)]
pub(crate) fn update_operator_fixture(
    context: &Context,
    update: impl FnOnce(&mut Value),
) -> Result<Value, Error> {
    Store::open(Path::new(&context.project_root))?.update(context, &|| Ok(()), |state| {
        update(&mut state.operator);
        Ok(json!({}))
    })
}

/// Derive caller context and, while enforcement is disabled, the protection
/// floor from one validated checkpoint. Later authority handoff still
/// performs its locked freshness check.
pub(crate) fn open_native(
    project: &Path,
    maintain_launchers: bool,
) -> Result<(Context, Option<mode::Disabled>), Error> {
    let store = if maintain_launchers {
        Store::open(project)?
    } else {
        Store::open_observations(project)?
    };
    let (context, state) = open_checkpoint(&store)?;
    drop(store);
    if maintain_launchers {
        integrations::rebind_launchers(&context, &state);
    }
    Ok((context, mode::disabled(&state)))
}

/// The history reader's event view: verified records with reader-derived
/// completion links, duplicate deliveries dropped and retention applied.
/// `shield history list` joins this same view into request entries.
pub(crate) fn history_events(project: &Path) -> Result<Value, Error> {
    let context = open(project)?;
    let state = Store::open(project)?.read_history()?;
    state.check(&context)?;
    Ok(
        json!({"schema_version":1,"available":state.history_available,"evicted":state.history_evicted,"events":state.events}),
    )
}

/// Where compiled plans of the policy files are cached in tests.
#[cfg(test)]
pub(crate) fn plan_cache_directory() -> std::path::PathBuf {
    files::plans(&cache::default_directory().expect("test cache directory"))
}

/// Inspect the shared authoring document's policy contract without compiling it.
pub(crate) fn uses_explicit_policy(project: &Path) -> bool {
    configuration_version(project) == Some(2)
}

pub(crate) fn configuration_version(project: &Path) -> Option<u64> {
    let config = crate::layout::config_file(project);
    crate::application::read(&config)
        .ok()
        .and_then(|source| crate::policy::parse::<serde_json::Value>(&source).ok())
        .and_then(|document| document["schema_version"].as_u64())
}

/// The cache folder the policy loader reads this project's plans from, which
/// native path guards protect.
pub(crate) fn compiled_cache_root(project: &Path) -> Result<Option<std::path::PathBuf>, Error> {
    let state = Store::open(project)?.read_checkpoint()?;
    files::cache_for(&state.operator).map(Some)
}

#[cfg(test)]
pub(crate) fn inspect(context: &Context) -> Result<Value, Error> {
    let (state, evaluator) =
        Store::open(Path::new(&context.project_root))?.read_current_evaluated()?;
    state.check(context)?;
    inspect_prepared(&state, &evaluator)
}

pub(in crate::review) fn inspect_prepared(
    state: &model::State,
    evaluator: &configuration::Evaluator,
) -> Result<Value, Error> {
    if evaluator.revision() != state.policy_revision {
        return Err(Error::StaleSnapshot);
    }
    let effective = evaluator.effective();
    // The caller bound the displayed source fields to the matching canonical
    // lock/revision; omitted source fields need not have been hydrated.
    // Rendering records never reconstructs a Snapshot or prepares matchers.
    let candidate = state
        .candidates
        .get("project")
        .filter(|_| state.candidates.len() == 1)
        .ok_or(Error::Invalid("project candidate is required"))?;
    let rules = match candidate["rules"].as_str() {
        Some(source) => policy::inspect_retained_custom(source)?,
        None => {
            json!({"schema_version":1,"rules":[],"kind":"custom","capabilities":["structured-rules-v1"]})
        }
    };
    let mut value = json!({"schema_version":1,"mode":"local-review","integration_state":"not-checked","project_id":state.project_id,
        "project_root":state.project_root,"policy_revision":state.policy_revision,"effective":effective,"project_rules":rules});
    let redacted = model::redact(&mut value);
    value["redacted"] = json!(redacted);
    Ok(value)
}

#[cfg(test)]
pub(crate) fn proposals(context: &Context, id: Option<&str>) -> Result<Value, Error> {
    let store = Store::open(Path::new(&context.project_root))?;
    let mut state = store.read_checkpoint()?;
    state.check(context)?;
    if let Some(id) = id {
        let proposal = state
            .proposals
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(Error::Missing)?;
        // The checkpoint keeps candidates as retained-source references. The
        // approval arguments bind and describe the captured candidate itself,
        // exactly as the proposal reply and apply do.
        store.hydrate_proposal(proposal)?;
        let mut result = proposal.public();
        result["authorization_events"] = json!(
            state
                .authorization_events
                .iter()
                .filter(|event| event["links"]["proposal_id"] == id)
                .collect::<Vec<_>>()
        );
        return Ok(result);
    }
    Ok(
        json!({"schema_version":1,"project_id":state.project_id,"proposals":state.proposals.iter().map(model::Proposal::summary).collect::<Vec<_>>()}),
    )
}

pub(crate) fn transition(
    context: &Context,
    id: &str,
    action: &str,
    checkpoint: Checkpoint<'_>,
) -> Result<Value, Error> {
    let store = Store::open(Path::new(&context.project_root))?;
    match action {
        "reject" => {
            return admin::policy::Reject::new(context, id, None)?.commit(context, checkpoint);
        }
        "withdraw" => {}
        _ => return Err(Error::Invalid("invalid proposal transition")),
    }
    store.update_checkpoint(context, checkpoint, |state| {
        let index = state.proposals.iter().position(|p| p.id == id).ok_or(Error::Missing)?;
        if context.surface == "mcp" {
            let proposal = &state.proposals[index];
            if !proposal_lifecycle::owns(proposal, context) { return Err(Error::ApprovalRequired); }
            // Closed in any way after the caller's read (superseded, rejected,
            // applied): return that outcome, the same shape as an unlocked
            // read, and say nothing changed now.
            if proposal.status != "pending" { let mut outcome = proposal.summary(); outcome["already_closed"] = json!(true); return Ok(outcome); }
        }
        store.hydrate_proposal(&mut state.proposals[index])?;
        let proposal = &state.proposals[index];
        if proposal.status != "pending" { return Err(Error::Invalid("proposal is terminal or stale")); }
        if proposal.policy_revision != state.policy_revision {
            proposal_lifecycle::close(&mut state.proposals[index], "stale", "base_changed");
            let event = state.event("proposal_stale", context, json!({"proposal_id":id}), json!({}), json!({"policy_revision":state.policy_revision}));
            state.record(event);
            return Ok(json!({"schema_version":1,"error":{"code":"stale-proposal"},"proposal":state.proposals[index].public()}));
        }
        proposal_lifecycle::close(&mut state.proposals[index], "withdrawn", "withdrawn");
        state.proposals[index].operator = None;
        let mut event = state.event("proposal_withdrawn", context, json!({"proposal_id":id}), json!({"operator_reason":null}),
            json!({"policy_revision":state.policy_revision}));
        event["operator"] = Value::Null;
        state.record(event);
        Ok(state.proposals[index].public())
    })
}

pub(crate) fn history_settings(
    context: &Context,
    enabled: Option<bool>,
    limit: Option<usize>,
    purge: bool,
    checkpoint: Checkpoint<'_>,
) -> Result<Value, Error> {
    admin::policy::History::new(context, enabled, limit, purge)?.commit(context, checkpoint)
}
