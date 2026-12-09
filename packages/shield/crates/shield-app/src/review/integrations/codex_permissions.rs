//! Reconcile pack decisions into Codex project servers, both those Shield
//! projects and those others publish, such as Hub, in the reviewed native
//! settings plan.
use super::{Error, Plan, Registration, agents, files, json};
use crate::{
    agents::codex_permissions::{Tools, merge},
    configuration::Evaluator,
    mcp_connections::Connection,
    policy::rules::agent_outputs::valid_claude_mcp_tool,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(super) const CONFIG: &str = ".codex/config.toml";

/// The scopes of servers defined in the project's own Codex file, the only
/// file Shield writes. A server also defined in the user's file is ambiguous
/// and never observed, so Codex has no other table to merge with it.
const PROJECT_SOURCES: [&str; 2] = ["host-project", "host-hub-workspace"];

/// The transport digest of each server that gains a setting, by alias.
pub(super) type Bindings = BTreeMap<String, String>;

#[derive(Default)]
pub(super) struct Selection {
    pub(super) tools: Tools,
    observed: Bindings,
    /// Servers Shield projects, whose tables it owns.
    own: BTreeSet<String>,
}

pub(super) fn owned(registration: Option<&Registration>) -> Result<Tools, Error> {
    let tools = registration.map_or_else(Tools::new, |r| r.codex_mcp_permissions.clone());
    for (alias, decisions) in &tools {
        if alias == "shield"
            || agents::mcp_namespace("codex", alias).is_err()
            || decisions.is_empty()
            || !decisions.keys().all(|tool| valid_claude_mcp_tool(tool))
        {
            return Err(Error::Invalid("invalid owned Codex MCP permissions"));
        }
    }
    Ok(tools)
}

fn digest(value: &impl serde::Serialize) -> Result<String, Error> {
    crate::json::fingerprint(value)
        .map_err(|_| Error::Invalid("Codex MCP permission binding encoding"))
}

/// The aliases of the Codex servers a registration projects.
fn projected(registration: Option<&Registration>) -> BTreeSet<String> {
    registration
        .and_then(|r| r.connections.get("codex"))
        .and_then(|owned| owned["entries"].as_object())
        .map_or_else(BTreeSet::new, |entries| entries.keys().cloned().collect())
}

pub(super) fn selected(
    root: &Path,
    previous: Option<&Registration>,
    desired: Option<&Registration>,
    evaluator: &Evaluator,
) -> Result<Selection, Error> {
    let mut selection = Selection::default();
    if !desired.is_some_and(|r| r.native_covers("codex")) || !evaluator.has_mcp_tool_permissions() {
        return Ok(selection);
    }
    let managed = evaluator.effective().mcp_connections();
    // Shield wrote these tables from the reviewed connections, so they need
    // no binding to the observed file.
    selection.own = projected(desired);
    for alias in &selection.own {
        let Some(connection) = managed
            .values()
            .find(|c| c.enabled && c.agents.get("codex") == Some(alias))
        else {
            continue;
        };
        let decisions = evaluator.mcp_tool_permissions(connection, "codex")?;
        if !decisions.is_empty() {
            selection.tools.insert(alias.clone(), decisions);
        }
    }
    let codex = agents::find("codex").expect("Codex adapter");
    let Ok(Some(observed)) = codex.discover_mcp(root, root) else {
        return Ok(selection);
    };
    // A table Shield projected before and withdraws now is no one else's.
    let withdrawn = projected(previous);
    for (alias, entry) in &observed.entries {
        if !PROJECT_SOURCES.contains(&entry.source)
            || selection.own.contains(alias)
            || withdrawn.contains(alias)
        {
            continue;
        }
        let Ok(Some(Ok(Some(transport)))) = observed.get(alias).map(|e| e.map(|e| &e.transport))
        else {
            continue;
        };
        let connection = match managed
            .values()
            .find(|c| c.agents.get("codex") == Some(alias))
        {
            Some(c) if c.enabled && super::connections::native_matches(root, "codex", c) => {
                c.clone()
            }
            Some(_) => continue,
            None => Connection::observed("codex", alias, transport.clone()),
        };
        let decisions = evaluator.mcp_tool_permissions(&connection, "codex")?;
        if decisions.is_empty() {
            continue;
        }
        selection.observed.insert(alias.clone(), digest(transport)?);
        selection.tools.insert(alias.clone(), decisions);
    }
    Ok(selection)
}

pub(super) fn prepare(
    root: &Path,
    changes: &mut Vec<files::Change>,
    previous: &Tools,
    desired: Option<&mut Registration>,
    selected: &Selection,
) -> Result<Bindings, Error> {
    if previous.is_empty() && selected.tools.is_empty() {
        return Ok(Bindings::new());
    }
    let mut owned = Tools::new();
    let mut added = BTreeSet::new();
    files::edit_optional(root, changes, CONFIG, |source| {
        let update = merge(source, previous, &selected.tools, &selected.own)?;
        owned = update.owned;
        added = update.added;
        Ok(update.source)
    })?;
    if let Some(registration) = desired {
        registration.codex_mcp_permissions = owned;
    }
    Ok(added
        .into_iter()
        .filter_map(|alias| {
            let digest = selected.observed.get(&alias)?.clone();
            Some((alias, digest))
        })
        .collect())
}

/// Settings name aliases, so recheck each reviewed server before writing a
/// new setting, including on a retry of the same approved file plan.
pub(super) fn validate(root: &Path, plan: &Plan) -> Result<(), Error> {
    if plan.codex_mcp_bindings.is_empty() {
        return Ok(());
    }
    let changed = || {
        Error::Invalid(
            "review setup again because the Codex MCP connection changed before permission publication",
        )
    };
    let observed = agents::find("codex")
        .expect("Codex adapter")
        .discover_mcp(root, root)?
        .ok_or_else(changed)?;
    for (alias, expected) in &plan.codex_mcp_bindings {
        let entry = observed.get(alias)?.ok_or_else(changed)?;
        let transport = entry
            .transport
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .ok_or_else(changed)?;
        if !PROJECT_SOURCES.contains(&entry.source) || &digest(transport)? != expected {
            return Err(changed());
        }
    }
    Ok(())
}

pub(super) fn changes(plan: &Plan) -> Vec<Value> {
    if !plan.affects("codex") {
        return Vec::new();
    }
    let flat = |registration: Option<&Registration>| {
        owned(registration)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|(alias, decisions)| {
                decisions
                    .into_iter()
                    .map(move |(tool, decision)| ((alias.clone(), tool), decision))
            })
            .collect::<BTreeMap<_, _>>()
    };
    let before = flat(plan.previous.as_ref());
    let after = flat(plan.desired.as_ref());
    [(false, &before, &after), (true, &after, &before)]
        .into_iter()
        .flat_map(|(added, side, other)| {
            side.iter()
                .filter(|(key, decision)| other.get(*key) != Some(*decision))
                .map(move |((server, tool), decision)| {
                    json!({"server":server,"tool":tool,"decision":decision,"added":added})
                })
        })
        .collect()
}

/// Whether the plan writes or withdraws a Codex tool setting.
pub(super) fn publishes(plan: &Plan) -> bool {
    !plan.codex_mcp_bindings.is_empty()
        || owned(plan.previous.as_ref()).ok() != owned(plan.desired.as_ref()).ok()
}

/// Cancellation restores the earlier file but must never regrant a setting
/// the cancelled plan withdrew because the active policy no longer selects it.
pub(super) fn cancel_settings(
    plan: &Plan,
    restored: Option<&str>,
) -> Result<Option<String>, Error> {
    let desired = owned(plan.desired.as_ref())?;
    let mut withdrawn = owned(plan.previous.as_ref())?;
    for (alias, decisions) in &mut withdrawn {
        decisions.retain(|tool, decision| {
            desired.get(alias).and_then(|kept| kept.get(tool)) != Some(decision)
        });
    }
    withdrawn.retain(|_, decisions| !decisions.is_empty());
    if withdrawn.is_empty() {
        return Ok(restored.map(str::to_owned));
    }
    Ok(merge(restored, &withdrawn, &Tools::new(), &BTreeSet::new())?.source)
}
