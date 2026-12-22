//! Review and confirmation compose pure codecs with owned host-file publication.
use super::{
    Authorization, Context, Error, Options, Result, Scope, SetupPolicy, agents, inputs::Inputs,
    storage,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, IsTerminal, Write},
    path::PathBuf,
};
mod hooks;
mod portability;
#[cfg(test)]
mod tests;
pub use portability::relocate_project;

/// Offer interactive publication of one completed project definition through
/// a co-installed Hub. Explicit registration-only and machine calls skip this.
///
/// # Errors
/// Reports a failed terminal prompt or publisher without rolling back registration.
pub fn offer_hub_publication(result: &Value) -> Result<bool> {
    if result["scope"] != "project"
        || result["applied"] != true
        || result["configuration_written"] != true
        || result["operation"] != "install or repair"
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || !result["registrations"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["agents"] == json!(["hub"])))
    {
        return Ok(false);
    }
    let product = result["product"]
        .as_str()
        .ok_or_else(|| Error::invalid("Missing product"))?;
    let root = PathBuf::from(
        result["root"]
            .as_str()
            .ok_or_else(|| Error::invalid("Missing project"))?,
    )
    .canonicalize()?;
    let candidate =
        std::env::current_exe()?.with_file_name(format!("hub{}", std::env::consts::EXE_SUFFIX));
    let Ok(hub) = candidate.canonicalize() else {
        return Ok(false);
    };
    if !hub.is_file() || hub.starts_with(&root) || hub != candidate {
        return Ok(false);
    }
    writeln!(
        io::stdout().lock(),
        "Review publication of {product:?} in {} with {}.",
        root.display(),
        hub.display()
    )?;
    if !canonic_tui_kit::runtime::prompts::setup::confirm("Continue to Hub setup for this server?")?
    {
        return Ok(false);
    }
    let status = std::process::Command::new(hub)
        .arg("--project")
        .arg(&root)
        .args(["setup", "--server", product])
        .current_dir(&root)
        .status()?;
    if !status.success() {
        return Err(Error::Conflict(format!(
            "Definition kept. Review publication with hub setup --server {product} in {}",
            root.display()
        )));
    }
    Ok(true)
}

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

    /// Return the initial tool-permission picker marks and whether they came from a saved choice.
    #[must_use]
    pub fn picker_defaults(&self, options: &Options) -> (Vec<String>, bool) {
        let selection = approved(
            self.context,
            options,
            &options.agents,
            &self.inputs,
            self.policy,
            true,
        );
        (selection.approved, selection.saved)
    }

    /// Resolve the selected agents and any requested permission edits.
    /// Returns `None` when the person cancels a picker.
    ///
    /// # Errors
    /// Returns selection, unavailable-prompt and terminal I/O errors.
    pub fn select(&self, mut options: Options, interactive: bool) -> Result<Option<Options>> {
        let context = self.context;
        if options.yes && options.agents.is_empty() {
            return Err(Error::selection(
                "--yes requires explicit --agent selections",
            ));
        }
        if interactive
            && options.agents.is_empty()
            && !options.remove
            && options.scope == Scope::Project
            && self.policy.exclusive_routes
            && !options.tool_permissions
            && !options.reset_tool_permissions
            && super::detection::defaults(context, &options) == ["hub"]
        {
            options.agents.push("hub".into());
        }
        if options.agents.is_empty() {
            if !interactive {
                return Err(Error::ConfirmationRequired(
                    "Agent selection requires a terminal; pass --agent and --dry-run to inspect without prompts".into(),
                ));
            }
            if !options.remove && !options.reset_tool_permissions && !options.tool_permissions {
                use canonic_tui_kit::runtime::prompts::setup::{Action, action};
                match action()? {
                    Some(Action::Install) => {}
                    Some(Action::Remove) => options.remove = true,
                    None => return Ok(None),
                }
            }
            let Some(agents) = select_agents(context, &options, &self.inputs)? else {
                return Ok(None);
            };
            options.agents = agents;
        }
        validate_policy(&options, self.policy)?;
        if options.tool_permissions && !options.dry_run && options.approved.is_none() {
            if !interactive {
                return Err(Error::ConfirmationRequired(
                    "--tool-permissions requires a terminal".into(),
                ));
            }
            if !context.tools.is_empty()
                && options
                    .agents
                    .iter()
                    .any(|id| agents::APPROVALS.contains(&id.as_str()))
            {
                let Some(selected) = permissions(context, &options, &self.inputs, self.policy)?
                else {
                    return Ok(None);
                };
                options.approved = Some(selected);
            }
        }
        Ok(Some(options))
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

    /// Review metadata excludes unrelated configuration and credentials.
    #[must_use]
    pub fn review(&self) -> Value {
        let tool_approvals = self.approval_report();
        json!({"product":self.context.product,"scope":self.scope,"root":self.context.root,
            "operation":if self.remove {"remove"} else {"install or repair"},
            "confirmation_required":self.requires_confirmation(),
            "other_scopes":self.other_scopes,
            "version_requirements":self.version_requirements,
            "tool_approvals":tool_approvals,
            "registrations":self.changes.iter().map(|c| {
                let mut row = json!({"agents":c.agents,"path":c.path,
                "change":if c.before == c.after {"unchanged"} else if self.remove {"remove"} else {"write"},
                "pending_recovery":c.record.pending,
                "format_note":if c.path.extension().is_some_and(|e| e == "yaml") {Some("YAML is rewritten as equivalent JSON; comments and formatting are not retained")} else {None}});
                match c.kind {
                    Kind::Server => {
                        row["entry"] = json!(server_entry(c.record.desired.as_ref()));
                        if let Some(hook) = hooks::settings_hook(c.record.desired.as_ref()) {
                            row["prompt_hook"] = json!(hook);
                        }
                    }
                    Kind::Approvals => {
                        row["permission_rules"] = json!(setting_rules(c.record.desired.as_ref()));
                        row["prompt_hook"] = json!(hooks::settings_hook(c.record.desired.as_ref()));
                        if c.record
                            .desired
                            .as_ref()
                            .is_some_and(records_enabled_mcpjson_server)
                        {
                            row["enabled_mcpjson_server"] = json!(true);
                        }
                    }
                    Kind::PromptHook => row["prompt_hook"] = json!(c.record.desired),
                    Kind::Definition => {
                        row["definition"] = json!(c.after);
                        row["entry"] = json!(c.launch);
                        if c.after.is_some() {
                            row["prompt_hook"] = json!(self.context.prompt_hook);
                        }
                    }
                }
                row
            }).collect::<Vec<_>>(),
            "launch_note":(self.scope == super::Scope::Project && !self.remove).then(|| format!(
                "Project files name {} for PATH lookup so they can be shared; agents must find it on PATH (installed at {})",
                self.context.product, self.context.program.display())),
            "host_action":"Trust/reload the agent and inspect its MCP server list; a file write does not establish a live connection"})
    }

    fn approval_report(&self) -> Option<Value> {
        if self.remove {
            return None;
        }
        let approved = self.approvals.values().next()?;
        let same = self.approvals.values().all(|value| value == approved);
        // Other permission rules only exist for Claude Code.
        let report = |agents: Vec<&String>, approved: &[String]| {
            let (kept, rules): (&[String], &[String]) = if agents.iter().any(|id| *id == "claude") {
                (&self.kept_by_other_rules, &self.other_rules)
            } else {
                (&[], &[])
            };
            json!({"agents":agents,"approved":approved,
                "ask":self.context.tools.iter().filter(|t| !approved.contains(&t.name) && !kept.contains(&t.name)).map(|t| &t.name).collect::<Vec<_>>(),
                "approved_by_other_rules":kept,"other_rules":rules})
        };
        if same && (self.approvals.len() == 1 || self.kept_by_other_rules.is_empty()) {
            return Some(report(self.approvals.keys().collect(), approved));
        }
        let per_agent: Vec<_> = self
            .approvals
            .iter()
            .map(|(id, approved)| report(vec![id], approved))
            .collect();
        let mut value = per_agent.first()?.clone();
        value["per_agent"] = Value::Array(per_agent);
        Some(value)
    }
    /// Apply only after caller confirmation; refuses concurrent file changes.
    ///
    /// # Errors
    /// Returns an error on lock contention, changed reviewed files or publication
    /// failure. A partial-publication error identifies completed and pending agents.
    pub fn apply(self) -> Result<Value> {
        let mut locks = Vec::new();
        // Stable path order avoids cross-process deadlocks and protects entries
        // shared by multiple products/surfaces using this library.
        let paths: BTreeSet<_> = self.changes.iter().map(|c| c.path.clone()).collect();
        for path in paths {
            locks.push(storage::lock(
                &self.context.state,
                &storage::identity(&path),
            )?);
        }
        self.check_inputs()?;
        if self.unchanged() {
            return Ok(self.result("unchanged"));
        }
        let mut completed = Vec::new();
        for (index, change) in self.changes.iter().enumerate() {
            if let Err(error) = self.publish(change) {
                return Err(Error::Partial {
                    completed,
                    pending: self.changes[index..]
                        .iter()
                        .flat_map(|change| change.agents.clone())
                        .collect(),
                    source: Box::new(error),
                });
            }
            completed.extend(change.agents.clone());
        }
        Ok(self.result("applied"))
    }

    /// Recheck a retained plan before the consumer begins another setup phase.
    /// Publication checks these inputs again under the destination locks.
    ///
    /// # Errors
    /// Returns an error if reviewed configuration or ownership bytes changed.
    pub fn check_inputs(&self) -> Result<()> {
        for change in &self.changes {
            Self::validate(change)?;
        }
        Ok(())
    }

    fn result(&self, status: &str) -> Value {
        let mut result = self.review();
        result["status"] = json!(status);
        result["applied"] = json!(true);
        result["configuration_written"] = json!(self.changes.iter().any(|c| c.before != c.after));
        result["registration_verified"] = json!(true);
        result["connected"] = Value::Null;
        result
    }

    /// Run the trusted catalog check before publishing a changed install plan.
    ///
    /// # Errors
    /// Returns a catalog check error without changing any registrations.
    pub fn preflight(&self, policy: SetupPolicy) -> Result<()> {
        if !self.remove && !self.unchanged() {
            let _observed = policy
                .catalog_observer
                .map(|observe| observe(&self.context.program));
            super::check_catalog(&self.context)?;
        }
        Ok(())
    }
    fn validate(change: &Change) -> Result<()> {
        let legacy_changed = match &change.legacy_ledger {
            Some((legacy_path, legacy_before)) => {
                storage::read(legacy_path)?.as_deref() != Some(legacy_before.as_str())
            }
            None => false,
        };
        if storage::read(&change.path)? != change.before
            || storage::read(&change.ledger)? != change.ledger_before
            || legacy_changed
        {
            return Err(Error::Conflict(format!(
                "Configuration changed after review: {}; run setup again",
                change.path.display()
            )));
        }
        Ok(())
    }
    fn publish(&self, change: &Change) -> Result<()> {
        // Apply already checked fresh bytes under the lock; a change that
        // writes nothing needs no second identical read.
        if self.settled(change) {
            return Ok(());
        }
        Self::validate(change)?;
        let mut record = change.record.clone();
        record.pending = true;
        let pending =
            serde_json::to_string_pretty(&record).map_err(|e| Error::invalid(e.to_string()))?;
        storage::write(
            &change.ledger,
            &pending,
            true,
            change.ledger_before.as_deref(),
        )?;
        // Recheck host bytes after recording intent, before replacing the file.
        if storage::read(&change.path)? != change.before {
            return Err(Error::Conflict(
                "Host configuration changed during setup".into(),
            ));
        }
        if change.before != change.after {
            match &change.after {
                Some(after) => {
                    storage::write(&change.path, after, false, change.before.as_deref())?;
                }
                // Only a whole owned file is removed rather than edited.
                None if change.kind == Kind::Definition => {
                    storage::remove(&change.path)?;
                }
                None => {}
            }
        }
        if storage::read(&change.path)? != change.after {
            return Err(Error::invalid("Registration verification failed"));
        }
        if storage::read(&change.ledger)?.as_deref() != Some(&pending) {
            return Err(Error::Conflict(
                "Setup ownership changed during publication; review it before repair".into(),
            ));
        }
        if self.remove {
            storage::remove(&change.ledger)?;
            return Self::retire_legacy(change);
        }
        record.previous = record.desired.clone();
        record.pending = false;
        storage::write(
            &change.ledger,
            &serde_json::to_string_pretty(&record).map_err(|e| Error::invalid(e.to_string()))?,
            true,
            Some(&pending),
        )?;
        Self::retire_legacy(change)
    }

    /// Remove an earlier per-user record once the project holds its own.
    fn retire_legacy(change: &Change) -> Result<()> {
        if let Some((legacy, _)) = &change.legacy_ledger {
            match storage::remove(legacy) {
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        Ok(())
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
    let (approvals, remembered) = select_approvals(context, options, inputs, policy);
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
            let change = definition_change(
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
            .extend(other_scope(context, id, options.scope, inputs));
        if let Some(existing) = plan.changes.iter_mut().find(|c| c.path == destination.path) {
            if !existing.agents.contains(id) {
                existing.agents.push(id.clone());
            }
            continue;
        }
        plan.changes.extend(server_change(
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

/// The approvals each selected approval agent writes, and the absent tools it
/// keeps unapproved. Removal writes no approvals; remembered tools are read
/// even for an empty catalog, which still records them.
fn select_approvals(
    context: &Context,
    options: &Options,
    inputs: &Inputs,
    policy: SetupPolicy,
) -> (BTreeMap<String, Vec<String>>, BTreeMap<String, Vec<String>>) {
    let mut approvals = BTreeMap::new();
    let mut remembered = BTreeMap::new();
    for agent in agents::APPROVALS
        .iter()
        .filter_map(|id| options.agents.iter().find(|agent| agent.as_str() == *id))
    {
        let selection = approved(
            context,
            options,
            std::slice::from_ref(agent),
            inputs,
            policy,
            false,
        );
        if !context.tools.is_empty() && selection.active && !options.remove {
            approvals.insert(agent.clone(), selection.approved);
        }
        remembered.insert(agent.clone(), selection.remembered);
    }
    (approvals, remembered)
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
            claude_other_rules(context, options, claude, inputs, project_ledger_dir)?;
    }
    if options.agents.iter().any(|id| id == "claude")
        && let Some(change) = claude_approvals(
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

/// The agent's registration in the scope not being configured, which the host
/// may load alongside or instead of this one. `None` when that file is absent.
fn other_scope(context: &Context, id: &str, scope: Scope, inputs: &Inputs) -> Option<Value> {
    let other_scope = if scope == Scope::Project {
        Scope::User
    } else {
        Scope::Project
    };
    let other = agents::destination(context, id, other_scope).ok()?;
    let status = match inputs.exists(&other.path) {
        Ok(true) => {
            match inputs
                .document(&other.path, other.format)
                .and_then(|doc| doc.entry(other.key, &context.product))
            {
                Ok(Some(_)) => "registration exists; host scope precedence applies",
                Ok(None) => "no registration",
                Err(_) => "invalid configuration; host loading may fail",
            }
        }
        Ok(false) => return None,
        Err(_) => "unreadable configuration; host loading is unverified",
    };
    Some(json!({"agent":id,"scope":other_scope,"path":other.path,"status":status}))
}

pub(super) fn server_entry(value: Option<&Value>) -> Option<&Value> {
    let value = value?;
    if value.get("prompt_hook").is_some() || value.get("mcp").is_some() {
        value.get("mcp").filter(|v| !v.is_null())
    } else {
        Some(value)
    }
}

pub(super) fn gemini_record(server: Option<Value>, prompt_hook: Option<Value>) -> Option<Value> {
    match (server, prompt_hook) {
        (None, None) => None,
        (Some(server), None) => Some(server),
        (Some(server), Some(hook)) => Some(json!({"mcp": server, "prompt_hook": hook})),
        (None, Some(hook)) => Some(json!({"prompt_hook": hook})),
    }
}

fn edited_server(record: &storage::Record, current: Option<&Value>) -> bool {
    current.is_some()
        && current != server_entry(record.desired.as_ref())
        && !(record.pending && current == server_entry(record.previous.as_ref()))
}

/// The server-entry change for one destination file, refusing entries setup
/// does not own. `None` when removing an entry that is already absent.
fn server_change(
    context: &Context,
    options: &Options,
    destination: agents::Destination,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<Change>> {
    let before = inputs.read(&destination.path)?;
    if !options.remove
        && destination.surfaces.iter().any(|host| host == "opencode")
        && let Some(source) = before.as_deref()
        && crate::entries::opencode_v2_file(source, destination.format)?
    {
        return Err(Error::selection(
            "OpenCode 2.x configuration uses mcp.servers; configure it manually instead of using OpenCode 1.x setup",
        ));
    }
    let desired = (!options.remove).then_some(destination.entry);
    // One edit yields both the observed entry and the reviewed result.
    let (current, mut after) = inputs
        .document(&destination.path, destination.format)?
        .edit(destination.key, &context.product, desired.as_ref())?;
    let ledger = read_ledger(context, &destination.path, inputs, project_ledger_dir)?;
    let owned = ledger.record.as_ref();
    if let Some(record) = owned {
        if edited_server(record, current.as_ref()) {
            return Err(Error::Conflict(format!(
                "Owned {} entry was edited in {}; resolve it manually",
                context.product,
                destination.path.display()
            )));
        }
    } else if current.is_some() {
        return Err(Error::Conflict(format!(
            "Unowned {} entry in {}; preserve or rename it before setup",
            context.product,
            destination.path.display()
        )));
    }
    let gemini_has_hook = destination.surfaces.iter().any(|s| s == "gemini")
        && (context.prompt_hook.is_some()
            || owned_sides(owned).any(|side| hooks::settings_hook(Some(side)).is_some()));
    let (previous_value, desired_value) = if gemini_has_hook {
        let desired_hook = match context.prompt_hook.as_ref().filter(|_| !options.remove) {
            Some(group) => Some(hooks::gemini_group(context, group)?),
            None => None,
        };
        let document = if before.as_deref() == Some(&after) {
            inputs.document(&destination.path, destination.format)?
        } else {
            std::rc::Rc::new(crate::document::Prepared::parse(
                after.clone(),
                destination.format,
            )?)
        };
        let hook = hooks::gemini(&document, owned, desired_hook.as_ref())?;
        if let Some(groups) = hook.groups_for_edit() {
            after = document.edit_settings(None, Some(groups))?;
        }
        (
            gemini_record(current.clone(), hook.observed),
            gemini_record(desired, hook.owned.filter(|_| !options.remove)),
        )
    } else {
        (current.clone(), desired)
    };
    // An absent removal is a genuine no-op, including no ownership file.
    if options.remove && current.is_none() && owned.is_none() {
        return Ok(None);
    }
    let after = if options.remove && before.is_none() {
        None
    } else {
        Some(after)
    };
    let (record, ownership) = next_record(
        context,
        &destination.path,
        owned,
        previous_value,
        desired_value,
        ledger.legacy.is_some(),
        project_ledger_dir,
    );
    Ok(Some(Change {
        kind: Kind::Server,
        agents: destination.surfaces,
        path: destination.path,
        before,
        after,
        ledger: ledger.path,
        ledger_before: ledger.before,
        legacy_ledger: ledger.legacy,
        record,
        ownership,
        launch: None,
    }))
}

/// Keep exact shared definitions unowned. Legacy upgrades remain material
/// changes and require review. Absent unowned removals are no-ops.
#[expect(
    clippy::too_many_arguments,
    reason = "composes host definition rendering with ownership and ledger relocation"
)]
fn definition_change(
    host: &agents::ConfigHost,
    context: &Context,
    options: &Options,
    approved: &[String],
    remembered: &[String],
    write_approvals: bool,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<Change>> {
    let path = agents::definition_path(host, context, options.scope, options.remove)?;
    let before = inputs.read(&path)?;
    let ledger = read_ledger(context, &path, inputs, project_ledger_dir)?;
    let current = before.clone().map(Value::String);
    // A fresh checkout can hold a definition an older release committed, with
    // no ownership record; compare it in the form this release writes.
    let generated = before
        .as_deref()
        .map(|text| agents::definition_in_current_form(context, text))
        .transpose()?;
    let connection_only = !options.remove
        && !chooses_approvals(options)
        && !options.tool_permissions
        && options.scope == Scope::Project
        && context.prompt_hook.is_none()
        && ledger.record.is_none()
        && before
            .as_deref()
            .is_some_and(|source| matching_connection(context, source))
        && agents::launch_command(context, options.scope)? == context.product;
    let after = if connection_only {
        before.clone()
    } else if options.remove {
        None
    } else {
        let render = |record_offered| {
            agents::definition(
                host,
                context,
                options.scope,
                approved,
                remembered,
                record_offered,
            )
        };
        // Preserve the legacy shape until the user chooses approvals again.
        let legacy = match &ledger.record {
            Some(record) => record
                .desired
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|text| agents::definition_unapproved(text).is_none()),
            None => generated.is_some() && generated == Some(render(false)?),
        };
        Some(render(
            write_approvals && (chooses_approvals(options) || !legacy),
        )?)
    };
    // Keep matching shared bytes in the reviewed input set. A fresh checkout
    // can use them without acquiring permission to update or remove them.
    let borrowed = ledger.record.is_none() && before.is_some() && before == after;
    let desired = after.clone().map(Value::String);
    match &ledger.record {
        Some(record) if edited(record, current.as_ref()) => {
            return Err(Error::Conflict(format!(
                "Kept edited definition {}. Review connection, hooks and permissions before updating registration",
                path.display()
            )));
        }
        None if current.is_some() && generated != after => {
            return Err(Error::Conflict(format!(
                "Kept unowned definition {}. Review connection, hooks and permissions with the publisher before changing registration",
                path.display()
            )));
        }
        _ => {}
    }
    if options.remove && current.is_none() && ledger.record.is_none() {
        return Ok(None);
    }
    let (record, ownership) = next_record(
        context,
        &path,
        ledger.record.as_ref(),
        current,
        desired,
        ledger.legacy.is_some(),
        project_ledger_dir,
    );
    Ok(Some(Change {
        kind: Kind::Definition,
        launch: if options.remove {
            None
        } else {
            Some(
                json!({"command":agents::launch_command(context, options.scope)?,"args":context.arguments}),
            )
        },
        agents: vec![host.id.into()],
        record,
        path,
        before,
        after,
        ledger: ledger.path,
        ledger_before: ledger.before,
        legacy_ledger: ledger.legacy,
        ownership: if borrowed {
            OwnershipChange::Unchanged
        } else {
            ownership
        },
    }))
}

/// Whether a shared definition contains only this product's stdio connection.
fn matching_connection(context: &Context, source: &str) -> bool {
    serde_saphyr::from_str::<Value>(source).is_ok_and(|value| {
        value
            == json!({"schema_version":1,"connection":{
                "transport":"stdio","command":context.product,"args":context.arguments
            }})
    })
}

/// Tools left unapproved by this setup that Claude Code still approves through
/// permission rules setup did not write, such as one the user added or a
/// server-wide `mcp__<product>` rule, and those rules. Setup never removes them.
fn claude_other_rules(
    context: &Context,
    options: &Options,
    approved: &[String],
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<(Vec<String>, Vec<String>)> {
    let path = agents::claude_settings(context, options.scope);
    if !inputs.exists(&path)? {
        return Ok((Vec::new(), Vec::new()));
    }
    let current = inputs.document(&path, agents::Format::Json)?.allowed()?;
    // As in claude_approvals: an interrupted publication may own either side.
    let record = read_ledger(context, &path, inputs, project_ledger_dir)?.record;
    let owned: Vec<String> = owned_sides(record.as_ref())
        .flat_map(|rules| setting_rules(Some(rules)))
        .collect();
    let server = format!("mcp__{}", context.product);
    let others: Vec<String> = current
        .into_iter()
        .filter(|rule| !owned.contains(rule))
        .filter(|rule| {
            *rule == server
                || rule
                    .strip_prefix(&server)
                    .is_some_and(|rest| rest.starts_with("__"))
        })
        .collect();
    let covers = |tool: &str| {
        others.iter().any(|rule| {
            *rule == server
                || *rule == format!("{server}__*")
                || *rule == agents::claude_rule(&context.product, tool)
        })
    };
    let kept = context
        .tools
        .iter()
        .map(|tool| &tool.name)
        .filter(|tool| options.remove || !approved.contains(tool))
        .filter(|tool| covers(tool))
        .cloned()
        .collect();
    Ok((kept, others))
}

/// Whether an owned file holds an entry setup neither wrote nor was writing.
fn edited(record: &storage::Record, current: Option<&Value>) -> bool {
    current.is_some()
        && current != record.desired.as_ref()
        && !(record.pending && current == record.previous.as_ref())
}

/// The values an ownership record may own on disk: its desired side and,
/// while an interrupted publication is pending, its previous side.
fn owned_sides(record: Option<&storage::Record>) -> impl Iterator<Item = &Value> {
    record
        .into_iter()
        .flat_map(|r| {
            [
                r.desired.as_ref(),
                r.previous.as_ref().filter(|_| r.pending),
            ]
        })
        .flatten()
}

/// The record a change publishes, keeping an interrupted publication pending,
/// and how its desired value compares with the existing ownership record.
fn next_record(
    context: &Context,
    path: &std::path::Path,
    owned: Option<&storage::Record>,
    previous: Option<Value>,
    desired: Option<Value>,
    migrating_legacy: bool,
    project_ledger_dir: Option<&str>,
) -> (storage::Record, OwnershipChange) {
    let ownership_change = match owned.filter(|record| record.desired == desired) {
        Some(record) if !migrating_legacy && !record.pending && record.previous == desired => {
            OwnershipChange::Unchanged
        }
        Some(_) => OwnershipChange::Repair,
        None => OwnershipChange::Material,
    };
    let record = storage::Record {
        version: 1,
        path: recorded_path(context, path, project_ledger_dir),
        product: context.product.clone(),
        previous,
        desired,
        pending: owned.is_some_and(|r| r.pending),
    };
    (record, ownership_change)
}

fn project_relative(
    context: &Context,
    path: &std::path::Path,
    project_ledger_dir: Option<&str>,
) -> Option<PathBuf> {
    project_ledger_dir?;
    if context.home.starts_with(&context.root) {
        return None;
    }
    path.strip_prefix(&context.root).ok().map(ToOwned::to_owned)
}

fn ledger(context: &Context, path: &std::path::Path) -> PathBuf {
    context
        .state
        .join(&context.product)
        .join(format!("{}.json", storage::identity(path)))
}

fn ledger_path(
    context: &Context,
    path: &std::path::Path,
    project_ledger_dir: Option<&str>,
) -> PathBuf {
    match (
        project_ledger_dir,
        project_relative(context, path, project_ledger_dir),
    ) {
        (Some(dir), Some(relative)) => context
            .root
            .join(dir)
            .join(&context.product)
            .join(format!("{}.json", storage::identity(&relative))),
        _ => ledger(context, path),
    }
}

fn recorded_path(
    context: &Context,
    path: &std::path::Path,
    project_ledger_dir: Option<&str>,
) -> PathBuf {
    project_relative(context, path, project_ledger_dir).unwrap_or_else(|| path.to_owned())
}

/// The per-user record earlier releases kept for a project file, when the
/// consumer now stores project records inside the project.
fn legacy_ledger(
    context: &Context,
    path: &std::path::Path,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<(PathBuf, String)>> {
    if project_relative(context, path, project_ledger_dir).is_none() {
        return Ok(None);
    }
    let legacy = ledger(context, path);
    Ok(inputs.read(&legacy)?.map(|text| (legacy, text)))
}

struct LedgerState {
    path: PathBuf,
    before: Option<String>,
    legacy: Option<(PathBuf, String)>,
    record: Option<storage::Record>,
}

fn read_ledger(
    context: &Context,
    path: &std::path::Path,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<LedgerState> {
    let ledger = ledger_path(context, path, project_ledger_dir);
    let before = inputs.read(&ledger)?;
    // Probe the per-user record even beside a project record, so a migration
    // interrupted after the project record was written still retires it.
    let legacy = legacy_ledger(context, path, inputs, project_ledger_dir)?;
    let record = ownership(
        context,
        path,
        before
            .as_deref()
            .or(legacy.as_ref().map(|(_, text)| text.as_str())),
        project_ledger_dir,
    )?;
    Ok(LedgerState {
        path: ledger,
        before,
        legacy,
        record,
    })
}

/// The product's ownership record for `path`, refusing one for another file.
fn ownership(
    context: &Context,
    path: &std::path::Path,
    ledger: Option<&str>,
    project_ledger_dir: Option<&str>,
) -> Result<Option<storage::Record>> {
    let Some(text) = ledger else {
        return Ok(None);
    };
    let mut record = serde_json::from_str::<storage::Record>(text)
        .map_err(|_| Error::invalid("Invalid setup ownership record; restore it before repair"))?;
    let recorded = recorded_path(context, path, project_ledger_dir);
    let named = record.path == recorded || record.path == path;
    if record.version != 1 || !named || record.product != context.product {
        return Err(Error::Conflict("Mismatched setup ownership record".into()));
    }
    record.path = recorded;
    Ok(Some(record))
}

/// Return approved tool names in catalog order and whether an explicit or saved
/// selection was found, including an empty selection. Explicit choices win;
/// otherwise reuse saved approvals unless resetting, then use catalog defaults.
/// A saved selection keeps the tools it left unapproved; tools it never offered
/// take their catalog default unless `policy.omit_default_approvals` is set.
fn approved(
    context: &Context,
    options: &Options,
    selected_agents: &[String],
    inputs: &Inputs,
    policy: SetupPolicy,
    for_picker: bool,
) -> Approvals {
    let saved = (!options.reset_tool_permissions)
        .then(|| {
            current_approvals(
                context,
                options,
                selected_agents,
                inputs,
                policy.project_ledger_dir,
            )
        })
        .flatten();
    let active = !policy.omit_default_approvals
        || options.approved.is_some()
        || options.reset_tool_permissions
        || saved.is_some();
    // Catalog order, so the review reads the same however the set was found.
    let approved = context
        .tools
        .iter()
        .filter(|tool| match (&options.approved, &saved) {
            (Some(explicit), _) => explicit.contains(&tool.name),
            (None, Some(saved)) => {
                saved.approved.contains(&tool.name)
                    || (!policy.omit_default_approvals
                        && tool.approved
                        && saved
                            .offered
                            .as_ref()
                            .is_some_and(|offered| !offered.contains(&tool.name)))
            }
            (None, None) => (for_picker || active) && tool.approved,
        })
        .map(|t| t.name.clone())
        .collect();
    // Unapproved tools a saved selection offered that left the catalog. Each
    // format records them as offered and never approved, so a tool that
    // returns in a later release keeps the user's unapproval instead of
    // looking new and taking its default. Only a reset forgets them; the
    // picker shows only the current catalog, so choosing there keeps them.
    let remembered = saved
        .as_ref()
        .and_then(|saved| saved.offered.as_ref().map(|offered| (saved, offered)))
        .map_or_else(Vec::new, |(saved, offered)| {
            let mut remembered: Vec<String> = Vec::new();
            for name in offered {
                if !saved.approved.contains(name)
                    && !context.tools.iter().any(|tool| tool.name == *name)
                    && !remembered.contains(name)
                {
                    remembered.push(name.clone());
                }
            }
            remembered
        });
    Approvals {
        approved,
        remembered,
        saved: options.approved.is_some() || saved.is_some(),
        active,
    }
}

/// The tools a setup approves, the absent tools it keeps unapproved, and
/// whether an explicit or saved selection was found.
struct Approvals {
    approved: Vec<String>,
    remembered: Vec<String>,
    saved: bool,
    active: bool,
}

/// Whether this setup chooses approvals rather than reusing a saved selection.
fn chooses_approvals(options: &Options) -> bool {
    options.approved.is_some() || options.reset_tool_permissions
}

/// A selection an earlier setup saved: the tools it approved and, when it
/// recorded them, every tool it offered. Selections saved before setup recorded
/// its offered tools have none, so every unapproved tool stays unapproved.
struct Saved {
    approved: Vec<String>,
    offered: Option<Vec<String>>,
}

/// Approvals an earlier setup left in a publisher definition, Codex entry or Claude settings.
fn current_approvals(
    context: &Context,
    options: &Options,
    selected_agents: &[String],
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Option<Saved> {
    if let Some(host) = selected_agents.iter().find_map(|a| agents::config_host(a))
        && let Ok(path) = agents::definition_path(host, context, options.scope, options.remove)
        && let Some(source) = saved_entry(context, &path, inputs, project_ledger_dir)
        && let Some(source) = source.as_str()
    {
        let (approved, offered) = agents::definition_approvals(source);
        return Some(Saved { approved, offered });
    }
    if selected_agents.iter().any(|a| a == "codex")
        && let Ok(destination) = agents::destination(context, "codex", options.scope)
        && let Some(entry) = saved_entry(context, &destination.path, inputs, project_ledger_dir)
        && let Some(tools) = entry["tools"].as_object()
    {
        // The owned entry names every offered tool, approved or prompting.
        return Some(Saved {
            approved: tools
                .iter()
                .filter(|(_, t)| t["approval_mode"] == "approve")
                .map(|(name, _)| name.clone())
                .collect(),
            offered: Some(tools.keys().cloned().collect()),
        });
    }
    if selected_agents.iter().any(|a| a == "claude") {
        let path = agents::claude_settings(context, options.scope);
        let record = saved_record(context, &path, inputs, project_ledger_dir)?;
        if record
            .desired
            .as_ref()
            .is_some_and(|value| value.is_object() && !records_permission_selection(value))
        {
            return None;
        }
        // Read the stable settings so a user can revoke a rule. Recover a
        // missing file or an approved pending write from the recorded value.
        let rules = if !record.pending && inputs.exists(&path).ok()? {
            inputs
                .document(&path, agents::Format::Json)
                .ok()?
                .allowed()
                .ok()?
        } else {
            setting_rules(record.desired.as_ref())
        };
        let offered = offered_tools(record.desired.as_ref());
        // Offered tools too, so one approved before it left the catalog is not
        // remembered as unapproved.
        return Some(Saved {
            approved: context
                .tools
                .iter()
                .map(|t| &t.name)
                .chain(offered.iter().flatten())
                .filter(|name| rules.contains(&agents::claude_rule(&context.product, name)))
                .cloned()
                .collect(),
            offered,
        });
    }
    None
}

fn saved_entry(
    context: &Context,
    path: &std::path::Path,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Option<Value> {
    saved_record(context, path, inputs, project_ledger_dir)?.desired
}

fn saved_record(
    context: &Context,
    path: &std::path::Path,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Option<storage::Record> {
    read_ledger(context, path, inputs, project_ledger_dir)
        .ok()?
        .record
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

/// Claude Code permission rules for the approved tools. Setup owns only the
/// rules it added; a rule the user already had is left alone and never removed.
#[expect(
    clippy::too_many_lines,
    reason = "one reconciliation of Claude permission rules, prompt hooks, server approval and ledger relocation"
)]
fn claude_approvals(
    context: &Context,
    options: &Options,
    approved: &[String],
    remembered: &[String],
    write_approvals: bool,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<Change>> {
    let path = agents::claude_settings(context, options.scope);
    let before = inputs.read(&path)?;
    let ledger = read_ledger(context, &path, inputs, project_ledger_dir)?;
    let record = ledger.record.as_ref();
    let owned = owned_claude_rules(record);
    let desired: Vec<String> = if options.remove {
        Vec::new()
    } else {
        approved
            .iter()
            .map(|tool| agents::claude_rule(&context.product, tool))
            .collect()
    };
    if record.is_none() && (options.remove || (!write_approvals && context.prompt_hook.is_none())) {
        return Ok(None);
    }
    let source = before.as_deref().unwrap_or("{}\n");
    let stale: Vec<String> = owned
        .iter()
        .filter(|rule| !desired.contains(rule))
        .cloned()
        .collect();
    let document = inputs.document(&path, agents::Format::Json)?;
    let (current, rules) = document.plan_allow_list(&stale, &desired)?;
    let hook = hooks::claude(
        &document,
        record,
        context.prompt_hook.as_ref().filter(|_| !options.remove),
    )?;
    let edited = document.edit_settings(
        rules.as_deref().map(|rules| ("allow", rules)),
        hook.groups_for_edit(),
    )?;
    let owned_enabled = owned_sides(record).any(records_enabled_mcpjson_server);
    let enable_server = !desired.is_empty() || hook.owned.is_some();
    let (edited, now_enabled) = apply_claude_mcpjson_approval(
        context,
        options,
        &path,
        before.as_deref(),
        edited,
        owned_enabled,
        record.is_some_and(|r| r.pending),
        enable_server,
    )?;
    let now_owned: Vec<String> = desired
        .iter()
        .filter(|rule| owned.contains(rule) || !current.contains(rule))
        .cloned()
        .collect();
    let after = if before.is_none() && edited == source {
        None
    } else {
        Some(edited)
    };
    // Preserve an empty selection for a known catalog. Settings that only
    // managed a hook leave the first future catalog free to propose defaults.
    let recorded_selection = owned_sides(record).any(records_permission_selection);
    // A selection also records the tools it offered, so a later setup can
    // approve tools added since by default. A selection saved without them
    // keeps its shape until the user chooses approvals again.
    let recorded_offered = record.and_then(|r| offered_tools(r.desired.as_ref()));
    let previous_selection = match (recorded_selection, recorded_offered) {
        (false, _) => Selection::None,
        (true, None) => Selection::Unrecorded,
        (true, Some(offered)) => Selection::Offered(offered),
    };
    let desired = (!options.remove).then(|| {
        let selection = match &previous_selection {
            Selection::None if !write_approvals => Selection::None,
            Selection::Unrecorded if !chooses_approvals(options) => Selection::Unrecorded,
            // Remembered tools left the catalog unapproved and get no rule.
            _ => Selection::Offered(
                context
                    .tools
                    .iter()
                    .map(|t| t.name.clone())
                    .chain(remembered.iter().cloned())
                    .collect(),
            ),
        };
        settings_record(&now_owned, hook.owned, selection, now_enabled)
    });
    let previous =
        record.map(|_| settings_record(&owned, hook.observed, previous_selection, owned_enabled));
    let (record, ownership) = next_record(
        context,
        &path,
        record,
        previous,
        desired,
        ledger.legacy.is_some(),
        project_ledger_dir,
    );
    Ok(Some(Change {
        kind: Kind::Approvals,
        agents: vec!["claude".into()],
        record,
        path,
        before,
        after,
        ledger: ledger.path,
        ledger_before: ledger.before,
        legacy_ledger: ledger.legacy,
        ownership,
        launch: None,
    }))
}

/// What a Claude settings record says about tool approvals.
enum Selection {
    /// No saved selection; the record only tracks a hook, if any.
    None,
    /// A selection saved without the tools it offered.
    Unrecorded,
    /// A selection with every tool it offered.
    Offered(Vec<String>),
}

/// The owned Claude settings value for a selection, any hook, and project server approval.
fn settings_record(
    rules: &[String],
    hook: Option<Value>,
    selection: Selection,
    enabled_server: bool,
) -> Value {
    let mut value = match selection {
        Selection::None => json!({}),
        Selection::Unrecorded if hook.is_none() && !enabled_server => return json!(rules),
        Selection::Unrecorded => json!({"permission_rules":rules}),
        Selection::Offered(offered) => json!({"permission_rules":rules,"tools":offered}),
    };
    if let Some(hook) = hook {
        value["prompt_hook"] = hook;
    }
    if enabled_server {
        value["enabled_mcpjson_server"] = json!(true);
    }
    value
}

fn owned_claude_rules(record: Option<&storage::Record>) -> Vec<String> {
    // An interrupted publication may have written either side of the record.
    let mut owned = record.map_or_else(Vec::new, |r| setting_rules(r.desired.as_ref()));
    if let Some(r) = record.filter(|r| r.pending) {
        for rule in setting_rules(r.previous.as_ref()) {
            if !owned.contains(&rule) {
                owned.push(rule);
            }
        }
    }
    owned
}

fn records_enabled_mcpjson_server(value: &Value) -> bool {
    value["enabled_mcpjson_server"] == true
}

#[expect(
    clippy::too_many_arguments,
    reason = "maps Claude project enabledMcpjsonServers ownership transitions cleanly"
)]
fn apply_claude_mcpjson_approval(
    context: &Context,
    options: &Options,
    path: &std::path::Path,
    before: Option<&str>,
    edited: String,
    owned_enabled: bool,
    record_pending: bool,
    enable_server: bool,
) -> Result<(String, bool)> {
    if options.scope != Scope::Project {
        return Ok((edited, owned_enabled));
    }
    if options.remove || !enable_server {
        if owned_enabled {
            let (_, edited) = crate::document::list_item(
                &edited,
                "enabledMcpjsonServers",
                &context.product,
                false,
            )?;
            return Ok((edited, false));
        }
        return Ok((edited, false));
    }
    if let Some(raw) = before
        && let Ok(Value::Object(settings)) = serde_json::from_str::<Value>(raw)
    {
        let mut rejected = BTreeSet::new();
        crate::claude::collect_rejected_mcp_servers(&settings, &mut rejected)?;
        if rejected.contains(&context.product) {
            return Err(Error::Conflict(format!(
                "Claude Code rejects {} in {}; remove it from disabledMcpjsonServers or disabledMcpServers before setup",
                context.product,
                path.display()
            )));
        }
    }
    let (was, edited) =
        crate::document::list_item(&edited, "enabledMcpjsonServers", &context.product, true)?;
    if owned_enabled && !was && !record_pending && before.is_some() {
        return Err(Error::Conflict(format!(
            "Owned {} approval was removed from enabledMcpjsonServers in {}; resolve it manually or run setup with --remove",
            context.product,
            path.display()
        )));
    }
    Ok((edited, owned_enabled || !was))
}

fn records_permission_selection(value: &Value) -> bool {
    value.is_array() || value.get("permission_rules").is_some()
}

/// The tools a Claude settings record offered, absent from older records.
fn offered_tools(value: Option<&Value>) -> Option<Vec<String>> {
    serde_json::from_value(value?.get("tools")?.clone()).ok()
}

fn setting_rules(value: Option<&Value>) -> Vec<String> {
    value
        .map(|v| {
            if v.is_array() {
                v
            } else {
                &v["permission_rules"]
            }
        })
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// A concise human report over the same metadata exposed to JSON callers.
#[must_use]
pub fn human(value: &Value) -> String {
    if value["cancelled_by_user"] == true {
        return "Setup cancelled".into();
    }
    if value["applied"] == true
        && value["status"] == "unchanged"
        && value["operation"] == "install or repair"
        && value["version_requirements"]
            .as_array()
            .is_some_and(Vec::is_empty)
        && value["other_scopes"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["status"] == "no registration"))
    {
        return "Agent registration unchanged.".into();
    }
    let mut lines = vec![format!(
        "{} MCP setup · {} · {} scope",
        value["product"].as_str().unwrap_or(""),
        value["operation"].as_str().unwrap_or(""),
        value["scope"].as_str().unwrap_or("")
    )];
    if let Some(note) = value["launch_note"].as_str() {
        lines.push(format!("  {note}"));
    }
    for requirement in value["version_requirements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("  {requirement}"));
    }
    let scope = if value["scope"] == "user" {
        Scope::User
    } else {
        Scope::Project
    };
    for row in value["registrations"].as_array().into_iter().flatten() {
        registration_lines(row, scope, &mut lines);
    }
    approval_lines(&value["tool_approvals"], &mut lines);
    for row in value["other_scopes"].as_array().into_iter().flatten() {
        if row["status"] != "no registration" {
            lines.push(format!(
                "  Other scope {}: {} ({})",
                row["agent"].as_str().unwrap_or(""),
                row["path"].as_str().unwrap_or(""),
                row["status"].as_str().unwrap_or("")
            ));
        }
    }
    if value["applied"] == true {
        lines.push(
            "Configuration verified. Trust/reload your agent and check its MCP server list.".into(),
        );
    }
    lines
        .join("\n")
        .chars()
        .flat_map(|c| {
            if c.is_control() && c != '\n' {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

/// A short review for a confirmation form or terminal. `human` carries detail.
#[must_use]
pub fn summary(value: &Value) -> String {
    use std::fmt::Write as _;
    let label = |value: &Value| -> String {
        value
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(256)
            .map(|ch| if ch.is_control() { '�' } else { ch })
            .collect()
    };
    let names = |value: &Value| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .map(label)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!(
        "{} MCP setup · {} · {} scope at {}.\n",
        label(&value["product"]),
        label(&value["operation"]),
        label(&value["scope"]),
        label(&value["root"])
    );
    for row in value["registrations"].as_array().into_iter().flatten() {
        let agents = names(&row["agents"]);
        let change = if row["pending_recovery"] == true {
            "resume".into()
        } else {
            label(&row["change"])
        };
        let _ = writeln!(out, "  {agents}: {change} {}", label(&row["path"]));
        if row["change"] == "write" || row["pending_recovery"] == true {
            if let Some(launch) = launch_line(&row["entry"]) {
                let _ = writeln!(out, "    {launch}");
            }
            let event = hooks::event_label(row["agents"].as_array().map_or(&[], Vec::as_slice));
            for command in prompt_hook_commands(row) {
                let _ = writeln!(out, "    {event}: {command:?}");
            }
        }
        if row["format_note"].is_string() && row["change"] == "write" {
            let _ = writeln!(out, "    {}", label(&row["format_note"]));
        }
    }
    let approvals = &value["tool_approvals"];
    let groups = approvals["per_agent"]
        .as_array()
        .map_or(std::slice::from_ref(approvals), Vec::as_slice);
    for group in groups.iter().filter(|group| group.is_object()) {
        let count = |key: &str| group[key].as_array().map_or(0, Vec::len);
        let agents = names(&group["agents"]);
        let _ = writeln!(
            out,
            "Tools for {agents}: {} approved by setup, {} ask each time, {} allowed by other rules.",
            count("approved"),
            count("ask"),
            count("approved_by_other_rules")
        );
        for (key, label) in [
            ("approved", "Approved by setup"),
            ("approved_by_other_rules", "Allowed by other rules"),
        ] {
            if let Some(tools) = group[key].as_array().filter(|tools| !tools.is_empty()) {
                let tools = tools
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|tool| format!("{tool:?}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let _ = writeln!(out, "  {label}: {tools}");
            }
        }
    }
    let others = value["other_scopes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["status"] != "no registration")
        .count();
    if others > 0 {
        let _ = writeln!(out, "Other scope diagnostics: {others}.");
    }
    out
}

/// One registration's path, change, launch command and notes.
fn registration_lines(row: &Value, scope: Scope, lines: &mut Vec<String>) {
    lines.push(format!(
        "  {}: {} {}",
        row["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        row["change"].as_str().unwrap_or(""),
        row["path"].as_str().unwrap_or("")
    ));
    let event = hooks::event_label(row["agents"].as_array().map_or(&[], Vec::as_slice));
    for command in prompt_hook_commands(row) {
        lines.push(format!("    {event}: {command:?}"));
    }
    let entry = &row["entry"];
    if let Some(launch) = launch_line(entry) {
        lines.push(format!("    {launch}"));
    }
    if let Some(directory) = entry["cwd"].as_str() {
        lines.push(format!("    Folder: {directory}"));
    }
    if row["definition"].is_string()
        && let Some(host) = row["agents"][0].as_str().and_then(agents::config_host)
    {
        lines.push(format!("    {}", host.publish(scope)));
    }
    if let Some(rules) = row["permission_rules"].as_array() {
        lines.push(format!(
            "    Permission rules added by setup: {}",
            rules.len()
        ));
    }
    if let Some(note) = row["format_note"].as_str() {
        lines.push(format!("    {note}"));
    }
}

fn prompt_hook_commands(row: &Value) -> Vec<&str> {
    if let Some(items) = row["prompt_hook"]["hooks"].as_array() {
        items
            .iter()
            .filter_map(|hook| hook["command"].as_str())
            .collect()
    } else if let Some(items) = row["prompt_hook"].as_array() {
        items
            .iter()
            .filter_map(|hook| hook["command"].as_str())
            .collect()
    } else {
        Vec::new()
    }
}

fn launch_line(entry: &Value) -> Option<String> {
    let argv: Vec<_> = if let Some(command) = entry["command"].as_array() {
        command.iter().filter_map(Value::as_str).collect()
    } else {
        let program = entry["command"]
            .as_str()
            .or_else(|| entry["cmd"].as_str())?;
        std::iter::once(program)
            .chain(
                entry["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            )
            .collect()
    };
    (!argv.is_empty()).then(|| {
        format!(
            "Launch: {}",
            argv.iter()
                .map(|arg| format!("{arg:?}"))
                .collect::<Vec<_>>()
                .join(" ")
        )
    })
}

/// Which tools run without asking, for the agents setup writes approvals to.
fn approval_lines(approvals: &Value, lines: &mut Vec<String>) {
    if let Some(per_agent) = approvals["per_agent"].as_array() {
        for approval in per_agent {
            approval_lines(approval, lines);
        }
        return;
    }
    if approvals["agents"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        let names = |key: &str| -> Vec<&str> {
            approvals[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect()
        };
        let (approved, ask) = (names("approved"), names("ask"));
        lines.push(format!(
            "  Tool permissions ({}): {} of {} tools run without asking",
            names("agents").join(", "),
            approved.len(),
            approved.len() + ask.len()
        ));
        lines.push(format!(
            "    Ask each time: {}",
            if ask.is_empty() {
                "none".to_owned()
            } else {
                ask.join(", ")
            }
        ));
        let kept = names("approved_by_other_rules");
        if !kept.is_empty() {
            lines.push(format!(
                "    Still run without asking in Claude Code, through rules setup did not write ({}): {}",
                names("other_rules").join(", "),
                kept.join(", ")
            ));
        }
    }
}

/// The permissions page: every tool, with the current or default approvals
/// marked. `None` means the user cancelled.
fn permissions(
    context: &Context,
    options: &Options,
    inputs: &Inputs,
    policy: SetupPolicy,
) -> Result<Option<Vec<String>>> {
    let Approvals {
        approved: marked,
        saved,
        ..
    } = approved(context, options, &options.agents, inputs, policy, true);
    let source = if saved {
        "Saved selection. Use --reset-tool-permissions to restore current defaults."
    } else {
        "Current product defaults."
    };
    let marked: Vec<&str> = marked.iter().map(String::as_str).collect();
    let choices = context
        .tools
        .iter()
        .map(|tool| {
            let mut choice =
                canonic_tui_kit::picker::Choice::new(tool.name.clone(), tool.name.clone());
            choice.detail.clone_from(&tool.description);
            choice
        })
        .collect();
    Ok(canonic_tui_kit::runtime::prompts::choose_many(
        "Tool permissions",
        &format!(
            "{source} Marked tools run without asking in Claude Code, Codex and the agents Hub publishes to; unmarked tools ask each time. Other agents keep their own approval settings."
        ),
        choices,
        &marked,
        0,
        "continue",
    )?)
}

/// One multiple-choice list of agents with each one's registration status.
/// Space marks, Enter continues once one is marked; `None` changes nothing.
fn select_agents(
    context: &Context,
    options: &Options,
    inputs: &Inputs,
) -> Result<Option<Vec<String>>> {
    let choices = agents::catalog()
        .map(|(id, _)| {
            let status = inspect_inputs(context, id, options.scope, options.remove, inputs);
            let mut choice = canonic_tui_kit::picker::Choice::new(&status.id, &status.id);
            choice.detail = status.detail;
            choice.disabled = status.unavailable;
            choice
        })
        .collect();
    let defaults = super::detection::defaults(context, options);
    let marked: Vec<&str> = defaults.iter().map(String::as_str).collect();
    Ok(canonic_tui_kit::runtime::prompts::setup::agents(
        choices,
        &marked,
        options.remove,
    )?)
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

/// Guided selection and confirmation. JSON and pipes never prompt; explicit
/// selection with `yes` can apply without terminal confirmation.
///
/// # Errors
/// Returns an error for invalid selections, unavailable confirmation, failed
/// catalog checks, terminal I/O, preparation conflicts or publication failures.
pub fn run(context: &Context, options: Options, machine: bool) -> Result<Value> {
    run_with_policy(context, options, machine, SetupPolicy::default())
}

/// Run shared setup under consumer-selected authorization and launch policy.
///
/// # Errors
/// Returns setup, confirmation, catalog and publication failures as [`run`] does.
pub fn run_with_policy(
    context: &Context,
    options: Options,
    machine: bool,
    policy: SetupPolicy,
) -> Result<Value> {
    let session = PreparationSession::new(context, options.scope, policy);
    let interactive = !machine && io::stdin().is_terminal() && io::stdout().is_terminal();
    let Some(options) = session.select(options, interactive)? else {
        return Ok(json!({"cancelled_by_user":true}));
    };
    let plan = session.prepare(&options)?;
    drop(session);
    if options.dry_run {
        return Ok(plan.review());
    }
    let ask = plan.requires_confirmation() && !options.yes;
    if ask && !interactive {
        return Err(Error::ConfirmationRequired(
            if policy.authorization == Authorization::TerminalOnly {
                "Setup needs terminal confirmation to authorize registrations and tool approvals; --dry-run --json inspects selected changes without writes".into()
            } else {
                "Setup needs terminal confirmation or --yes; --dry-run --json inspects selected changes without writes".into()
            },
        ));
    }
    if ask {
        writeln!(io::stdout().lock(), "{}", summary(&plan.review()))?;
        if !canonic_tui_kit::runtime::prompts::setup::confirm(
            "Apply this setup? Cancel keeps your configuration.",
        )? {
            return Ok(json!({"cancelled_by_user":true}));
        }
    }
    plan.preflight(policy)?;
    plan.apply()
}
