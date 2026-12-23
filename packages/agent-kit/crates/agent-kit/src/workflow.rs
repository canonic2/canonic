//! Prepare a registration plan from a single set of host-file snapshots.
mod approvals;
mod claude;
mod hooks;
mod ownership;
mod portability;
mod prompts;
mod publication;
mod report;
mod servers;
#[cfg(test)]
mod tests;

pub use portability::relocate_project;
pub use prompts::{offer_hub_publication, run, run_with_policy};
pub use report::{human, summary};

use crate::{
    Authorization, Context, Error, Options, Result, Scope, SetupPolicy, agents, inputs::Inputs,
    storage,
};
use ownership::saved_entry;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

/// What a change owns in its file: the product's server entry, or the
/// permission rules setup added for its tools.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Server,
    Approvals,
    PromptHook,
    /// A whole Hub server definition.
    Definition,
}

#[derive(PartialEq, Eq)]
enum OwnershipChange {
    Unchanged,
    Repair,
    Material,
}

struct Change {
    kind: Kind,
    agents: Vec<String>,
    path: PathBuf,
    before: Option<String>,
    after: Option<String>,
    ledger: PathBuf,
    ledger_before: Option<String>,
    /// An earlier per-user record for a project file, removed once the
    /// project's own record is published.
    legacy_ledger: Option<(PathBuf, String)>,
    record: storage::Record,
    ownership: OwnershipChange,
    launch: Option<Value>,
}

/// A reviewed plan binds the exact configuration and ownership bytes read.
pub struct Plan {
    context: Context,
    scope: Scope,
    remove: bool,
    project_ledger_dir: Option<&'static str>,
    changes: Vec<Change>,
    other_scopes: Vec<Value>,
    version_requirements: Vec<&'static str>,
    /// Explicit edits can align agents, while ordinary setup preserves each saved list.
    approvals: BTreeMap<String, Vec<String>>,
    /// Unmarked tools that Claude Code still approves through permission rules
    /// setup did not write, with those rules.
    kept_by_other_rules: Vec<String>,
    other_rules: Vec<String>,
}

/// Host inspection metadata independent of a terminal UI representation.
#[derive(Clone, Debug)]
pub struct AgentStatus {
    pub id: String,
    pub detail: String,
    pub unavailable: Option<String>,
}

/// One context/scope/policy-bound lifetime for inspection and plan preparation.
/// It retains native-file snapshots only until the caller drops the session.
pub struct PreparationSession<'a> {
    context: &'a Context,
    scope: Scope,
    policy: SetupPolicy,
    inputs: Inputs,
}

impl<'a> PreparationSession<'a> {
    #[must_use]
    pub fn new(context: &'a Context, scope: Scope, policy: SetupPolicy) -> Self {
        Self {
            context,
            scope,
            policy,
            inputs: Inputs::default(),
        }
    }

    /// Inspect a host through this session's shared snapshots without writes.
    #[must_use]
    pub fn inspect(&self, id: &str, remove: bool) -> AgentStatus {
        inspect_inputs(self.context, id, self.scope, remove, &self.inputs)
    }

    /// Prepare an immutable plan from the same inputs used by inspection.
    ///
    /// # Errors
    /// Returns an error for mismatched scope or any failure described by [`prepare`].
    pub fn prepare(&self, options: &Options) -> Result<Plan> {
        if options.scope != self.scope {
            return Err(Error::invalid("Preparation session scope changed"));
        }
        prepare_inputs(self.context, options, &self.inputs, self.policy)
    }
}

impl Options {
    fn chooses_approvals(&self) -> bool {
        self.approved.is_some() || self.reset_tool_permissions
    }
}

impl Plan {
    /// Only previously approved owned values can be repaired without a new review.
    #[must_use]
    pub fn requires_confirmation(&self) -> bool {
        self.remove
            || self
                .changes
                .iter()
                .any(|change| change.ownership == OwnershipChange::Material)
    }

    /// Whether applying this plan would modify any configuration file or ownership ledger.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.unchanged()
    }

    /// All agent identifiers referenced by the plan's changes.
    #[must_use]
    pub fn agents(&self) -> BTreeSet<String> {
        self.changes
            .iter()
            .flat_map(|change| change.agents.iter().cloned())
            .collect()
    }

    /// Tool approvals the plan writes per approval-capable agent.
    #[must_use]
    pub fn approvals(&self) -> &BTreeMap<String, Vec<String>> {
        &self.approvals
    }

    /// Version requirements active for the selected agents and scope.
    #[must_use]
    pub fn version_requirements(&self) -> &[&'static str] {
        &self.version_requirements
    }

    /// Whether any pending change writes an ownership ledger under the project root.
    #[must_use]
    pub fn uses_project_ledgers(&self) -> bool {
        self.project_ledger_dir.is_some_and(|dir| {
            let base = self.context.root.join(dir);
            self.changes
                .iter()
                .any(|change| !self.settled(change) && change.ledger.starts_with(&base))
        })
    }

    /// Binds a remote confirmation to the exact current and proposed file bytes.
    ///
    /// # Errors
    /// Returns an error if an ownership record cannot be encoded.
    pub fn fingerprint(&self) -> Result<String> {
        let mut hash = Sha256::new();
        for change in &self.changes {
            let record =
                serde_json::to_string(&change.record).map_err(|e| Error::invalid(e.to_string()))?;
            for part in [
                change.path.to_str(),
                change.before.as_deref(),
                change.after.as_deref(),
                change.ledger_before.as_deref(),
                change
                    .legacy_ledger
                    .as_ref()
                    .and_then(|(path, _)| path.to_str()),
                change
                    .legacy_ledger
                    .as_ref()
                    .map(|(_, bytes)| bytes.as_str()),
                Some(record.as_str()),
            ] {
                if let Some(part) = part {
                    hash.update(part.len().to_le_bytes());
                    hash.update(part);
                } else {
                    hash.update(usize::MAX.to_le_bytes());
                }
            }
        }
        Ok(storage::hex(&hash.finalize()))
    }

    /// Whether publishing this change would write neither file.
    fn settled(&self, change: &Change) -> bool {
        change.before == change.after
            && change.ownership == OwnershipChange::Unchanged
            && !self.remove
    }

    fn unchanged(&self) -> bool {
        self.changes.iter().all(|change| self.settled(change))
    }
}

/// Prepare every selected host before any writes. This function never prompts.
///
/// # Errors
/// Returns an error for invalid product or agent selections, unsupported scopes,
/// malformed host configuration, filesystem failures or ownership conflicts.
pub fn prepare(context: &Context, options: &Options) -> Result<Plan> {
    prepare_inputs(context, options, &Inputs::default(), SetupPolicy::default())
}

/// Prepare registration using the embedding product's explicit policy.
///
/// # Errors
/// Returns the same preparation errors as [`prepare`], plus incompatible-route errors.
pub fn prepare_with_policy(
    context: &Context,
    options: &Options,
    policy: SetupPolicy,
) -> Result<Plan> {
    PreparationSession::new(context, options.scope, policy).prepare(options)
}

pub(crate) fn prepare_inputs(
    context: &Context,
    options: &Options,
    inputs: &Inputs,
    policy: SetupPolicy,
) -> Result<Plan> {
    validate_request(context, options)?;
    validate_policy(options, policy)?;
    let (approvals, remembered) = approvals::select_approvals(context, options, inputs, policy);
    let remembered = |id: &str| remembered.get(id).map_or(&[][..], Vec::as_slice);
    let mut plan = Plan {
        context: context.clone(),
        scope: options.scope,
        remove: options.remove,
        project_ledger_dir: policy.project_ledger_dir,
        changes: Vec::new(),
        other_scopes: Vec::new(),
        version_requirements: Vec::new(),
        approvals,
        kept_by_other_rules: Vec::new(),
        other_rules: Vec::new(),
    };
    let mut selected = BTreeSet::new();
    for id in &options.agents {
        if !selected.insert(id.as_str()) {
            continue;
        }
        if !options.remove
            && let Some(requirement) = agents::surface(id)
                .and_then(|surface| surface.version_requirement_for(options.scope))
        {
            plan.version_requirements.push(requirement);
        }
        if let Some(host) = agents::config_host(id) {
            let change = servers::definition_change(
                host,
                context,
                options,
                plan.approvals.get(id).map_or(&[], Vec::as_slice),
                remembered(id),
                plan.approvals.contains_key(id) || !remembered(id).is_empty(),
                inputs,
                policy.project_ledger_dir,
            )?;
            if let Some(change) = &change
                && change.before == change.after
                && let Some(source) = &change.after
                && let Some(approved) = plan.approvals.get_mut(id)
            {
                // A shared connection may deliberately grant no tool approvals.
                *approved = agents::definition_approvals(source).0;
            }
            plan.changes.extend(change);
            continue;
        }
        let mut destination = agents::destination(context, id, options.scope)?;
        if policy.project_directory && options.scope == Scope::Project {
            agents::project_directory(&mut destination.entry, id, context);
        }
        if id == "codex" && (plan.approvals.contains_key(id) || !remembered(id).is_empty()) {
            agents::codex_approvals(
                &mut destination.entry,
                &context.tools,
                plan.approvals.get(id).map_or(&[], Vec::as_slice),
                remembered(id),
            );
        }
        plan.other_scopes
            .extend(servers::other_scope(context, id, options.scope, inputs));
        if let Some(existing) = plan.changes.iter_mut().find(|c| c.path == destination.path) {
            if !existing.agents.contains(id) {
                existing.agents.push(id.clone());
            }
            continue;
        }
        plan.changes.extend(servers::server_change(
            context,
            options,
            destination,
            inputs,
            policy.project_ledger_dir,
        )?);
        if id == "codex"
            && let Some(change) = hooks::codex(context, options, inputs, policy.project_ledger_dir)?
        {
            plan.changes.push(change);
        }
    }
    // Hooks need the settings change even without tools; other-rule coverage
    // only matters for tools, so a product without them never parses the file
    // unless it owns something there.
    prepare_native_hooks(context, options, &mut plan, remembered("claude"), inputs)?;
    Ok(plan)
}

/// Refuse an invalid product name, an empty selection or an unknown tool.
fn validate_request(context: &Context, options: &Options) -> Result<()> {
    if context.product.is_empty()
        || context.product.len() > 64
        || !context
            .product
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::invalid(
            "Setup product must be a simple name of at most 64 characters",
        ));
    }
    if options.agents.is_empty() {
        return Err(Error::selection(
            "Select agents with --agent, or run mcp setup in a terminal",
        ));
    }
    if options.approved.as_ref().is_some_and(|tools| {
        tools
            .iter()
            .any(|name| !context.tools.iter().any(|tool| tool.name == *name))
    }) {
        return Err(Error::selection(
            "Unknown --approve-tool; use names from the setup review",
        ));
    }
    Ok(())
}

fn prepare_native_hooks(
    context: &Context,
    options: &Options,
    plan: &mut Plan,
    remembered_claude: &[String],
    inputs: &Inputs,
) -> Result<()> {
    let project_ledger_dir = plan.project_ledger_dir;
    let claude: &[String] = plan.approvals.get("claude").map_or(&[], Vec::as_slice);
    let write_approvals = plan.approvals.contains_key("claude");
    if write_approvals {
        (plan.kept_by_other_rules, plan.other_rules) =
            claude::claude_other_rules(context, options, claude, inputs, project_ledger_dir)?;
    }
    if options.agents.iter().any(|id| id == "claude")
        && let Some(change) = claude::claude_approvals(
            context,
            options,
            claude,
            remembered_claude,
            write_approvals,
            inputs,
            project_ledger_dir,
        )?
    {
        plan.changes.push(change);
    }
    if options.agents.iter().any(|id| id == "copilot-cli")
        && let Some(change) = hooks::copilot_cli(context, options, inputs, project_ledger_dir)?
    {
        plan.changes.push(change);
    }
    Ok(())
}

fn validate_policy(options: &Options, policy: SetupPolicy) -> Result<()> {
    for (selected, flag) in [
        (options.tool_permissions, "--tool-permissions"),
        (options.reset_tool_permissions, "--reset-tool-permissions"),
    ] {
        if selected && options.remove {
            return Err(Error::selection(format!("{flag} conflicts with --remove")));
        }
    }
    if options.yes && policy.authorization == Authorization::TerminalOnly {
        return Err(Error::selection(
            "Setup requires terminal confirmation; unattended authorization is unavailable",
        ));
    }
    if policy.exclusive_routes && !options.remove {
        let mut ids = options.agents.iter().map(String::as_str);
        if let Some(host) = ids.clone().find_map(agents::config_host)
            && ids.any(|a| a != host.id)
        {
            return Err(Error::selection(
                "Choose only --agent hub or native agents alone; combined routes would publish competing server entries",
            ));
        }
    }
    Ok(())
}

/// Explicit choices win, then an existing publisher, then owned or detected native agents.
#[must_use]
pub fn setup_defaults(context: &Context, options: &Options) -> Vec<String> {
    let detected = super::detection::defaults(context, options);
    if options.remove
        || !options.agents.is_empty()
        || detected.iter().any(|id| agents::config_host(id).is_some())
    {
        return detected;
    }
    let inputs = Inputs::default();
    let owned: Vec<_> = agents::SURFACES
        .iter()
        .flat_map(|surface| {
            let id = surface.id;
            let Ok(destination) = agents::destination(context, id, options.scope) else {
                return Vec::new();
            };
            if destination.surfaces.first().map(String::as_str) != Some(id) {
                return Vec::new();
            }
            if saved_entry(context, &destination.path, &inputs, None).is_none() {
                return Vec::new();
            }
            // The shared entry alone provides no evidence of Claude-specific setup.
            if id == "claude" && options.scope == Scope::Project {
                let mut found = Vec::new();
                if saved_entry(
                    context,
                    &agents::claude_settings(context, options.scope),
                    &inputs,
                    None,
                )
                .is_some()
                {
                    found.push("claude".to_owned());
                }
                if let Ok(Some(copilot_hooks)) = crate::hooks::hooks_path(
                    "copilot-cli",
                    options.scope,
                    &context.root,
                    &context.home,
                    &context.agent_homes,
                    &context.product,
                ) && saved_entry(context, &copilot_hooks, &inputs, None).is_some()
                {
                    found.push("copilot-cli".to_owned());
                }
                if found.is_empty() {
                    found.push("copilot-cli".to_owned());
                }
                return found;
            }
            vec![id.to_owned()]
        })
        .collect();
    if owned.is_empty() { detected } else { owned }
}

fn inspect_inputs(
    context: &Context,
    id: &str,
    scope: Scope,
    remove: bool,
    inputs: &Inputs,
) -> AgentStatus {
    let mut choice = AgentStatus {
        id: id.to_owned(),
        detail: String::new(),
        unavailable: None,
    };
    if let Some(host) = agents::config_host(id) {
        match agents::definition_path(host, context, scope, remove) {
            Ok(path) => {
                choice.detail = match inputs.exists(&path) {
                    Ok(true) => {
                        format!("defined for {}; ownership checked on review", host.name)
                    }
                    Ok(false) => format!("{} publishes it to each developer's agents", host.name),
                    Err(_) => "unreadable definition".into(),
                };
            }
            Err(error) => choice.unavailable = Some(error.to_string()),
        }
        return choice;
    }
    match agents::destination(context, id, scope) {
        Ok(dest) => {
            choice.detail = match inputs.exists(&dest.path) {
                Ok(true) => match inputs
                    .document(&dest.path, dest.format)
                    .and_then(|doc| doc.entry(dest.key, &context.product))
                {
                    Ok(Some(_)) => "configured; ownership checked on review",
                    Ok(None) => "not registered",
                    Err(_) => "invalid configuration",
                },
                Ok(false) => "not registered",
                Err(_) => "unreadable configuration",
            }
            .into();
            if let Some(requirement) =
                agents::surface(id).and_then(|surface| surface.version_requirement_for(scope))
            {
                choice.detail.push_str(". ");
                choice.detail.push_str(requirement);
            }
        }
        Err(error) => {
            choice.unavailable = Some(
                error
                    .to_string()
                    .lines()
                    .next()
                    .unwrap_or("unavailable in this scope")
                    .trim()
                    .to_owned(),
            );
        }
    }
    choice
}
