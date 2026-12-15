//! Reconcile pack decisions in the reviewed native settings plan.
use super::{Error, Plan, Registration, agents, files, json};
use crate::{
    agents::claude_permissions::{Rules, merge},
    configuration::Evaluator,
    mcp_connections::Connections,
    policy::rules::agent_outputs::valid_claude_mcp_tool,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Binding {
    Observed(String),
    Projected(String),
}

pub(super) type Bindings = BTreeMap<String, Binding>;

#[derive(Default)]
pub(super) struct Selection {
    pub(super) rules: Rules,
    observed: BTreeMap<String, String>,
}

pub(super) fn owned(registration: Option<&Registration>) -> Result<Rules, Error> {
    let rules = registration.map_or_else(Rules::new, |registration| {
        registration.claude_mcp_permissions.clone()
    });
    for name in rules.keys() {
        rule_alias(name)?;
    }
    Ok(rules)
}

fn rule_alias(name: &str) -> Result<&str, Error> {
    let (alias, _) = name
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"))
        .filter(|(alias, tool)| {
            *alias != "shield"
                && valid_claude_mcp_tool(tool)
                && agents::mcp_namespace("claude", alias).is_ok()
        })
        .ok_or(Error::Invalid("invalid owned Claude MCP permissions"))?;
    Ok(alias)
}

fn digest(value: &impl Serialize) -> Result<String, Error> {
    crate::json::fingerprint(value)
        .map_err(|_| Error::Invalid("Claude MCP permission binding encoding"))
}

pub(super) fn selected(
    root: &Path,
    previous: Option<&Registration>,
    desired: Option<&Registration>,
    evaluator: &Evaluator,
    connections_prepared: bool,
) -> Result<Selection, Error> {
    let Some(registration) = desired.filter(|r| r.native_covers("claude")) else {
        return Ok(Selection::default());
    };
    if !evaluator.has_mcp_tool_permissions() {
        return Ok(Selection::default());
    }
    let claude = agents::find("claude").expect("Claude adapter");
    let managed = evaluator.effective().mcp_connections();
    let previous_entries = previous
        .and_then(|r| r.connections.get("claude"))
        .and_then(|r| r["entries"].as_object());
    let mut connections = Connections::new();
    if let Ok(Some(observed)) = claude.discover_mcp(root, root) {
        connections = observed.connections(managed, "claude");
        connections.retain(|id, connection| {
            id.starts_with("host:")
                && !previous_entries
                    .is_some_and(|entries| entries.contains_key(&connection.agents["claude"]))
        });
    }
    for (id, connection) in managed.iter().filter(|(_, connection)| connection.enabled) {
        let Some(alias) = connection.agents.get("claude") else {
            continue;
        };
        if connections_prepared
            || super::connections::projected(root, registration, "claude", id, connection)
                .is_ok_and(|transport| {
                    super::verify_mcp_connection(root, "claude", alias, &transport).is_ok()
                })
        {
            connections.insert(id.clone(), connection.clone());
        }
    }
    let mut selection = Selection::default();
    for (id, connection) in &connections {
        let namespace = agents::mcp_namespace("claude", &connection.agents["claude"])?;
        let decisions = evaluator.mcp_tool_permissions(connection, "claude")?;
        if !decisions.is_empty() && id.starts_with("host:") {
            selection
                .observed
                .insert(namespace.clone(), digest(&connection.transport)?);
        }
        for (tool, decision) in decisions {
            selection
                .rules
                .entry(format!("mcp__{namespace}__{tool}"))
                .and_modify(|current| *current = (*current).max(decision))
                .or_insert(decision);
        }
    }
    Ok(selection)
}

pub(super) fn prepare(
    root: &Path,
    changes: &mut Vec<files::Change>,
    previous: &Rules,
    desired: Option<&mut Registration>,
    selected: &Selection,
    shared: &str,
) -> Result<Bindings, Error> {
    if previous.is_empty() && selected.rules.is_empty() {
        return Ok(Bindings::new());
    }
    let path = agents::find("claude")
        .expect("Claude adapter")
        .spec()
        .hooks_path;
    let mut owned = Rules::new();
    let mut added = std::collections::BTreeSet::new();
    files::edit_optional(root, changes, path, |source| {
        let update = merge(source, previous, &selected.rules)?;
        owned = update.owned;
        added = update.added;
        Ok(update.source)
    })?;
    if let Some(registration) = desired {
        registration.claude_mcp_permissions = owned;
    }
    let mut bindings = Bindings::new();
    let mut project = None;
    for name in &added {
        let alias = rule_alias(name)?;
        if bindings.contains_key(alias) {
            continue;
        }
        let binding = if let Some(observed) = selected.observed.get(alias) {
            Binding::Observed(observed.clone())
        } else {
            if project.is_none() {
                project = Some(parse_shared(shared)?);
            }
            Binding::Projected(projected_digest(
                project.as_ref().expect("parsed settings"),
                alias,
            )?)
        };
        bindings.insert(alias.to_owned(), binding);
    }
    Ok(bindings)
}

fn parse_shared(source: &str) -> Result<Value, Error> {
    crate::json::parse(source.as_bytes()).map_err(|_| Error::Invalid("invalid MCP configuration"))
}

fn projected_digest(shared: &Value, alias: &str) -> Result<String, Error> {
    let servers = shared["mcpServers"]
        .as_object()
        .ok_or(Error::StaleSnapshot)?;
    agents::unambiguous_mcp_alias("claude", alias, servers.keys().map(String::as_str))?;
    let entry = servers.get(alias).ok_or(Error::StaleSnapshot)?;
    digest(entry)
}

/// Permissions name aliases, so recheck the reviewed transport before writing
/// a new occurrence, including on a retry of the same approved file plan.
pub(super) fn validate(root: &Path, plan: &Plan) -> Result<(), Error> {
    if plan.claude_mcp_bindings.is_empty() {
        return Ok(());
    }
    let claude = agents::find("claude").expect("Claude adapter");
    let mut observed = None;
    let mut projected = None;
    for (alias, binding) in &plan.claude_mcp_bindings {
        let (actual, expected) = match binding {
            Binding::Observed(expected) => {
                if observed.is_none() {
                    observed = Some(
                        claude
                            .discover_mcp(root, root)?
                            .ok_or(Error::StaleSnapshot)?,
                    );
                }
                let transport = observed
                    .as_ref()
                    .expect("observed settings")
                    .get(alias)?
                    .and_then(|entry| entry.transport.as_ref().ok().and_then(Option::as_ref))
                    .ok_or(Error::StaleSnapshot)?;
                (digest(transport)?, expected)
            }
            Binding::Projected(expected) => {
                claude.check_mcp_scopes(root, root, alias)?;
                if projected.is_none() {
                    let current = super::read_file(root)?;
                    let after = super::reconcile::reconcile(
                        ".mcp.json",
                        plan.before.as_deref(),
                        super::shared_after(plan),
                        current.as_deref(),
                    )?
                    .ok_or(Error::StaleSnapshot)?;
                    projected = Some(parse_shared(&after)?);
                }
                (
                    projected_digest(projected.as_ref().expect("projected settings"), alias)?,
                    expected,
                )
            }
        };
        if &actual != expected {
            return Err(Error::Invalid(
                "review setup again because the Claude MCP connection changed before permission publication",
            ));
        }
    }
    Ok(())
}

pub(super) fn changes(plan: &Plan) -> Vec<Value> {
    if !plan.affects("claude") {
        return Vec::new();
    }
    let before = owned(plan.previous.as_ref()).unwrap_or_default();
    let after = owned(plan.desired.as_ref()).unwrap_or_default();
    [(false, &before, &after), (true, &after, &before)]
        .into_iter()
        .flat_map(|(added, side, other)| {
            side.iter()
                .filter(|(rule, decision)| other.get(*rule) != Some(*decision))
                .map(move |(rule, decision)| json!({"tool":rule,"decision":decision,"added":added}))
        })
        .collect()
}

/// Whether the plan writes or withdraws native tool permissions for Claude or
/// Codex, which binds its publication to the reviewed policy revision.
pub(super) fn publishes_permissions(plan: &Plan) -> bool {
    plan.scope_reason.as_deref() == Some(CANCEL_REASON)
        || !plan.claude_mcp_bindings.is_empty()
        || owned(plan.previous.as_ref()).ok() != owned(plan.desired.as_ref()).ok()
        || super::codex_permissions::publishes(plan)
        || super::access_roots::publishes(plan)
}

pub(super) const SETTINGS: &str = ".claude/settings.local.json";
pub(super) const PUBLICATION: &str = "integration_claude_permission_publication";
pub(super) const CANCEL_REASON: &str = "cancel native permission publication";

pub(super) fn publication_key(plan: &Plan) -> Result<Option<String>, Error> {
    publishes_permissions(plan)
        .then(|| digest(plan))
        .transpose()
}

/// Claude settings may be reformatted by the shared writer. Compare their
/// complete content while retaining the approved before and after images.
pub(super) fn same_settings(left: Option<&str>, right: Option<&str>) -> Result<bool, Error> {
    Ok(left == right
        || match (left, right) {
            (Some(left), Some(right)) => parse_shared(left)? == parse_shared(right)?,
            _ => false,
        })
}

pub(super) fn cancel_settings(
    plan: &Plan,
    current: Option<&str>,
    applied: bool,
) -> Result<Option<String>, Error> {
    if !applied {
        return Ok(current.map(str::to_owned));
    }
    let before = owned(plan.previous.as_ref())?;
    let mut added = owned(plan.desired.as_ref())?;
    added.retain(|rule, decision| before.get(rule) != Some(decision));
    // Cancellation can withdraw proven additions. It must never regrant a
    // permission that an active policy publication already removed.
    Ok(merge(current, &added, &Rules::new())?.source)
}
