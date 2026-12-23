//! Retention of finished executions and settled workspace-wide stops. Once
//! an execution or stop settles with nothing else referring to it, the next
//! retirement commit of its workspace moves it, with every record only it
//! uses, to the workspace's history segment ([`storage::history`]), leaving
//! the registry live work. Each workspace's history keeps its newest
//! [`KEPT`] finished commands, [`KEPT_SERVICES`] finished service executions
//! and [`KEPT`] settled stops; older ones are retired with their generation
//! folders. Executions that still hold unresolved receipts, live instances,
//! pending controls, recovery work or generations another record references
//! stay in the registry.

use super::{History, drop_references, remove_history};
use crate::execution::compose;
use crate::execution::graph::{Execution, InstancePhase};
use crate::execution::process::model::GenerationReceipt;
#[cfg(unix)]
use crate::workspaces::model::valid_id;
use crate::workspaces::model::{HistoryKind, Registry, Result, RuntimeState, Tag};
use crate::workspaces::storage::{self, history};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// Finished commands each workspace keeps.
#[cfg(unix)]
pub(crate) const KEPT: usize = 32;

/// Finished service executions each workspace keeps, with their stopped
/// service generations.
#[cfg(unix)]
pub(crate) const KEPT_SERVICES: usize = 8;

/// Settled executions, and settled stops, each workspace keeps in the
/// registry before history: the ones its clients still poll and retry.
#[cfg(unix)]
pub(crate) const RECENT: usize = 4;

/// Allowances in history: finished commands, finished service executions
/// and settled stops.
type Kept = [usize; 3];

/// Moves `workspace`'s settled executions and stops to its history, then
/// retires its history beyond [`KEPT`] commands, [`KEPT_SERVICES`] service
/// executions and [`KEPT`] stops, oldest first by finishing commit; legacy
/// records without a stamp sort oldest. Returns the retired generations'
/// folders; delete them with [`delete_folders`] once the commit carrying
/// this state has succeeded. `root` is the state folder.
#[cfg(unix)]
pub(crate) fn retire(state: &mut Registry, root: &Path, workspace: &str) -> Vec<Retired> {
    move_settled(state, root, workspace, RECENT);
    let kept = in_history(state, workspace, [KEPT, KEPT_SERVICES, KEPT]);
    trim(state, root, workspace, kept)
}

/// Moves settled work during format conversion without retiring any history.
#[cfg(unix)]
pub(crate) fn archive_for_migration(state: &mut Registry, root: &Path) {
    let workspaces: Vec<String> = state.workspaces.keys().cloned().collect();
    for workspace in &workspaces {
        move_settled(state, root, workspace, RECENT);
    }
}

/// [`retire`] that retires only settled stops beyond their allowance.
#[cfg(unix)]
pub(crate) fn retire_stops(state: &mut Registry, root: &Path, workspace: &str) {
    move_settled(state, root, workspace, RECENT);
    let kept = in_history(state, workspace, [usize::MAX, usize::MAX, KEPT]);
    trim(state, root, workspace, kept);
}

/// The allowances left for history once the registry's recent settled work
/// of each class is counted: the allowances cover both.
#[cfg(unix)]
fn in_history(state: &Registry, workspace: &str, allowances: Kept) -> Kept {
    let (executions, stops) = settled_in_registry(state, workspace);
    let commands = executions
        .iter()
        .filter(|id| command(state, &state.executions.executions[*id]))
        .count();
    let services = executions.len() - commands;
    [
        allowances[0].saturating_sub(commands),
        allowances[1].saturating_sub(services),
        allowances[2].saturating_sub(stops.len()),
    ]
}

/// A finite command execution: every node is a command instance it created.
#[cfg(unix)]
fn command(state: &Registry, execution: &Execution) -> bool {
    execution.finite_command(|id| state.executions.instances.get(id))
}

/// Commits the retirement of every settled execution and stop of a removed
/// workspace; unresolved records stay, as for [`retire`]. Its work moves to
/// history, so a removal that kept data or could not delete a volume leaves
/// nothing for other commands to load. With `delete`, history goes too.
/// Returns the folders to delete with [`delete_folders`] after releasing the
/// store.
pub(crate) fn commit_removed(
    store: &mut storage::Store,
    workspace: &str,
    delete: bool,
) -> Result<Vec<Retired>> {
    let root = store.root.clone();
    let (moved, folders) = store.update(|state| {
        let moved = move_all(state, &root, workspace);
        let folders = if delete {
            trim(state, &root, workspace, [0, 0, 0])
        } else {
            Vec::new()
        };
        Ok((moved, folders))
    })?;
    if moved {
        store.renew_checkpoint();
    }
    Ok(folders)
}

/// Moves to history the settled work that removed workspaces still have in
/// the registry, as an earlier Hub left it. Run when the manager opens.
#[cfg(unix)]
pub(crate) fn archive_removed(store: &mut storage::Store) -> Result<()> {
    let state = &store.state;
    let workspaces: Vec<String> = state
        .workspaces
        .values()
        .filter(|workspace| {
            workspace.removal.is_some() && !super::pending_cleanup(state, &workspace.id, None)
        })
        .filter(|workspace| {
            let (executions, stops) = settled_in_registry(state, &workspace.id);
            !executions.is_empty() || !stops.is_empty()
        })
        .map(|workspace| workspace.id.clone())
        .collect();
    if workspaces.is_empty() {
        return Ok(());
    }
    let root = store.root.clone();
    let moved = store.update(|state| {
        let mut moved = false;
        for workspace in &workspaces {
            moved |= move_all(state, &root, workspace);
        }
        Ok(moved)
    })?;
    if moved {
        store.renew_checkpoint();
    }
    Ok(())
}

/// Moves all of `workspace`'s settled work to history. An execution that
/// borrowed another's generation moves first and frees it for the next pass.
fn move_all(state: &mut Registry, root: &Path, workspace: &str) -> bool {
    let mut moved = false;
    while move_settled(state, root, workspace, 0) {
        moved = true;
    }
    moved
}

/// The settled executions and stops of `workspace` still in the registry,
/// oldest first by finishing commit.
fn settled_in_registry(state: &Registry, workspace: &str) -> (Vec<String>, Vec<String>) {
    let mut executions: Vec<(u64, String)> = state
        .executions
        .executions
        .find(Tag::Workspace, workspace)
        .filter(|(_, execution)| retirable(state, execution))
        .map(|(id, execution)| (execution.finished.unwrap_or_default(), id.clone()))
        .collect();
    let retirable_ids: BTreeSet<&str> = executions.iter().map(|(_, id)| id.as_str()).collect();
    let mut stops: Vec<(u64, String)> = state
        .operations
        .find(Tag::Workspace, workspace)
        .filter(|(id, operation)| {
            !operation.phase.unsettled()
                && state.stop_sets.get(*id).is_some_and(|targets| {
                    targets.iter().all(|target| {
                        retirable_ids.contains(target.as_str())
                            || state
                                .executions
                                .executions
                                .get(target)
                                .is_none_or(|execution| retirable(state, execution))
                    })
                })
        })
        .map(|(id, _)| {
            (
                state.stop_finished.get(id).copied().unwrap_or_default(),
                id.clone(),
            )
        })
        .collect();
    executions.sort_unstable();
    stops.sort_unstable();
    let ids = |list: Vec<(u64, String)>| list.into_iter().map(|(_, id)| id).collect();
    (ids(executions), ids(stops))
}

/// Whether `workspace` has more settled work in the registry than it keeps
/// there, so a commit should move some to history.
#[cfg(unix)]
pub(crate) fn movable(state: &Registry, workspace: &str) -> bool {
    let (executions, stops) = settled_in_registry(state, workspace);
    executions.len() > RECENT || stops.len() > RECENT
}

/// Moves the settled executions and stops of `workspace` beyond its newest
/// `recent` of each to its history segment and the registry's directory.
/// The segment is appended and flushed first; if that fails, the records
/// stay in the registry for a later commit. Work this change finished is
/// stamped first, so retention orders it with its finishing commit. Returns
/// whether anything moved.
fn move_settled(state: &mut Registry, root: &Path, workspace: &str, recent: usize) -> bool {
    storage::stamp_touched(state);
    let (mut executions, mut stops) = settled_in_registry(state, workspace);
    executions.truncate(executions.len().saturating_sub(recent));
    stops.truncate(stops.len().saturating_sub(recent));
    // A stop moves only with or after the executions it captured.
    stops.retain(|stop| {
        state.stop_sets[stop].iter().all(|target| {
            executions.contains(target) || !state.executions.executions.contains_key(target)
        })
    });
    let bundles: Vec<_> = executions
        .iter()
        .filter_map(|id| history::execution_bundle(state, id))
        .chain(
            stops
                .iter()
                .filter_map(|id| history::stop_bundle(state, id)),
        )
        .collect();
    if bundles.is_empty() {
        return false;
    }
    let project = crate::workspaces::project::root_of(root);
    if let Err(error) = history::append(root, project, workspace, &bundles) {
        eprintln!("hub manager: history kept in the registry for now: {error}");
        return false;
    }
    let mut moved = History {
        operations: BTreeSet::new(),
        runs: BTreeSet::new(),
        executions: BTreeSet::new(),
    };
    for bundle in &bundles {
        moved.operations.extend(bundle.operations.keys().cloned());
        moved.runs.extend(bundle.runs.keys().cloned());
        moved
            .executions
            .extend(bundle.execution.as_ref().map(|e| e.id.clone()));
    }
    // Stop sets and caller hosts keep naming moved executions, which history
    // still holds; retiring them from history drops those references.
    remove_history(state, &moved);
    for bundle in &bundles {
        for (id, entry) in bundle.refs(workspace) {
            state.history.insert(id, entry);
        }
    }
    true
}

/// Retires `workspace`'s history beyond `kept`, preserving bundles that own
/// generations still referenced by retained executions. Once the commit is
/// durable the store rewrites an oversized segment.
fn trim(state: &mut Registry, root: &Path, workspace: &str, kept: Kept) -> Vec<Retired> {
    // A confirmed cleanup inventory can still name any one of these plans.
    if super::pending_cleanup(state, workspace, None) {
        return Vec::new();
    }
    let mut classes: [Vec<(u64, String)>; 3] = Default::default();
    for (_, entry) in state.history.find(Tag::Workspace, workspace) {
        let class = match entry.kind {
            HistoryKind::Execution if entry.command => 0,
            HistoryKind::Execution => 1,
            HistoryKind::Stop => 2,
            _ => continue,
        };
        classes[class].push((entry.finished, entry.bundle.clone()));
    }
    let mut retired = BTreeSet::new();
    for (bundles, kept) in classes.iter_mut().zip(kept) {
        if bundles.len() > kept {
            bundles.sort_unstable();
            bundles.truncate(bundles.len() - kept);
            retired.extend(bundles.drain(..).map(|(_, id)| id));
        }
    }
    if retired.is_empty() {
        return Vec::new();
    }
    if let Err(error) = keep_borrowed_generations(state, root, workspace, &mut retired) {
        eprintln!("hub manager: retained generations were kept: {error}");
        return Vec::new();
    }
    let entries: Vec<(String, HistoryKind)> = state
        .history
        .find(Tag::Workspace, workspace)
        .filter(|(_, entry)| retired.contains(&entry.bundle))
        .map(|(id, entry)| (id.clone(), entry.kind))
        .collect();
    let generations = state.workspaces.get(workspace).map(|registered| {
        root.join("workspaces")
            .join(&registered.data_id)
            .join("generations")
    });
    let mut folders = Vec::new();
    let executions: BTreeSet<String> = entries
        .iter()
        .filter(|(_, kind)| *kind == HistoryKind::Execution)
        .map(|(id, _)| id.clone())
        .collect();
    drop_references(state, &executions);
    for (id, kind) in entries {
        state.history.remove(&id);
        if kind == HistoryKind::Generation
            && let Some(generations) = &generations
        {
            folders.push(Retired {
                path: generations.join(&id),
                workspace_id: workspace.to_owned(),
                generation_id: id,
            });
        }
    }
    // The store rewrites the segment once this commit is durable.
    folders
}

/// A kept bundle can borrow a generation from a bundle selected for retirement.
/// Protect its owner and follow that owner's references transitively.
fn keep_borrowed_generations(
    state: &Registry,
    root: &Path,
    workspace: &str,
    retired: &mut BTreeSet<String>,
) -> Result<()> {
    let candidates: Vec<_> = state
        .history
        .find(Tag::Workspace, workspace)
        .filter(|(_, entry)| {
            entry.kind == HistoryKind::Generation && retired.contains(&entry.bundle)
        })
        .map(|(id, _)| id)
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let bundles = history::retained(state, root, workspace)?;
    let bundles: std::collections::BTreeMap<_, _> = bundles
        .iter()
        .map(|bundle| (bundle.id.as_str(), bundle))
        .collect();
    let missing = || {
        crate::workspaces::model::Error::new(
            "corrupt_history",
            "a retained execution's history is missing",
        )
    };
    for generation in &candidates {
        let entry = &state.history[*generation];
        if !bundles
            .get(entry.bundle.as_str())
            .is_some_and(|bundle| bundle.runs.contains_key(*generation))
        {
            return Err(missing());
        }
    }
    let released = state
        .workspaces
        .get(workspace)
        .map_or(&[][..], |workspace| workspace.released_volumes.as_slice());
    let mut volumes: BTreeSet<_> = state
        .runs
        .find(Tag::Workspace, workspace)
        .flat_map(|(_, run)| compose::unreleased_volumes(run, released))
        .collect();
    for bundle in bundles
        .values()
        .filter(|bundle| !retired.contains(&bundle.id))
    {
        volumes.extend(
            bundle
                .runs
                .values()
                .flat_map(|run| compose::unreleased_volumes(run, released)),
        );
    }
    // Keep one archived report and its generation plan for any volume whose
    // exact receipt would otherwise be discarded. Later runs can take over.
    for bundle in bundles.values() {
        for receipt in bundle
            .runs
            .values()
            .flat_map(|run| compose::unreleased_volumes(run, released))
        {
            if volumes.insert(receipt) {
                retired.remove(&bundle.id);
            }
        }
    }
    let mut needed: Vec<&str> = candidates
        .into_iter()
        .filter(|id| pinned(state, id))
        .map(String::as_str)
        .collect();
    for (id, entry) in state.history.find(Tag::Workspace, workspace) {
        if entry.kind == HistoryKind::Execution && !retired.contains(id) {
            retain_bundle_dependencies(bundles.get(id.as_str()).ok_or_else(missing)?, &mut needed);
        }
    }
    while let Some(id) = needed.pop() {
        if let Some(entry) = state.history.get(id)
            && entry.kind == HistoryKind::Generation
            && retired.remove(&entry.bundle)
        {
            retain_bundle_dependencies(
                bundles.get(entry.bundle.as_str()).ok_or_else(missing)?,
                &mut needed,
            );
        }
    }
    Ok(())
}

fn retain_bundle_dependencies<'a>(bundle: &'a history::Bundle, needed: &mut Vec<&'a str>) {
    if let Some(execution) = &bundle.execution {
        needed.extend(
            execution
                .roots
                .values()
                .chain(&execution.service_references)
                .map(String::as_str),
        );
    }
    for instance in bundle.instances.values() {
        needed.extend(
            instance
                .dependencies
                .keys()
                .chain(&instance.service_references)
                .map(String::as_str),
        );
    }
}

/// A retired generation's folder, deleted once the commit that retired it
/// succeeded.
pub(crate) struct Retired {
    path: PathBuf,
    workspace_id: String,
    generation_id: String,
}

/// Deletes retired generation folders that Hub provably owns: the folder's
/// `owner.json` names its workspace and generation. The folder's identity is
/// observed before that receipt is read and again just before deletion, so a
/// folder replaced in between is left alone, as is one without the receipt.
/// The records are already gone, so a folder that cannot be deleted holds
/// only Hub's own files for a generation nothing refers to; it is reported,
/// not retried.
pub(crate) fn delete_folders(folders: &[Retired]) {
    for folder in folders {
        let Ok(observed) = storage::identity(&folder.path) else {
            continue;
        };
        if owned_generation(
            &folder.path,
            None,
            &folder.workspace_id,
            &folder.generation_id,
        ) && storage::identity(&folder.path).is_ok_and(|current| current == observed)
        {
            delete_generation(&folder.path, "retired");
        }
    }
}

/// Whether the folder at `path` holds Hub's receipt for `generation` of
/// `workspace`, and of state `root_id` when given. Persisted receipts carry
/// no native identity, so a recorded one is compared only when present.
fn owned_generation(path: &Path, root_id: Option<&str>, workspace: &str, generation: &str) -> bool {
    std::fs::read(path.join("owner.json"))
        .ok()
        .and_then(|bytes| storage::decode::<GenerationReceipt>(&bytes).ok())
        .is_some_and(|receipt| {
            root_id.is_none_or(|root_id| receipt.root_id == root_id)
                && receipt.workspace_id == workspace
                && receipt.generation_id == generation
                && storage::identity(path)
                    .is_ok_and(|identity| identity.matches(&receipt.directory.identity))
        })
}

/// Deletes generation folders that no record names any more: a retired
/// generation's folder is deleted only after the commit that dropped its
/// records, so a crash in between leaves it behind. Run when the manager
/// opens, before it serves anything. A run is recorded before its folder is
/// created, so a folder no run names is never one being prepared. Only a
/// folder whose `owner.json` names this project state, workspace and generation is
/// deleted, and only in a workspace that is not removed or being cleaned up,
/// whose data folder is still the one recorded.
#[cfg(unix)]
pub(crate) fn delete_unrecorded_folders(root_id: &str, root: &Path, state: &Registry) {
    for workspace in state.workspaces.values().filter(|workspace| {
        workspace.removal.is_none() && !super::pending_cleanup(state, &workspace.id, None)
    }) {
        let data = root.join("workspaces").join(&workspace.data_id);
        if !storage::matches_identity(&data, workspace.data_receipt.as_ref()).unwrap_or(false) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(data.join("generations")) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(generation) = name.to_str().filter(|name| valid_id(name)) else {
                continue;
            };
            if state.runs.contains_key(generation)
                || state.history.contains_key(generation)
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            let path = entry.path();
            if owned_generation(&path, Some(root_id), &workspace.id, generation) {
                delete_generation(&path, "unrecorded");
            }
        }
    }
}

fn delete_generation(path: &Path, kind: &str) {
    crate::execution::process::temporary::retire(&path.join("plan.json"));
    if let Err(error) = std::fs::remove_dir_all(path) {
        eprintln!(
            "hub manager: delete {kind} generation {}: {error}",
            path.display()
        );
    }
}

/// Whether other records still need the execution or generation `id`: a
/// closure's barrier, a frozen stop or recovery control whose outcome is not
/// recorded yet, an unsettled workspace-wide stop, or another execution or
/// its instance that depends on or borrowed it. A finished control reports
/// its target's phase, which retirement only deletes once settled, and is
/// deleted with it. Reads only live work and the records that refer to `id`.
fn pinned(state: &Registry, id: &str) -> bool {
    use crate::workspaces::manager::control::Action;
    let creator = state
        .executions
        .instances
        .get(id)
        .map(|instance| instance.creator_execution.as_str());
    state
        .executions
        .executions
        .find(Tag::Target, id)
        .any(|(execution, _)| Some(execution.as_str()) != creator)
        || state
            .closures
            .live()
            .any(|(_, close)| close.family.iter().any(|member| member == id))
        || state.controls.find(Tag::Target, id).any(|(_, record)| {
            record.phase.unsettled()
                && matches!(
                    record.action,
                    Action::StopExecution { .. } | Action::RecoverGeneration { .. }
                )
        })
        || state.stop_sets.find(Tag::Target, id).any(|(operation, _)| {
            state
                .operations
                .get(operation)
                .is_none_or(|operation| operation.phase.unsettled())
        })
        || state
            .executions
            .instances
            .find(Tag::Dependency, id)
            .any(|(_, instance)| {
                state
                    .executions
                    .instances
                    .get(id)
                    .is_none_or(|other| other.creator_execution != instance.creator_execution)
            })
}

/// A finished execution whose every record is resolved: its execution and
/// operations settled, its instances stopped with verified cleanup, its runs
/// stopped with released ports, and nothing else refers to it.
fn retirable(state: &Registry, execution: &Execution) -> bool {
    let settled = |operation: &str| {
        state
            .operations
            .get(operation)
            .is_some_and(|operation| !operation.phase.unsettled())
    };
    execution.phase.finished()
        && execution.references_released
        && settled(&execution.operation_id)
        && !pinned(state, &execution.id)
        && execution.nodes.iter().all(|generation| {
            let instance = &state.executions.instances[generation];
            instance.phase == InstancePhase::Stopped
                && !pinned(state, generation)
                && instance.cleanup_errors.is_empty()
                && state.runs.get(generation).is_some_and(|run| {
                    run.state == RuntimeState::Stopped
                        && (run.ports_released || run.ports.is_empty())
                        && run.cleanup_errors.is_empty()
                        && run.consumer.is_none()
                        && settled(&run.operation_id)
                })
        })
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
