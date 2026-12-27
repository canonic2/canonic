//! Paged registry queries shared by the live owner and offline inspection.

use super::{Error, Result, inspection, model::Registry};
use crate::features::{
    pagination::{self, Arguments},
    task::filter::Filters,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
    path::Path,
};

#[derive(Clone, Copy)]
pub(super) struct Query<'a> {
    pub name: &'a str,
    pub workspace: Option<&'a str>,
    pub page: &'a Arguments,
    pub filters: &'a Filters,
    pub removed: bool,
    pub details: bool,
}

pub(super) fn read(
    root: &Path,
    state: &Registry,
    query: Query<'_>,
    manager: Option<&str>,
) -> Result<Value> {
    read_with(root, state, query, manager, None)
}

type WorkspaceView<'a> = Option<&'a dyn Fn(&super::model::Workspace) -> Result<Value>>;

pub(super) fn read_with(
    root: &Path,
    state: &Registry,
    query: Query<'_>,
    manager: Option<&str>,
    view: WorkspaceView<'_>,
) -> Result<Value> {
    let selected = query
        .workspace
        .map(|selector| {
            crate::execution::coordination::select_workspace(state, selector)
                .map(|workspace| workspace.id)
                .or_else(|error| {
                    state
                        .workspaces
                        .get(selector)
                        .map(|workspace| workspace.id.clone())
                        .ok_or(error)
                })
        })
        .transpose()?;
    let query = Query {
        workspace: selected.as_deref(),
        ..query
    };
    let Query {
        name,
        workspace,
        page,
        filters,
        removed,
        details,
    } = query;
    let scope = pagination::scope(
        name,
        &(
            root,
            workspace,
            filters,
            removed,
            details,
            if name == "manager_blocker_list" {
                manager
            } else {
                None
            },
        ),
    )?;
    let start = pagination::start(&scope, page)?
        .map(String::from_utf8)
        .transpose()
        .map_err(|_| canonic_mcp_kit::page::Error::InvalidCursor)?;
    if let Some(key) = start.as_deref() {
        let valid = match name {
            "workspace_list" | "operation_list" => super::model::valid_id(key),
            "process_list" | "process_list_running" | "manager_blocker_list" => {
                key.get(1..).is_some_and(super::model::valid_id)
                    && matches!(key.as_bytes().first(), Some(b'e' | b'i' | b'o' | b'r'))
            }
            _ => true,
        };
        if !valid {
            return Err(canonic_mcp_kit::page::Error::InvalidCursor.into());
        }
    }
    let retained;
    let state = if matches!(name, "process_list" | "operation_list") && !state.history.is_empty() {
        retained = page_history(root, state, query, start.as_deref())?;
        &retained
    } else {
        state
    };
    match name {
        "workspace_list" => workspaces(root, state, query, &scope, start.as_deref(), manager, view),
        "process_list" | "process_list_running" | "manager_blocker_list" => {
            resources(state, query, &scope, start.as_deref(), manager)
        }
        "operation_list" => pagination::collect(
            &scope,
            page,
            state
                .operations
                .range::<str, _>((
                    start.as_deref().map_or(Bound::Unbounded, Bound::Excluded),
                    Bound::Unbounded,
                ))
                .filter(|(_, operation)| workspace.is_none_or(|id| operation.workspace_id == id))
                .map(|(id, operation)| (id.as_bytes().to_vec(), operation)),
            |operation| Ok(json!(operation)),
            "operation_show",
        ),
        // Saved records never prove an endpoint live.
        "process_url" => Err(Error::new(
            "manager_unavailable",
            "live endpoints need an existing manager; explicitly run a target first",
        )),
        _ => Err(Error::new("invalid_arguments", "unknown collection")),
    }
}

/// Only open segments that can contribute rows after the cursor. Decode only
/// the bundles named by eligible rows in those segments.
fn page_history<'a>(
    root: &Path,
    state: &'a Registry,
    query: Query<'_>,
    start: Option<&str>,
) -> Result<Registry> {
    use super::model::{HistoryKind, Tag};
    use super::storage::history;
    let bounds = (
        kind_start(start, 'e'),
        kind_start(start, 'i'),
        kind_start(start, 'r'),
    );
    let mut wanted: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let mut include = |id: &str, entry: &'a super::model::HistoryRef| {
        if if query.name == "operation_list" {
            start.is_none_or(|start| id > start)
        } else {
            match entry.kind {
                HistoryKind::Execution => after(&bounds.0, id),
                HistoryKind::Generation => after(&bounds.1, id) || after(&bounds.2, id),
                _ => false,
            }
        } {
            wanted
                .entry(entry.workspace_id.as_str())
                .or_default()
                .insert(entry.bundle.as_str());
        }
    };
    if let Some(workspace) = query.workspace {
        for (id, entry) in state.history.find(Tag::Workspace, workspace) {
            include(id, entry);
        }
    } else {
        for (id, entry) in &state.history {
            include(id, entry);
        }
    }
    let mut bundles = Vec::new();
    for (workspace, wanted) in wanted {
        bundles.extend(history::retained_matching(root, workspace, |id| {
            wanted.contains(id)
        })?);
    }
    Ok(history::overlay(state, &bundles))
}

fn workspaces(
    root: &Path,
    state: &Registry,
    query: Query<'_>,
    scope: &canonic_mcp_kit::page::Scope,
    start: Option<&str>,
    manager: Option<&str>,
    view: WorkspaceView<'_>,
) -> Result<Value> {
    let Query {
        page,
        filters,
        removed,
        details,
        ..
    } = query;
    let bound = start.map_or(Bound::Unbounded, Bound::Excluded);
    let rows=state.workspaces.range::<str,_>((bound,Bound::Unbounded)).filter(|(_,workspace)| {
                (removed || workspace.removal.is_none())
                    && branch_matches(state, workspace, filters.branch.as_deref())
                    && filters.matches(&json!({
                        "state":filters.runtime_state.as_ref().map(|_|workspace_state(state,workspace,manager)),"work":crate::features::task::storage::summary(state,&workspace.id),
                    }))
            }).map(|(id,workspace)|(id.as_bytes().to_vec(),workspace));
    let mut result = pagination::collect(
        scope,
        page,
        rows,
        |workspace| {
            #[cfg(test)]
            #[cfg(unix)]
            tests::VIEWS.with(|views| views.set(views.get() + 1));
            let mut value = if let Some(view) = view {
                view(workspace)?
            } else {
                inspection::workspace_view(
                    root,
                    state,
                    workspace,
                    &state.operations[&workspace.operation_id],
                )
            };
            value["live"] = json!(manager.is_some());
            if manager.is_some() {
                if value["state"] != "recovery_required" {
                    value["state"] = workspace_state(state, workspace, manager);
                }
                value["observation"] = json!("live");
            }
            if details {
                workspace_preview(&mut value);
                Ok(value)
            } else {
                if let Some(work) = value.get_mut("work") {
                    preview(work, "labels", "task_export");
                }
                Ok(compact_workspace(state, workspace, &value))
            }
        },
        "workspace_show",
    )?;
    result["sequence"] = json!(state.sequence);
    let items = result
        .as_object_mut()
        .expect("page object")
        .remove("items")
        .expect("page items");
    let (tombstones, workspaces): (Vec<_>, Vec<_>) = items
        .as_array()
        .expect("page items")
        .iter()
        .cloned()
        .partition(|workspace| workspace["removal"].is_object());
    result["workspaces"] = json!(workspaces);
    result["tombstones"] = json!(tombstones);
    Ok(result)
}

fn workspace_branches(
    state: &Registry,
    workspace: &super::model::Workspace,
) -> (Option<String>, BTreeMap<String, String>) {
    let mut per_repo = BTreeMap::new();
    if let Some(receipt) = &workspace.gate_receipt
        && let Some(details) = receipt.report["repository_details"].as_object()
    {
        for (repo, info) in details {
            if let Some(branch) = info["branch"].as_str().filter(|b| !b.is_empty()) {
                per_repo.insert(repo.clone(), branch.to_owned());
            }
        }
    }
    let primary = workspace
        .git_receipt
        .as_ref()
        .map(|receipt| receipt.branch.as_str())
        .or_else(|| {
            workspace
                .gate_receipt
                .as_ref()
                .map(|receipt| receipt.branch.as_str())
        })
        .or_else(|| {
            state
                .operations
                .get(&workspace.operation_id)
                .and_then(|op| op.arguments.as_ref())
                .and_then(|args| {
                    args.git
                        .as_ref()
                        .map(|git| git.branch.as_str())
                        .or_else(|| args.gate.as_ref().and_then(|gate| gate.branch.as_deref()))
                })
        })
        .filter(|branch| !branch.is_empty())
        .map(str::to_owned);
    (primary, per_repo)
}

fn branch_matches(
    state: &Registry,
    workspace: &super::model::Workspace,
    wanted: Option<&str>,
) -> bool {
    let Some(wanted) = wanted else {
        return true;
    };
    let (primary, per_repo) = workspace_branches(state, workspace);
    primary.as_deref() == Some(wanted) || per_repo.values().any(|branch| branch == wanted)
}

fn compact_workspace(state: &Registry, workspace: &super::model::Workspace, view: &Value) -> Value {
    let (branch, per_repo) = workspace_branches(state, workspace);
    if workspace.removal.is_some() {
        let mut row = json!({
            "id": view["id"],
            "project_id": view["project_id"],
            "name": view["name"],
            "address": view["address"],
            "provider": view["provider"],
            "state": view["state"],
            "checkout": workspace.checkout.path,
            "created_at": workspace.created_at,
            "work": view["work"],
            "removal": view["removal"],
            "live": view["live"],
            "observation": view["observation"],
        });
        if let Some(branch) = &branch {
            row["branch"] = json!(branch);
        }
        if !per_repo.is_empty()
            && (branch.is_none() || per_repo.values().any(|b| Some(b) != branch.as_ref()))
        {
            row["branches"] = json!(per_repo);
        }
        return row;
    }
    let mut row = json!({
        "id": view["id"],
        "project_id": view["project_id"],
        "name": view["name"],
        "address": view["address"],
        "provider": view["provider"],
        "state": view["state"],
        "checkout": {"path": view["checkout"]["path"]},
        "created_at": view["created_at"],
        "work": view["work"],
        "live": view["live"],
        "observation": view["observation"],
    });
    if let Some(branch) = &branch {
        row["branch"] = json!(branch);
    }
    if !per_repo.is_empty()
        && (branch.is_none() || per_repo.values().any(|b| Some(b) != branch.as_ref()))
    {
        row["branches"] = json!(per_repo);
    }
    if let Some(preparation) = view.get("preparation").filter(|value| value.is_object()) {
        let outcome = preparation["outcome"].as_str().unwrap_or("unknown");
        let mut summary = json!({
            "outcome": outcome,
            "operation_id": preparation["operation_id"],
            "generation_id": preparation["generation_id"],
        });
        if outcome != "ready" {
            if let Some(step) = preparation.get("step") {
                summary["step"] = step.clone();
            }
            if !preparation["blocker"].is_null() {
                summary["blocker"] = preparation["blocker"].clone();
            }
            if let Some(next_actions) = preparation.get("next_actions") {
                summary["next_actions"] = next_actions.clone();
            }
        }
        row["preparation"] = summary;
    }
    for key in [
        "removing",
        "diagnostics",
        "checkout_problem",
        "reconciliation",
    ] {
        if let Some(value) = view.get(key) {
            row[key] = value.clone();
        }
    }
    row
}

/// Runtime filters inspect metadata, before any selected workspace view is built.
fn workspace_state(
    state: &Registry,
    workspace: &super::model::Workspace,
    manager: Option<&str>,
) -> Value {
    use crate::execution::graph::InstancePhase;
    if workspace.removal.is_some() {
        return json!("removed");
    }
    // Each listed workspace reads its own live runs and instances only.
    let runs: Vec<_> = state
        .runs
        .find(super::model::Tag::Workspace, &workspace.id)
        .map(|(_, run)| run)
        .filter(|run| run.state != super::model::RuntimeState::Stopped)
        .collect();
    let Some(manager) = manager else {
        return json!(inspection::offline_pending(runs).unwrap_or("stopped"));
    };
    let active: Vec<_> = state
        .executions
        .instances
        .find(super::model::Tag::Workspace, &workspace.id)
        .map(|(_, instance)| instance)
        .filter(|instance| instance.phase != InstancePhase::Stopped)
        .collect();
    if active.iter().any(|instance| {
        instance.phase == InstancePhase::RecoveryRequired
            && state
                .runs
                .get(&instance.id)
                .is_none_or(crate::execution::process::model::Run::cleanup_blocked)
    }) {
        return json!("recovery_required");
    }
    if active.iter().any(|instance| {
        instance.manager_id != manager || instance.phase == InstancePhase::RecoveryRequired
    }) || (active.is_empty() && runs.iter().any(|run| run.manager_id != manager))
    {
        return json!("stopping");
    }
    if active
        .iter()
        .any(|instance| instance.phase == InstancePhase::Degraded)
    {
        return json!("degraded");
    }
    if active
        .iter()
        .any(|instance| instance.phase == InstancePhase::Stopping)
    {
        return json!("stopping");
    }
    if active.iter().any(|instance| {
        matches!(
            instance.phase,
            InstancePhase::Preparing | InstancePhase::Starting
        )
    }) {
        return json!("starting");
    }
    if !active.is_empty() {
        return json!("running");
    }
    json!(workspace.state)
}

fn resources(
    state: &Registry,
    query: Query<'_>,
    scope: &canonic_mcp_kit::page::Scope,
    start: Option<&str>,
    manager: Option<&str>,
) -> Result<Value> {
    let Query {
        name,
        workspace,
        page,
        ..
    } = query;
    let blockers = name == "manager_blocker_list";
    let rows: Box<dyn Iterator<Item = _>> = match name {
        "manager_blocker_list" => Box::new(blocker_rows(state, workspace, start).into_iter()),
        // Offline inspection has no manager, so nothing it supervises runs.
        "process_list_running" if manager.is_none() => Box::new(std::iter::empty()),
        "process_list_running" => Box::new(process_rows(state, workspace, start, manager)),
        _ => Box::new(process_rows(state, workspace, start, None)),
    };
    let limits = if blockers {
        canonic_mcp_kit::page::Limits::STANDARD
    } else {
        pagination::PROCESS_LIMITS
    };
    let mut result = pagination::collect_with_limits(
        scope,
        page,
        rows,
        |record| {
            Ok(match record {
                Record::Execution(execution) => {
                    let mut value = inspection::execution_record(execution);
                    value["kind"] = json!("execution");
                    value
                }
                Record::Instance(id) => {
                    let mut value = inspection::instance_view(state, id);
                    value["kind"] = json!("instance");
                    value
                }
                Record::Operation(operation) => {
                    let mut value = json!(operation);
                    value["kind"] = json!("operation");
                    value
                }
                Record::Run(run) => {
                    json!({"kind":"generation","id":run.id,"workspace_id":run.workspace_id,"manager_id":run.manager_id,"operation_id":run.operation_id,"ports_released":run.ports_released,"state":if manager.is_some() {json!(run.state)} else {json!(inspection::offline_run_state(run))},
                    "services":run.services,"failure":run.failure,"cleanup_errors":run.cleanup_errors})
                }
            })
        },
        "workspace_show",
        limits,
    )?;
    if blockers {
        result["items_total"] = json!(blocker_rows(state, None, None).len());
    }
    Ok(result)
}

fn process_rows<'a>(
    state: &'a Registry,
    workspace: Option<&str>,
    start: Option<&str>,
    running_in: Option<&str>,
) -> impl Iterator<Item = (Vec<u8>, Record<'a>)> {
    use super::model::{RuntimeState, Tag};
    use crate::execution::graph::{ExecutionPhase, InstancePhase};
    let index = match (running_in, workspace) {
        (Some(_), Some(id)) => Some((Tag::LiveWorkspace, id)),
        (Some(_), None) => Some((Tag::Live, "")),
        (None, workspace) => workspace.map(|id| (Tag::Workspace, id)),
    };
    // Without a manager filter every record is kept; with one, only work that
    // manager is starting or running in the selected workspace.
    let keep =
        move |live: bool, owner: &str| running_in.is_none_or(|manager| live && manager == owner);
    process_records(&state.executions.executions, index, kind_start(start, 'e'))
        .filter(move |(_, execution)| {
            keep(
                matches!(
                    execution.phase,
                    ExecutionPhase::Accepted
                        | ExecutionPhase::Planning
                        | ExecutionPhase::Waiting
                        | ExecutionPhase::Running
                ),
                &execution.manager_id,
            )
        })
        .map(|(id, execution)| (format!("e{id}").into_bytes(), Record::Execution(execution)))
        .chain(
            process_records(&state.executions.instances, index, kind_start(start, 'i'))
                .filter(move |(_, instance)| {
                    keep(
                        matches!(
                            instance.phase,
                            InstancePhase::Preparing
                                | InstancePhase::Starting
                                | InstancePhase::Ready
                                | InstancePhase::Running
                                | InstancePhase::Degraded
                        ),
                        &instance.manager_id,
                    )
                })
                .map(|(id, _)| (format!("i{id}").into_bytes(), Record::Instance(id))),
        )
        .chain(
            process_records(&state.runs, index, kind_start(start, 'r'))
                .filter(move |(_, run)| {
                    keep(
                        !run.stop_requested
                            && matches!(
                                run.state,
                                RuntimeState::Starting
                                    | RuntimeState::Running
                                    | RuntimeState::Degraded
                            ),
                        &run.manager_id,
                    )
                })
                .map(|(id, run)| (format!("r{id}").into_bytes(), Record::Run(run))),
        )
}

enum Record<'a> {
    Execution(&'a crate::execution::graph::Execution),
    Instance(&'a str),
    Operation(&'a super::model::Operation),
    Run(&'a crate::execution::process::model::Run),
}

/// Whether `id` lies after `bound`, the cursor position within its kind.
fn after(bound: &Bound<String>, id: &str) -> bool {
    match bound {
        Bound::Excluded(start) => id > start.as_str(),
        Bound::Included(start) => id >= start.as_str(),
        Bound::Unbounded => true,
    }
}

/// Unsettled executions and operations and unreleased runs after `start`,
/// read through the record indexes rather than retained history.
fn blocker_rows<'a>(
    state: &'a Registry,
    workspace: Option<&str>,
    start: Option<&str>,
) -> Vec<(Vec<u8>, Record<'a>)> {
    use super::model::Tag;
    let (executions, operations, runs) = (
        kind_start(start, 'e'),
        kind_start(start, 'o'),
        kind_start(start, 'r'),
    );
    let in_workspace = |id: &str| workspace.is_none_or(|selected| selected == id);
    let mut rows: Vec<_> = state
        .executions
        .executions
        .live()
        .filter(|(id, execution)| {
            after(&executions, id)
                && in_workspace(&execution.workspace_id)
                && !execution.phase.terminal()
        })
        .map(|(id, execution)| (format!("e{id}").into_bytes(), Record::Execution(execution)))
        .collect();
    rows.extend(
        state
            .operations
            .live()
            .filter(|(id, operation)| {
                after(&operations, id)
                    && !operation.phase.terminal()
                    && operation.runtime_command.is_none()
            })
            .map(|(id, operation)| (format!("o{id}").into_bytes(), Record::Operation(operation))),
    );
    let unreleased: std::collections::BTreeMap<_, _> = state
        .runs
        .live()
        .chain(state.runs.find(Tag::Unreleased, ""))
        .filter(|(id, run)| after(&runs, id) && in_workspace(&run.workspace_id))
        .collect();
    rows.extend(
        unreleased
            .into_iter()
            .map(|(id, run)| (format!("r{id}").into_bytes(), Record::Run(run))),
    );
    rows
}

fn process_records<'a, T: super::model::Indexed>(
    records: &'a super::model::Records<T>,
    index: Option<(super::model::Tag, &str)>,
    bound: Bound<String>,
) -> Box<dyn Iterator<Item = (&'a String, &'a T)> + 'a> {
    if let Some((tag, name)) = index {
        Box::new(records.find_from(tag, name, bound.as_ref().map(String::as_str)))
    } else {
        Box::new(records.range::<String, _>((bound, Bound::Unbounded)))
    }
}

fn kind_start(start: Option<&str>, kind: char) -> Bound<String> {
    match start {
        Some(start) if start.starts_with(kind) => Bound::Excluded(start[1..].to_owned()),
        Some(start) if start.chars().next().is_some_and(|first| first > kind) => {
            Bound::Excluded("z".repeat(32))
        }
        _ => Bound::Unbounded,
    }
}

/// Every embedded collection is a preview with an explicit route to its list.
pub(crate) fn preview(value: &mut Value, field: &str, tool: &str) {
    let known = value.get(format!("{field}_total")).cloned();
    if let Some(items) = value.get_mut(field).and_then(Value::as_array_mut) {
        let total = items.len();
        items.truncate(16);
        value[format!("{field}_total")] = known.unwrap_or_else(|| json!(total));
        value[format!("{field}_tool")] = json!(tool);
    }
}

pub(crate) fn workspace_preview(value: &mut Value) {
    if !value.is_object() {
        return;
    }
    if let Some(work) = value.get_mut("work") {
        preview(work, "labels", "task_export");
    }
    if let Some(runtime) = value.get_mut("runtime") {
        for (field, tool) in [
            ("services", "process_list"),
            ("ports", "process_url"),
            ("routes", "process_url"),
            ("endpoints", "process_url"),
        ] {
            preview_map(runtime, field, tool);
        }
    }
    preview_map(value, "urls", "process_url");
    for field in [
        "commands",
        "processes",
        "executions",
        "instances",
        "runtimes",
    ] {
        preview(value, field, "process_list");
    }
    preview(value, "operations", "operation_list");
    if value["commands"].is_object() {
        preview(&mut value["commands"], "active", "process_list");
    }
    preview(value, "agents", "agent_list");
    if let Some(items) = value
        .get_mut("agents")
        .and_then(|agents| agents.get_mut("items"))
        .and_then(Value::as_array_mut)
    {
        items.truncate(16);
        value["agents_total"] = value["agents"]["total"].clone();
        value["agents_tool"] = json!("agent_list");
    }
}

fn preview_map(value: &mut Value, field: &str, tool: &str) {
    let known = value.get(format!("{field}_total")).cloned();
    if let Some(items) = value.get_mut(field).and_then(Value::as_object_mut) {
        let total = items.len();
        let mut kept = 0;
        items.retain(|_, _| {
            kept += 1;
            kept <= 16
        });
        value[format!("{field}_total")] = known.unwrap_or_else(|| json!(total));
        value[format!("{field}_tool")] = json!(tool);
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::features::task::{model::Document, storage::Reference};
    use crate::workspaces::{
        engine::Engine,
        model::{Binding, id},
    };
    use std::cell::Cell;
    thread_local! {pub(super) static VIEWS:Cell<usize>=const {Cell::new(0)};}

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "One production registry fixture measures view construction before and after boundary deletion"
    )]
    fn workspace_filters_precede_views_and_cursor_survives_deleted_boundary() {
        let temp = assert_fs::TempDir::new().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let root = temp.path().join("profile");
        let engine = Engine::open(&root).unwrap();
        let operation = engine
            .reserve("seed".into(), &checkout, &checkout, &id().unwrap())
            .unwrap()
            .0;
        let mut state = super::super::engine::lock(&engine.store)
            .unwrap()
            .state
            .clone();
        let seed = state.workspaces[&operation.workspace_id].clone();
        state.workspaces.clear();
        for number in 0..120 {
            let id = format!("{number:032x}");
            let mut workspace = seed.clone();
            workspace.id = id.clone();
            workspace.name = format!("work-{number}");
            state.workspaces.insert(id.clone(), workspace);
            let mut summary = crate::features::task::summary(&Document::default());
            summary["priority"] = json!(if number % 2 == 0 { "urgent" } else { "low" });
            state.planning.insert(
                id.clone(),
                Reference {
                    bindings: std::collections::BTreeMap::default(),
                    agent_operations: std::collections::BTreeSet::default(),
                    directory: Binding {
                        path: root.join("workspace-content").join(&id),
                        identity: crate::workspaces::model::Identity::default(),
                    },
                    revision: 0,
                    digest: "0".repeat(64),
                    previous: None,
                    summary,
                },
            );
        }
        let filters = Filters {
            priority: Some("urgent".into()),
            ..Default::default()
        };
        let mut page = Arguments::default();
        VIEWS.set(0);
        let first = read(
            &root,
            &state,
            Query {
                name: "workspace_list",
                workspace: None,
                page: &page,
                filters: &filters,
                removed: false,
                details: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(first["workspaces"].as_array().unwrap().len(), 50);
        assert_eq!(VIEWS.get(), 50);
        page.limit = Some(2);
        let first = read(
            &root,
            &state,
            Query {
                name: "workspace_list",
                workspace: None,
                page: &page,
                filters: &filters,
                removed: false,
                details: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(first["workspaces"][1]["id"], format!("{:032x}", 2));
        state.workspaces.remove(&format!("{:032x}", 2));
        page.cursor = first["next_cursor"].as_str().map(str::to_owned);
        let last = read(
            &root,
            &state,
            Query {
                name: "workspace_list",
                workspace: None,
                page: &page,
                filters: &filters,
                removed: false,
                details: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(last["workspaces"][0]["id"], format!("{:032x}", 4));
        assert_eq!(
            read(
                &root,
                &state,
                Query {
                    name: "workspace_list",
                    workspace: None,
                    page: &page,
                    filters: &Filters::default(),
                    removed: false,
                    details: false,
                },
                None
            )
            .unwrap_err()
            .code,
            "invalid_cursor"
        );
    }

    #[test]
    fn task_filters_match_the_defaults_of_a_workspace_without_task_content() {
        let temp = assert_fs::TempDir::new().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let root = temp.path().join("profile");
        let engine = Engine::open(&root).unwrap();
        let operation = engine
            .reserve("fresh".into(), &checkout, &checkout, &id().unwrap())
            .unwrap()
            .0;
        let mut state = super::super::engine::lock(&engine.store)
            .unwrap()
            .state
            .clone();
        state.planning.clear();
        let listed = |filters: Filters| {
            read(
                &root,
                &state,
                Query {
                    name: "workspace_list",
                    workspace: None,
                    page: &Arguments::default(),
                    filters: &filters,
                    removed: false,
                    details: false,
                },
                None,
            )
            .unwrap()["workspaces"]
                .as_array()
                .unwrap()
                .iter()
                .map(|workspace| workspace["id"].clone())
                .collect::<Vec<_>>()
        };
        let fresh = vec![json!(operation.workspace_id)];
        let priority = |priority: &str| Filters {
            priority: Some(priority.into()),
            ..Default::default()
        };
        assert_eq!(listed(priority("normal")), fresh);
        assert_eq!(listed(priority("urgent")), [] as [serde_json::Value; 0]);
    }

    #[test]
    fn operation_pages_resolve_names_and_seek_past_deleted_keys() {
        let temp = assert_fs::TempDir::new().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let root = temp.path().join("profile");
        let engine = Engine::open(&root).unwrap();
        let seed = engine
            .reserve("selected".into(), &checkout, &checkout, &id().unwrap())
            .unwrap()
            .0;
        let mut state = super::super::engine::lock(&engine.store)
            .unwrap()
            .state
            .clone();
        state.operations.clear();
        for number in 0..8 {
            let mut operation = seed.clone();
            operation.id = format!("{number:032x}");
            state.operations.insert(operation.id.clone(), operation);
        }
        let filters = Filters::default();
        let page = Arguments {
            cursor: None,
            limit: Some(2),
        };
        let query = Query {
            name: "operation_list",
            workspace: Some("selected"),
            page: &page,
            filters: &filters,
            removed: false,
            details: false,
        };
        let first = read(&root, &state, query, None).unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 2);
        let page = Arguments {
            cursor: first["next_cursor"].as_str().map(str::to_owned),
            ..page.clone()
        };
        state.operations.remove(&format!("{:032x}", 1));
        let next = read(
            &root,
            &state,
            Query {
                page: &page,
                ..query
            },
            None,
        )
        .unwrap();
        assert_eq!(next["items"][0]["id"], format!("{:032x}", 2));
    }

    #[test]
    fn running_process_page_seeks_only_the_selected_workspaces_live_records() {
        use crate::execution::graph::{Execution, ExecutionPhase};
        use crate::workspaces::model::index_reads;

        let mut state = Registry::default();
        let insert = |state: &mut Registry, number: u32, workspace: &str| {
            let id = format!("{number:032x}");
            state.executions.executions.insert(
                id.clone(),
                Execution {
                    id: id.clone(),
                    operation_id: id,
                    workspace_id: workspace.into(),
                    manager_id: "manager".into(),
                    request_digest: String::new(),
                    detached: true,
                    phase: ExecutionPhase::Running,
                    roots: BTreeMap::new(),
                    nodes: BTreeSet::new(),
                    service_references: BTreeSet::new(),
                    references_released: false,
                    reason: None,
                    failure: None,
                    configuration_digest: None,
                    command_kind: None,
                    timeout_ms: None,
                    binding: None,
                    agent_kind: None,
                    finished: None,
                },
            );
        };
        for number in 2048..2064 {
            insert(&mut state, number, "selected");
        }
        let scope = pagination::scope("process_list_running", &()).unwrap();
        let page = Arguments {
            limit: Some(1),
            cursor: None,
        };
        let query = Query {
            name: "process_list_running",
            workspace: Some("selected"),
            page: &page,
            filters: &Filters::default(),
            removed: false,
            details: false,
        };
        let start = format!("e{:032x}", 1024);
        let read_page = |state: &Registry| {
            let before = index_reads();
            let result = resources(state, query, &scope, Some(&start), Some("manager")).unwrap();
            assert_eq!(index_reads() - before, 2, "one row and the page lookahead");
            assert_eq!(result["items"][0]["id"], format!("{:032x}", 2048));
            assert!(result["next_cursor"].is_string());
        };
        read_page(&state);
        for number in 0..512 {
            insert(&mut state, number, "selected");
            insert(&mut state, 1025 + number, "neighbor");
        }
        read_page(&state);
    }

    #[test]
    fn running_process_page_includes_work_that_is_still_starting() {
        use crate::execution::graph::{Execution, Instance};
        use crate::execution::process::model::Run;

        let listed = |execution: &str, instance: &str, run: &str| {
            let id = format!("{:032x}", 1);
            let execution: Execution = serde_json::from_value(json!({
                "id":id, "operation_id":id, "workspace_id":"workspace", "manager_id":"manager",
                "request_digest":"", "detached":true, "phase":execution, "roots":{}, "nodes":[],
                "service_references":[], "references_released":false, "reason":null, "failure":null
            }))
            .unwrap();
            let instance: Instance = serde_json::from_value(json!({
                "id":id, "creator_execution":id, "workspace_id":"workspace", "manager_id":"manager",
                "target":"web", "kind":"service", "fingerprint":"", "dependencies":{},
                "service_references":[], "phase":instance, "exit_code":null, "failure":null,
                "cleanup_errors":[]
            }))
            .unwrap();
            let run: Run = serde_json::from_value(json!({
                "id":id, "workspace_id":"workspace", "operation_id":id, "manager_id":"manager",
                "plan_path":"plan.json", "plan_digest":"digest", "inputs_digest":"digest",
                "environment_digest":"digest", "environment_keys":[], "state":run,
                "stop_requested":false, "services":{}, "cleanup_errors":[]
            }))
            .unwrap();
            let mut state = Registry::default();
            state.executions.executions.insert(id.clone(), execution);
            state.executions.instances.insert(id.clone(), instance);
            state.runs.insert(id, run);
            let page = Arguments::default();
            let query = Query {
                name: "process_list_running",
                workspace: None,
                page: &page,
                filters: &Filters::default(),
                removed: false,
                details: false,
            };
            let result = read(Path::new("fixture"), &state, query, Some("manager")).unwrap();
            result["items"].as_array().unwrap().len()
        };
        assert_eq!(listed("accepted", "preparing", "starting"), 3);
        assert_eq!(listed("planning", "preparing", "starting"), 3);
        assert_eq!(listed("waiting", "starting", "starting"), 3);
        assert_eq!(listed("running", "ready", "running"), 3);
        assert_eq!(listed("stopping", "stopping", "stopping"), 0);
        assert_eq!(
            listed("failed", "recovery_required", "recovery_required"),
            0
        );
    }

    #[test]
    fn process_list_continues_at_the_byte_budget_before_the_item_limit() {
        use crate::execution::process::model::{Observation, Run};

        let mut state = Registry::default();
        let services: BTreeMap<_, _> = (0..256)
            .map(|number| {
                (
                    format!("worker-{number:03}"),
                    Observation {
                        phase: "ready".into(),
                        ..Observation::default()
                    },
                )
            })
            .collect();
        let ids: Vec<_> = (1..=3).map(|number| format!("{number:032x}")).collect();
        for id in &ids {
            let run: Run = serde_json::from_value(json!({
                "id":id, "workspace_id":"workspace", "operation_id":id, "manager_id":"manager",
                "plan_path":"plan.json", "plan_digest":"digest", "inputs_digest":"digest",
                "environment_digest":"digest", "environment_keys":[], "state":"running",
                "stop_requested":false, "services":services, "cleanup_errors":[]
            }))
            .unwrap();
            state.runs.insert(id.clone(), run);
        }

        for name in ["process_list", "process_list_running"] {
            let mut page = Arguments::default();
            let mut items = Vec::new();
            for expected in &ids {
                let result = read(
                    Path::new("fixture"),
                    &state,
                    Query {
                        name,
                        workspace: None,
                        page: &page,
                        filters: &Filters::default(),
                        removed: false,
                        details: false,
                    },
                    Some("manager"),
                )
                .unwrap();
                let rows = result["items"].as_array().unwrap();
                assert_eq!(rows.len(), 1, "{name} should paginate before 10 items");
                assert_eq!(rows[0]["id"].as_str(), Some(expected.as_str()));
                assert!(serde_json::to_vec(rows).unwrap().len() <= 24 * 1024);
                items.push(rows[0].clone());
                page.cursor = result["next_cursor"].as_str().map(str::to_owned);
                assert_eq!(page.cursor.is_none(), expected == ids.last().unwrap());
            }
            assert!(serde_json::to_vec(&items[..2]).unwrap().len() > 24 * 1024);
        }
    }

    #[test]
    fn composite_previews_count_and_route_every_array() {
        let mut value = json!({"processes":(0..30).collect::<Vec<_>>(),"operations":(0..40).collect::<Vec<_>>(),"agents":{"items":(0..20).collect::<Vec<_>>(),"total":20}});
        workspace_preview(&mut value);
        assert_eq!(value["processes"].as_array().unwrap().len(), 16);
        assert_eq!(value["processes_total"], 30);
        assert_eq!(value["processes_tool"], "process_list");
        assert_eq!(value["operations_total"], 40);
        assert_eq!(value["agents"]["items"].as_array().unwrap().len(), 16);
        assert_eq!(value["agents_total"], 20);
        assert_eq!(value["agents_tool"], "agent_list");
        workspace_preview(&mut value);
        assert_eq!(value["processes_total"], 30);
        assert_eq!(value["operations_total"], 40);
        let mut absent = Value::Null;
        workspace_preview(&mut absent);
        assert!(absent.is_null());
        value["runtime"] = json!({"services":(0..32).map(|id|(format!("service-{id:02}"),json!(id))).collect::<serde_json::Map<_,_>>()});
        workspace_preview(&mut value);
        assert_eq!(value["runtime"]["services"].as_object().unwrap().len(), 16);
        assert_eq!(value["runtime"]["services_total"], 32);
        assert_eq!(value["runtime"]["services_tool"], "process_list");
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "Fixture builds a 25-workspace registry and asserts compact, detailed and branch-filtered responses"
    )]
    fn workspace_list_defaults_to_compact_rows_supports_details_and_filters_by_branch() {
        let temp = assert_fs::TempDir::new().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let root = temp.path().join("profile");
        let engine = Engine::open(&root).unwrap();
        let operation = engine
            .reserve("seed".into(), &checkout, &checkout, &id().unwrap())
            .unwrap()
            .0;
        let mut state = super::super::engine::lock(&engine.store)
            .unwrap()
            .state
            .clone();
        let seed = state.workspaces[&operation.workspace_id].clone();
        state.workspaces.clear();
        let heavy_copies: Vec<Value> = (0..14)
            .map(|index| {
                json!({
                    "pattern": format!("packages/pkg-{index}/node_modules"),
                    "path": format!("packages/pkg-{index}/node_modules"),
                    "outcome": "cloned",
                    "message": "may be stale: copied from an earlier revision"
                })
            })
            .collect();
        for number in 0..9 {
            let wid = format!("{number:032x}");
            let mut workspace = seed.clone();
            workspace.id = wid.clone();
            workspace.name = format!("feature-{number}");
            workspace.provider = "gate".into();
            workspace.gate_receipt = Some(
                serde_json::from_value(json!({
                    "location": workspace.checkout,
                    "source": temp.path(),
                    "branch": format!("branch-{number}"),
                    "repositories": ["private", "public"],
                    "report": {
                        "ready": true,
                        "repository_details": {
                            "private": {"branch": format!("branch-{number}")},
                            "public": {"branch": if number == 3 { "special-public-branch".to_owned() } else { format!("branch-{number}") }}
                        }
                    }
                }))
                .unwrap(),
            );
            state.workspaces.insert(wid, workspace);
        }
        let view = |workspace: &super::super::model::Workspace| {
            let mut value = inspection::workspace_view(
                &root,
                &state,
                workspace,
                &state.operations[&workspace.operation_id],
            );
            value["copies"] = json!(heavy_copies);
            value["paths"] = json!({"data": {"path": "/tmp/example/data"}});
            value["preparation"] = json!({
                "outcome": "ready",
                "workspace_id": workspace.id,
                "operation_id": workspace.operation_id,
                "generation_id": "11111111111111111111111111111111",
                "current_operation_id": workspace.operation_id,
                "blocker": null,
                "next_actions": [{"tool": "operation_show"}]
            });
            Ok(value)
        };
        let compact = read_with(
            &root,
            &state,
            Query {
                name: "workspace_list",
                workspace: None,
                page: &Arguments::default(),
                filters: &Filters::default(),
                removed: false,
                details: false,
            },
            Some("manager"),
            Some(&view),
        )
        .unwrap();
        let detailed = read_with(
            &root,
            &state,
            Query {
                name: "workspace_list",
                workspace: None,
                page: &Arguments::default(),
                filters: &Filters::default(),
                removed: false,
                details: true,
            },
            Some("manager"),
            Some(&view),
        )
        .unwrap();
        let compact_bytes = serde_json::to_vec(&compact).unwrap().len();
        let detailed_bytes = serde_json::to_vec(&detailed).unwrap().len();
        assert!(
            compact_bytes < 10 * 1024 && compact_bytes < detailed_bytes / 2,
            "compact={compact_bytes}, detailed={detailed_bytes}"
        );
        let row = &compact["workspaces"][0];
        assert_eq!(row["branch"], "branch-0");
        assert!(row.get("branches").is_none());
        assert_eq!(row["preparation"]["outcome"], "ready");
        assert!(row["preparation"].get("next_actions").is_none());
        for omitted in ["gate_receipt", "copies", "executions", "instances", "paths"] {
            assert!(row.get(omitted).is_none(), "compact row included {omitted}");
            assert!(
                detailed["workspaces"][0].get(omitted).is_some(),
                "detailed row omitted {omitted}"
            );
        }
        // Workspace 3 has differing per-repo branches, so compact rows expose `branches`.
        assert_eq!(
            compact["workspaces"][3]["branches"]["public"],
            "special-public-branch"
        );
        // Branch filter matches both primary branch and per-repository Gate branches.
        let filtered = read_with(
            &root,
            &state,
            Query {
                name: "workspace_list",
                workspace: None,
                page: &Arguments::default(),
                filters: &Filters {
                    branch: Some("special-public-branch".into()),
                    ..Default::default()
                },
                removed: false,
                details: false,
            },
            Some("manager"),
            Some(&view),
        )
        .unwrap();
        let rows = filtered["workspaces"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "feature-3");
    }
}
