//! Automatic publication for a newly managed checkout. The project review
//! authorizes only the native entries it approved, with fresh local ownership.

use super::{Environment, Error, Result, state, unresolved};
use crate::integrations::{
    agent_config::{
        discovery,
        layout::{self, Root, Scope},
        managed_catalog::Route,
        resolve,
        sources::{self, SeedError, Snapshot},
    },
    mcp_project,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

#[cfg(target_os = "macos")]
pub(crate) use super::claude_approvals::{
    UserConfigDir as ClaudeUserConfigDir, user_config_dir as claude_user_config_dir,
};

/// Creations of different workspaces run concurrently in one manager. Queue
/// their publications so they never refuse each other's nonblocking project
/// locks; another process holding them still makes this publication fail.
static PUBLICATION: Mutex<()> = Mutex::new(());

/// Agent setup status for a managed checkout, independent of checkout readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Configured,
    ConfigurationInvalid,
    ProjectReviewRequired,
    CheckoutReviewRequired,
    PublicationFailed,
}

impl Outcome {
    /// What setup must still settle for the checkout, and why; `None` once
    /// configured.
    pub(crate) fn message(self) -> Option<&'static str> {
        match self {
            Self::Configured => None,
            Self::ConfigurationInvalid => Some("Agent configuration is invalid"),
            Self::ProjectReviewRequired => Some(
                "Review agent configuration for this checkout: the project's setup hasn't approved it for new workspaces, it changed since, or an approved tool grant is paused",
            ),
            Self::CheckoutReviewRequired => Some(
                "Review the remaining agent configuration for this checkout. Agents can start with the integrations already available.",
            ),
            Self::PublicationFailed => Some("Inspect and finish agent setup for this checkout"),
        }
    }
}

/// Setup's decision at checkout creation: the outcome and, when Hub withheld
/// publication, why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Setup {
    pub(crate) outcome: Outcome,
    pub(crate) reason: Option<Reason>,
}

impl From<Reason> for Setup {
    fn from(reason: Reason) -> Self {
        Self {
            outcome: reason.outcome(),
            reason: Some(reason),
        }
    }
}

impl From<Outcome> for Setup {
    fn from(outcome: Outcome) -> Self {
        Self {
            outcome,
            reason: None,
        }
    }
}

/// The folder whose setup sources failed validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceScope {
    Project,
    Checkout,
}

/// Why setup withheld a new checkout's publication. It names integrations,
/// agents, tools, approval modes and source or destination paths, never native
/// values, connection details or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Reason {
    /// Setup's source diagnostic, safe to retain with the creation record.
    InvalidSource {
        scope: SourceScope,
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        message: String,
    },
    /// The project root has no setup, or its setup hasn't approved new
    /// workspaces.
    ProjectNotApproved,
    /// The project's setup changed, or has unfinished publication, while the
    /// checkout was being set up.
    ProjectChanged,
    /// The project paused an approved tool grant.
    GrantPaused,
    /// The checkout folder isn't a root Hub configures.
    NotProjectRoot,
    /// The checkout has its own recorded setup choices, and publishing would
    /// change them.
    CheckoutChoices,
    /// Publishing would change native entries Hub doesn't own there.
    OwnershipConflict,
    /// Hooks Hub published there were removed.
    OwnedHooksRemoved,
    /// An agent can't express the checkout's configuration.
    CapabilityUnavailable,
    /// The checkout's setup selects nothing to publish.
    SelectionEmpty,
    /// Native hooks need reconciling before publication.
    UnreconciledHooks { count: usize },
    /// The checkout would set up other agents than the project approved.
    AgentsDiffer {
        approved: Vec<String>,
        proposed: Vec<String>,
    },
    /// An entry differs from the one the project approved. Modes are set for
    /// tool permissions: `ask`, `allow` or `deny`, absent when that side has
    /// no such entry.
    EntryDiffers {
        integration: String,
        agents: Vec<String>,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approved_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposed_mode: Option<String>,
    },
    /// The checkout's configuration differs from what the project approved.
    ConfigurationDiffers,
    /// Publishing would replace a value in an existing native file.
    ReplacesFile { path: String },
}

impl Reason {
    /// Whose review settles it: the project's, or the checkout's.
    fn outcome(&self) -> Outcome {
        match self {
            Self::InvalidSource { .. } => Outcome::ConfigurationInvalid,
            Self::ProjectNotApproved | Self::ProjectChanged | Self::GrantPaused => {
                Outcome::ProjectReviewRequired
            }
            _ => Outcome::CheckoutReviewRequired,
        }
    }

    /// One line for people, naming what differs and where.
    pub(crate) fn message(&self) -> String {
        let list = |items: &[String]| {
            if items.is_empty() {
                "none".to_owned()
            } else {
                items.join(", ")
            }
        };
        match self {
            Self::InvalidSource { message, .. } => message.clone(),
            Self::ProjectNotApproved => {
                "the project's setup hasn't approved agent configuration for new workspaces".into()
            }
            Self::ProjectChanged => {
                "the project's agent configuration changed while this checkout was set up, or its last publication didn't finish".into()
            }
            Self::GrantPaused => "the project paused an approved tool grant".into(),
            Self::NotProjectRoot => "the checkout isn't a folder Hub configures".into(),
            Self::CheckoutChoices => {
                "the checkout has its own setup choices, which publishing would change".into()
            }
            Self::OwnershipConflict => {
                "publishing would change native agent entries Hub doesn't own".into()
            }
            Self::OwnedHooksRemoved => "hooks Hub published in the checkout were removed".into(),
            Self::CapabilityUnavailable => {
                "an agent can't express the checkout's configuration".into()
            }
            Self::SelectionEmpty => "the checkout's setup selects nothing to publish".into(),
            Self::UnreconciledHooks { count } => {
                let entries = if *count == 1 { "entry needs" } else { "entries need" };
                format!("{count} native hook {entries} reconciling")
            }
            Self::AgentsDiffer { approved, proposed } => format!(
                "the project approved agents {}, the checkout selects {}",
                list(approved),
                list(proposed)
            ),
            Self::EntryDiffers {
                integration,
                agents,
                path,
                tool,
                approved_mode,
                proposed_mode,
            } => {
                let agents = list(agents);
                let subject = match tool {
                    Some(tool) => format!("tool {tool} of {integration} for {agents}"),
                    None => format!("{integration} for {agents}"),
                };
                let change = match (approved_mode, proposed_mode) {
                    (Some(approved), Some(proposed)) => format!(
                        "the project approved {approved}, this checkout would set {proposed}"
                    ),
                    (Some(approved), None) => {
                        format!("the project approved {approved}, this checkout would leave it out")
                    }
                    (None, Some(proposed)) => {
                        format!(
                            "this checkout would add {proposed}, which the project didn't approve"
                        )
                    }
                    (None, None) => "the entry differs from what the project approved".into(),
                };
                format!("{subject}: {change} ({path})")
            }
            Self::ConfigurationDiffers => {
                "the checkout's configuration differs from what the project approved".into()
            }
            Self::ReplacesFile { path } => {
                format!("publishing would replace an existing value in {path}")
            }
        }
    }
}

/// Only the setup loader's semantic source error belongs in saved history.
fn source_failure(error: Error, scope: SourceScope) -> Result<Option<Setup>> {
    let Error::Invalid { file, .. } = &error else {
        return Err(error);
    };
    // Some diagnostics name a skill or the whole source set. Only paths in
    // an automatically discovered source tree belong in the repair action.
    let path = Path::new(file);
    let names_path = path.starts_with(layout::SOURCE)
        || path.starts_with(layout::GROUPED_SOURCE)
        || Path::new(layout::GROUPED_SOURCE).parent() == Some(path);
    Ok(Some(
        Reason::InvalidSource {
            scope,
            code: error.code().into(),
            path: names_path.then(|| file.clone()),
            message: error.to_string(),
        }
        .into(),
    ))
}

/// The `setup` action, as an MCP call and a CLI command, for the folder `path`.
pub(crate) fn setup_action(path: &Path) -> serde_json::Value {
    let quoted = crate::interface::output::shell_quote(&path.to_string_lossy());
    serde_json::json!({"tool":"setup", "arguments":{"project":path},
        "command":format!("hub --project {quoted} setup")})
}

/// How much of what the project approved for new workspaces a checkout gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Coverage<'a> {
    /// Everything, in a checkout Hub created.
    Full,
    /// Shield's integration alone, in a worktree its user attached.
    Shield,
    /// Restore checkout publication or add one newly project-approved agent
    /// without changing existing checkout choices.
    Agent(&'a str),
}

pub(crate) fn configure(project: &Path, checkout: &Path) -> Option<Setup> {
    configure_with(project, checkout, Coverage::Full, Environment::native)
}

/// Ensures `checkout` has the project-approved publication for `kind`:
/// restores lost files or, when `checkout` already has non-empty receipts that
/// predate `kind` in the project's approval, safely adds `kind` alone without
/// modifying other agents or overwriting existing files.
pub(crate) fn configure_for_agent(project: &Path, checkout: &Path, kind: &str) -> Option<Setup> {
    configure_with(
        project,
        checkout,
        Coverage::Agent(kind),
        Environment::native,
    )
}

/// Publishes the project's approved Shield integration, and nothing else, in
/// `checkout`, a worktree its user attached. One with its own recorded setup,
/// or where publishing would change an existing agent file, gets none. Returns
/// whether Shield's own setup can follow: the integration is in place, or the
/// project publishes no agent configuration through Hub.
pub(crate) fn configure_shield(project: &Path, checkout: &Path) -> bool {
    configure_with(project, checkout, Coverage::Shield, Environment::native)
        .is_none_or(|setup| setup.outcome == Outcome::Configured)
}

/// Seed the private sources before checkout hooks. A source refusal withholds
/// agent setup. A failed copy is reported independently of checkout readiness.
pub(crate) fn seed(project: &Path, checkout: &Path) -> Result<Option<Setup>> {
    // A first setup can precede the commit of its starter marker. Recreate
    // only the built-in default, never copy project policy from another tree.
    if discovery::classify(checkout)? == discovery::State::Absent
        && let Some(root) = discovery::classify(project)?.project_root(project)
        && root.source == Path::new(layout::SOURCE)
        && !crate::integrations::shield::configured(project)
        && !crate::integrations::shield::configured(checkout)
    {
        let source = Snapshot::capture(&root)?;
        if !source.agents.is_empty()
            && !source.local_layer
            && source.definitions.is_empty()
            && source.skills.is_empty()
            && state::receipts(&root)?.1.approves_workspaces()?
            && unresolved(&root).is_ok()
        {
            let starter = crate::integrations::agent_config::init::plan(
                checkout,
                Scope::Project,
                &root.source,
            )?;
            if source.config.bytes == starter.config().as_bytes() {
                starter.apply()?;
            }
        }
    }
    match sources::seed_checkout(project, checkout) {
        Ok(_) => Ok(None),
        Err(error) => seed_failure(error),
    }
}

fn seed_failure(error: SeedError) -> Result<Option<Setup>> {
    match error {
        SeedError::ProjectSource(error) => source_failure(error, SourceScope::Project),
        SeedError::CheckoutSource(error) => source_failure(error, SourceScope::Checkout),
        SeedError::Copy(error) => Err(error),
    }
}

/// [`configure`] with the agents' homes and lock folder `environment` names.
pub(super) fn configure_with(
    project: &Path,
    checkout: &Path,
    coverage: Coverage<'_>,
    environment: impl FnOnce() -> Result<Environment>,
) -> Option<Setup> {
    publish(project, checkout, coverage, environment)
        .unwrap_or(Some(Outcome::PublicationFailed.into()))
}

/// What setup can repair when an agent of `kind` starts in `checkout`, from
/// the current publication rather than the outcome recorded at creation.
/// `None` when the checkout's publication for `kind` is in place, or when Hub
/// publishes nothing for `kind` there: the project or the checkout has no
/// agent configuration, or the setup selection leaves `kind` out. The
/// checkout's own recorded selection decides when it has one, else the
/// project's.
pub(crate) fn readiness(project: &Path, checkout: &Path, kind: &str) -> Option<Outcome> {
    ready(project, checkout, kind).unwrap_or(Some(Outcome::PublicationFailed))
}

/// Whether the checkout has a saved selection for directory grants.
pub(crate) fn published(checkout: &Path) -> bool {
    discovery::classify(checkout)
        .ok()
        .and_then(|classified| classified.project_root(checkout))
        .and_then(|root| state::receipts(&root).ok())
        .is_some_and(|(bytes, receipts)| bytes.is_some() && !receipts.agents.is_empty())
}

fn ready(project: &Path, checkout: &Path, kind: &str) -> Result<Option<Outcome>> {
    let Some(project) = discovery::classify(project)?.project_root(project) else {
        return Ok(None);
    };
    let Some(checkout) = discovery::classify(checkout)?.project_root(checkout) else {
        return Ok(None);
    };
    let selects = |receipts: &state::Receipts| receipts.agents.iter().any(|agent| agent == kind);
    let (bytes, receipts) = state::receipts(&checkout)?;
    if bytes.is_some() {
        if selects(&receipts) {
            return Ok(super::incomplete(&checkout, &receipts, kind)?
                .then_some(Outcome::PublicationFailed));
        }
        // Preserve an explicit empty opt-out. Otherwise, when the project has
        // since approved `kind` for workspaces, launch can safely add it.
        if receipts.agents.is_empty() {
            return Ok(None);
        }
        let (project_bytes, approved) = state::receipts(&project)?;
        return Ok((project_bytes.is_some()
            && selects(&approved)
            && approved.approves_workspaces()?)
        .then_some(Outcome::CheckoutReviewRequired));
    }
    let (bytes, approved) = state::receipts(&project)?;
    if bytes.is_none() {
        return Ok(Some(Outcome::ProjectReviewRequired));
    }
    if !selects(&approved) {
        return Ok(None);
    }
    Ok(Some(if approved.approves_workspaces()? {
        Outcome::CheckoutReviewRequired
    } else {
        Outcome::ProjectReviewRequired
    }))
}

/// Observe the checkout's own publication independently of project approval
/// for future workspaces. Missing evidence leaves the recorded review in place.
pub(crate) fn observe(checkout: &Path, recorded: Option<Outcome>) -> Option<Outcome> {
    observe_publication(checkout, recorded).unwrap_or(Some(Outcome::PublicationFailed))
}

fn observe_publication(path: &Path, recorded: Option<Outcome>) -> Result<Option<Outcome>> {
    let checkout = Root::new(path.to_path_buf(), Scope::Project);
    let (bytes, receipts) = state::receipts(&checkout)?;
    unresolved(&checkout)?;
    if receipts.agents.is_empty() {
        return Ok(None);
    }
    if paused_grant(&checkout, &receipts) {
        // A pause the project passed down during creation still needs its
        // original review. A later checkout pause invalidates local evidence.
        return Ok((recorded != Some(Outcome::ProjectReviewRequired))
            .then_some(Outcome::PublicationFailed));
    }
    let mut texts = BTreeMap::new();
    for receipt in receipts.entries.values() {
        mcp_project::checked(path, Path::new(&receipt.destination))?;
        if super::drift(&checkout, receipt, &mut texts) != "in_sync" {
            return Ok(Some(Outcome::PublicationFailed));
        }
    }
    if recorded == Some(Outcome::Configured) {
        return Ok(recorded);
    }
    // A scoped setup can leave every recorded entry intact while other entries
    // still need publication. Check the full checkout plan before clearing review.
    let Some(root) = discovery::classify(path)?.project_root(path) else {
        return Ok(None);
    };
    let effective = resolve::resolve(Snapshot::capture(&root)?.with_hub())?;
    let candidate = super::plan(
        &effective,
        &super::Selection::default(),
        false,
        &Environment::native()?,
    )?;
    let complete = bytes == candidate.receipts_before
        && !candidate.changes()
        && candidate.unreconciled_hooks.is_empty();
    Ok(complete.then_some(Outcome::Configured))
}

fn publish(
    project: &Path,
    checkout: &Path,
    coverage: Coverage<'_>,
    environment: impl FnOnce() -> Result<Environment>,
) -> Result<Option<Setup>> {
    let withheld = |reason: Reason| Ok(Some(reason.into()));
    let project = match discovery::classify(project).map(|state| state.project_root(project)) {
        Ok(Some(project)) => project,
        Ok(None) => return Ok(None),
        Err(error) => return source_failure(error, SourceScope::Project),
    };
    // The project can have uncommitted or private sources absent from the
    // checkout. A receipt approves publication, but cannot validate those files.
    if let Err(error) = resolve_sources(&project, &[]) {
        return source_failure(error, SourceScope::Project);
    }
    let (bytes, approved) = state::receipts(&project)?;
    if bytes.is_none() {
        return withheld(Reason::ProjectNotApproved);
    }
    if approved.agents.is_empty() {
        return Ok(None);
    }
    if !approved.approves_workspaces()? {
        return withheld(Reason::ProjectNotApproved);
    }
    let checkout = match discovery::classify(checkout).map(|state| state.project_root(checkout)) {
        Ok(Some(checkout)) => checkout,
        Ok(None) => return withheld(Reason::NotProjectRoot),
        Err(error) => return source_failure(error, SourceScope::Checkout),
    };
    let mut add_agent: Option<(&str, state::Receipts)> = None;
    match coverage {
        Coverage::Shield => {
            if state::receipts(&checkout)?.0.is_some() {
                return withheld(Reason::CheckoutChoices);
            }
            // The project approved the executable its private definition pins,
            // which a fresh worktree lacks. Creation copies the whole private layer.
            if let Err(error) = sources::seed_definition(&project, &checkout, SHIELD_SERVER) {
                return seed_failure(error);
            }
        }
        Coverage::Agent(kind) => {
            let (checkout_bytes, existing) = state::receipts(&checkout)?;
            if checkout_bytes.is_some() && !existing.agents.iter().any(|agent| agent == kind) {
                if existing.agents.is_empty() || !approved.agents.iter().any(|agent| agent == kind)
                {
                    return withheld(Reason::CheckoutChoices);
                }
                add_agent = Some((kind, existing));
            }
        }
        Coverage::Full => {}
    }
    let effective = match resolve_for_publish(&checkout, &approved.agents, add_agent.as_ref()) {
        Ok(effective) => effective,
        Err(error) => return source_failure(error, SourceScope::Checkout),
    };
    let environment = environment()?;

    // Hold the project's approval stable until the checkout's publication is
    // accepted. The normal publisher takes its own checkout and file locks.
    let _queued = PUBLICATION.lock().unwrap_or_else(PoisonError::into_inner);
    let _entries = mcp_project::lock_entries(&project.path)?;
    let _lease = mcp_project::lease(&project.path)?;
    if bytes != state::receipts(&project)?.0 || unresolved(&project).is_err() {
        return withheld(Reason::ProjectChanged);
    }
    // Preexisting approvals need the project's current Claude settings as
    // evidence. When those can't be read, the checkout gets none of them; the
    // approvals Hub owns don't depend on those files.
    let authorized =
        super::claude_approvals::with_preexisting(&project, &approved, &environment.agent_homes)
            .unwrap_or_else(|_| {
                let mut owned = approved.clone();
                owned.entries.retain(|_, receipt| !receipt.preexisting);
                owned
            });
    match (coverage, add_agent) {
        (_, Some((kind, existing))) => publish_approved_agent(
            &project,
            &effective,
            &existing,
            kind,
            &authorized,
            &environment,
        ),
        (Coverage::Full | Coverage::Agent(_), None) => {
            publish_approved(&project, &effective, authorized, &environment)
        }
        (Coverage::Shield, None) => publish_shield(&project, &effective, &authorized, &environment),
    }
    .map(Some)
}

fn resolve_for_publish(
    checkout: &Root,
    default_agents: &[String],
    add_agent: Option<&(&str, state::Receipts)>,
) -> Result<resolve::Effective> {
    let Some((kind, _)) = add_agent else {
        return resolve_sources(checkout, default_agents);
    };
    let mut snapshot = Snapshot::capture(checkout)?.with_hub();
    if !snapshot.agents.iter().any(|agent| agent == *kind) {
        snapshot.agents.push((*kind).to_owned());
    }
    resolve::resolve(snapshot)
}

/// Safely adds one newly project-approved `kind` to a managed checkout that
/// already holds non-empty receipts for earlier agents, without modifying any
/// existing agent's receipts or overwriting any existing native values.
fn publish_approved_agent(
    project: &Root,
    effective: &resolve::Effective,
    existing: &state::Receipts,
    kind: &str,
    authorized: &state::Receipts,
    environment: &Environment,
) -> Result<Setup> {
    let checkout = &effective.snapshot.root;
    if unresolved(checkout).is_err() || paused_grant(checkout, existing) {
        return Ok(Reason::CheckoutChoices.into());
    }
    let existing_destinations: std::collections::BTreeSet<&str> = existing
        .entries
        .values()
        .map(|receipt| receipt.destination.as_str())
        .collect();
    let requires_shield = effective.authority.requested == super::super::model::Authority::Shield
        && authorized
            .entries
            .values()
            .any(|entry| entry.server == SHIELD_SERVER && entry.surfaces.iter().any(|s| s == kind));
    let scopes: &[&[&str]] = &[&[], &["hub", SHIELD_SERVER], &["hub"], &[SHIELD_SERVER]];
    for servers in scopes {
        if !servers.is_empty()
            && ((requires_shield && !servers.contains(&SHIELD_SERVER))
                || !servers.iter().all(|id| {
                    authorized.entries.values().any(|entry| {
                        entry.server == *id && entry.surfaces.iter().any(|s| s == kind)
                    })
                }))
        {
            continue;
        }
        let selection = super::Selection {
            agents: vec![kind.to_owned()],
            servers: servers.iter().map(|id| (*id).to_owned()).collect(),
        };
        let mut scope = authorized.clone();
        scope.entries.retain(|_, entry| {
            selection.server(&entry.server) && entry.surfaces.iter().any(|s| s == kind)
        });
        if scope.entries.is_empty() || paused_grant(project, &scope) {
            continue;
        }
        let Ok(plan) = super::prepare(
            effective,
            &selection,
            false,
            super::Purpose::Checkout(&scope),
            environment,
        ) else {
            continue;
        };
        if !plan.unreconciled_hooks.is_empty() || paused_grant(checkout, &plan.receipts_after) {
            continue;
        }
        if !approved_agent_plan_matches(existing, &existing_destinations, &plan, &mut scope) {
            continue;
        }
        let status = if servers.is_empty() {
            Outcome::Configured.into()
        } else {
            Reason::CheckoutChoices.into()
        };
        return accept(project, checkout, plan, &scope, environment, status);
    }
    Ok(Reason::CheckoutChoices.into())
}

fn approved_agent_plan_matches(
    existing: &state::Receipts,
    existing_destinations: &std::collections::BTreeSet<&str>,
    plan: &super::Plan,
    scope: &mut state::Receipts,
) -> bool {
    let prior_preserved = existing
        .entries
        .iter()
        .all(|(id, receipt)| plan.receipts_after.entries.get(id) == Some(receipt));
    let safe_effects = plan.effects.iter().all(|effect| {
        effect.before.is_none()
            && (existing_destinations.contains(effect.destination.as_str())
                || plan
                    .documents
                    .get(&effect.destination)
                    .is_none_or(|document| document.before.is_none()))
    });
    if !prior_preserved || !safe_effects {
        return false;
    }
    scope
        .entries
        .retain(|id, receipt| !receipt.preexisting || plan.receipts_after.entries.contains_key(id));
    scope.inherit_builtin_trace_hooks(&plan.receipts_after);
    let expected: BTreeMap<&String, &state::Receipt> = scope
        .entries
        .iter()
        .filter(|(_, receipt)| !receipt.is_attribution())
        .collect();
    let added_unexpected = plan.receipts_after.entries.iter().any(|(id, receipt)| {
        !existing.entries.contains_key(id)
            && !receipt.is_attribution()
            && !expected.contains_key(id)
    });
    let all_expected_match = !expected.is_empty()
        && expected.iter().all(|(id, approved)| {
            plan.receipts_after
                .entries
                .get(*id)
                .is_some_and(|published| approved.same_reviewed(published))
        });
    !added_unexpected && all_expected_match
}

fn publish_shield(
    project: &Root,
    effective: &resolve::Effective,
    approved: &state::Receipts,
    environment: &Environment,
) -> Result<Setup> {
    let scopes: &[&[&str]] = &[&[SHIELD_SERVER]];
    let Some((plan, scope)) =
        workspace_integrations(project, effective, approved, environment, scopes)
    else {
        return Ok(Outcome::CheckoutReviewRequired.into());
    };
    // Creation may add entries beside others in a file; this folder is the
    // user's, so a file that already exists there is never edited.
    let edited = plan.effects.iter().find(|effect| {
        plan.documents
            .get(&effect.destination)
            .is_some_and(|document| document.before.is_some())
    });
    if let Some(effect) = edited {
        let path = effect.destination.clone();
        return Ok(Reason::ReplacesFile { path }.into());
    }
    accept(
        project,
        &effective.snapshot.root,
        plan,
        &scope,
        environment,
        Outcome::Configured.into(),
    )
}

fn publish_approved(
    project: &Root,
    effective: &resolve::Effective,
    mut authorized: state::Receipts,
    environment: &Environment,
) -> Result<Setup> {
    let checkout = &effective.snapshot.root;
    let recorded = effective.snapshot.recorded;
    let candidate = if paused_grant(project, &authorized) {
        Err(Reason::GrantPaused)
    } else {
        let purpose = if recorded {
            super::Purpose::Setup
        } else {
            super::Purpose::Checkout(&authorized)
        };
        match super::prepare(
            effective,
            &super::Selection::default(),
            false,
            purpose,
            environment,
        ) {
            Ok(plan) => {
                if recorded {
                    // Restore only lost documents under both reviews. Never
                    // change a saved choice or replace edited values.
                    if !plan.changes_publication() {
                        if plan.changes() {
                            plan.apply(environment)?;
                        }
                        return Ok(Outcome::Configured.into());
                    }
                    if plan.receipts_changed || paused_grant(checkout, &plan.receipts_after) {
                        return Ok(Reason::CheckoutChoices.into());
                    }
                }
                match publication_difference(&mut authorized, &plan) {
                    None => Ok(plan),
                    Some(reason) => Err(reason),
                }
            }
            Err(Error::OwnershipConflict(_)) => Err(Reason::OwnershipConflict),
            Err(Error::OwnedHooksRemoved { .. }) => Err(Reason::OwnedHooksRemoved),
            Err(Error::CapabilityUnavailable(_)) => Err(Reason::CapabilityUnavailable),
            Err(Error::SelectionEmpty(_)) => Err(Reason::SelectionEmpty),
            Err(error) => return Err(error),
        }
    };
    let (plan, status) = match candidate {
        Ok(plan) => (plan, Outcome::Configured.into()),
        Err(reason) if recorded => return Ok(reason.into()),
        Err(reason) => {
            let scopes: &[&[&str]] = &[&["hub", SHIELD_SERVER], &["hub"], &[SHIELD_SERVER]];
            let Some((plan, scope)) =
                workspace_integrations(project, effective, &authorized, environment, scopes)
            else {
                return Ok(reason.into());
            };
            authorized = scope;
            (plan, reason.into())
        }
    };
    accept(project, checkout, plan, &authorized, environment, status)
}

/// Applies `plan`, which `approved` covers, and reports `status` unless the
/// project paused one of its grants meanwhile.
fn accept(
    project: &Root,
    checkout: &Root,
    plan: super::Plan,
    approved: &state::Receipts,
    environment: &Environment,
    status: Setup,
) -> Result<Setup> {
    let published = plan.receipts_after.clone();
    plan.apply(environment)?;
    if follow_pause(project, approved, checkout, &published)? {
        return Ok(Reason::GrantPaused.into());
    }
    Ok(status)
}

/// A checkout without its own setup can still receive Hub and Shield if a
/// different server needs review. Plans the first of `scopes`, sets of server
/// IDs, that the project approved, from sources under the same locks. Never
/// slice a rendered file or resume a paused grant.
fn workspace_integrations(
    project: &Root,
    effective: &resolve::Effective,
    approved: &state::Receipts,
    environment: &Environment,
    scopes: &[&[&str]],
) -> Option<(super::Plan, state::Receipts)> {
    for servers in scopes {
        if !servers
            .iter()
            .all(|id| approved.entries.values().any(|entry| entry.server == *id))
        {
            continue;
        }
        let selection = super::Selection {
            servers: servers.iter().map(|id| (*id).to_owned()).collect(),
            ..Default::default()
        };
        let mut scope = approved.clone();
        scope
            .entries
            .retain(|_, entry| selection.server(&entry.server));
        if paused_grant(project, &scope) {
            continue;
        }
        if let Ok(plan) = super::prepare(
            effective,
            &selection,
            false,
            super::Purpose::Checkout(&scope),
            environment,
        ) && plan.receipts_before.is_none()
            && publication_difference(&mut scope, &plan).is_none()
        {
            return Some((plan, scope));
        }
    }
    None
}

fn publication_difference(
    authorized: &mut state::Receipts,
    candidate: &super::Plan,
) -> Option<Reason> {
    // A preexisting approval the checkout omits grants nothing.
    authorized.entries.retain(|id, receipt| {
        !receipt.preexisting || candidate.receipts_after.entries.contains_key(id)
    });
    authorized.inherit_builtin_trace_hooks(&candidate.receipts_after);
    if !candidate.unreconciled_hooks.is_empty() {
        return Some(Reason::UnreconciledHooks {
            count: candidate.unreconciled_hooks.len(),
        });
    }
    if !authorized.matches_checkout(&candidate.receipts_after) {
        return Some(authorized.checkout_difference(&candidate.receipts_after));
    }
    candidate
        .effects
        .iter()
        .find(|effect| effect.before.is_some())
        .map(|effect| Reason::ReplacesFile {
            path: effect.destination.clone(),
        })
}

fn resolve_sources(root: &Root, default_agents: &[String]) -> Result<resolve::Effective> {
    let mut snapshot = Snapshot::capture(root)?.with_hub();
    if !snapshot.recorded {
        default_agents.clone_into(&mut snapshot.agents);
    }
    resolve::resolve(snapshot)
}

/// The relay records a pause without the project locks held above, so one can
/// land after the check before planning and before the checkout journals its
/// grants under their fresh generation, which no pause names. Checking again
/// once they are accepted orders the two: a pause seen now also pauses every
/// grant the checkout just published, and a later one finds an accepted
/// checkout, as it would any older checkout. Returns whether it paused them.
fn follow_pause(
    project: &Root,
    approved: &state::Receipts,
    checkout: &Root,
    published: &state::Receipts,
) -> Result<bool> {
    if !paused_grant(project, approved) {
        return Ok(false);
    }
    for (entry, receipt) in &published.entries {
        if let Some(grant) = &receipt.managed_grant {
            Route::new(checkout, entry, grant).revoke(&receipt.server)?;
        }
    }
    Ok(true)
}

/// Catalog drift pauses a grant without changing the receipts. A checkout
/// derives a fresh generation, so it must not resume approvals the project
/// paused before the project's review records fresh evidence. An unreadable
/// pause record counts as paused.
fn paused_grant(project: &Root, approved: &state::Receipts) -> bool {
    approved.entries.iter().any(|(entry, receipt)| {
        receipt
            .managed_grant
            .as_ref()
            .is_some_and(|grant| Route::new(project, entry, grant).revoked().unwrap_or(true))
    })
}

/// The project MCP servers Hub published in a checkout, split by whether the
/// user still approves their connection.
#[cfg(target_os = "macos")]
pub(crate) use canonic_agent_kit::claude::workspace::Servers as ClaudeServers;

/// Connection approvals name aliases. Match each registration independently
/// so a changed connection cannot inherit its old approval or take unrelated
/// servers offline. Settings and hooks apply to the session as a whole.
#[cfg(target_os = "macos")]
pub(crate) fn claude_reviewed_servers(project: &Path, checkout: &Path) -> Result<ClaudeServers> {
    use super::claude_approvals::{
        is_project_connection_approval, native_file, rejections, user_config_dir, with_preexisting,
    };

    let unavailable = || Error::OwnershipConflict("Claude publication unavailable".into());
    let publication = |path: &Path| -> Result<_> {
        let root = discovery::classify(path)?
            .project_root(path)
            .ok_or_else(unavailable)?;
        unresolved(&root)?;
        let (_, receipts) = state::receipts(&root)?;
        if !receipts.agents.iter().any(|agent| agent == "claude") {
            return Err(unavailable());
        }
        Ok((root, receipts))
    };
    let (project, mut approved) = publication(project)?;
    if !approved.approves_workspaces()? {
        return Err(unavailable());
    }
    let (checkout, published) = publication(checkout)?;
    approved.inherit_builtin_trace_hooks(&published);
    let homes = BTreeMap::from([("claude".to_owned(), user_config_dir()?.settings_dir())]);
    let current = with_preexisting(&project, &approved, &homes)?;
    let rejected = rejections(&project, &mut BTreeMap::new(), &homes)?;
    let holds_approval = |receipts: &state::Receipts, alias: &str| {
        receipts
            .entries
            .values()
            .any(|receipt| is_project_connection_approval(receipt) && receipt.alias == alias)
    };
    let active = |root: &Root, id: &str, receipt: &state::Receipt| {
        receipt.managed_grant.as_ref().is_none_or(|grant| {
            Route::new(root, id, grant)
                .revoked()
                .is_ok_and(|paused| !paused)
        })
    };
    let file = native_file();
    let mut servers = ClaudeServers::default();
    let mut texts = BTreeMap::new();
    for (id, receipt) in &published.entries {
        if !receipt.surfaces.iter().any(|surface| surface == "claude")
            || is_project_connection_approval(receipt)
            || receipt.is_attribution()
        {
            continue;
        }
        let matches = approved.entries.get(id).is_some_and(|entry| {
            entry.matches_claude_launch(receipt) && active(&project, id, entry)
        }) && active(&checkout, id, receipt);
        let drift = super::drift(&checkout, receipt, &mut texts);
        if receipt.destination != file.path || receipt.key != [file.key] || receipt.list {
            if !matches || drift != "in_sync" {
                return Err(unavailable());
            }
            continue;
        }
        let alias = &receipt.alias;
        if drift == "unreadable"
            || servers.approved.contains(alias)
            || servers.withheld.contains(alias)
        {
            return Err(unavailable());
        }
        if matches
            && drift == "in_sync"
            && holds_approval(&published, alias)
            && holds_approval(&current, alias)
            && !rejected.contains(alias)
        {
            servers.approved.insert(alias.clone());
        } else {
            servers.withheld.insert(alias.clone());
        }
    }
    Ok(servers)
}

/// Whether Hub's current reviewed publication accounts for everything Codex
/// loads from `checkout`'s project configuration file: the project approved
/// it for workspaces, no grant is paused, Codex is selected, every Codex entry
/// Hub published there is in place, and `.codex/config.toml` holds nothing
/// but Hub's own MCP servers. Codex then loads no unreviewed project setting
/// when the checkout is trusted for a launch. Hooks have their own review.
#[cfg(target_os = "macos")]
pub(crate) fn codex_launch_reviewed(project: &Path, checkout: &Path) -> bool {
    codex_reviewed(project, checkout).unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn codex_reviewed(project: &Path, checkout: &Path) -> Result<bool> {
    const CONFIG: &str = ".codex/config.toml";
    let (Some(project), Some(checkout)) = (
        discovery::classify(project)?.project_root(project),
        discovery::classify(checkout)?.project_root(checkout),
    ) else {
        return Ok(false);
    };
    let (_, approved) = state::receipts(&project)?;
    let (_, published) = state::receipts(&checkout)?;
    if !approved.approves_workspaces()?
        || unresolved(&project).is_err()
        || unresolved(&checkout).is_err()
        || paused_grant(&project, &approved)
        || paused_grant(&checkout, &published)
        || !approved.matches_checkout_without_claude_mcp_approvals(&published)
        || !published.agents.iter().any(|agent| agent == "codex")
    {
        return Ok(false);
    }
    let mut texts = BTreeMap::new();
    let mut servers = std::collections::BTreeSet::new();
    for receipt in published
        .entries
        .values()
        .filter(|receipt| receipt.surfaces.iter().any(|surface| surface == "codex"))
    {
        if super::drift(&checkout, receipt, &mut texts) != "in_sync" {
            return Ok(false);
        }
        if receipt.destination == CONFIG {
            if receipt.key != ["mcp_servers"] || receipt.list {
                return Ok(false);
            }
            servers.insert(receipt.alias.as_str());
        }
    }
    let Some(text) = super::files::read(&checkout.path.join(CONFIG), false)? else {
        return Ok(true);
    };
    let Ok(document) = text.parse::<toml_edit::DocumentMut>() else {
        return Ok(false);
    };
    // Workspace directory access writes `writable_roots` here. A trusted
    // launch loads it, so it counts as reviewed only when every root is the
    // checkout or one of its verified workspace members: what Hub or Shield
    // publishes. Any other root, or any other sandbox key, could widen what
    // Codex may write and keeps the launch unreviewed.
    let mut allowed = None;
    let mut roots_reviewed = |table: &dyn toml_edit::TableLike| {
        let allowed = allowed.get_or_insert_with(|| {
            let mut allowed = crate::workspaces::checkouts::members(&project.path, &checkout.path);
            allowed.extend(checkout.path.canonicalize().ok());
            allowed
        });
        table.iter().all(|(key, item)| {
            key == "writable_roots"
                && item.as_array().is_some_and(|roots| {
                    roots.iter().all(|root| {
                        root.as_str()
                            .is_some_and(|root| allowed.iter().any(|path| path == Path::new(root)))
                    })
                })
        })
    };
    Ok(document.iter().all(|(key, item)| match key {
        "mcp_servers" => item
            .as_table_like()
            .is_some_and(|table| table.iter().all(|(alias, _)| servers.contains(alias))),
        "sandbox_workspace_write" => item.as_table_like().is_some_and(&mut roots_reviewed),
        _ => false,
    }))
}

/// Codex launch review needs the native hook inventory Hub checks on macOS.
#[cfg(not(target_os = "macos"))]
pub(crate) fn codex_launch_reviewed(_: &Path, _: &Path) -> bool {
    false
}

/// The server ID of Shield's agent configuration, as `shield mcp setup`
/// writes it for Hub.
const SHIELD_SERVER: &str = "shield";

/// What Hub's agent configuration in a checkout says about Shield enforcing
/// an agent's tool calls there. Only macOS launches agents that read it.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShieldPublication {
    /// The checkout's configuration doesn't select Shield as the permission
    /// authority, the checkout has no agent configuration, or Hub can't read
    /// it.
    NotAuthority,
    /// Shield is the authority, but Hub's publication there has no Shield
    /// pre-tool hook for the agent, or one of Shield's hooks is no longer in
    /// place.
    HooksMissing,
    /// Shield is the authority, its pre-tool hook is published for the agent
    /// and every Shield hook Hub published there for the agent is in place.
    Published,
}

/// Whether `checkout`'s agent configuration requests Shield as its permission
/// authority and Hub's publication there holds Shield's hooks for `kind`,
/// including the pre-tool hook that decides each tool call, each unchanged in
/// its native file. Reads the checkout's sources and receipts once; runs
/// nothing.
#[cfg(target_os = "macos")]
pub(crate) fn shield_publication(checkout: &Path, kind: &str) -> Result<ShieldPublication> {
    use crate::integrations::agent_config::model::{Authority, HookEvent};
    let Some(root) = discovery::classify(checkout)?.project_root(checkout) else {
        return Ok(ShieldPublication::NotAuthority);
    };
    let effective = resolve::resolve(Snapshot::capture(&root)?.with_hub())?;
    if effective.authority.requested != Authority::Shield {
        return Ok(ShieldPublication::NotAuthority);
    }
    let (_, receipts) = state::receipts(&root)?;
    let Some(server) = effective.servers.get(SHIELD_SERVER).filter(|server| {
        server.activation == resolve::Activation::Active
            && server.agents.effective.iter().any(|agent| agent == kind)
    }) else {
        return Ok(ShieldPublication::HooksMissing);
    };
    let mut texts = BTreeMap::new();
    let published = if kind == "opencode" {
        let expected = server.hooks.iter().find_map(|hook| {
            let plugin = hook.plugin.as_deref()?;
            let targets_opencode = hook
                .agents
                .as_ref()
                .is_none_or(|agents| agents.iter().any(|agent| agent == kind));
            (targets_opencode && hook.events.contains(&HookEvent::PreToolUse))
                .then(|| super::files::retained(true, &super::files::value(plugin.as_bytes(), 0)))
        });
        let mut plugins = receipts
            .owned()
            .filter(|receipt| {
                receipt.server == SHIELD_SERVER
                    && receipt.key.is_empty()
                    && receipt.surfaces.iter().any(|surface| surface == kind)
            })
            .peekable();
        expected.is_some_and(|expected| {
            plugins.peek().is_some()
                && plugins.all(|receipt| {
                    receipt.value == expected
                        && super::drift(&root, receipt, &mut texts) == "in_sync"
                })
        })
    } else {
        // Verify every rendered hook and require one that decides tool calls.
        let desired = super::projection::hook_entries(&root, server, kind, &BTreeMap::new(), "")?;
        let pre_tool = super::projection::native_event(kind, HookEvent::PreToolUse);
        let named = canonic_agent_kit::hooks::envelope_format(kind)
            == Some(canonic_agent_kit::hooks::EnvelopeFormat::NamedObject);
        let decides = desired.iter().any(|hook| {
            if named {
                hook.entry.key.len() == 1 && Some(hook.entry.alias.as_str()) == pre_tool
            } else {
                hook.entry
                    .key
                    .get(1)
                    .is_some_and(|event| Some(event.as_str()) == pre_tool)
            }
        });
        decides
            && desired.iter().all(|hook| {
                let expected = super::files::retained(hook.entry.key.is_empty(), &hook.value);
                receipts
                    .entries
                    .get(&hook.entry.id())
                    .is_some_and(|receipt| {
                        !receipt.preexisting
                            && receipt.server == SHIELD_SERVER
                            && receipt.surfaces.iter().any(|surface| surface == kind)
                            && receipt.value == expected
                            && super::drift(&root, receipt, &mut texts) == "in_sync"
                    })
            })
    };
    Ok(if published {
        ShieldPublication::Published
    } else {
        ShieldPublication::HooksMissing
    })
}

/// Native Codex hook identities, keyed by the published receipt ID.
/// Each identity names the actual slot in the current native file.
#[cfg(target_os = "macos")]
pub(crate) use canonic_agent_kit::control::hooks::CodexHookSlots;
#[cfg(target_os = "macos")]
pub(crate) fn codex_hook_slots(project: &Path, checkout: &Path) -> Result<CodexHookSlots> {
    let Some(checkout) = discovery::classify(checkout)?.project_root(checkout) else {
        return Ok(CodexHookSlots::default());
    };
    let (_, checkout_receipts) = state::receipts(&checkout)?;
    let published = native_codex_hook_slots(&checkout.path, &checkout_receipts, true)?;
    if published.is_empty() {
        return Ok(CodexHookSlots::default());
    }

    // Linked Git worktrees can load hooks directly from the main checkout.
    // Main-checkout drift must not hide the target's own declarations.
    let corresponding =
        native_codex_hook_slots(project, &checkout_receipts, false).unwrap_or_default();
    Ok(CodexHookSlots {
        published,
        corresponding,
    })
}

#[cfg(target_os = "macos")]
fn native_codex_hook_slots(
    root: &Path,
    receipts: &state::Receipts,
    require_all: bool,
) -> Result<BTreeMap<String, String>> {
    const DESTINATION: &str = ".codex/hooks.json";
    let mut owned = receipts
        .entries
        .iter()
        .filter(|(_, receipt)| receipt.destination == DESTINATION && receipt.list)
        .peekable();
    if owned.peek().is_none() {
        return Ok(BTreeMap::new());
    }
    let source = root.canonicalize()?.join(DESTINATION);
    let invalid =
        || super::Error::OwnershipConflict("A published Codex hook is missing or ambiguous".into());
    let text = super::files::read(&source, false)?.ok_or_else(invalid)?;
    let document: serde_json::Value = serde_json::from_str(&text).map_err(|_| invalid())?;
    let slot = |receipt: &state::Receipt| {
        let [container, event] = receipt.key.as_slice() else {
            return None;
        };
        let group: serde_json::Value = serde_json::from_str(&receipt.alias).ok()?;
        canonic_agent_kit::hooks::codex_slot(&source, &document, container, event, &group)
    };
    let mut slots = BTreeMap::new();
    for (id, receipt) in owned {
        if let Some(key) = slot(receipt) {
            slots.insert(id.clone(), key);
        } else if require_all {
            return Err(invalid());
        }
    }
    Ok(slots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::agent_config::layout::Scope;

    fn receipts(generation: &str) -> state::Receipts {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "next_sequence": 1,
            "entries": {"entry": {
                "destination": ".codex/config.toml",
                "format": "toml",
                "key": ["mcp_servers", "acme-db"],
                "alias": "acme-db",
                "server": "acme-db",
                "surfaces": ["codex"],
                "value": {},
                "identity": "",
                "catalog": "",
                "managed_grant": {
                    "generation": generation,
                    "approved": {},
                    "default_allow": false,
                    "exceptions": [],
                },
                "operation": "",
            }},
        }))
        .unwrap()
    }

    fn route(root: &Root, receipts: &state::Receipts) -> Route {
        let grant = receipts.entries["entry"].managed_grant.as_ref().unwrap();
        Route::new(root, "entry", grant)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn verifies_checkout_hook_slots_independently_of_main_checkout() {
        use serde_json::json;
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let root = |name: &str| {
            let path = temp.path().join(name);
            fs::create_dir_all(path.join(".hub")).unwrap();
            fs::write(path.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
            fs::create_dir(path.join(".codex")).unwrap();
            Root::new(path.canonicalize().unwrap(), Scope::Project)
        };
        let (project, checkout) = (root("acme"), root("acme-a"));
        let check = json!({"hooks": [{"type": "command", "command": "acme check"}]});
        let log = json!({"hooks": [{"type": "command", "command": "acme log"}]});
        let other = json!({"hooks": [{"type": "command", "command": "acme other"}]});
        let hook = |event: &str, group: &serde_json::Value| {
            json!({
                "destination": ".codex/hooks.json",
                "format": "json",
                "key": ["hooks", event],
                "alias": group.to_string(),
                "list": true,
                "server": "acme",
                "surfaces": ["codex"],
                "value": group,
                "identity": "",
                "catalog": "",
                "operation": "",
            })
        };
        let checkout_receipts: state::Receipts = serde_json::from_value(json!({
            "schema_version": 1,
            "next_sequence": 1,
            "agents": ["codex"],
            "entries": {
                "check": hook("PreToolUse", &check),
                "log": hook("UserPromptSubmit", &log),
            },
        }))
        .unwrap();
        state::save_receipts(&checkout, &checkout_receipts).unwrap();
        let write_hooks = |root: &Root, pre_tool_use| {
            fs::write(
                root.path.join(".codex/hooks.json"),
                json!({"hooks": {"PreToolUse": pre_tool_use, "UserPromptSubmit": [&log]}})
                    .to_string(),
            )
            .unwrap();
        };
        write_hooks(&checkout, [&other, &check]);
        write_hooks(&project, [&check, &other]);
        let key = |root: &Root, event: &str, index| {
            format!(
                "{}:{event}:{index}:0",
                root.path.join(".codex/hooks.json").display()
            )
        };
        let slots = codex_hook_slots(&project.path, &checkout.path).unwrap();
        assert_eq!(slots.published["check"], key(&checkout, "pre_tool_use", 1));
        assert_eq!(
            slots.corresponding["check"],
            key(&project, "pre_tool_use", 0)
        );

        write_hooks(&project, [&check, &check]);
        let slots = codex_hook_slots(&project.path, &checkout.path).unwrap();
        assert_eq!(slots.published["check"], key(&checkout, "pre_tool_use", 1));
        assert!(!slots.corresponding.contains_key("check"));
        assert_eq!(
            slots.corresponding["log"],
            key(&project, "user_prompt_submit", 0)
        );

        write_hooks(&checkout, [&check, &check]);
        assert!(matches!(
            codex_hook_slots(&project.path, &checkout.path),
            Err(super::super::Error::OwnershipConflict(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn codex_launch_review_covers_the_whole_checkout_configuration() {
        use serde_json::json;
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let root = |name: &str| {
            let path = temp.path().join(name);
            fs::create_dir_all(path.join(".hub")).unwrap();
            fs::write(path.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
            fs::create_dir(path.join(".codex")).unwrap();
            Root::new(path.canonicalize().unwrap(), Scope::Project)
        };
        let (project, checkout) = (root("acme"), root("acme-a"));
        let mut checkout_receipts: state::Receipts = serde_json::from_value(json!({
            "schema_version": 1,
            "next_sequence": 1,
            "agents": ["codex"],
            "entries": {".codex/config.toml|mcp_servers|acme": {
                "destination": ".codex/config.toml",
                "format": "toml",
                "key": ["mcp_servers"],
                "alias": "acme",
                "server": "acme",
                "surfaces": ["codex"],
                "value": {"command": "acme", "args": ["mcp", "serve"]},
                "identity": "",
                "catalog": "",
                "operation": "",
            }},
        }))
        .unwrap();
        let mut project_receipts = checkout_receipts.clone();
        project_receipts.workspace_approval = Some(project_receipts.workspace_digest().unwrap());
        state::save_receipts(&project, &project_receipts).unwrap();
        state::save_receipts(&checkout, &checkout_receipts).unwrap();
        let config = checkout.path.join(".codex/config.toml");
        let published = "[mcp_servers.acme]\ncommand = \"acme\"\nargs = [\"mcp\", \"serve\"]\n";
        let reviewed = || codex_launch_reviewed(&project.path, &checkout.path);

        fs::write(&config, published).unwrap();
        assert!(reviewed());
        // Anything else Codex would load from the file is unreviewed.
        for extra in [
            "[mcp_servers.other]\ncommand = \"other\"\n",
            "notify = [\"acme-notify\"]\n",
        ] {
            fs::write(&config, format!("{extra}{published}")).unwrap();
            assert!(!reviewed(), "{extra}");
        }
        // Directory access keeps the launch reviewed only for roots Hub or
        // Shield publishes: the checkout and its verified members. This one
        // has no workspace record, so it has no members.
        let roots = |roots: &str, extra: &str| {
            format!("{published}[sandbox_workspace_write]\nwritable_roots = [{roots}]\n{extra}")
        };
        let own = format!("{:?}", checkout.path.to_str().unwrap());
        fs::write(&config, roots(&own, "")).unwrap();
        assert!(reviewed(), "the checkout itself");
        for (listed, extra) in [
            ("\"/\"".to_owned(), ""),
            (format!("{own}, {:?}", project.path.to_str().unwrap()), ""),
            (own.clone(), "network_access = true\n"),
        ] {
            fs::write(&config, roots(&listed, extra)).unwrap();
            assert!(!reviewed(), "{listed} {extra}");
        }
        // Hub's own entry must be in place, as published.
        fs::write(&config, published.replace("\"acme\"\n", "\"other\"\n")).unwrap();
        assert!(!reviewed());
        fs::write(&config, published).unwrap();
        // Codex must be selected for the checkout.
        checkout_receipts.agents = vec!["claude".into()];
        state::save_receipts(&checkout, &checkout_receipts).unwrap();
        assert!(!reviewed());
    }

    /// The pause lands after the check before planning: accepting the
    /// checkout's grants must not leave them running.
    #[test]
    fn a_pause_recorded_before_acceptance_pauses_the_checkout_s_new_grants() {
        let temp = tempfile::tempdir().unwrap();
        let root = |name: &str| {
            let path = temp.path().join(name);
            std::fs::create_dir(&path).unwrap();
            Root::new(path.canonicalize().unwrap(), Scope::Project)
        };
        let (project, checkout) = (root("acme"), root("acme-a"));
        let (approved, published) = (receipts("a"), receipts("b"));

        assert!(!follow_pause(&project, &approved, &checkout, &published).unwrap());
        assert!(!route(&checkout, &published).revoked().unwrap());

        route(&project, &approved).revoke("acme-db").unwrap();
        assert!(follow_pause(&project, &approved, &checkout, &published).unwrap());
        assert!(route(&checkout, &published).revoked().unwrap());
    }
}
