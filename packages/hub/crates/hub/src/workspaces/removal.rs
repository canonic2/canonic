//! Registration retirement, selected cleanup, checkout deletion and data reset under the
//! existing lifecycle owner. Destructive work binds a digest-confirmed inventory
//! in a private file, journals its intent before any effect and resumes after
//! manager loss through the next owner's automatic reconciliation, from that
//! same inventory. Unknown never counts as absent.

use super::{
    engine::{Engine, lock},
    model::{
        Binding, Cleanup, Error, Identity, Operation, Outcome, Phase, RECEIPT_VERSION as VERSION,
        Registry, Result, RuntimeState, Tombstone, Workspace, id, now, one_line, valid_id,
    },
    storage,
};
use crate::checkout::{gate, git};
use crate::execution::{compose, process};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path, sync::Arc};

pub(crate) mod assessment;
#[cfg(unix)]
mod checkout_users;
pub(crate) mod forgets;
mod hooks;
mod preparation;
pub(crate) mod retention;
mod selected;
#[cfg(test)]
#[cfg(unix)]
mod tests;

pub(crate) use forgets::Forget;

/// Top-level entries per reset; a larger inventory refuses instead of growing unbounded.
const MAX_ENTRIES: usize = 65_536;

/// Recent removal previews whose digest a confirmation may still name.
const REVIEWED_INVENTORIES: usize = 16;

/// Gate removal plans remembered as live until an attempt acts on them.
const LIVE_GATE_PLANS: usize = 16;

/// Adds a forgetting removal's state to its operation view: `forget_pending`
/// while it runs, so a waiting caller keeps polling, then its outcome. A
/// removal whose record is already forgotten answers with its last view.
pub(crate) fn with_forget_outcome(
    engine: &Engine,
    id: &str,
    result: Result<Value>,
) -> Result<Value> {
    let Some(forget) = forgotten(engine, id)? else {
        return result;
    };
    // The record can be forgotten while `result` is being read, which leaves
    // out what only the record could tell, such as the kept branches.
    if let Some(last) = &forget.view
        && last.get("forgotten").is_some()
    {
        return Ok(last.clone());
    }
    match result {
        Ok(mut view) if !forget.done => {
            view["forget_pending"] = json!(true);
            Ok(view)
        }
        Ok(mut view) => {
            if let Some(last) = forget.view.as_ref() {
                if let Some(error) = last.get("forget_error") {
                    view["forget_error"] = error.clone();
                }
                if let Some(error) = last.get("outcome_not_persisted") {
                    view["outcome_not_persisted"] = error.clone();
                }
            }
            Ok(view)
        }
        Err(error) if error.code == "operation_missing" => match forget.view {
            Some(mut view) if !forget.done || view.get("forgotten").is_some() => {
                if !forget.done {
                    view["forget_pending"] = json!(true);
                }
                Ok(view)
            }
            _ => Err(error),
        },
        Err(error) => Err(error),
    }
}

fn forgotten(engine: &Engine, id: &str) -> Result<Option<Forget>> {
    Ok(lock(&engine.removal_forgets)?.find(id))
}

/// One exact target of a confirmed destructive operation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Item {
    /// A coordinated cleanup, with each component bound to this same confirmation.
    Selected {
        borrowed: bool,
        selection: super::model::CleanupSelection,
        checkout: Option<Box<Inventory>>,
        data: Option<Box<Inventory>>,
        branches: Vec<git::branches::Target>,
    },
    /// A top-level entry of an owned root; deletion requires the same native identity.
    Entry {
        root: String,
        name: String,
        identity: Identity,
        directory: bool,
    },
    /// A retained named volume, observed on its recorded engine, or
    /// `unobserved` when a removal could not reach that engine.
    Volume {
        generation: String,
        service: String,
        engine: String,
        object: compose::Object,
        present: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unobserved: bool,
    },
    /// A managed Git worktree with clean, unlocked provider checks.
    Checkout {
        directory: Binding,
        branch: String,
        head: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        missing: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes: Option<git::discard::Evidence>,
    },
    /// Hub owns its complete confirmed inventory and removal journal.
    GateCheckout {
        #[serde(default)]
        discard_changes: bool,
        #[serde(default)]
        changes: Value,
        directory: Binding,
        branch: String,
        digest: String,
        heads: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        missing: bool,
        /// Unassigned paths the digest confirms for deletion, bounded, and their total.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unassigned: Vec<String>,
        #[serde(default, skip_serializing_if = "is_zero")]
        unassigned_count: u64,
    },
    /// Accepted native preparation, including absent or partly allocated resources.
    GatePreparation {
        #[serde(default)]
        discard_changes: bool,
        #[serde(default)]
        changes: Value,
        digest: String,
        heads: BTreeMap<String, String>,
    },
    /// Reciprocal Git registration, empty owned directory or verified absence.
    GitPreparation {
        #[serde(default)]
        discard_changes: bool,
        directory: Option<Binding>,
        receipt: Option<git::Receipt>,
        head: Option<String>,
        present: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes: Option<git::discard::Evidence>,
    },
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inventory {
    version: u32,
    workspace_id: String,
    kind: String,
    roots: BTreeMap<String, Binding>,
    items: Vec<Item>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before_remove: Option<hooks::Plan>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) task_unreadable: bool,
}

/// Whether `agent_usage` reported an unreadable committed task record.
fn task_unreadable_usage(usage: &Value) -> bool {
    usage["observations"]
        .as_array()
        .is_some_and(|items| items.iter().any(|entry| entry["task_unreadable"] == true))
}

/// The requested cleanup, compared with recorded operations for retries.
struct Request<'a> {
    selector: &'a str,
    kind: &'a str,
    delete_checkout: bool,
    discard_changes: bool,
    confirm: Option<&'a str>,
    id: &'a str,
    selection: Option<super::model::CleanupSelection>,
}

impl Engine {
    /// Whether a new cleanup may be recorded under `request`. The caller holds
    /// the store lock, as cancelling a closure does when it withdraws one.
    fn admit_request(&self, state: &Registry, request: &str) -> Result<()> {
        if lock(&self.withdrawn_removals)?.contains(request) {
            return Err(Error::new(
                "operation_cancelled",
                "the closure that requested this removal was cancelled; nothing was deleted",
            ));
        }
        if state.request_known(request) {
            return Err(Error::new(
                "request_conflict",
                "request ID already names another operation",
            ));
        }
        Ok(())
    }

    /// Retires a registration, or plans/confirms deletion of its managed Git or Gate checkout.
    pub(crate) fn remove_workspace(
        self: &Arc<Self>,
        selector: &str,
        delete_checkout: bool,
        discard_changes: bool,
        confirm: Option<&str>,
        request: &str,
    ) -> Result<Value> {
        super::closure::removal_request(
            &lock(&self.store)?.state,
            request,
            selector,
            delete_checkout,
            None,
            discard_changes,
            confirm,
        )?;
        let input = Request {
            selector,
            kind: "remove",
            delete_checkout,
            discard_changes,
            confirm,
            id: request,
            selection: None,
        };
        if let Some(operation) = self.cleanup_retry(&input)? {
            return self.operation(&operation);
        }
        if discard_changes && !delete_checkout {
            return Err(Error::new(
                "invocation",
                "discard requires checkout deletion",
            ));
        }
        let workspace = self.cleanup_workspace(selector, delete_checkout)?;
        if !delete_checkout {
            return self.retire(&workspace, request);
        }
        // Already removed: report that removal, with anything still left at the path.
        if let Some(retired) = &workspace.removal
            && retired.checkout == "deleted"
        {
            let mut result = self.operation(&retired.operation_id)?;
            if fs::symlink_metadata(&workspace.checkout.path).is_err()
                && let Some(results) = result["operation"]["cleanup"]["results"].as_object_mut()
            {
                for outcome in results.values_mut() {
                    outcome.as_object_mut().map(|o| o.remove("remaining"));
                }
            }
            return Ok(result);
        }
        match workspace.provider.as_str() {
            "git" | "gate" => {}
            _ => {
                return Err(Error::new(
                    "checkout_borrowed",
                    "attached directories cannot be deleted by Hub",
                ));
            }
        }
        if let Some(result) = self.join_removal(&workspace, confirm, None)? {
            return Ok(result);
        }
        self.admit(&workspace, &input)
    }

    /// A confirmed checkout removal of this workspace that has not finished.
    /// A preview shows its confirmed inventory and digest; confirming that
    /// digest follows it while it runs and resumes it when it stopped, so a
    /// repeated removal joins the first instead of refusing. A selected
    /// removal joins only one with the same selection: other options refuse,
    /// naming how to resume the unfinished one, so a review never shows
    /// choices the request did not make. Forgetting follows a removal only when
    /// its own review selected it.
    pub(crate) fn join_removal(
        self: &Arc<Self>,
        workspace: &Workspace,
        confirm: Option<&str>,
        requested: Option<&super::model::CleanupSelection>,
    ) -> Result<Option<Value>> {
        let (pending, root, address) = {
            let store = lock(&self.store)?;
            let pending = store
                .state
                .operations
                .find(super::model::Tag::Workspace, &workspace.id)
                .map(|(_, op)| op)
                .find(|op| {
                    op.cleanup.as_ref().is_some_and(|c| {
                        (c.kind == "remove" && c.delete_checkout) || c.kind == "cleanup"
                    }) && op.phase.unsettled()
                })
                .cloned();
            (pending, store.root.clone(), store.state.address(workspace))
        };
        let Some(pending) = pending else {
            return Ok(None);
        };
        let cleanup = pending.cleanup.as_ref().expect("cleanup record");
        let digest = cleanup.digest.clone().unwrap_or_default();
        let inventory = read_inventory(cleanup, workspace)?;
        let saved = match inventory.items.first() {
            Some(Item::Selected { selection, .. }) => Some(selection),
            _ => None,
        };
        if let Some(requested) = requested
            && saved != Some(requested)
        {
            let id = &workspace.id;
            let resume = saved.map_or_else(
                || format!("Hub finishes it by itself; check it with hub workspace show -w {id}"),
                |saved| {
                    format!(
                        "continue it with hub workspace remove -w {id}{}",
                        selection_flags(saved)
                    )
                },
            );
            let forget = if requested.history && !saved.is_some_and(|saved| saved.history) {
                format!(", then forget the record with hub workspace remove -w {id} --forget")
            } else {
                String::new()
            };
            return Err(Error::new(
                "cleanup_pending",
                format!(
                    "unfinished removal {} of this workspace has other options; {resume}{forget}",
                    pending.id
                ),
            ));
        }
        match confirm {
            None => {
                let mut result = summary(&inventory, &digest, workspace, &address, &root);
                result["pending_operation"] = json!(pending.id);
                Ok(Some(result))
            }
            Some(confirm) if confirm == digest => {
                if pending.phase == Phase::EffectPending && pending.manager_id == self.manager_id {
                    self.operation(&pending.id).map(Some)
                } else {
                    self.recover_cleanup(&pending.id, &pending.generation_id)
                        .map(Some)
                }
            }
            Some(_) => Err(Error::new(
                "inventory_changed",
                "a confirmed removal of this workspace is unfinished; preview again to continue it",
            )),
        }
    }

    /// Plans or confirms a reset of a workspace's exact owned data inventory.
    pub(crate) fn reset_data(
        self: &Arc<Self>,
        selector: &str,
        confirm: Option<&str>,
        request: &str,
    ) -> Result<Value> {
        let input = Request {
            selector,
            kind: "reset",
            delete_checkout: false,
            discard_changes: false,
            confirm,
            id: request,
            selection: None,
        };
        if let Some(operation) = self.cleanup_retry(&input)? {
            return self.operation(&operation);
        }
        // A tombstone's retained data stays resettable by its exact ID.
        let workspace = self.cleanup_workspace(selector, true)?;
        self.admit(&workspace, &input)
    }

    /// Deletes a retired registration's record and Hub's private folder for it.
    ///
    /// An unambiguous workspace name, address or ID is accepted, and only once its data reset
    /// inventory is empty: no application data, temporary files or present named
    /// volume remain, so nothing of value loses its owner. The private folder then
    /// holds only Hub's own plans, receipts and logs. The checkout is never touched.
    #[expect(
        clippy::too_many_lines,
        reason = "Forgetting rechecks admission, the data inventory and running direct commands before one commit"
    )]
    pub(crate) fn forget_workspace(self: &Arc<Self>, selector: &str) -> Result<Value> {
        let store = lock(&self.store)?;
        let matches: Vec<_> = store
            .state
            .workspaces
            .values()
            .filter(|workspace| store.state.selects(workspace, selector))
            .collect();
        let [workspace] = matches.as_slice() else {
            return Err(store.state.selection_refusal(selector));
        };
        let workspace = (*workspace).clone();
        drop(store);
        if workspace.removal.is_none() {
            return Err(Error::new(
                "workspace_active",
                "remove the workspace first, then delete its saved history",
            ));
        }
        let mutex = self.workspace_lock(&workspace.id)?;
        let _admission = lock(&mutex)?;
        let managed = self.owns_checkout(&workspace)?;
        if managed {
            self.forget_checkout_check(&workspace)?;
        }
        let root = {
            let store = lock(&self.store)?;
            if store
                .state
                .planning
                .get(&workspace.id)
                .is_some_and(|r| r.summary["agent_unknown"].as_u64().unwrap_or(0) > 0)
            {
                return Err(Error::new(
                    "agent_outcome_unknown",
                    "acknowledge agent requests with unknown outcomes (hub operation cancel --reason) before forgetting their history",
                ));
            }
            admissible(
                &store.state,
                &self.manager_id,
                &workspace.id,
                None,
                "reset",
                false,
            )?;
            store.root.clone()
        };
        let _direct = super::direct::exclusive(&root, &workspace.id)?;
        let directory = root.join("workspaces").join(&workspace.data_id);
        if workspace.data_receipt.is_some() {
            let inventory = self.reset_inventory(&workspace)?;
            if inventory
                .items
                .iter()
                .any(|item| !matches!(item, Item::Volume { present: false, .. }))
            {
                return Err(Error::new(
                    "data_retained",
                    format!(
                        "the workspace still has data, temporary files or volumes; run hub workspace data-reset -w {} first",
                        workspace.id
                    ),
                ));
            }
            if let Some(path) = self.unlisted_temporary(&workspace)? {
                return Err(Error::new(
                    "data_retained",
                    format!(
                        "{} holds temporary files of a generation whose cleanup reported errors; data reset does not cover them, so check and delete them first",
                        path.display()
                    ),
                ));
            }
        } else if fs::symlink_metadata(&directory).is_ok() {
            return Err(Error::new(
                "path_replaced",
                "private workspace data exists without a receipt",
            ));
        }
        if managed
            && workspace
                .removal
                .as_ref()
                .is_none_or(|retired| retired.checkout != "deleted")
        {
            git::absent(&workspace.checkout.path)?;
        }
        let (address, content) = {
            let store = lock(&self.store)?;
            if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(Error::new("manager_stopping", "manager is shutting down"));
            }
            admissible(
                &store.state,
                &self.manager_id,
                &workspace.id,
                None,
                "reset",
                false,
            )?;
            let address = store.state.address(&workspace);
            let content = store.state.planning.get(&workspace.id).cloned();
            // Its data folders are deleted only once forgetting is durable.
            storage::Store::commit_released(store, |state| {
                forget(state, &workspace);
                Ok(())
            })?;
            (address, content)
        };
        super::direct::forget(&root, &workspace.id);
        let content_kept = content.is_some_and(|reference| {
            if storage::verify(&reference.directory).is_ok()
                && storage::pinned_bodies(&root, &workspace.id).is_ok_and(|pins| pins.is_empty())
            {
                let _ = fs::remove_dir_all(&reference.directory.path);
            }
            fs::symlink_metadata(&reference.directory.path).is_ok()
        });
        // The record is gone. A folder that cannot be deleted holds only Hub's
        // own records, so the result reports it instead of failing. A workspace that
        // never got a folder has nothing to delete or keep.
        if let Some(receipt) = &workspace.data_receipt
            && storage::identity(&directory).is_ok_and(|actual| actual.matches(receipt))
        {
            let _ = fs::remove_dir_all(&directory);
        }
        Ok(json!({
            "forgotten": true,
            "workspace_id": workspace.id,
            "address": address,
            "data_root": directory,
            "data_root_kept": fs::symlink_metadata(&directory).is_ok(),
            "content_kept": content_kept,
        }))
    }

    /// Takes over an interrupted or unresolved cleanup and resumes its confirmed inventory.
    pub(crate) fn recover_cleanup(
        self: &Arc<Self>,
        operation: &str,
        generation: &str,
    ) -> Result<Value> {
        {
            let store = lock(&self.store)?;
            let op =
                store.state.operations.get(operation).ok_or_else(|| {
                    Error::new("operation_missing", "operation ID is not registered")
                })?;
            if op.generation_id != generation {
                return Err(Error::new(
                    "stale_generation",
                    "recovery generation differs",
                ));
            }
            if !op.phase.unsettled() {
                drop(store);
                return self.operation(operation);
            }
            if op.manager_id == self.manager_id && op.phase == Phase::EffectPending {
                return Err(Error::new(
                    "cleanup_active",
                    "this manager is still running the cleanup",
                ));
            }
            storage::Store::commit_released(store, |state| {
                let op = state
                    .operations
                    .get_mut(operation)
                    .expect("operation exists");
                op.manager_id.clone_from(&self.manager_id);
                op.phase = Phase::EffectPending;
                op.detail = None;
                op.message = None;
                Ok(())
            })?;
        }
        self.spawn_cleanup(operation, generation, true);
        self.operation(operation)
    }

    fn cleanup_retry(&self, input: &Request<'_>) -> Result<Option<String>> {
        let store = lock(&self.store)?;
        let Some(op) = store
            .state
            .requests
            .get(input.id)
            .and_then(|id| store.state.operations.get(id))
        else {
            return Ok(None);
        };
        let workspace = &store.state.workspaces[&op.workspace_id];
        let confirmed = if input.kind == "remove" && !input.delete_checkout {
            input.confirm.is_none()
        } else {
            input.confirm.is_some()
        };
        if store.state.selects(workspace, input.selector)
            && confirmed
            && op.cleanup.as_ref().is_some_and(|c| {
                c.kind == input.kind
                    && c.delete_checkout == input.delete_checkout
                    && c.discard_changes == input.discard_changes
                    && c.digest.as_deref() == input.confirm
                    && input.selection.as_ref().is_none_or(|selection| {
                        read_inventory(c, workspace).is_ok_and(|inventory| {
                            matches!(inventory.items.first(), Some(Item::Selected { selection: saved, .. }) if saved == selection)
                        })
                    })
            })
        {
            return Ok(Some(op.id.clone()));
        }
        Err(Error::new(
            "request_conflict",
            "request ID already has different arguments",
        ))
    }

    fn cleanup_workspace(&self, selector: &str, tombstones: bool) -> Result<Workspace> {
        let store = lock(&self.store)?;
        let live: Vec<_> = store
            .state
            .workspaces
            .values()
            .filter(|s| s.removal.is_none() && store.state.selects(s, selector))
            .collect();
        if let [workspace] = live.as_slice() {
            return Ok((*workspace).clone());
        }
        if live.is_empty() {
            let retired: Vec<_> = store
                .state
                .workspaces
                .values()
                .filter(|workspace| {
                    store.state.selects(workspace, selector)
                        && (!tombstones || workspace.id == selector)
                })
                .collect();
            if let [workspace] = retired.as_slice() {
                if tombstones {
                    return Ok((*workspace).clone());
                }
                return Err(Error::new(
                    "workspace_removed",
                    format!(
                        "the workspace is already removed; delete what it kept with hub workspace remove -w {id}, or its record too with hub workspace remove -w {id} --forget",
                        id = workspace.id
                    ),
                ));
            }
        }
        Err(store.state.selection_refusal(selector))
    }

    fn retire(&self, workspace: &Workspace, request: &str) -> Result<Value> {
        if !valid_id(request) {
            return Err(Error::new(
                "request_id",
                "request IDs must be 32 lowercase hex digits",
            ));
        }
        let mutex = self.workspace_lock(&workspace.id)?;
        let _admission = lock(&mutex)?;
        let store = lock(&self.store)?;
        // Like a recorded execution, a direct shell or exec keeps its workspace
        // registered: retiring would free the name under its workspace ID and paths.
        let _direct = super::direct::exclusive(&store.root, &workspace.id)?;
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::new("manager_stopping", "manager is shutting down"));
        }
        self.admit_request(&store.state, request)?;
        admissible(
            &store.state,
            &self.manager_id,
            &workspace.id,
            Some(request),
            "remove",
            false,
        )?;
        let borrowed = storage::Store::commit_released(store, |state| {
            let mut operation = cleanup_operation(state, workspace, request, &self.manager_id)?;
            operation.phase = Phase::Succeeded;
            operation.cleanup = Some(Cleanup {
                discard_changes: false,
                kind: "remove".into(),
                delete_checkout: false,
                digest: None,
                inventory: None,
                results: BTreeMap::new(),
            });
            state
                .workspaces
                .get_mut(&workspace.id)
                .expect("workspace exists")
                .removal = Some(Tombstone {
                operation_id: request.into(),
                removed_at: now(),
                checkout: "retained".into(),
            });
            let registration = state.operations[&workspace.operation_id].attach();
            let borrowed =
                registration.git.is_none() && !super::engine::creates_gate_workspace(registration);
            state.operations.insert(request.into(), operation);
            state.requests.insert(request.into(), request.into());
            super::root::record_retirement(state, &workspace.id);
            Ok(borrowed)
        })?;
        // A borrowed directory is an ordinary folder again; a retained managed
        // checkout keeps its link so Hub inside it reports the removal.
        // Removal is already committed, so a link left behind is reported, not a failure.
        let unlinked = if borrowed {
            super::project::unlink(&workspace.checkout.path, &workspace.id).err()
        } else {
            None
        };
        // The removal is committed too, and opening the manager retries this.
        if let Err(error) = lock(&self.store)
            .and_then(|mut store| retention::commit_removed(&mut store, &workspace.id, false))
        {
            eprintln!("hub manager: finished work kept in the registry for now: {error}");
        }
        let mut result = self.operation(request)?;
        if let Some(error) = unlinked {
            result["link_warning"] = json!({"code":error.code,"message":error.message,
                "path":workspace.checkout.path.join(".hub/local/workspace.json")});
        }
        Ok(result)
    }

    /// The direct-command lock for a confirmed cleanup. A preview records
    /// nothing, so it takes no lock and also works from inside the workspace.
    fn direct_lock(&self, workspace: &Workspace, confirmed: bool) -> Result<Option<std::fs::File>> {
        if !confirmed {
            return Ok(None);
        }
        super::direct::exclusive(&lock(&self.store)?.root, &workspace.id).map(Some)
    }

    /// Computes a fresh inventory. Without a confirmation it is returned with its
    /// digest; a matching confirmation journals the intent and starts the effects.
    #[expect(
        clippy::too_many_lines,
        reason = "One cleanup admission binds fresh host-use evidence, exact provider inventory and the caller confirmation before journaling"
    )]
    fn admit(self: &Arc<Self>, workspace: &Workspace, input: &Request<'_>) -> Result<Value> {
        if !valid_id(input.id) {
            return Err(Error::new(
                "request_id",
                "request IDs must be 32 lowercase hex digits",
            ));
        }
        let usage = if input.delete_checkout || input.selection.as_ref().is_some_and(|s| s.worktree)
        {
            Some(self.agent_usage(workspace)?)
        } else {
            None
        };
        // Only a preview warns, and the warning never changes the digest.
        #[cfg(unix)]
        let checkout_users = if usage.is_some() && input.confirm.is_none() {
            checkout_users::observe(&workspace.checkout.path)
        } else {
            Vec::new()
        };
        let mutex = self.workspace_lock(&workspace.id)?;
        let admission = lock(&mutex)?;
        // Direct shells and execs are unrecorded; their lock refuses a confirmed
        // cleanup while one runs and keeps new ones out until it is recorded.
        let direct = self.direct_lock(workspace, input.confirm.is_some())?;
        // A removal preview stops nothing, so it may read the inventory while
        // the workspace's runtime still runs; it lists what confirming stops.
        let preview = input.confirm.is_none() && matches!(input.kind, "remove" | "cleanup");
        let (root, address, running) = {
            let store = lock(&self.store)?;
            if usage.as_ref().is_some_and(|(revision, observations)| {
                !observations.is_null()
                    && store
                        .state
                        .planning
                        .get(&workspace.id)
                        .map_or(0, |r| r.revision)
                        != *revision
            }) {
                return Err(Error::new(
                    "inventory_changed",
                    "workspace content changed during host-use inspection; preview cleanup again",
                ));
            }
            admissible_while(
                &store.state,
                store.owns_writer().then_some(self.manager_id.as_str()),
                &workspace.id,
                Some(input.id),
                input.kind,
                true,
                preview,
            )?;
            (
                store.root.clone(),
                store.state.address(workspace),
                running_work(&store.state, &workspace.id),
            )
        };
        let mut inventory = if let Some(selection) = &input.selection {
            self.selected_inventory(workspace, selection)?
        } else if input.kind == "reset" {
            self.reset_inventory(workspace)?
        } else {
            self.checkout_inventory(workspace, input.discard_changes)?
        };
        if input.kind != "reset"
            && (input.delete_checkout || input.selection.as_ref().is_some_and(|s| s.data))
        {
            inventory.before_remove = Self::removal_hooks(workspace, &root)?;
        }
        inventory.task_unreadable = usage
            .as_ref()
            .is_some_and(|(_, observations)| task_unreadable_usage(observations));
        let digest = process::digest(&inventory)?;
        let Some(confirm) = input.confirm else {
            if input.kind == "cleanup" {
                self.remember_review(&digest, &inventory);
            }
            let mut result = summary(&inventory, &digest, workspace, &address, &root);
            if !running.is_empty() {
                result["stops"] = json!(running);
                result["stops_running_work"] = json!(true);
            }
            if let Some((_, observations)) = usage
                && !observations.is_null()
            {
                result["agent_usage"] = observations;
            }
            #[cfg(unix)]
            if let Some(warning) =
                checkout_users::warning(checkout_users, &lock(&self.store)?.state, &workspace.id)
            {
                result["checkout_users"] = warning;
            }
            return Ok(result);
        };
        // Stopping a removal's running work can delete the temporary folders
        // it listed. What is left of the reviewed inventory needs no new review.
        if confirm != digest && !self.within_review(confirm, &inventory) {
            return Err(Error::new(
                "inventory_changed",
                "the inventory differs from the confirmed digest; inspect it again",
            ));
        }
        self.prepare_cleanup_storage(workspace)?;
        let directory = root.join("workspaces").join(&workspace.data_id);
        let path = directory.join("cleanup").join(format!("{}.json", input.id));
        let store = lock(&self.store)?;
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::new("manager_stopping", "manager is shutting down"));
        }
        self.admit_request(&store.state, input.id)?;
        admissible(
            &store.state,
            &self.manager_id,
            &workspace.id,
            Some(input.id),
            input.kind,
            true,
        )?;
        let current = &store.state.workspaces[&workspace.id];
        if !storage::matches_identity(&directory, current.data_receipt.as_ref())? {
            return Err(Error::new(
                "path_replaced",
                "private workspace data was replaced",
            ));
        }
        // The inventory is durable before the intent that names it.
        storage::directory(&directory.join("cleanup"))?;
        storage::atomic(&path, &storage::encode(&inventory)?)?;
        // The cleanup starts only once its intent is durable.
        let generation = storage::Store::commit_released(store, |state| {
            let mut operation = cleanup_operation(state, workspace, input.id, &self.manager_id)?;
            operation.phase = Phase::EffectPending;
            operation.cleanup = Some(Cleanup {
                discard_changes: input.discard_changes,
                kind: input.kind.into(),
                delete_checkout: input.delete_checkout,
                digest: Some(digest),
                inventory: Some(path),
                results: BTreeMap::new(),
            });
            let generation = operation.generation_id.clone();
            if input.kind == "remove" || input.kind == "cleanup" {
                let registration = state
                    .operations
                    .get_mut(&workspace.operation_id)
                    .expect("registration");
                if registration.phase != Phase::Succeeded {
                    registration.phase = Phase::Cancelled;
                    registration.cancellation_requested = true;
                    state
                        .workspaces
                        .get_mut(&workspace.id)
                        .expect("workspace")
                        .state = RuntimeState::Stopped;
                }
            }
            state.operations.insert(input.id.into(), operation);
            state.requests.insert(input.id.into(), input.id.into());
            Ok(generation)
        })?;
        // The recorded cleanup keeps direct commands out from here. Forgetting
        // takes this lock again and would report it as a running shell.
        drop(direct);
        drop(admission);
        self.spawn_cleanup(input.id, &generation, false);
        self.operation(input.id)
    }

    fn spawn_cleanup(self: &Arc<Self>, operation: &str, generation: &str, recovering: bool) {
        let engine = Arc::clone(self);
        let operation = operation.to_owned();
        let generation = generation.to_owned();
        let attempt = self.pins.next_cleanup_attempt();
        let pin = match self.pins.cleanup_guard(attempt) {
            Ok(pin) => Some(pin),
            Err(error) => {
                eprintln!("hub manager: cleanup pin for {operation} was not acquired: {error}");
                None
            }
        };
        std::thread::spawn(move || {
            let _pin = pin;
            // Mark the forget before any effect, so no poll sees the removal
            // finished before its record is forgotten.
            let selection = engine.forgetting_selection(&operation).ok().flatten();
            if let Some(selection) = &selection {
                engine.set_forget(Forget {
                    operation: operation.clone(),
                    attempt,
                    selection: selection.clone(),
                    view: None,
                    done: false,
                    pending: false,
                });
            }
            match engine.run_cleanup(&operation, &generation) {
                Ok(()) => {
                    if let Some(selection) = selection {
                        engine.forget_after_removal(&operation, attempt, selection);
                    }
                }
                Err(error) => {
                    engine.drop_forget(&operation, attempt);
                    if let Err(record) =
                        engine.cleanup_error(&operation, &generation, &error, recovering)
                    {
                        eprintln!("hub manager: {error}; recording cleanup failure: {record}");
                    }
                }
            }
        });
    }

    /// Records or replaces a removal's forget, keeping only the most recent
    /// finished ones.
    fn set_forget(&self, forget: Forget) {
        if let Ok(mut forgets) = lock(&self.removal_forgets) {
            forgets.upsert(forget);
        }
    }

    /// Keeps a removal preview's inventory, by digest, for its confirmation.
    fn remember_review(&self, digest: &str, inventory: &Inventory) {
        let Ok(mut reviews) = lock(&self.reviewed_inventories) else {
            return;
        };
        reviews.retain(|(kept, _)| kept != digest);
        reviews.push((digest.into(), inventory.clone()));
        if reviews.len() > REVIEWED_INVENTORIES {
            reviews.remove(0);
        }
    }

    /// Whether `fresh` is the inventory reviewed as `confirm` less entries
    /// that no longer exist: the same selection, checkout, branches and hooks,
    /// and nothing that review did not list.
    fn within_review(&self, confirm: &str, fresh: &Inventory) -> bool {
        let Ok(reviews) = lock(&self.reviewed_inventories) else {
            return false;
        };
        let Some((_, reviewed)) = reviews.iter().find(|(digest, _)| digest == confirm) else {
            return false;
        };
        let same = |fresh: &Inventory, reviewed: &Inventory| {
            fresh.version == reviewed.version
                && fresh.workspace_id == reviewed.workspace_id
                && fresh.kind == reviewed.kind
                && fresh.before_remove == reviewed.before_remove
                && fresh.task_unreadable == reviewed.task_unreadable
        };
        let data_within = |fresh: &Inventory, reviewed: &Inventory| {
            same(fresh, reviewed)
                && fresh
                    .roots
                    .iter()
                    .all(|(key, root)| reviewed.roots.get(key) == Some(root))
                && fresh.items.iter().all(|item| reviewed.items.contains(item))
        };
        match (fresh.items.as_slice(), reviewed.items.as_slice()) {
            (
                [
                    Item::Selected {
                        borrowed,
                        selection,
                        checkout,
                        data,
                        branches,
                    },
                ],
                [
                    Item::Selected {
                        borrowed: reviewed_borrowed,
                        selection: reviewed_selection,
                        checkout: reviewed_checkout,
                        data: reviewed_data,
                        branches: reviewed_branches,
                    },
                ],
            ) => {
                same(fresh, reviewed)
                    && fresh.roots == reviewed.roots
                    && borrowed == reviewed_borrowed
                    && selection == reviewed_selection
                    && checkout == reviewed_checkout
                    && branches == reviewed_branches
                    && match (data, reviewed_data) {
                        (None, None) => true,
                        (Some(data), Some(reviewed)) => data_within(data, reviewed),
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    /// Records Gate's latest report of the removal plan `digest`: live, or
    /// already removed.
    fn note_gate_plan(&self, digest: &str, live: bool) {
        let Ok(mut plans) = lock(&self.live_gate_plans) else {
            return;
        };
        plans.retain(|kept| kept != digest);
        if live {
            plans.push(digest.into());
            if plans.len() > LIVE_GATE_PLANS {
                plans.remove(0);
            }
        }
    }

    /// Whether Gate last reported the removal plan `digest` live and no
    /// attempt has acted on it since. The caller is that attempt.
    fn take_live_gate_plan(&self, digest: &str) -> bool {
        let Ok(mut plans) = lock(&self.live_gate_plans) else {
            return false;
        };
        let known = plans.len();
        plans.retain(|kept| kept != digest);
        plans.len() != known
    }

    /// Drops a removal's forget for `attempt`: the removal did not finish cleanly.
    fn drop_forget(&self, operation: &str, attempt: u64) {
        if let Ok(mut forgets) = lock(&self.removal_forgets) {
            forgets.remove_attempt(operation, attempt);
        }
    }

    /// The confirmed selection of a cleanup that forgets the workspace record.
    fn forgetting_selection(
        &self,
        operation: &str,
    ) -> Result<Option<super::model::CleanupSelection>> {
        let version = self.version();
        let Some(op) = version.state.operations.get(operation) else {
            return Ok(None);
        };
        let Some(cleanup) = op.cleanup.as_ref().filter(|c| c.kind == "cleanup") else {
            return Ok(None);
        };
        let Some(workspace) = version.state.workspaces.get(&op.workspace_id) else {
            return Ok(None);
        };
        Ok(match read_inventory(cleanup, workspace)?.items.first() {
            Some(Item::Selected { selection, .. }) if selection.history => Some(selection.clone()),
            _ => None,
        })
    }

    /// Forgets the record of a workspace whose removal finished with nothing
    /// kept. The manager does it, not the caller, so a removal the caller does
    /// not wait for still forgets. Anything kept leaves the record.
    fn forget_after_removal(
        self: &Arc<Self>,
        operation: &str,
        attempt: u64,
        selection: super::model::CleanupSelection,
    ) {
        let mut view = match self.registered_operation_view(operation, true) {
            Ok(view)
                if view["operation"]["phase"] == "succeeded"
                    && view["operation"]["detail"].is_null() =>
            {
                view
            }
            // Something was kept, or the view is unreadable: the record stays.
            _ => return self.drop_forget(operation, attempt),
        };
        // The branches the checks kept are named while the inventory exists.
        self.report_kept_branches(&mut view);
        // Checkpoint the pre-forget view on disk before deleting the registry
        // records so a crash between forget and post-save still recovers.
        let _ = self.record_and_persist_forget(
            Forget {
                operation: operation.into(),
                attempt,
                selection: selection.clone(),
                view: Some(view.clone()),
                done: false,
                pending: true,
            },
            false,
        );
        let workspace = view["operation"]["workspace_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        match self.forget_workspace(&workspace) {
            Ok(forgotten) => view["forgotten"] = forgotten,
            Err(error) => {
                view["forget_error"] = json!({"code":error.code,"message":error.message});
            }
        }
        // Publish `done: true` and persist atomically under the store and
        // forgets locks so waiting callers observe completion only after the
        // outcome is durable, or observe `outcome_not_persisted` immediately.
        if let Err(error) = self.record_and_persist_forget(
            Forget {
                operation: operation.into(),
                attempt,
                selection,
                view: Some(view),
                done: true,
                pending: false,
            },
            true,
        ) {
            eprintln!("hub manager: forgotten removal outcomes were not saved: {error}");
        }
    }

    fn record_and_persist_forget(&self, forget: Forget, report_failure: bool) -> Result<()> {
        let operation = forget.operation.clone();
        let store = lock(&self.store)?;
        let mut forgets = lock(&self.removal_forgets)?;
        forgets.upsert(forget);
        let result = forgets.save(&store);
        if report_failure && let Err(error) = &result {
            forgets.mark_not_persisted(&operation, error);
        }
        result
    }

    /// Runs a journaled cleanup's effects under the workspace's mutation lock.
    pub(crate) fn run_cleanup(&self, operation: &str, generation: &str) -> Result<()> {
        let workspace_id = lock(&self.store)?
            .state
            .operations
            .get(operation)
            .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?
            .workspace_id
            .clone();
        let agent_usage = {
            let workspace = {
                let store = lock(&self.store)?;
                let op = &store.state.operations[operation];
                if op.generation_id != generation
                    || op.cancellation_requested
                    || op.phase != Phase::EffectPending
                {
                    None
                } else {
                    op.cleanup
                        .as_ref()
                        .filter(|c| c.delete_checkout)
                        .map(|_| store.state.workspaces[&workspace_id].clone())
                }
            };
            match workspace {
                Some(workspace) => Some(self.agent_usage(&workspace)?.1),
                None => None,
            }
        };
        let mutex = self.workspace_lock(&workspace_id)?;
        let _workspace = lock(&mutex)?;
        let (op, workspace) = {
            let store = lock(&self.store)?;
            let op = store.state.operations[operation].clone();
            if op.generation_id != generation {
                return Err(Error::new("stale_generation", "cleanup generation differs"));
            }
            if op.phase != Phase::EffectPending {
                return Ok(());
            }
            if op.manager_id != self.manager_id {
                return Err(Error::new(
                    "recovery_required",
                    "interrupted cleanup is settled by the next Hub owner, not this request",
                ));
            }
            (op, store.state.workspaces[&workspace_id].clone())
        };
        let cleanup = op
            .cleanup
            .clone()
            .ok_or_else(|| Error::new("corrupt_state", "cleanup record missing"))?;
        // A cancelled cleanup ends before any further observation or effect, even
        // when its inventory can no longer be read.
        if op.cancellation_requested {
            if cleanup.kind == "cleanup" {
                // Reconcile a checkout effect that may have completed before its
                // result checkpoint; cancellation must not strand its receipt.
                let inventory = read_inventory(&cleanup, &workspace)?;
                return self.selected_effects(&op, &workspace, &inventory);
            }
            return self.finish_cleanup(&op, Phase::Cancelled, None, None, |_| {});
        }
        let refusal = {
            let store = lock(&self.store)?;
            admissible(
                &store.state,
                &self.manager_id,
                &workspace_id,
                Some(operation),
                &cleanup.kind,
                true,
            )
            .err()
        };
        if let Some(error) = refusal {
            // Nothing was deleted; the refusal is an ordinary retryable failure.
            return self.finish_cleanup(&op, Phase::Failed, Some(&error.code), None, |_| {});
        }
        let inventory = read_inventory(&cleanup, &workspace)?;
        if !inventory.task_unreadable && agent_usage.as_ref().is_some_and(task_unreadable_usage) {
            return self.finish_cleanup(
                &op,
                Phase::Failed,
                Some("inventory_changed"),
                None,
                |_| {},
            );
        }
        if self.crash_point("reset_before_effects") {
            return Ok(());
        }
        if let Some(plan) = &inventory.before_remove
            && !self.run_removal_hooks(&op, &workspace, plan)?
        {
            return Ok(());
        }
        if cleanup.kind == "cleanup" {
            self.selected_effects(&op, &workspace, &inventory)
        } else if cleanup.kind == "reset" {
            self.reset_effects(&op, &inventory).map(|_| ())
        } else {
            self.checkout_effects(&op, &workspace, &inventory)
        }
    }

    fn reset_effects(&self, op: &Operation, inventory: &Inventory) -> Result<bool> {
        let mut results: BTreeMap<String, Outcome> = BTreeMap::new();
        for (key, root) in &inventory.roots {
            if self.cleanup_cancelled(&op.id)? {
                return self.finish_reset_cancelled(op, results).map(|()| true);
            }
            let outcome = results
                .entry(if key.starts_with("tmp/") {
                    "temporary".into()
                } else {
                    key.clone()
                })
                .or_default();
            if let Err(error) = storage::verify(root) {
                outcome.failed.push(error.code);
                continue;
            }
            for item in &inventory.items {
                if let Item::Entry {
                    root: owner,
                    name,
                    identity,
                    directory,
                } = item
                    && owner == key
                {
                    match remove_entry(&root.path, name, identity, *directory) {
                        Ok(true) => outcome.deleted += 1,
                        Ok(false) => outcome.absent += 1,
                        Err(error) => outcome.failed.push(error.code),
                    }
                }
            }
        }
        if self.crash_point("reset_after_files") {
            return Ok(false);
        }
        self.record_results(op, &results, None)?;
        for item in &inventory.items {
            let Item::Volume {
                generation,
                service,
                engine,
                object,
                ..
            } = item
            else {
                continue;
            };
            if self.cleanup_cancelled(&op.id)? {
                return self.finish_reset_cancelled(op, results).map(|()| true);
            }
            let outcome = results
                .entry(format!("volume/{}", object.name))
                .or_default();
            let released =
                match self
                    .volume_plan(generation, service)
                    .and_then(|(plan, command, checkout)| {
                        if compose::engine(&plan) != engine {
                            return Err(Error::new(
                                "compose_engine_changed",
                                "retained volume belongs to another Docker engine",
                            ));
                        }
                        compose::remove_volume(&plan, &command, &checkout, object)
                    }) {
                    Ok(deleted) => {
                        if deleted {
                            outcome.deleted += 1;
                        } else {
                            outcome.absent += 1;
                        }
                        Some(compose::Released {
                            engine: engine.clone(),
                            object: object.clone(),
                        })
                    }
                    // Docker's own message names the cause; a retry needs it.
                    Err(error) => {
                        outcome
                            .failed
                            .push(format!("{}: {}", error.code, error.message));
                        None
                    }
                };
            if self.crash_point("reset_after_volume") {
                return Ok(false);
            }
            self.record_results(op, &results, released)?;
        }
        self.finish_reset(op, results)
    }

    fn finish_reset(&self, op: &Operation, results: BTreeMap<String, Outcome>) -> Result<bool> {
        if op.cleanup.as_ref().is_some_and(|c| c.kind == "cleanup") {
            return self.record_results(op, &results, None).map(|()| true);
        }
        let partial = results.values().any(|o| !o.failed.is_empty());
        self.finish_cleanup(
            op,
            if partial {
                Phase::Failed
            } else {
                Phase::Succeeded
            },
            partial.then_some("reset_partial"),
            Some(results),
            |_| {},
        )
        .map(|()| true)
    }

    fn finish_reset_cancelled(
        &self,
        op: &Operation,
        results: BTreeMap<String, Outcome>,
    ) -> Result<()> {
        if op.cleanup.as_ref().is_some_and(|c| c.kind == "cleanup") {
            self.record_results(op, &results, None)
        } else {
            self.finish_cleanup(op, Phase::Cancelled, None, Some(results), |_| {})
        }
    }

    fn checkout_effects(
        &self,
        op: &Operation,
        workspace: &Workspace,
        inventory: &Inventory,
    ) -> Result<()> {
        match inventory.items.first() {
            Some(Item::GatePreparation { .. } | Item::GitPreparation { .. }) => {
                return self.preparation_effects(op, workspace, inventory);
            }
            Some(Item::GateCheckout { .. }) => {
                return self.gate_checkout_effects(op, workspace, inventory);
            }
            _ => {}
        }
        let Some(Item::Checkout {
            directory,
            head,
            missing,
            changes,
            ..
        }) = inventory.items.first()
        else {
            return Err(Error::new("corrupt_state", "checkout inventory is missing"));
        };
        let intent = op
            .attach()
            .git
            .clone()
            .ok_or_else(|| Error::new("git_unreceipted", "provider intent missing"))?;
        let receipt = workspace
            .git_receipt
            .clone()
            .ok_or_else(|| Error::new("git_unreceipted", "provider receipt missing"))?;
        if !receipt.directory.same(directory) {
            return Err(Error::new(
                "corrupt_state",
                "checkout inventory differs from the provider receipt",
            ));
        }
        let removed = match git::removed(&intent, &receipt) {
            Ok(removed) => removed,
            Err(error) => {
                return self.stop_checkout(
                    op,
                    Phase::RecoveryRequired,
                    &error.code,
                    Some(&error.message),
                );
            }
        };
        if !removed
            && !self.delete_checkout(op, &intent, &receipt, head, *missing, changes.as_ref())?
        {
            return Ok(());
        }
        self.finish_checkout_removal(op, removed)
    }

    fn finish_checkout_removal(&self, op: &Operation, removed: bool) -> Result<()> {
        self.finish_checkout_removal_with(op, removed, None)
    }

    /// Completes a checkout removal. `remaining` names the folder a process
    /// still running in the checkout kept writing to; the removal succeeds and
    /// reports it for the user to delete.
    fn finish_checkout_removal_with(
        &self,
        op: &Operation,
        removed: bool,
        remaining: Option<Value>,
    ) -> Result<()> {
        let results = BTreeMap::from([(
            "checkout".into(),
            Outcome {
                deleted: u64::from(!removed),
                absent: u64::from(removed),
                failed: Vec::new(),
                remaining,
                kept: None,
            },
        )]);
        if op.cleanup.as_ref().is_some_and(|c| c.kind == "cleanup") {
            return self.record_results(op, &results, None);
        }
        let operation = op.id.clone();
        self.finish_cleanup(op, Phase::Succeeded, None, Some(results), |workspace| {
            workspace.removal = Some(Tombstone {
                operation_id: operation,
                removed_at: now(),
                checkout: "deleted".into(),
            });
        })
    }

    fn gate_checkout_effects(
        &self,
        op: &Operation,
        workspace: &Workspace,
        inventory: &Inventory,
    ) -> Result<()> {
        let Some(Item::GateCheckout {
            directory,
            digest,
            discard_changes,
            heads,
            ..
        }) = inventory.items.first()
        else {
            return Err(Error::new(
                "corrupt_state",
                "Gate checkout inventory missing",
            ));
        };
        let intent = op
            .attach()
            .gate
            .as_ref()
            .ok_or_else(|| Error::new("corrupt_state", "Gate provider intent missing"))?;
        let copied = &op.attach().copy;
        let receipt = workspace
            .gate_receipt
            .as_ref()
            .ok_or_else(|| Error::new("corrupt_state", "Gate provider receipt missing"))?;
        let refreshed;
        let receipt = if heads.keys().collect::<std::collections::BTreeSet<_>>()
            == receipt
                .repositories
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
        {
            receipt
        } else {
            refreshed = self.refresh_gate_receipt(workspace, intent, *discard_changes)?;
            &refreshed
        };
        if &receipt.location != directory {
            return Err(Error::new(
                "corrupt_state",
                "Hub inventory differs from its provider receipt",
            ));
        }
        let scan = || gate::removed(intent, receipt, digest, copied, *discard_changes);
        // The manager's latest preview found this plan live. Gate's confirmed
        // call recomputes the inventory and refuses a changed one before any
        // effect, so such an attempt needs no preview of its own.
        let live = self.take_live_gate_plan(digest);
        // A cancelled removal still records a checkout Gate already removed.
        let cancelled = self.cleanup_cancelled(&op.id)?;
        let removed =
            cancelled && op.cleanup.as_ref().is_some_and(|c| c.kind == "cleanup") && scan()?;
        if cancelled && !removed {
            return self.finish_cleanup(op, Phase::Cancelled, None, None, |_| {});
        }
        let outcome = (|| {
            // A previous attempt may already have removed the checkout.
            let removed = removed || (!live && scan()?);
            let mut remaining = None;
            if !removed {
                if self.crash_point("remove_before_checkout") {
                    return Ok(None);
                }
                if self.cleanup_cancelled(&op.id)? {
                    self.finish_cleanup(op, Phase::Cancelled, None, None, |_| {})?;
                    return Ok(None);
                }
                match gate::remove(intent, receipt, digest, copied, *discard_changes) {
                    Ok(left) => remaining = left,
                    Err(error) if error.code == gate::SOURCE_BUSY => return Err(error),
                    // Gate may have finished before it failed.
                    Err(error) => match scan() {
                        Ok(true) => {}
                        // Gate refused an inventory that changed after the confirmation.
                        Err(changed) if changed.code == "checkout_changed" => return Err(changed),
                        _ => return Err(error),
                    },
                }
                if self.crash_point("remove_after_checkout") {
                    return Ok(None);
                }
            }
            Ok(Some((removed, remaining)))
        })();
        match outcome {
            Ok(Some((removed, remaining))) => {
                self.finish_checkout_removal_with(op, removed, remaining)
            }
            Ok(None) => Ok(()),
            Err(error) if error.code == gate::SOURCE_BUSY => Err(error),
            Err(error) => self.stop_checkout(
                op,
                Phase::RecoveryRequired,
                &error.code,
                Some(&error.message),
            ),
        }
    }

    /// Ends a checkout removal that did not complete. The provider's bounded
    /// message is saved whole, so status keeps Git's stderr online and offline.
    fn stop_checkout(
        &self,
        op: &Operation,
        phase: Phase,
        code: &str,
        message: Option<&str>,
    ) -> Result<()> {
        let mut failed = op.clone();
        failed.message =
            message.map(|text| one_line(text, super::model::MAX_FAILURE_MESSAGE_CHARS));
        self.finish_cleanup(
            &failed,
            phase,
            Some(code),
            Some(checkout_failure(code)),
            |_| {},
        )
    }

    /// Rechecks and deletes an intact checkout. `Ok(false)` means the operation
    /// already finished as refused, failed, cancelled or unresolved.
    fn delete_checkout(
        &self,
        op: &Operation,
        intent: &git::Intent,
        receipt: &git::Receipt,
        head: &str,
        missing: bool,
        changes: Option<&git::discard::Evidence>,
    ) -> Result<bool> {
        let stop = |phase, code: &str, message: Option<&str>| {
            self.stop_checkout(op, phase, code, message).map(|()| false)
        };
        if self.cleanup_cancelled(&op.id)? {
            return self
                .finish_cleanup(op, Phase::Cancelled, None, None, |_| {})
                .map(|()| false);
        }
        let fresh = git::removal_check(intent, receipt);
        let invalidated = match &fresh {
            Ok(check) => {
                (check.dirty && changes.is_none())
                    || check.locked
                    || check.head != head
                    || (missing && !check.missing)
                    || changes.is_some_and(|saved| {
                        git::discard::evidence(intent, receipt).as_ref() != Ok(saved)
                    })
            }
            Err(_) => true,
        };
        if invalidated {
            return match fresh.err() {
                Some(error) => stop(Phase::Failed, &error.code, Some(&error.message)),
                None => stop(Phase::Failed, "checkout_changed", None),
            };
        }
        if self.crash_point("remove_before_checkout") {
            return Ok(false);
        }
        if let Err(error) = git::discard::remove(intent, receipt, changes.is_some()) {
            // Git may fail before or after deleting files; only observation decides.
            match git::removed(intent, receipt) {
                Ok(true) => {}
                Ok(false) => return stop(Phase::Failed, &error.code, Some(&error.message)),
                Err(unknown) => {
                    return stop(
                        Phase::RecoveryRequired,
                        &unknown.code,
                        Some(&unknown.message),
                    );
                }
            }
        }
        if self.crash_point("remove_after_checkout") {
            return Ok(false);
        }
        if !git::removed(intent, receipt).unwrap_or(false) {
            return stop(Phase::RecoveryRequired, "checkout_ambiguous", None);
        }
        Ok(true)
    }

    fn volume_plan(
        &self,
        generation: &str,
        service: &str,
    ) -> Result<(compose::Plan, process::model::Command, std::path::PathBuf)> {
        let (path, digest) = {
            let store = lock(&self.store)?;
            let archived;
            let run = if let Some(entry) = store.state.history.get(generation) {
                archived =
                    storage::history::retained_matching(&store.root, &entry.workspace_id, |id| {
                        id == entry.bundle
                    })?;
                archived
                    .iter()
                    .find_map(|bundle| bundle.runs.get(generation))
            } else {
                store.state.runs.get(generation)
            };
            let run =
                run.ok_or_else(|| Error::new("runtime_missing", "volume generation is absent"))?;
            (run.plan_path.clone(), run.plan_digest.clone())
        };
        let plan = process::plan::load_retained(&path, &digest)?;
        let service = plan
            .services
            .get(service)
            .ok_or_else(|| Error::new("runtime_plan", "volume service is absent"))?;
        let compose = service
            .compose
            .clone()
            .ok_or_else(|| Error::new("runtime_plan", "volume service has no Compose plan"))?;
        Ok((compose, service.command.clone(), plan.checkout.path))
    }

    /// The first non-empty temporary folder of a stopped generation whose cleanup
    /// reported errors. Data reset leaves those folders out, so forgetting must
    /// not delete them unseen.
    fn unlisted_temporary(&self, workspace: &Workspace) -> Result<Option<std::path::PathBuf>> {
        let runs: Vec<_> = lock(&self.store)?
            .state
            .runs
            .find(super::model::Tag::Workspace, &workspace.id)
            .map(|(_, run)| run)
            .filter(|run| !run.cleanup_errors.is_empty())
            .cloned()
            .collect();
        for run in runs {
            let Some(tmp) = run.storage.as_ref().and_then(|s| s.paths.get("tmp")) else {
                continue;
            };
            match fs::read_dir(&tmp.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
                Ok(mut entries) => {
                    if entries.next().is_some() {
                        return Ok(Some(tmp.path.clone()));
                    }
                }
            }
        }
        Ok(None)
    }

    fn reset_inventory(&self, workspace: &Workspace) -> Result<Inventory> {
        self.data_inventory(workspace, false)
    }

    /// The data a workspace removal deletes. Each generation's temporary folder,
    /// including one still running when previewed, is a single item bound to the
    /// folder's identity, so stopping the workspace before its confirmed removal
    /// does not change the inventory the person reviewed.
    fn removal_data_inventory(&self, workspace: &Workspace) -> Result<Inventory> {
        self.data_inventory(workspace, true)
    }

    fn data_inventory(&self, workspace: &Workspace, whole_temporary: bool) -> Result<Inventory> {
        let (root, temporary, volumes) = {
            let store = lock(&self.store)?;
            let archived =
                storage::history::generation_history(&store.state, &store.root, &workspace.id)?;
            let runs = workspace_runs(&store.state, &archived, workspace);
            let volumes = retained_volumes(runs.values().copied(), workspace)?;
            // Temporary files belong to generations whose stop verified every cleanup;
            // a removal also takes those it stops first.
            let temporary = runs
                .into_values()
                .filter(|run| {
                    run.cleanup_errors.is_empty()
                        && (run.state == RuntimeState::Stopped || whole_temporary)
                })
                .filter_map(|run| {
                    let tmp = run.storage.as_ref()?.paths.get("tmp")?;
                    Some((run.id.clone(), tmp.clone()))
                })
                .collect::<Vec<_>>();
            (store.root.clone(), temporary, volumes)
        };
        let directory = root.join("workspaces").join(&workspace.data_id);
        if never_provisioned(workspace, &directory)? {
            return Ok(data_set(workspace, BTreeMap::new(), Vec::new()));
        }
        if !storage::matches_identity(&directory, workspace.data_receipt.as_ref())? {
            return Err(Error::new(
                "path_replaced",
                "private workspace data was replaced",
            ));
        }
        let mut roots = process::plan::owned_paths(&directory)?;
        if !workspace.paths.is_empty()
            && !crate::workspaces::model::Binding::same_map(&roots, &workspace.paths)
        {
            return Err(Error::new(
                "path_replaced",
                "managed application paths were replaced",
            ));
        }
        let mut items = Vec::new();
        for (generation, tmp) in temporary {
            match fs::symlink_metadata(&tmp.path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
                Ok(_) => storage::verify(&tmp)?,
            }
            let key = format!("tmp/{generation}");
            if whole_temporary
                && let (Some(parent), Some(name)) = (
                    tmp.path.parent(),
                    tmp.path.file_name().and_then(|name| name.to_str()),
                )
            {
                let (identity, directory) = inventoried_identity(&tmp.path)?;
                items.push(Item::Entry {
                    root: key.clone(),
                    name: name.into(),
                    identity,
                    directory,
                });
                roots.insert(key, storage::binding(parent)?);
            } else {
                roots.insert(key, tmp);
            }
        }
        for (key, binding) in &roots {
            // A whole temporary folder is already one item under its generation.
            if whole_temporary && key.starts_with("tmp/") {
                continue;
            }
            items.extend(entries(key, binding)?);
            if items.len() > MAX_ENTRIES {
                return Err(Error::new(
                    "reset_capacity",
                    "more than 65536 top-level owned entries; nothing was deleted",
                ));
            }
        }
        for (generation, service, engine, object) in volumes {
            let (plan, command, checkout) = self.volume_plan(&generation, &service)?;
            if compose::engine(&plan) != engine {
                return Err(Error::new(
                    "compose_engine_changed",
                    "retained volume belongs to another Docker engine",
                ));
            }
            let (present, unobserved) =
                observe_volume(&plan, &command, &checkout, &object, whole_temporary)?;
            items.push(Item::Volume {
                generation,
                service,
                engine,
                object,
                present,
                unobserved,
            });
        }
        Ok(data_set(workspace, roots, items))
    }

    fn checkout_inventory(
        &self,
        workspace: &Workspace,
        discard_changes: bool,
    ) -> Result<Inventory> {
        if (workspace.provider == "gate" && workspace.gate_receipt.is_none())
            || (workspace.provider == "git" && workspace.git_receipt.is_none())
        {
            return self.preparation_inventory(workspace, discard_changes);
        }
        if workspace.provider == "gate" {
            let (intent, copied) = {
                let store = lock(&self.store)?;
                let arguments = store.state.operations[&workspace.operation_id].attach();
                (arguments.gate.clone(), arguments.copy.clone())
            };
            let intent = intent
                .ok_or_else(|| Error::new("corrupt_state", "Gate provider intent missing"))?;
            let receipt = workspace
                .gate_receipt
                .as_ref()
                .ok_or_else(|| Error::new("recovery_required", "Gate provider receipt missing"))?;
            // The registry's frozen copy list, never a file the workspace could edit.
            let plan = gate::removal_plan(&intent, receipt, &copied, discard_changes)?;
            self.note_gate_plan(&plan.digest, !plan.removed);
            return Ok(Inventory {
                version: VERSION,
                workspace_id: workspace.id.clone(),
                kind: "remove".into(),
                before_remove: None,
                task_unreadable: false,
                roots: BTreeMap::new(),
                items: vec![Item::GateCheckout {
                    discard_changes,
                    changes: plan.changes,
                    directory: receipt.location.clone(),
                    branch: receipt.branch.clone(),
                    digest: plan.digest,
                    heads: plan.heads,
                    missing: !receipt.location.path.try_exists()?,
                    unassigned: plan.unassigned,
                    unassigned_count: plan.unassigned_count,
                }],
            });
        }
        let intent = lock(&self.store)?.state.operations[&workspace.operation_id]
            .attach()
            .git
            .clone()
            .ok_or_else(|| Error::new("git_unreceipted", "provider intent missing"))?;
        let receipt = workspace
            .git_receipt
            .clone()
            .ok_or_else(|| Error::new("recovery_required", "provider receipt missing"))?;
        let check = git::removal_check(&intent, &receipt)?;
        if check.dirty && !discard_changes {
            return Err(git::removal_refusal(check.blockers));
        }
        if check.locked {
            return Err(Error::new(
                "checkout_locked",
                "Git reports the worktree as locked",
            ));
        }
        Ok(Inventory {
            version: VERSION,
            workspace_id: workspace.id.clone(),
            kind: "remove".into(),
            before_remove: None,
            task_unreadable: false,
            roots: BTreeMap::new(),
            items: vec![Item::Checkout {
                directory: receipt.directory.clone(),
                branch: receipt.branch.clone(),
                head: check.head,
                missing: check.missing,
                changes: discard_changes
                    .then(|| git::discard::evidence(&intent, &receipt))
                    .transpose()?,
            }],
        })
    }

    fn cleanup_cancelled(&self, operation: &str) -> Result<bool> {
        Ok(lock(&self.store)?.state.operations[operation].cancellation_requested)
    }

    /// Journals partial results; a deleted or verified-absent volume loses its authority.
    fn record_results(
        &self,
        op: &Operation,
        results: &BTreeMap<String, Outcome>,
        released: Option<compose::Released>,
    ) -> Result<()> {
        storage::Store::commit_released(lock(&self.store)?, |state| {
            owned(state, op, &self.manager_id)?;
            let cleanup = state
                .operations
                .get_mut(&op.id)
                .and_then(|o| o.cleanup.as_mut())
                .expect("cleanup record");
            if cleanup.kind == "cleanup" {
                cleanup.results.extend(results.clone());
            } else {
                cleanup.results.retain(|name, _| name.starts_with("hook/"));
                cleanup.results.extend(results.clone());
            }
            if let Some(released) = released {
                let workspace = state
                    .workspaces
                    .get_mut(&op.workspace_id)
                    .expect("workspace");
                if !workspace.released_volumes.contains(&released) {
                    workspace.released_volumes.push(released);
                }
            }
            Ok(())
        })
    }

    fn finish_cleanup(
        &self,
        op: &Operation,
        phase: Phase,
        detail: Option<&str>,
        results: Option<BTreeMap<String, Outcome>>,
        update: impl FnOnce(&mut Workspace),
    ) -> Result<()> {
        let delete_checkout = op
            .cleanup
            .as_ref()
            .is_some_and(|cleanup| cleanup.delete_checkout);
        storage::Store::commit_released(lock(&self.store)?, |state| {
            owned(state, op, &self.manager_id)?;
            let saved = state.operations.get_mut(&op.id).expect("operation exists");
            if let (Some(current), Some(input)) = (&mut saved.cleanup, &op.cleanup)
                && current.kind == "cleanup"
            {
                current.delete_checkout = input.delete_checkout;
            }
            saved.phase = phase;
            saved.detail = detail.map(str::to_owned);
            saved.message = detail.and(op.message.clone());
            if let Some(results) = results {
                let retained = &mut saved.cleanup.as_mut().expect("cleanup record").results;
                retained.retain(|name, _| name.starts_with("hook/"));
                retained.extend(results);
            }
            update(
                state
                    .workspaces
                    .get_mut(&op.workspace_id)
                    .expect("workspace"),
            );
            super::root::record_retirement(state, &op.workspace_id);
            Ok(())
        })?;
        if delete_checkout && phase != Phase::Succeeded {
            let version = self.version();
            super::checkouts::refresh_checkout(&version.root, &version.state, &op.workspace_id);
        }
        Ok(())
    }

    fn cleanup_error(
        &self,
        operation: &str,
        generation: &str,
        error: &Error,
        recovering: bool,
    ) -> Result<()> {
        let mut refresh_workspace = None;
        storage::Store::commit_released(lock(&self.store)?, |state| {
            let op = state
                .operations
                .get_mut(operation)
                .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
            if op.generation_id != generation || op.phase.terminal() {
                return Ok(());
            }
            if op.cleanup.as_ref().is_some_and(|c| c.delete_checkout) {
                refresh_workspace = Some(op.workspace_id.clone());
            }
            // Gate refused this call before effects. A previous attempt may
            // already have deleted the checkout or run a hook. Keep that
            // inventory and its checkpoints until reconciliation succeeds.
            let untouched =
                !recovering && op.cleanup.as_ref().is_some_and(|c| c.results.is_empty());
            if error.code == gate::SOURCE_BUSY && untouched && op.cancellation_requested {
                op.phase = Phase::Cancelled;
                op.detail = None;
                op.message = None;
                return Ok(());
            }
            op.phase = if error.code == gate::SOURCE_BUSY && untouched {
                Phase::Failed
            } else {
                Phase::RecoveryRequired
            };
            op.detail = Some(error.code.clone());
            op.message = Some(one_line(
                &error.message,
                super::model::MAX_FAILURE_MESSAGE_CHARS,
            ));
            Ok(())
        })?;
        if let Some(workspace_id) = refresh_workspace {
            let version = self.version();
            super::checkouts::refresh_checkout(&version.root, &version.state, &workspace_id);
        }
        Ok(())
    }

    #[cfg(test)]
    fn crash_point(&self, name: &str) -> bool {
        let Ok(mut crash) = self.crash.lock() else {
            return false;
        };
        if crash.as_deref() == Some(name) {
            *crash = Some(format!("hit:{name}"));
            return true;
        }
        false
    }

    #[cfg(not(test))]
    #[expect(
        clippy::unused_self,
        reason = "Builds without injected crash points never stop at a checkpoint"
    )]
    fn crash_point(&self, _name: &str) -> bool {
        false
    }
}

/// The workspace's executions that have not finished, which a confirmed removal stops first.
pub(crate) fn running_work(state: &Registry, id: &str) -> Vec<String> {
    state
        .executions
        .executions
        .live()
        .filter(|(_, execution)| execution.workspace_id == id && !execution.phase.terminal())
        .map(|(id, _)| id.clone())
        .collect()
}

#[cfg(unix)]
pub(crate) fn validate_reviewed_stops(
    actual: &[String],
    reviewed: Option<&[String]>,
) -> Result<()> {
    if reviewed.is_some_and(|reviewed| reviewed != actual) {
        return Err(Error::new(
            "inventory_changed",
            "the running work differs from the removal review; request a fresh review before stopping anything",
        ));
    }
    Ok(())
}

/// Whether a workspace can be retired or reset now. `own` excludes the running
/// cleanup itself; destructive work also needs the workspace's private storage.
/// Whether a plain `remove` of workspace `id` would be admitted in `state`, apart
/// from direct commands running in it. Every runtime must already be stopped.
#[cfg(test)]
#[cfg(unix)]
pub(crate) fn removable(state: &Registry, id: &str) -> Result<()> {
    admissible(state, "", id, None, "remove", false)
}

/// Refuses removing `id` for a reason that stopping its work cannot fix,
/// before that work is stopped. Runs and executions still running are left
/// to the stop, judged against the manager that owns the workspace's live runs;
/// Cleanup admission or the confirmed preview checks again once they stopped.
#[cfg(unix)]
pub(crate) fn removable_once_stopped(state: &Registry, id: &str, destructive: bool) -> Result<()> {
    let manager = state
        .runs
        .live()
        .find(|(_, run)| run.workspace_id == id)
        .map_or("", |(_, run)| run.manager_id.as_str());
    admissible_while(state, Some(manager), id, None, "remove", destructive, true)
}

fn admissible(
    state: &Registry,
    manager: &str,
    id: &str,
    own: Option<&str>,
    kind: &str,
    destructive: bool,
) -> Result<()> {
    admissible_while(state, Some(manager), id, own, kind, destructive, false)
}

/// [`admissible`], except that with `running` the workspace's runtime may still
/// run: a checkout-deletion preview reads the inventory without stopping
/// anything, and its confirmation is admitted only once the runtime stopped.
/// The nearest next step for a removal refused by unfinished cleanup: cancel
/// a blocked closure only when cancelling it succeeds, and otherwise let the
/// closing workspace finish.
pub(crate) fn pending_message(state: &Registry, id: &str) -> String {
    match state.closures.get(id).filter(|close| close.barrier()) {
        Some(close) if close.cancellable_block(state) => format!(
            "this workspace's closure is blocked; cancel it with `hub operation cancel {0} --generation {0}` before reviewing another removal",
            close.id
        ),
        Some(_) => "this workspace is already closing; Hub removes it once its session ends or its removal settles. Inspect it with hub workspace show".into(),
        None => "another removal or reset of this workspace is unfinished".into(),
    }
}

fn admissible_while(
    state: &Registry,
    manager: Option<&str>,
    id: &str,
    own: Option<&str>,
    kind: &str,
    destructive: bool,
    running: bool,
) -> Result<()> {
    let workspace = &state.workspaces[id];
    if state
        .planning
        .get(id)
        .is_some_and(|r| r.summary["agent_pending"].as_u64().unwrap_or(0) > 0)
    {
        return Err(Error::new(
            "agent_busy",
            "an agent request is in progress; cancel it with hub operation cancel and wait for its bounded outcome before cleanup",
        ));
    }
    if kind == "remove"
        && destructive
        && state.workspaces.values().any(|other| {
            other.id != workspace.id
                && other.removal.is_none()
                && other.checkout.path == workspace.checkout.path
        })
    {
        return Err(Error::new(
            "checkout_bound",
            "checkout belongs to another workspace; stop and remove that workspace before deleting",
        ));
    }
    if workspace.removal.is_some()
        && kind != "reset"
        && !(matches!(kind, "remove" | "cleanup") && destructive)
    {
        return Err(Error::new("workspace_removed", "workspace already removed"));
    }
    let abandonment = cleanup_registration(state, workspace, manager, kind, destructive)?;
    // Committed state records a run's owner but cannot tell a preview whether
    // that owner is still serving. Only a writer can identify a stale owner.
    let unresolved = |run: &process::model::Run| {
        run.state == RuntimeState::RecoveryRequired
            || (run.state != RuntimeState::Stopped
                && manager.is_some_and(|owner| run.manager_id != owner))
            || (run.state == RuntimeState::Stopped && run.consumer.is_none() && !run.ports_released)
    };
    let runs: Vec<_> = state
        .runs
        .find(super::model::Tag::Workspace, id)
        .map(|(_, run)| run)
        .collect();
    let executions: Vec<_> = state
        .executions
        .executions
        .find(super::model::Tag::Workspace, id)
        .map(|(_, execution)| execution)
        .collect();
    if (workspace.state == RuntimeState::RecoveryRequired && !abandonment)
        || runs.iter().any(|run| unresolved(run))
        || executions.iter().any(|execution| {
            execution.phase == crate::execution::graph::ExecutionPhase::RecoveryRequired
        })
    {
        return Err(Error::new(
            "recovery_required",
            "recover the workspace's unresolved generations first",
        ));
    }
    let mut blocking = executions
        .iter()
        .filter(|execution| !execution.phase.terminal() || !execution.references_released)
        .peekable();
    if !running
        && ((workspace.state != RuntimeState::Stopped && !abandonment)
            || runs.iter().any(|run| run.state != RuntimeState::Stopped)
            || blocking.peek().is_some())
    {
        let blocking: Vec<_> = blocking.map(|execution| execution.id.clone()).collect();
        let project = &state.projects[&workspace.project_id].source.path;
        return Err(running_work_error(
            "runtime_active",
            "the workspace's runtime and commands still run; stop them with process_stop, wait for the stop to finish, then review the request again",
            &blocking,
            [
                stop_action(project, id),
                retry_action(project, id, kind, None),
            ],
        ));
    }
    // A closure's own removal, of either kind, is not blocked by that closure.
    let own = own.filter(|own| {
        kind == "remove"
            || state
                .closures
                .get(id)
                .is_none_or(|close| !close.barrier() || close.removal_request == *own)
    });
    if pending_cleanup(state, id, own) {
        return Err(Error::new("cleanup_pending", pending_message(state, id)));
    }
    if destructive && workspace.data_receipt.is_none() && kind != "remove" && !abandonment {
        return Err(Error::new(
            "runtime_state",
            "workspace registration must finish first",
        ));
    }
    Ok(())
}

/// A cleanup refused by the workspace's running work, naming the blocking
/// `executions` and the `next_actions` that unblock it.
pub(crate) fn running_work_error(
    code: &str,
    message: impl Into<String>,
    executions: &[String],
    next_actions: [Value; 2],
) -> Error {
    let mut error = Error::new(code, message);
    error.context.insert("executions".into(), json!(executions));
    error
        .context
        .insert("next_actions".into(), Value::Array(next_actions.into()));
    error
}

/// Stopping every execution of `workspace`.
pub(crate) fn stop_action(project: &Path, workspace: &str) -> Value {
    json!({
        "tool":"process_stop","arguments":{"workspace":workspace,"project":project},
        "command":super::project::command(project, &format!("process stop -w {workspace}")),
        "prerequisites":"Stops the listed executions; wait until the stop succeeds."
    })
}

/// Following the accepted stop or removal `operation`.
pub(crate) fn stop_operation_action(project: &Path, operation: &str, prerequisites: &str) -> Value {
    json!({
        "tool":"operation_show","arguments":{"id":operation,"project":project},
        "command":super::project::command(project, &format!("operation show {operation}")),
        "prerequisites":prerequisites
    })
}

/// The confirmed removal of this workspace that has not settled: its operation,
/// phase and the call that follows it, with its `step` unless it needs recovery.
/// A data reset leaves the workspace in place.
pub(crate) fn unfinished(root: &Path, state: &Registry, workspace: &str) -> Option<Value> {
    // Unsettled operations are exactly the live ones.
    let (operation, cleanup) = state.operations.live().find_map(|(_, op)| {
        let cleanup = op.cleanup.as_ref().filter(|c| c.kind != "reset")?;
        (op.workspace_id == workspace).then_some((op, cleanup))
    })?;
    let mut removing = json!({
        "operation_id":operation.id,
        "phase":operation.phase,
        "deletes_checkout":cleanup.delete_checkout,
        "next_actions":[stop_operation_action(
            super::project::root_of(root),
            &operation.id,
            "Follow this removal before repairing the workspace or removing it again.",
        )]
    });
    if let Some(step) = super::removal_step(&json!({"operation":operation})) {
        removing["step"] = json!(step);
    }
    Some(removing)
}

/// Whether the removal a view shows is deleting the checkout now, so what is
/// missing from the checkout is its own effect.
pub(crate) fn deletes_checkout(removing: &Value) -> bool {
    removing["deletes_checkout"] == true && removing["step"].is_string()
}

/// Adds the unfinished removal to a workspace view. While it deletes the
/// checkout, it replaces what its own deletions make look broken: a checkout
/// that is half gone needs no repair, setup or new preparation.
pub(crate) fn show_unfinished(view: &mut Value, workspace: &Workspace, removing: Option<Value>) {
    let Some(removing) = removing else { return };
    if deletes_checkout(&removing) {
        if let Some(fields) = view.as_object_mut() {
            for fault in [
                "checkout_problem",
                "agent_setup",
                "diagnostics",
                "preparation",
                "retry_command",
            ] {
                fields.remove(fault);
            }
        }
        view["checkout_observation"] = json!("unobserved");
        view["data_observation"] = json!("unobserved");
        if view["state"] == "recovery_required" {
            view["state"] = json!(workspace.state);
        }
    }
    view["removing"] = removing;
}

/// Reviewing the refused cleanup again. It must repeat the same kind of
/// request with the same resources: a data reset never turns into a removal,
/// and a removal never deletes what its `selection` kept. Without a known
/// selection the prerequisites say to repeat the refused choices.
pub(crate) fn retry_action(
    project: &Path,
    workspace: &str,
    kind: &str,
    selection: Option<&super::model::CleanupSelection>,
) -> Value {
    if kind == "reset" {
        return json!({
            "tool":"workspace_data_reset","arguments":{"workspace":workspace,"project":project},
            "command":super::project::command(project, &format!("workspace data-reset -w {workspace}")),
            "confirmation_required":true,
            "prerequisites":"Review the data reset again once the stop succeeded."
        });
    }
    let mut arguments = json!({"workspace":workspace,"project":project});
    let flags = selection.map_or_default(selection_flags);
    let prerequisites = if let Some(selection) = selection {
        let keep = kept_resources(selection);
        if !keep.is_empty() {
            arguments["keep"] = json!(keep);
        }
        if selection.discard_changes {
            arguments["discard_changes"] = json!(true);
        }
        "Review the removal again once the stop succeeded."
    } else {
        "Review the removal again once the stop succeeded, with the same keep and discard_changes choices as the refused request."
    };
    json!({
        "tool":"workspace_remove","arguments":arguments,
        "command":super::project::command(project, &format!("workspace remove -w {workspace}{flags}")),
        "confirmation_required":true,
        "prerequisites":prerequisites
    })
}

/// Registration must settle, except when a confirmed removal abandons it: its
/// inventory holds only the preparation resources the provider proves Hub created.
fn cleanup_registration(
    state: &Registry,
    workspace: &Workspace,
    manager: Option<&str>,
    kind: &str,
    destructive: bool,
) -> Result<bool> {
    use crate::checkout::preparation::view;
    let registration = &state.operations[&workspace.operation_id];
    let abandonment = matches!(kind, "remove" | "cleanup")
        && destructive
        && registration.phase != Phase::Succeeded;
    if abandonment
        && manager.is_none_or(|owner| registration.manager_id == owner)
        && registration.phase == Phase::EffectPending
    {
        return Err(Error::new(
            "registration_active",
            "checkout preparation is still running; cancel it and wait for it to settle before deleting",
        ));
    }
    if !matches!(registration.phase, Phase::Succeeded | Phase::Cancelled) && !abandonment {
        let project = &state.projects[&workspace.project_id].source.path;
        let command = |verb: &str| {
            super::project::command(project, &format!("workspace {verb} -w {}", workspace.id))
        };
        let mut error = Error::new(
            "recovery_required",
            format!(
                "checkout preparation is unfinished; retry or revise it with {}, or abandon it with {}, which previews the preparation resources it deletes",
                command("prepare"),
                command("remove")
            ),
        );
        error.context.insert(
            "next_actions".into(),
            json!([
                view::action(
                    project,
                    "operation_show",
                    json!({"id":registration.id}),
                    &format!("operation show {}", registration.id),
                    "agent",
                    "Read-only inspection of the blocker and its retry choices.",
                    false,
                ),
                view::abandon_action(project, &workspace.id),
            ]),
        );
        return Err(error);
    }
    Ok(abandonment)
}

/// Whether an unfinished or unresolved removal or reset (other than `own`)
/// holds the workspace; cancelling and recovering it releases the workspace.
pub(crate) fn pending_cleanup(state: &Registry, workspace: &str, own: Option<&str>) -> bool {
    state
        .closures
        .get(workspace)
        .is_some_and(|close| close.barrier() && own != Some(close.removal_request.as_str()))
        // Unsettled operations are exactly the live ones.
        || state.operations.live().any(|(_, op)| {
            op.workspace_id == workspace && op.cleanup.is_some() && Some(op.id.as_str()) != own
        })
}

impl Engine {
    /// A provider may have finished removal without updating Hub's tombstone.
    /// Inspect that completion without deleting anything or dropping its owner.
    fn forget_checkout_check(&self, workspace: &Workspace) -> Result<()> {
        if workspace
            .removal
            .as_ref()
            .is_some_and(|retired| retired.checkout == "deleted")
        {
            return Ok(());
        }
        let (arguments, root) = {
            let store = lock(&self.store)?;
            (
                store.state.operations[&workspace.operation_id]
                    .attach()
                    .clone(),
                store.root.clone(),
            )
        };
        let missing = match fs::symlink_metadata(&workspace.checkout.path) {
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(error.into()),
        };
        if missing {
            let complete = if let (Some(intent), Some(receipt)) =
                (&arguments.git, &workspace.git_receipt)
            {
                git::removed(intent, receipt)?
            } else if let (Some(intent), Some(receipt)) = (&arguments.gate, &workspace.gate_receipt)
            {
                gate::completed_removal(intent, receipt)?
            } else {
                false
            };
            if complete {
                return Ok(());
            }
        }
        let mut error = Error::new(
            "checkout_retained",
            format!(
                "managed checkout {} has no verified completed removal; preview hub workspace remove -w {} --forget and confirm its inventory, which deletes the checkout first",
                workspace.checkout.path.display(),
                workspace.id
            ),
        );
        error.context.insert("next_actions".into(), json!([{
            "tool":"workspace_remove","arguments":{"workspace":workspace.id,"project":super::project::root_of(&root),"forget":true},
            "command":super::project::command(&root, &format!("workspace remove -w {} --forget", workspace.id)),
            "confirmation_required":true,
            "prerequisites":"Provider cleanup must complete before history is forgotten; a missing folder alone is insufficient."
        }]));
        Err(error)
    }
}

/// An admitted cleanup owns its checkout path even after retirement.
pub(crate) fn ensure_checkout_available(state: &Registry, path: &Path) -> Result<()> {
    if state.workspaces.values().any(|workspace| {
        workspace.checkout.path == path && pending_cleanup(state, &workspace.id, None)
    }) {
        return Err(Error::new(
            "cleanup_pending",
            "checkout has unfinished cleanup; recover it before registering the path",
        ));
    }
    Ok(())
}

/// Saved records to delete together: operations with their request aliases,
/// runs with their execution instances and launch plans, and executions with
/// their caller metadata.
struct History {
    operations: std::collections::BTreeSet<String>,
    runs: std::collections::BTreeSet<String>,
    executions: std::collections::BTreeSet<String>,
}

/// Deletes `history` and every record that only refers to it: controls that
/// name a deleted execution or generation, stop sets of deleted operations
/// and deleted executions' places in the remaining stop sets and caller hosts.
fn delete_history(state: &mut Registry, history: &History) {
    remove_history(state, history);
    drop_references(state, &history.executions);
}

/// Removes `history` from the registry with the records only it uses, but
/// keeps other stop sets' and caller hosts' references to its executions,
/// for records that move to retained history, which still holds them.
fn remove_history(state: &mut Registry, history: &History) {
    use super::manager::control::Action;
    use super::model::Tag;
    use std::collections::BTreeSet;
    let History {
        operations,
        runs,
        executions,
    } = history;
    // Every deletion is by key or through the index of records that refer
    // to a deleted one, so its cost follows the history it deletes.
    let referring = |records: &dyn Fn(&str) -> Vec<String>, ids: &BTreeSet<String>| {
        ids.iter()
            .flat_map(|id| records(id))
            .collect::<BTreeSet<String>>()
    };
    let aliases = referring(&|id| keys(state.requests.find(Tag::Target, id)), operations);
    let controls: BTreeSet<String> = referring(
        &|id| keys(state.controls.find(Tag::Target, id)),
        &executions.union(runs).cloned().collect(),
    )
    .into_iter()
    .filter(|id| match &state.controls[id].action {
        Action::StopExecution { execution, .. } => executions.contains(execution),
        Action::RecoverGeneration { generation, .. } => runs.contains(generation),
        _ => false,
    })
    .collect();
    for id in operations {
        state.operations.remove(id);
        state.stop_sets.remove(id);
        state.stop_finished.remove(id);
    }
    for id in &aliases {
        state.requests.remove(id);
    }
    for id in &controls {
        state.controls.remove(id);
    }
    for id in operations.iter().chain(&controls) {
        if !state.stop_sets.contains_key(id) && !state.controls.contains_key(id) {
            state.stop_acknowledgements.remove(id);
        }
    }
    for id in runs {
        state.runs.remove(id);
        state.node_plans.remove(id);
        state.executions.instances.remove(id);
    }
    for id in executions {
        state.executions.executions.remove(id);
        state.execution_hosts.remove(id);
    }
}

/// Deletes the places of `executions`, which no record keeps any more, from
/// the remaining stop sets and caller hosts. Changes only the records that
/// name one, through their index.
pub(super) fn drop_references(
    state: &mut Registry,
    executions: &std::collections::BTreeSet<String>,
) {
    use super::model::Tag;
    let referring = |records: &dyn Fn(&str) -> Vec<String>| {
        executions
            .iter()
            .flat_map(|id| records(id))
            .collect::<std::collections::BTreeSet<String>>()
    };
    let stops = referring(&|id| keys(state.stop_sets.find(Tag::Target, id)));
    let hosts = referring(&|id| keys(state.execution_hosts.find(Tag::Target, id)));
    for id in &stops {
        if let Some(stopped) = state.stop_sets.get_mut(id) {
            stopped.retain(|execution| !executions.contains(execution));
        }
    }
    for id in &hosts {
        if let Some(hosts) = state.execution_hosts.get_mut(id) {
            hosts.retain(|host| !executions.contains(&host.execution_id));
        }
    }
}

fn keys<'a, V: 'a>(records: impl Iterator<Item = (&'a String, &'a V)>) -> Vec<String> {
    records.map(|(id, _)| id.clone()).collect()
}

/// Removes a workspace's history and its project when no registrations remain.
fn forget(state: &mut Registry, workspace: &Workspace) {
    use super::model::Tag;
    state.workspaces.remove(&workspace.id);
    state.closures.remove(&workspace.id);
    state.planning.remove(&workspace.id);
    // Its history segment goes when the writer next opens.
    let retained: Vec<(String, super::model::HistoryKind)> = state
        .history
        .find(Tag::Workspace, &workspace.id)
        .map(|(id, entry)| (id.clone(), entry.kind))
        .collect();
    drop_references(
        state,
        &retained
            .iter()
            .filter(|(_, kind)| *kind == super::model::HistoryKind::Execution)
            .map(|(id, _)| id.clone())
            .collect(),
    );
    for (id, _) in retained {
        state.history.remove(&id);
    }
    let history = History {
        operations: state
            .operations
            .find(Tag::Workspace, &workspace.id)
            .map(|(id, _)| id.clone())
            .collect(),
        runs: state
            .runs
            .find(Tag::Workspace, &workspace.id)
            .map(|(id, _)| id.clone())
            .collect(),
        executions: state
            .executions
            .executions
            .find(Tag::Workspace, &workspace.id)
            .map(|(id, _)| id.clone())
            .collect(),
    };
    delete_history(state, &history);
    state.executions.draining_workspaces.remove(&workspace.id);
    if !state
        .workspaces
        .values()
        .any(|other| other.project_id == workspace.project_id)
    {
        state.projects.remove(&workspace.project_id);
    }
}

fn checkout_failure(code: &str) -> BTreeMap<String, Outcome> {
    BTreeMap::from([(
        "checkout".into(),
        Outcome {
            failed: vec![code.into()],
            ..Outcome::default()
        },
    )])
}

fn owned(state: &Registry, op: &Operation, manager: &str) -> Result<()> {
    let saved = &state.operations[&op.id];
    if saved.generation_id != op.generation_id
        || saved.manager_id != manager
        || saved.phase != Phase::EffectPending
    {
        return Err(Error::new(
            "stale_generation",
            "cleanup no longer owns the operation",
        ));
    }
    Ok(())
}

fn cleanup_operation(
    state: &Registry,
    workspace: &Workspace,
    request: &str,
    manager: &str,
) -> Result<Operation> {
    Ok(Operation {
        id: request.into(),
        workspace_id: workspace.id.clone(),
        generation_id: id()?,
        manager_id: manager.into(),
        arguments: state.operations[&workspace.operation_id].arguments.clone(),
        phase: Phase::Accepted,
        cancellation_requested: false,
        detail: None,
        message: None,
        failure_context: BTreeMap::new(),
        checkout_hooks: None,
        checkout_agent_setup: None,
        checkout_agent_setup_reason: None,
        runtime_id: None,
        runtime_command: None,
        root_workspace: None,
        cleanup: None,
    })
}

fn read_inventory(cleanup: &Cleanup, workspace: &Workspace) -> Result<Inventory> {
    let path = cleanup
        .inventory
        .as_ref()
        .ok_or_else(|| Error::new("corrupt_state", "cleanup inventory is missing"))?;
    let inventory: Inventory = storage::decode(&storage::read(path)?)?;
    if Some(process::digest(&inventory)?) != cleanup.digest
        || inventory.workspace_id != workspace.id
        || inventory.version != VERSION
        || inventory.kind != cleanup.kind
    {
        return Err(Error::new(
            "corrupt_state",
            "cleanup inventory differs from its confirmed digest",
        ));
    }
    Ok(inventory)
}

fn entries(key: &str, root: &Binding) -> Result<Vec<Item>> {
    storage::verify(root)?;
    let mut items = Vec::new();
    for entry in fs::read_dir(&root.path)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_| {
            Error::new(
                "reset_entry_name",
                "owned entry names must be UTF-8; remove such entries explicitly",
            )
        })?;
        let (identity, directory) = inventoried_identity(&entry.path())?;
        items.push(Item::Entry {
            root: key.into(),
            name,
            identity,
            directory,
        });
        if items.len() > MAX_ENTRIES {
            return Err(Error::new(
                "reset_capacity",
                "more than 65536 top-level owned entries; nothing was deleted",
            ));
        }
    }
    items.sort_by(|a, b| match (a, b) {
        (Item::Entry { name: a, .. }, Item::Entry { name: b, .. }) => a.cmp(b),
        _ => std::cmp::Ordering::Equal,
    });
    Ok(items)
}

const UNVERIFIABLE: &str = "identity_unverifiable";

/// The identity an inventory persists for an entry until its confirmed effect.
/// Without evidence that tells a recreated entry from the original, such as a
/// birth time the host could not read, nothing is confirmed.
fn inventoried_identity(path: &Path) -> Result<(Identity, bool)> {
    let (identity, directory) = storage::entry_identity(path)?;
    if !identity.verifiable() {
        return Err(Error::new(
            UNVERIFIABLE,
            format!(
                "Hub could not read a file birth time for {}, so it cannot tell this entry \
                 from one created after confirmation; nothing was deleted. Keep workspace \
                 state on a file system that reports birth times (on Linux through statx, \
                 for example ext4 with 256-byte inodes, XFS v5 or Btrfs; APFS on macOS). \
                 To remove the workspace without its data, use --keep data",
                path.display()
            ),
        ));
    }
    Ok((identity, directory))
}

/// Deletes one inventoried entry: `Ok(false)` when already absent; a replaced
/// entry refuses and stays, and so does one whose recorded or current identity
/// cannot prove it is the confirmed entry. Directories are removed without
/// following symlinks.
fn remove_entry(root: &Path, name: &str, identity: &Identity, directory: bool) -> Result<bool> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Err(Error::new(
            "corrupt_state",
            "invalid inventoried entry name",
        ));
    }
    let path = root.join(name);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    let (observed, is_directory) = storage::entry_identity(&path)?;
    // Both sides must carry a birth time before `matches`, which skips the
    // comparison when either lacks one. A current entry without one is not
    // necessarily a replacement (the host may no longer report birth times),
    // so it is reported as unverifiable rather than `path_replaced`.
    if !observed.verifiable() || !identity.verifiable() {
        return Err(Error::new(
            UNVERIFIABLE,
            "an entry's identity cannot prove it is the confirmed one; it was kept. \
             Review the operation again",
        ));
    }
    if !observed.matches(identity) || is_directory != directory {
        return Err(Error::new(
            "path_replaced",
            "an entry was replaced after confirmation and was kept",
        ));
    }
    if directory {
        fs::remove_dir_all(&path)?;
    } else {
        fs::remove_file(&path)?;
    }
    Ok(true)
}

/// A workspace's private data inventory over the given roots and items.
fn data_set(
    workspace: &Workspace,
    roots: BTreeMap<String, Binding>,
    items: Vec<Item>,
) -> Inventory {
    Inventory {
        version: VERSION,
        workspace_id: workspace.id.clone(),
        kind: "reset".into(),
        before_remove: None,
        task_unreadable: false,
        roots,
        items,
    }
}

/// Whether a workspace's preparation never provisioned private data: no
/// receipt and no folder. Only a proven absence counts, so any other I/O
/// error propagates instead of previewing an empty inventory.
fn never_provisioned(workspace: &Workspace, directory: &Path) -> Result<bool> {
    if workspace.data_receipt.is_some() {
        return Ok(false);
    }
    match fs::symlink_metadata(directory) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

type VolumeReceipt = (String, String, String, compose::Object);

/// Live and archived runs of `workspace`, in deterministic ID order with live
/// registry records taking precedence over history copies.
fn workspace_runs<'a>(
    state: &'a Registry,
    archived: &'a [storage::history::Bundle],
    workspace: &Workspace,
) -> BTreeMap<&'a String, &'a process::model::Run> {
    let mut runs = BTreeMap::new();
    for bundle in archived {
        runs.extend(&bundle.runs);
    }
    runs.extend(state.runs.find(super::model::Tag::Workspace, &workspace.id));
    runs
}

/// Unreleased named-volume receipts of a workspace; differing objects for one name refuse.
fn retained_volumes<'a>(
    runs: impl IntoIterator<Item = &'a process::model::Run>,
    workspace: &Workspace,
) -> Result<Vec<VolumeReceipt>> {
    let mut volumes: BTreeMap<(String, String), (String, String, compose::Object)> =
        BTreeMap::new();
    for run in runs {
        for (service, engine, object) in
            compose::unreleased_volumes(run, &workspace.released_volumes)
        {
            let key = (engine.to_owned(), object.name.clone());
            match volumes.get(&key) {
                Some((_, _, existing)) if existing != object => {
                    return Err(Error::new(
                        "compose_volume_changed",
                        "retained volume identities disagree",
                    ));
                }
                Some(_) => {}
                None => {
                    volumes.insert(key, (run.id.clone(), service.to_owned(), object.clone()));
                }
            }
        }
    }
    Ok(volumes
        .into_iter()
        .map(|((engine, _), (generation, service, object))| (generation, service, engine, object))
        .collect())
}

/// Whether a retained volume is present, and whether its engine was
/// unreachable. A removal (`removing`) goes ahead without Docker: the volume
/// is listed as unobserved, its deletion checks the exact identity once the
/// engine answers, and a failure keeps it for a repeated removal. A data reset
/// deletes only volumes it observed.
fn observe_volume(
    plan: &compose::Plan,
    command: &process::model::Command,
    checkout: &Path,
    object: &compose::Object,
    removing: bool,
) -> Result<(bool, bool)> {
    match compose::observe_volume(plan, command, checkout, object) {
        Ok(present) => Ok((present, false)),
        Err(error) if removing && error.code == "compose_engine_unavailable" => Ok((true, true)),
        Err(error) => Err(error),
    }
}

/// The `hub workspace remove` options that request `selection`, each with a
/// leading space; empty for the default removal.
fn selection_flags(selection: &super::model::CleanupSelection) -> String {
    let mut flags = String::new();
    for resource in kept_resources(selection) {
        flags.push_str(" --keep ");
        flags.push_str(resource);
    }
    if selection.discard_changes {
        flags.push_str(" --discard-changes");
    }
    flags
}

/// The `--keep` resources that request `selection`. Keeping the checkout or
/// the data keeps the record already, so `record` is named only on its own.
fn kept_resources(selection: &super::model::CleanupSelection) -> Vec<&'static str> {
    let record_implied = !selection.worktree || !selection.data;
    [
        (!selection.worktree, "checkout"),
        (!selection.branches, "branches"),
        (!selection.data, "data"),
        (!selection.history && !record_implied, "record"),
    ]
    .into_iter()
    .filter_map(|(kept, resource)| kept.then_some(resource))
    .collect()
}

/// A redacted inventory summary with its digest; nothing is changed.
fn summary(
    inventory: &Inventory,
    digest: &str,
    workspace: &Workspace,
    address: &str,
    root: &Path,
) -> Value {
    if let Some(mut summary) = selected::summary(inventory, digest, workspace, address, root) {
        hooks::decorate(&mut summary, inventory);
        return summary;
    }
    let mut targets = data_targets(inventory);
    let volumes = volume_targets(inventory);
    if !volumes.is_empty() {
        targets.insert("volumes".into(), json!(volumes));
    }
    if let Some(Item::Checkout {
        directory,
        branch,
        head,
        missing,
        changes,
    }) = inventory.items.first()
    {
        targets.insert(
            "checkout".into(),
            json!({"path":directory.path,"head":head,"retained_branch":branch,"present":!missing,"discard_changes":changes.is_some(),"changes":changes,"warning":if changes.is_some() {"Uncommitted changes will be permanently lost. Ignored files are also deleted."} else {"Ignored files are deleted with the checkout."}}),
        );
    }
    if let Some(Item::GateCheckout {
        directory,
        branch,
        heads,
        missing,
        unassigned,
        unassigned_count,
        discard_changes,
        changes,
        ..
    }) = inventory.items.first()
    {
        targets.insert(
            "checkout".into(),
            json!({"path":directory.path,"heads":heads,"retained_branch":branch,"provider":"gate","present":!missing,
                "unassigned":unassigned,"unassigned_count":unassigned_count,"discard_changes":discard_changes,"changes":changes,"warning":if *discard_changes {"Uncommitted changes will be permanently lost. Ignored files are also deleted."} else {"Ignored files are deleted with the checkout."}}),
        );
    }
    if let Some(Item::GatePreparation {
        heads,
        discard_changes,
        changes,
        ..
    }) = inventory.items.first()
    {
        targets.insert(
            "checkout".into(),
            json!({"path":workspace.checkout.path,"heads":heads,"provider":"gate","preparation":true,"discard_changes":discard_changes,"changes":changes,"warning":if *discard_changes {"Uncommitted changes will be permanently lost."} else {"Ignored files are deleted with the checkout."}}),
        );
    }
    if let Some(Item::GitPreparation {
        head,
        present,
        changes,
        discard_changes,
        ..
    }) = inventory.items.first()
    {
        targets.insert("checkout".into(), json!({"path":workspace.checkout.path,"head":head,"present":present,"provider":"git","preparation":true,"discard_changes":discard_changes,"changes":changes,"warning":if *discard_changes {"Uncommitted changes will be permanently lost."} else {"Ignored files are deleted with the checkout."}}));
    }
    let retained = if inventory.kind == "reset" {
        json!(["checkout", "branches", "registration", "logs and plans"])
    } else {
        json!(["branch", "data", "volumes", "receipts"])
    };
    let mut result = json!({
        "workspace_id": workspace.id,
        "name": workspace.name,
        "address": address,
        "kind": inventory.kind,
        "digest": digest,
        "confirmation_required": true,
        "data_root": root.join("workspaces").join(&workspace.data_id),
        "targets": targets,
        "retained": retained,
    });
    hooks::decorate(&mut result, inventory);
    result
}

fn data_targets(inventory: &Inventory) -> serde_json::Map<String, Value> {
    let count = |key: &str| {
        inventory
            .items
            .iter()
            .filter(|item| matches!(item, Item::Entry { root, .. } if root == key))
            .count()
    };
    let mut targets = serde_json::Map::new();
    let mut temporary = (0, 0);
    for (key, binding) in &inventory.roots {
        if key.starts_with("tmp/") {
            temporary.0 += 1;
            temporary.1 += count(key);
        } else {
            targets.insert(
                key.clone(),
                json!({"path":binding.path,"entries":count(key)}),
            );
        }
    }
    if inventory.kind == "reset" {
        targets.insert(
            "temporary".into(),
            json!({"generations":temporary.0,"entries":temporary.1}),
        );
    }
    targets
}

fn volume_targets(inventory: &Inventory) -> Vec<Value> {
    inventory
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Volume {
                engine,
                object,
                present,
                unobserved,
                ..
            } => Some(json!({
                "name":object.name,"engine":engine,
                "state":if *unobserved {"unobserved"} else if *present {"present"} else {"absent"}
            })),
            _ => None,
        })
        .collect()
}

/// Inspection view of a retired registration and the resources it retains.
pub(crate) fn tombstone_view(root: &Path, state: &Registry, workspace: &Workspace) -> Value {
    let volumes = storage::history::generation_history(state, root, &workspace.id)
        .and_then(|archived| {
            let runs = workspace_runs(state, &archived, workspace);
            retained_volumes(runs.into_values(), workspace)
        })
        .map_or_else(
            |error| json!({"error":error.code}),
            |volumes| {
                json!(
                    volumes
                        .iter()
                        .map(|(_, _, engine, object)| json!({"name":object.name,"engine":engine}))
                        .collect::<Vec<_>>()
                )
            },
        );
    json!({
        "id": workspace.id,
        "name": workspace.name,
        "address": state.address(workspace),
        "project_id": workspace.project_id,
        "provider": workspace.provider,
        "state": "removed",
        "work": crate::features::task::storage::summary(state,&workspace.id),
        "removal": workspace.removal,
        "checkout": workspace.checkout.path,
        "branch": workspace.git_receipt.as_ref().map(|r| &r.branch),
        "data_path": root.join("workspaces").join(&workspace.data_id).join("data"),
        "retained_volumes": volumes,
        "closure": state.closures.get(&workspace.id).map(|close| close.view(state)),
    })
}
