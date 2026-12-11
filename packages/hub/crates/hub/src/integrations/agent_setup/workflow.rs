//! Review and confirmation compose pure codecs with owned host-file publication.
use super::{Context, Error, Options, Result, Scope, agents, document, storage};
use crate::integrations::hosts;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

/// What a change owns in its file: the product's server entry, or the
/// permission rules setup added for its tools.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Server,
    Approvals,
    /// A whole Hub server definition.
    Definition,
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
    legacy: Option<PathBuf>,
    record: storage::Record,
    ownership_unchanged: bool,
}

/// A reviewed plan binds the exact configuration and ownership bytes read.
pub(super) struct Plan {
    context: Context,
    scope: Scope,
    remove: bool,
    changes: Vec<Change>,
    other_scopes: Vec<Value>,
    version_requirements: Vec<&'static str>,
    /// Tools approved without asking, and the selected agents that receive them.
    approved: Vec<String>,
    approval_agents: Vec<String>,
    /// Unmarked tools that Claude Code still approves through permission rules
    /// setup did not write, with those rules.
    kept_by_other_rules: Vec<String>,
    other_rules: Vec<String>,
}
impl Plan {
    /// Review metadata excludes unrelated configuration and credentials.
    #[must_use]
    pub(super) fn review(&self) -> Value {
        let tool_approvals = (!self.remove && !self.approval_agents.is_empty()).then(|| {
            json!({"agents":self.approval_agents,"approved":self.approved,
                "ask":self.context.tools.iter().filter(|t| !self.approved.contains(&t.name) && !self.kept_by_other_rules.contains(&t.name)).map(|t| &t.name).collect::<Vec<_>>(),
                "approved_by_other_rules":self.kept_by_other_rules,"other_rules":self.other_rules})
        });
        json!({"product":self.context.product,"scope":self.scope,"root":self.context.root,
            "operation":if self.remove {"remove"} else {"install or repair"},
            "other_scopes":self.other_scopes,
            "version_requirements":self.version_requirements,
            "tool_approvals":tool_approvals,
            "registrations":self.changes.iter().map(|c| {
                let mut row = json!({"agents":c.agents,"path":c.path,
                "change":if c.before == c.after {"unchanged"} else if self.remove {"remove"} else {"write"},
                "pending_recovery":c.record.pending,
                "format_note":if c.path.extension().is_some_and(|e| e == "yaml") {Some("YAML is rewritten as equivalent JSON; comments and formatting are not retained")} else {None}});
                match c.kind {
                    Kind::Server => row["entry"] = json!(c.record.desired),
                    Kind::Approvals => row["permission_rules"] = json!(c.record.desired),
                    Kind::Definition => row["definition"] = json!(c.after),
                }
                row
            }).collect::<Vec<_>>(),
            "launch_note":(self.scope == super::Scope::Project && !self.remove).then(|| format!(
                "Project files name {} for PATH lookup so they can be shared; agents must find it on PATH (installed at {})",
                self.context.product, self.context.program.display())),
            "host_action":"Trust/reload the agent and inspect its MCP server list; a file write does not establish a live connection"})
    }
    /// Apply only after caller confirmation; refuses concurrent file changes.
    pub(super) fn apply(self) -> Result<Value> {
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
        for change in &self.changes {
            Self::validate(change)?;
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
        let mut result = self.review();
        result["applied"] = json!(true);
        result["registration_verified"] = json!(true);
        result["connected"] = Value::Null;
        Ok(result)
    }
    fn validate(change: &Change) -> Result<()> {
        if storage::read(&change.path)? != change.before
            || storage::read(&change.ledger)? != change.ledger_before
        {
            return Err(Error::Conflict(format!(
                "Configuration changed after review: {}; run setup again",
                change.path.display()
            )));
        }
        Ok(())
    }
    fn publish(&self, change: &Change) -> Result<()> {
        Self::validate(change)?;
        if change.before == change.after && change.ownership_unchanged && !self.remove {
            return Ok(());
        }
        let mut record = change.record.clone();
        record.pending = true;
        let pending = serialize(&record)?;
        if change
            .ledger
            .starts_with(self.context.root.join(PROJECT_LEDGERS))
        {
            crate::integrations::mcp_project::prepare_local(&self.context.root)
                .map_err(|error| Error::invalid(error.to_string()))?;
        }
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
                    storage::safe(&change.path)?;
                    std::fs::remove_file(&change.path)?;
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
            storage::safe(&change.ledger)?;
            std::fs::remove_file(&change.ledger)?;
            return Self::retire_legacy(change);
        }
        record.previous = record.desired.clone();
        record.pending = false;
        storage::write(&change.ledger, &serialize(&record)?, true, Some(&pending))?;
        Self::retire_legacy(change)
    }
    /// Removes the earlier per-user record once the project holds its own.
    fn retire_legacy(change: &Change) -> Result<()> {
        if let Some(legacy) = &change.legacy {
            storage::safe(legacy)?;
            match std::fs::remove_file(legacy) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }
        Ok(())
    }
}

/// An ownership record as stored; a path that is not Unicode cannot be recorded.
fn serialize(record: &storage::Record) -> Result<String> {
    serde_json::to_string_pretty(record)
        .map_err(|_| Error::invalid("Setup ownership record path is not Unicode"))
}

fn validate_options(options: &Options) -> Result<()> {
    if options.reset_tool_permissions && options.remove {
        return Err(Error::selection(
            "--reset-tool-permissions conflicts with --remove",
        ));
    }
    if options.tool_permissions && options.remove {
        return Err(Error::selection(
            "--tool-permissions conflicts with --remove",
        ));
    }
    if options.tool_permissions && options.approved.is_some() {
        return Err(Error::selection(
            "--tool-permissions conflicts with --approve-tool",
        ));
    }
    if options.yes && options.agents.is_empty() {
        return Err(Error::selection(
            "--yes requires explicit --agent selections",
        ));
    }
    Ok(())
}

/// Prepare every selected host before any writes. This function never prompts.
pub(super) fn prepare(context: &Context, options: &Options) -> Result<Plan> {
    if context.product != "hub" {
        return Err(Error::invalid("Unknown setup product"));
    }
    validate_options(options)?;
    if options.approved.as_ref().is_some_and(|tools| {
        tools
            .iter()
            .any(|name| !context.tools.iter().any(|tool| tool.name == *name))
    }) {
        return Err(Error::selection(
            "Unknown --approve-tool; use names from the setup review",
        ));
    }
    if options.agents.is_empty() {
        return Err(Error::selection(
            "Select agents with --agent, or run hub mcp setup in a terminal",
        ));
    }
    let (approved, selected) = approved(context, options);
    let mut plan = Plan {
        context: context.clone(),
        scope: options.scope,
        remove: options.remove,
        changes: Vec::new(),
        other_scopes: Vec::new(),
        version_requirements: if options.remove {
            Vec::new()
        } else {
            options
                .agents
                .iter()
                .filter_map(|id| hosts::get(id)?.version_requirement(options.scope.into()))
                .collect()
        },
        approval_agents: if context.tools.is_empty() || !selected {
            Vec::new()
        } else {
            agents::approval_choices()
                .filter(|id| options.agents.iter().any(|a| a == *id))
                .map(str::to_owned)
                .collect()
        },
        approved,
        kept_by_other_rules: Vec::new(),
        other_rules: Vec::new(),
    };
    for id in &options.agents {
        if id == agents::HUB {
            plan.changes
                .extend(definition_change(context, options, &plan.approved)?);
            continue;
        }
        let mut destination = agents::destination(context, id, options.scope)?;
        if id == "codex" && !context.tools.is_empty() && selected {
            agents::codex_approvals(&mut destination.entry, &context.tools, &plan.approved);
        }
        plan.other_scopes
            .extend(other_scope(context, id, options.scope));
        if let Some(existing) = plan.changes.iter_mut().find(|c| c.path == destination.path) {
            if !existing.agents.contains(id) {
                existing.agents.push(id.clone());
            }
            continue;
        }
        plan.changes
            .extend(server_change(context, options, destination)?);
    }
    if plan.approval_agents.iter().any(|id| id == "claude") {
        (plan.kept_by_other_rules, plan.other_rules) =
            claude_other_rules(context, options, &plan.approved)?;
        if let Some(change) = claude_approvals(context, options, &plan.approved)? {
            plan.changes.push(change);
        }
    }
    Ok(plan)
}

/// What the agent's configuration in the scope not selected holds, when it
/// has a file there.
fn other_scope(context: &Context, id: &str, scope: Scope) -> Option<Value> {
    let other_scope = if scope == Scope::Project {
        Scope::User
    } else {
        Scope::Project
    };
    let other = agents::destination(context, id, other_scope).ok()?;
    let status = match storage::read(&other.path) {
        Ok(Some(text)) => {
            match document::edit(&text, other.format, other.key, &context.product, None) {
                Ok((Some(_), _)) => "registration exists; host scope precedence applies",
                Ok(_) => "no registration",
                Err(_) => "invalid configuration; host loading may fail",
            }
        }
        Ok(None) => return None,
        Err(_) => "unreadable configuration; host loading is unverified",
    };
    Some(json!({"agent":id,"scope":other_scope,"path":other.path,"status":status}))
}

/// The change to the product's server entry in one host file, or `None` when
/// removing an entry that is absent and unowned.
fn server_change(
    context: &Context,
    options: &Options,
    destination: agents::Destination,
) -> Result<Option<Change>> {
    let before = storage::read(&destination.path)?;
    let source = before.as_deref().unwrap_or(match destination.format {
        // JSON is a YAML subset, so an empty YAML file starts as `{}`.
        agents::Format::Json | agents::Format::Jsonc | agents::Format::Yaml => "{}\n",
        agents::Format::Toml => "",
    });
    if !options.remove
        && destination.surfaces.iter().any(|host| host == "opencode")
        && hosts::opencode_v2_file(source, destination.format)?
    {
        return Err(Error::selection(hosts::OPENCODE_V2_REFUSAL));
    }
    let (current, _) = document::edit(
        source,
        destination.format,
        destination.key,
        &context.product,
        None,
    )?;
    let ledger = ledger(context, &destination.path);
    let ledger_before = storage::read(&ledger)?;
    let legacy = legacy_ledger(context, &destination.path)?;
    let owned = ownership(
        context,
        &destination.path,
        ledger_before
            .as_deref()
            .or(legacy.as_ref().map(|(_, text)| text.as_str())),
    )?;
    if let Some(record) = &owned {
        if current.is_some()
            && current != record.desired
            && !(record.pending && current == record.previous)
        {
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
    let desired = (!options.remove).then_some(destination.entry);
    let (_, after) = document::edit(
        source,
        destination.format,
        destination.key,
        &context.product,
        desired.as_ref(),
    )?;
    // An absent removal is a genuine no-op, including no ownership file.
    if options.remove && current.is_none() && owned.is_none() {
        return Ok(None);
    }
    let ownership_unchanged = legacy.is_none()
        && owned
            .as_ref()
            .is_some_and(|r| !r.pending && r.desired == desired && r.previous == desired);
    let after = if options.remove && before.is_none() {
        None
    } else {
        Some(after)
    };
    let record = storage::Record {
        version: 1,
        path: recorded(context, &destination.path),
        product: context.product.clone(),
        previous: current,
        desired,
        pending: owned.as_ref().is_some_and(|r| r.pending),
    };
    Ok(Some(Change {
        kind: Kind::Server,
        agents: destination.surfaces,
        path: destination.path,
        before,
        after,
        ledger,
        ledger_before,
        legacy: legacy.map(|(path, _)| path),
        record,
        ownership_unchanged,
    }))
}

/// The change to the product's Hub definition: a whole file setup owns, or
/// `None` when removing one that is absent and unowned. An unowned file with
/// exactly the desired text is taken over; any other unowned file refuses.
fn definition_change(
    context: &Context,
    options: &Options,
    approved: &[String],
) -> Result<Option<Change>> {
    let path = agents::hub_definition_path(context, options.scope)?;
    let before = storage::read(&path)?;
    let ledger = ledger(context, &path);
    let ledger_before = storage::read(&ledger)?;
    let legacy = legacy_ledger(context, &path)?;
    let owned = ownership(
        context,
        &path,
        ledger_before
            .as_deref()
            .or(legacy.as_ref().map(|(_, text)| text.as_str())),
    )?;
    let current = before.clone().map(Value::String);
    let after = if options.remove {
        None
    } else {
        Some(agents::hub_definition(context, options.scope, approved)?)
    };
    let desired = after.clone().map(Value::String);
    match &owned {
        Some(record)
            if current.is_some()
                && current != record.desired
                && !(record.pending && current == record.previous) =>
        {
            return Err(Error::Conflict(format!(
                "{} was edited after setup wrote it; restore or delete it, then run setup again",
                path.display()
            )));
        }
        None if current.is_some() && current != desired => {
            return Err(Error::Conflict(format!(
                "{} exists and was not written by setup; delete it or keep it instead of running setup",
                path.display()
            )));
        }
        _ => {}
    }
    if options.remove && current.is_none() && owned.is_none() {
        return Ok(None);
    }
    let ownership_unchanged = legacy.is_none()
        && owned
            .as_ref()
            .is_some_and(|r| !r.pending && r.desired == desired && r.previous == desired);
    Ok(Some(Change {
        kind: Kind::Definition,
        agents: vec![agents::HUB.into()],
        record: storage::Record {
            version: 1,
            path: recorded(context, &path),
            product: context.product.clone(),
            previous: current,
            desired,
            pending: owned.as_ref().is_some_and(|r| r.pending),
        },
        path,
        before,
        after,
        ledger,
        ledger_before,
        legacy: legacy.map(|(path, _)| path),
        ownership_unchanged,
    }))
}

/// Tools left unapproved by this setup that Claude Code still approves through
/// permission rules setup did not write, such as one the user added or a
/// server-wide `mcp__<product>` rule, and those rules. Setup never removes them.
fn claude_other_rules(
    context: &Context,
    options: &Options,
    approved: &[String],
) -> Result<(Vec<String>, Vec<String>)> {
    let path = agents::claude_settings(context, options.scope);
    let Some(source) = storage::read(&path)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    let (current, _) = document::allow_list(&source, &[], &[])?;
    let ledger_before = ledger_text(context, &path)?;
    // As in claude_approvals: an interrupted publication may own either side.
    let owned: Vec<String> = ownership(context, &path, ledger_before.as_deref())?
        .into_iter()
        .flat_map(|record| [record.desired, record.previous.filter(|_| record.pending)])
        .flatten()
        .filter_map(|rules| serde_json::from_value::<Vec<String>>(rules).ok())
        .flatten()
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

/// The setup ledgers' folder inside a project.
const PROJECT_LEDGERS: &str = ".hub/local/agent-setup";

/// `path` relative to the project when it is a project file. A folder that is
/// the home folder or contains it is never a project.
fn project_relative(context: &Context, path: &std::path::Path) -> Option<PathBuf> {
    if context.home.starts_with(&context.root) {
        return None;
    }
    path.strip_prefix(&context.root).ok().map(ToOwned::to_owned)
}

/// Where setup records its ownership of `path`: a project file's record lives
/// in the project's private `.hub/local/`, keyed by its project-relative path,
/// so the record moves and copies with the project; a user file's record
/// lives in the per-user setup state.
fn ledger(context: &Context, path: &std::path::Path) -> PathBuf {
    match project_relative(context, path) {
        Some(relative) => context
            .root
            .join(PROJECT_LEDGERS)
            .join(&context.product)
            .join(format!("{}.json", storage::identity(&relative))),
        None => user_ledger(context, path),
    }
}

fn user_ledger(context: &Context, path: &std::path::Path) -> PathBuf {
    context
        .state
        .join(&context.product)
        .join(format!("{}.json", storage::identity(path)))
}

/// The path an ownership record names: project-relative for a project file.
fn recorded(context: &Context, path: &std::path::Path) -> PathBuf {
    project_relative(context, path).unwrap_or_else(|| path.to_owned())
}

/// A project file's record that earlier setups kept in the per-user state.
/// It is read in place of a missing project record and moved into the project
/// when setup next publishes.
fn legacy_ledger(context: &Context, path: &std::path::Path) -> Result<Option<(PathBuf, String)>> {
    if project_relative(context, path).is_none() || storage::read(&ledger(context, path))?.is_some()
    {
        return Ok(None);
    }
    let legacy = user_ledger(context, path);
    Ok(storage::read(&legacy)?.map(|text| (legacy, text)))
}

/// The ownership record text for `path`: the current record, or an earlier
/// per-user one for a project file.
fn ledger_text(context: &Context, path: &std::path::Path) -> Result<Option<String>> {
    match storage::read(&ledger(context, path))? {
        Some(text) => Ok(Some(text)),
        None => Ok(legacy_ledger(context, path)?.map(|(_, text)| text)),
    }
}

/// The product's ownership record for `path`, refusing one for another file.
fn ownership(
    context: &Context,
    path: &std::path::Path,
    ledger: Option<&str>,
) -> Result<Option<storage::Record>> {
    let Some(text) = ledger else {
        return Ok(None);
    };
    let mut record = serde_json::from_str::<storage::Record>(text)
        .map_err(|_| Error::invalid("Invalid setup ownership record; restore it before repair"))?;
    let named = record.path == recorded(context, path) || record.path == path;
    if record.version != 1 || !named || record.product != context.product {
        return Err(Error::Conflict("Mismatched setup ownership record".into()));
    }
    record.path = recorded(context, path);
    Ok(Some(record))
}

/// Return approved tool names in catalog order and whether an explicit or saved
/// selection was found, including an empty selection. Explicit choices win;
/// otherwise reuse saved approvals unless resetting, then use catalog defaults.
fn approved(context: &Context, options: &Options) -> (Vec<String>, bool) {
    let selected = options.approved.clone().or_else(|| {
        if options.reset_tool_permissions {
            None
        } else {
            current_approvals(context, options)
        }
    });
    // Catalog order, so the review reads the same however the set was found.
    let approved = context
        .tools
        .iter()
        .filter(|t| {
            selected
                .as_ref()
                .map_or(options.reset_tool_permissions && t.approved, |s| {
                    s.contains(&t.name)
                })
        })
        .map(|t| t.name.clone())
        .collect();
    (
        approved,
        selected.is_some() || options.reset_tool_permissions,
    )
}

/// Approvals an earlier setup left for the selected agents: Codex's owned
/// entry, or Claude Code's rules once setup owns any of them.
fn current_approvals(context: &Context, options: &Options) -> Option<Vec<String>> {
    if options.agents.iter().any(|a| a == agents::HUB)
        && let Ok(path) = agents::hub_definition_path(context, options.scope)
        && ledger_text(context, &path).ok().flatten().is_some()
        && let Ok(Some(source)) = storage::read(&path)
    {
        // Setup's own format: one `    "tool": allow` line per approved tool.
        return Some(
            source
                .lines()
                .filter_map(|line| line.strip_prefix("    ")?.strip_suffix(": allow"))
                .filter_map(|name| serde_json::from_str(name).ok())
                .collect(),
        );
    }
    if options.agents.iter().any(|a| a == "codex")
        && let Ok(destination) = agents::destination(context, "codex", options.scope)
        && let Ok(Some(source)) = storage::read(&destination.path)
        && let Ok((Some(entry), _)) = document::edit(
            &source,
            destination.format,
            destination.key,
            &context.product,
            None,
        )
        && let Some(tools) = entry["tools"].as_object()
    {
        return Some(
            tools
                .iter()
                .filter(|(_, t)| t["approval_mode"] == "approve")
                .map(|(name, _)| name.clone())
                .collect(),
        );
    }
    if options.agents.iter().any(|a| a == "claude") {
        let path = agents::claude_settings(context, options.scope);
        ledger_text(context, &path).ok().flatten()?;
        let source = storage::read(&path).ok()?.unwrap_or_else(|| "{}\n".into());
        let (rules, _) = document::allow_list(&source, &[], &[]).ok()?;
        return Some(
            context
                .tools
                .iter()
                .filter(|t| rules.contains(&agents::claude_rule(&context.product, &t.name)))
                .map(|t| t.name.clone())
                .collect(),
        );
    }
    None
}

/// Claude Code permission rules for the approved tools. Setup owns only the
/// rules it added; a rule the user already had is left alone and never removed.
fn claude_approvals(
    context: &Context,
    options: &Options,
    approved: &[String],
) -> Result<Option<Change>> {
    let path = agents::claude_settings(context, options.scope);
    let before = storage::read(&path)?;
    let ledger = ledger(context, &path);
    let ledger_before = storage::read(&ledger)?;
    let legacy = legacy_ledger(context, &path)?;
    let record = ownership(
        context,
        &path,
        ledger_before
            .as_deref()
            .or(legacy.as_ref().map(|(_, text)| text.as_str())),
    )?;
    let rules = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    };
    // An interrupted publication may have written either side of the record.
    let mut owned = record
        .as_ref()
        .map_or_else(Vec::new, |r| rules(r.desired.as_ref()));
    if let Some(r) = record.as_ref().filter(|r| r.pending) {
        for rule in rules(r.previous.as_ref()) {
            if !owned.contains(&rule) {
                owned.push(rule);
            }
        }
    }
    let desired: Vec<String> = if options.remove {
        Vec::new()
    } else {
        approved
            .iter()
            .map(|tool| agents::claude_rule(&context.product, tool))
            .collect()
    };
    if record.is_none() && options.remove {
        return Ok(None);
    }
    let source = before.as_deref().unwrap_or("{}\n");
    let stale: Vec<String> = owned
        .iter()
        .filter(|rule| !desired.contains(rule))
        .cloned()
        .collect();
    let (current, edited) = document::allow_list(source, &stale, &desired)?;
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
    let desired = (!options.remove).then(|| json!(now_owned));
    let previous = record.as_ref().map(|_| json!(owned));
    let ownership_unchanged = legacy.is_none()
        && record
            .as_ref()
            .is_some_and(|r| !r.pending && r.desired == desired && r.previous == desired);
    Ok(Some(Change {
        kind: Kind::Approvals,
        agents: vec!["claude".into()],
        legacy: legacy.map(|(path, _)| path),
        record: storage::Record {
            version: 1,
            path: recorded(context, &path),
            product: context.product.clone(),
            previous,
            desired,
            pending: record.is_some_and(|r| r.pending),
        },
        path,
        before,
        after,
        ledger,
        ledger_before,
        ownership_unchanged,
    }))
}

/// A concise human report over the same metadata exposed to JSON callers.
#[must_use]
pub fn human(value: &Value) -> String {
    let version_requirements = value["version_requirements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    if value.get("changes").is_some() {
        let mut summary = crate::integrations::agent_config::summary::human(value);
        for requirement in version_requirements {
            summary.push('\n');
            summary.push_str(requirement);
        }
        return summary;
    }
    if value["cancelled_by_user"] == true {
        return "Setup cancelled".into();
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
    lines.extend(version_requirements.map(|requirement| format!("  {requirement}")));
    for row in value["registrations"].as_array().into_iter().flatten() {
        registration_lines(row, &mut lines);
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

/// One registration's lines in the human report: its agents, change and
/// path, then its launch command, folder, permission rules and format note.
fn registration_lines(row: &Value, lines: &mut Vec<String>) {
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
    if let Some(entry) = row.get("entry").filter(|v| !v.is_null()) {
        let argv: Vec<_> = if let Some(command) = entry["command"].as_array() {
            command.iter().filter_map(Value::as_str).collect()
        } else {
            entry["command"]
                .as_str()
                .or_else(|| entry["cmd"].as_str())
                .into_iter()
                .chain(
                    entry["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                )
                .collect()
        };
        lines.push(format!(
            "    Launch: {}",
            argv.iter()
                .map(|arg| format!("{arg:?}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
        if let Some(directory) = entry["cwd"].as_str() {
            lines.push(format!("    Folder: {directory}"));
        }
    }
    if row["definition"].is_string() {
        lines.push(
            "    Hub publishes it to each developer's agents: run `hub setup`, again after a change".into(),
        );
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

/// The tool-permission lines in the human report, when setup writes approvals.
fn approval_lines(approvals: &Value, lines: &mut Vec<String>) {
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

/// One agent's row: its registration status, or disabled with the reason its
/// configuration is unavailable in this scope.
pub(super) fn agent_choice(
    context: &Context,
    id: &str,
    scope: Scope,
) -> canonic_tui_kit::picker::Choice {
    let mut choice = canonic_tui_kit::picker::Choice::new(id, id);
    if id == agents::HUB {
        match agents::hub_definition_path(context, scope) {
            Ok(path) => {
                choice.detail = match storage::read(&path) {
                    Ok(Some(_)) => "defined for Hub; ownership checked on review",
                    Ok(None) => "Hub publishes it to each developer's agents",
                    Err(_) => "unreadable definition",
                }
                .into();
            }
            Err(error) => choice.disabled = Some(error.to_string()),
        }
        return choice;
    }
    match agents::destination(context, id, scope) {
        Ok(dest) => {
            choice.detail = match storage::read(&dest.path) {
                Ok(Some(source)) => {
                    match document::edit(&source, dest.format, dest.key, &context.product, None) {
                        Ok((Some(_), _)) => "configured; ownership checked on review",
                        Ok(_) => "not registered",
                        Err(_) => "invalid configuration",
                    }
                }
                Ok(None) => "not registered",
                Err(_) => "unreadable configuration",
            }
            .into();
            if let Some(requirement) =
                hosts::get(id).and_then(|surface| surface.version_requirement(scope.into()))
            {
                choice.detail.push_str(". ");
                choice.detail.push_str(requirement);
            }
        }
        Err(error) => {
            let reason = error.to_string();
            let reason = reason.lines().next().unwrap_or_default().trim();
            choice.disabled = Some(if reason.is_empty() {
                "unavailable in this scope".into()
            } else {
                reason.into()
            });
        }
    }
    choice
}

/// One multiple-choice list of agents with each one's registration status.
/// Space marks, Enter continues once one is marked; `None` changes nothing.
fn select_agents(context: &Context, options: &Options) -> Result<Option<Vec<String>>> {
    let choices = agents::catalog()
        .map(|(id, _)| agent_choice(context, id, options.scope))
        .collect();
    let defaults = super::detection::defaults(context, options);
    let marked: Vec<&str> = defaults.iter().map(String::as_str).collect();
    Ok(canonic_tui_kit::runtime::prompts::setup::agents(
        choices,
        &marked,
        options.remove,
    )?)
}

/// Preserve the installed server's failure cause before any registration writes.
pub(super) fn validate_catalog_output(output: &std::process::Output) -> Result<()> {
    if !output.status.success() {
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        return Err(Error::CatalogCheck(format!(
            "Installed MCP catalog check failed ({}): {}; no agent configuration changed",
            output.status,
            diagnostic.trim()
        )));
    }
    serde_json::from_slice::<Value>(&output.stdout).map_err(|error| {
        Error::CatalogCheck(format!(
            "Installed MCP catalog check returned invalid JSON: {error}; no agent configuration changed"
        ))
    })?;
    Ok(())
}

fn brief(plan: &Plan, applied: bool) -> Value {
    let changed = plan
        .changes
        .iter()
        .any(|change| change.before != change.after || !change.ownership_unchanged);
    let agents: BTreeSet<_> = plan
        .changes
        .iter()
        .flat_map(|change| change.agents.iter())
        .collect();
    let actions = if changed {
        vec![format!(
            "{} Hub's MCP registration",
            if plan.remove { "Remove" } else { "Configure" }
        )]
    } else {
        Vec::new()
    };
    json!({"root":plan.context.root, "scope":plan.scope,"agents":agents,"changed":changed,
        "changes":actions,"applied":applied,"reload_required":applied && changed,
        "inspection":"hub mcp setup --dry-run --details",
        "version_requirements":plan.version_requirements})
}

pub(super) fn picker_defaults(context: &Context, options: &Options) -> (Vec<String>, bool) {
    let saved = (!options.reset_tool_permissions)
        .then(|| current_approvals(context, options))
        .flatten();
    let marked = context
        .tools
        .iter()
        .filter(|tool| {
            saved
                .as_ref()
                .map_or(tool.approved, |selected| selected.contains(&tool.name))
        })
        .map(|tool| tool.name.clone())
        .collect();
    (marked, saved.is_some())
}

fn select_tool_permissions(context: &Context, options: &Options) -> Result<Option<Vec<String>>> {
    let (marked, saved) = picker_defaults(context, options);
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
            "Checked tools run without asking in supported agents; unchecked tools ask each time. {source}"
        ),
        choices,
        &marked,
        0,
        "Ask for every tool",
    )?)
}

fn resolve_tool_permissions(
    context: &Context,
    options: &mut Options,
    interactive: bool,
) -> Result<bool> {
    if !options.tool_permissions || options.dry_run || options.approved.is_some() {
        return Ok(true);
    }
    if !interactive {
        return Err(Error::ConfirmationRequired(
            "--tool-permissions requires a terminal".into(),
        ));
    }
    if !context.tools.is_empty()
        && options
            .agents
            .iter()
            .any(|id| agents::approval_choices().any(|choice| choice == id))
    {
        let Some(selected) = select_tool_permissions(context, options)? else {
            return Ok(false);
        };
        options.approved = Some(selected);
    }
    options.tool_permissions = false;
    Ok(true)
}

/// Guided selection or --yes, with optional interactive tool-permission review.
pub fn run(context: &Context, mut options: Options, machine: bool) -> Result<Value> {
    validate_options(&options)?;
    let interactive =
        !options.yes && !machine && io::stdin().is_terminal() && io::stdout().is_terminal();
    if options.agents.is_empty() {
        if !interactive {
            return Err(Error::ConfirmationRequired(
                "Pass --agent and --yes for unattended setup, or run hub setup in a terminal"
                    .into(),
            ));
        }
        if !options.remove && !options.reset_tool_permissions && !options.tool_permissions {
            match canonic_tui_kit::runtime::prompts::setup::action()? {
                Some(canonic_tui_kit::runtime::prompts::setup::Action::Install) => {}
                Some(canonic_tui_kit::runtime::prompts::setup::Action::Remove) => {
                    options.remove = true;
                }
                None => return Ok(json!({"cancelled_by_user":true})),
            }
        }
        match select_agents(context, &options)? {
            Some(agents) => options.agents = agents,
            None => return Ok(json!({"cancelled_by_user":true})),
        }
    }
    if !resolve_tool_permissions(context, &mut options, interactive)? {
        return Ok(json!({"cancelled_by_user":true}));
    }
    let plan = prepare(context, &options)?;
    let review = plan.review();
    if options.dry_run {
        return Ok(if options.details {
            review
        } else {
            brief(&plan, false)
        });
    }
    let summary = brief(&plan, true);
    if options.yes
        && !options.remove
        && (options
            .approved
            .as_ref()
            .is_some_and(|tools| !tools.is_empty())
            || (!plan.approved.is_empty() && summary["changed"] == true))
    {
        return Err(Error::ConfirmationRequired(
            "Tool approvals need review. Run `hub mcp setup` without --yes in a terminal.".into(),
        ));
    }
    if !options.yes && !interactive && summary["changed"] == true {
        return Err(Error::ConfirmationRequired(
            "Run setup with --yes for unattended setup, or use a terminal to choose Apply".into(),
        ));
    }
    // Only a product's known check entry point is run; host settings cannot
    // select the executable used by this probe.
    if !options.remove && summary["changed"] == true {
        let mut command = std::process::Command::new(&context.program);
        command.args(&context.arguments).arg("--check");
        let _traced = crate::interface::trace::spawn(command.get_program());
        let output = command.current_dir(&context.root).output().map_err(|error| {
            Error::CatalogCheck(format!("Installed MCP catalog check could not run: {error}; no agent configuration changed"))
        })?;
        validate_catalog_output(&output)?;
    }
    // Keep the complete review in terminal scrollback; a many-agent plan must
    // not be truncated to the picker's small inline region.
    if !options.yes && summary["changed"] == true {
        let mut output = io::stdout().lock();
        writeln!(output, "{}", human(&brief(&plan, false)))?;
        if !plan.approval_agents.is_empty() && !plan.approved.is_empty() {
            writeln!(
                output,
                "  Run without asking ({}): {}",
                plan.approval_agents.join(", "),
                plan.approved.join(", ")
            )?;
        }
        drop(output);
        if !canonic_tui_kit::runtime::prompts::setup::confirm(
            "Configure Hub's MCP registration. Use --dry-run --details to inspect configuration.",
        )? {
            return Ok(json!({"cancelled_by_user":true}));
        }
    }
    let result = plan.apply()?;
    Ok(if options.details { result } else { summary })
}
