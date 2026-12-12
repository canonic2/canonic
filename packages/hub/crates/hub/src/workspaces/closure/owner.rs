//! Closure coordination outside the agent, on the existing project lifecycle owner.

use super::{Phase, Record};
use crate::execution::graph::ExecutionPhase;
use crate::workspaces::closure::caller::Caller;
use crate::workspaces::engine::{Engine, lock};
use crate::workspaces::manager::admission::Pin;
use crate::workspaces::model::{Error, Phase as OperationPhase, Registry, Result, id};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
#[cfg(test)]
mod tests;

/// How long cancellation waits for a retry that is only rechecking inventory.
const CANCEL_WAIT: Duration = Duration::from_secs(30);

/// The closure outcome for a removal that failed with `code` because the
/// checkout no longer matches the confirmation.
fn stale_removal(code: &str, removal: &str) -> Option<Error> {
    matches!(code, "inventory_changed" | "checkout_changed").then(|| {
        Error::new(
            code,
            format!(
                "the checkout changed after this removal was confirmed; inspect operation {removal}"
            ),
        )
    })
}

impl Engine {
    pub(crate) fn recover_closure(
        self: &Arc<Self>,
        request: &str,
        generation: &str,
    ) -> Result<Option<Value>> {
        let mut store = lock(&self.store)?;
        let Some(close) = store
            .state
            .closures
            .values()
            .find(|close| close.id == request)
        else {
            return Ok(None);
        };
        if close.id != generation {
            return Err(Error::new("stale_generation", "closure generation differs"));
        }
        let workspace = close.workspace_id.clone();
        if close.phase == Phase::Blocked {
            // A settled failure is an outcome, not a resumable intent. Retain
            // its receipts and retry under a fresh internal operation identity;
            // the closure identity and confirmed resources remain unchanged.
            let settled = store
                .state
                .operations
                .get(&close.removal_request)
                .filter(|operation| {
                    matches!(
                        operation.phase,
                        OperationPhase::Failed | OperationPhase::Cancelled
                    )
                });
            let retry_removal = settled.is_some();
            // Something else can block the closure while its removal settles,
            // so keep an outcome that only the removal's receipt records.
            let stale = settled
                .filter(|operation| operation.phase == OperationPhase::Failed)
                .and_then(|operation| stale_removal(operation.detail.as_deref()?, &operation.id));
            store.update(|next| {
                let close = next.closures.get_mut(&workspace).expect("closure");
                if retry_removal {
                    close.removal_request = id()?;
                }
                if stale.is_some() {
                    close.failure = stale;
                }
                close.phase = Phase::AwaitingSessionExit;
                close.manager_id.clone_from(&self.manager_id);
                Ok(())
            })?;
        }
        drop(store);
        self.resume_closure(&workspace)?;
        let store = lock(&self.store)?;
        store
            .state
            .closures
            .get(&workspace)
            .map(|close| Some(close.view(&store.state)))
            .ok_or_else(|| {
                Error::new(
                    "operation_missing",
                    "closure history was forgotten during recovery",
                )
            })
    }

    pub(crate) fn cancel_closure(&self, request: &str, generation: &str) -> Result<Option<Value>> {
        self.await_inventory_retry(request)?;
        let mut store = lock(&self.store)?;
        let Some(close) = store
            .state
            .closures
            .values()
            .find(|close| close.id == request)
        else {
            return Ok(None);
        };
        if close.id != generation {
            return Err(Error::new("stale_generation", "closure generation differs"));
        }
        let workspace = close.workspace_id.clone();
        let removal_blocks_cancel = store
            .state
            .operations
            .get(&close.removal_request)
            .is_some_and(|operation| {
                !matches!(
                    operation.phase,
                    OperationPhase::Failed | OperationPhase::Cancelled
                )
            });
        if close.phase == Phase::Removing || removal_blocks_cancel {
            return Err(Error::new(
                "operation_not_cancellable",
                "removal is active, succeeded or unresolved; inspect its recorded cleanup operation",
            ));
        }
        if close.barrier() {
            store.update(|next| {
                let close = next.closures.get_mut(&workspace).expect("closure");
                close.phase = Phase::Cancelled;
                close.failure = None;
                Ok(())
            })?;
        }
        Ok(Some(store.state.closures[&workspace].view(&store.state)))
    }

    /// A retry that has not admitted its removal operation is only rechecking
    /// the confirmed inventory. Cancellation lets it settle, for at most
    /// [`CANCEL_WAIT`], instead of refusing a closure that is about to block
    /// again. An admitted removal is never waited for; it refuses as before.
    fn await_inventory_retry(&self, request: &str) -> Result<()> {
        let deadline = std::time::Instant::now() + CANCEL_WAIT;
        loop {
            let rechecking = {
                let store = lock(&self.store)?;
                let Some(close) = store.state.closures.values().find(|c| c.id == request) else {
                    return Ok(());
                };
                !store.state.operations.contains_key(&close.removal_request)
                    && lock(&self.closure_workers)?.contains(&close.workspace_id)
            };
            if !rechecking || std::time::Instant::now() >= deadline {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub(crate) fn close_workspace(
        self: &Arc<Self>,
        selector: &str,
        removal: super::Removal,
        confirm: Option<&str>,
        request: &str,
        caller: &Caller,
    ) -> Result<Value> {
        if removal.selection.as_ref().is_some_and(|s| s.history) {
            return Err(Error::new(
                "invocation",
                "the removed-workspace record outlives the session closing it; forget it later by exact ID",
            ));
        }
        let workspace = self.runtime_workspace(selector)?;
        if let Some(preview) =
            self.closure_inventory(&workspace.id, &removal, confirm, request, caller)?
        {
            return Ok(preview);
        }
        let super::Removal {
            delete_checkout,
            discard_changes,
            selection,
            reviewed_stops,
        } = removal;
        let mutex = self.workspace_lock(&workspace.id)?;
        let admission = lock(&mutex)?;
        let mut store = lock(&self.store)?;
        if let Some(saved) = store
            .state
            .closures
            .get(&workspace.id)
            .filter(|close| close.phase != Phase::Cancelled)
        {
            if saved.discard_changes != discard_changes
                || saved.delete_checkout != delete_checkout
                || saved.selection != selection
                || saved.confirm.as_deref() != confirm
                || saved.allow_self_stop != caller.allow_self_stop
            {
                return Err(Error::new(
                    "request_conflict",
                    "the accepted closure has different cleanup or self-stop choices; inspect status before changing it",
                ));
            }
            let result = saved.view(&store.state);
            drop(store);
            drop(admission);
            self.resume_closure(&workspace.id)?;
            return Ok(result);
        }
        let (root, family) = caller_family(&store.state, caller, &workspace.id)?;
        super::super::removal::validate_reviewed_stops(
            &super::super::removal::running_work(&store.state, &workspace.id),
            reviewed_stops.as_deref(),
        )?;
        super::super::removal::removable_once_stopped(
            &store.state,
            &workspace.id,
            delete_checkout || selection.as_ref().is_some_and(|s| !s.is_empty()),
        )?;
        if !super::super::model::valid_id(request)
            || store.state.operations.contains_key(request)
            || store.state.request_known(request)
            || store
                .state
                .closures
                .values()
                .any(|close| close.id == request || close.removal_request == request)
        {
            return Err(Error::new(
                "request_conflict",
                "closure request identity is invalid or already used",
            ));
        }
        let close = Record {
            id: request.into(),
            workspace_id: workspace.id.clone(),
            manager_id: self.manager_id.clone(),
            removal_request: id()?,
            root_execution: root,
            family,
            discard_changes,
            delete_checkout,
            selection,
            confirm: confirm.map(str::to_owned),
            allow_self_stop: caller.allow_self_stop,
            phase: Phase::AwaitingSessionExit,
            failure: None,
        };
        store.update(|next| begin_closure(next, &workspace.id, &close))?;
        let result = close.view(&store.state);
        drop(store);
        drop(admission);
        self.resume_closure(&workspace.id)?;
        Ok(result)
    }

    fn closure_inventory(
        self: &Arc<Self>,
        workspace: &str,
        removal: &super::Removal,
        confirm: Option<&str>,
        request: &str,
        caller: &Caller,
    ) -> Result<Option<Value>> {
        let pending = lock(&self.store)?
            .state
            .closures
            .get(workspace)
            .is_some_and(Record::barrier);
        if removal.deletes() && !pending {
            let mut preview = match &removal.selection {
                Some(selection) => self.cleanup_selected(workspace, selection, None, request)?,
                None => {
                    self.remove_workspace(workspace, true, removal.discard_changes, None, request)?
                }
            };
            if let Some(confirm) = confirm {
                if preview["digest"].as_str() != Some(confirm) {
                    return Err(Error::new(
                        "inventory_changed",
                        "the inventory differs from the confirmed digest; inspect it again",
                    ));
                }
            } else {
                preview["closes_after_session"] = json!(!caller.allow_self_stop);
                preview["ends_session"] = json!(caller.allow_self_stop);
                preview["stops_running_work"] = json!(true);
                return Ok(Some(preview));
            }
        }
        Ok(None)
    }

    pub(crate) fn resume_closures(self: &Arc<Self>) -> Result<()> {
        let workspaces: Vec<_> = lock(&self.store)?
            .state
            .closures
            .values()
            .filter(|close| close.active())
            .map(|close| close.workspace_id.clone())
            .collect();
        for workspace in workspaces {
            self.resume_closure(&workspace)?;
        }
        Ok(())
    }

    pub(crate) fn resume_closure(self: &Arc<Self>, workspace: &str) -> Result<()> {
        if !lock(&self.store)?
            .state
            .closures
            .get(workspace)
            .is_some_and(Record::active)
        {
            return Ok(());
        }
        let mut workers = lock(&self.closure_workers)?;
        if workers.contains(workspace) {
            return Ok(());
        }
        self.pins.pin(Pin::Closure(workspace.into()))?;
        workers.insert(workspace.into());
        let engine = Arc::clone(self);
        let workspace = workspace.to_owned();
        std::thread::spawn(move || {
            if let Err(error) = engine.drive_closure(&workspace)
                && let Err(record) = engine.closure_phase(&workspace, Phase::Blocked, Some(error))
            {
                eprintln!(
                    "hub manager: closure {workspace}: failure publication failed: {record}; ownership remains pinned"
                );
                return;
            }
            if let Ok(mut workers) = lock(&engine.closure_workers) {
                workers.remove(&workspace);
            }
            engine.pins.unpin(&Pin::Closure(workspace.clone()));
            // Recovery may have rearmed this record while the old worker was
            // releasing its slot. The durable state hold bridges that handoff.
            let _ = engine.resume_closure(&workspace);
        });
        Ok(())
    }

    fn closure_phase(&self, workspace: &str, phase: Phase, failure: Option<Error>) -> Result<()> {
        let mut store = lock(&self.store)?;
        let Some(saved) = store.state.closures.get(workspace) else {
            return Ok(());
        };
        if saved.phase == Phase::Cancelled {
            return Ok(());
        }
        if saved.phase == phase && (phase.active() || saved.failure == failure) {
            return Ok(());
        }
        store.update(|next| {
            let close = next.closures.get_mut(workspace).expect("accepted closure");
            close.manager_id.clone_from(&self.manager_id);
            close.phase = phase;
            if !phase.active() {
                close.failure = failure;
            }
            Ok(())
        })
    }

    fn finish_workspace_closure(self: &Arc<Self>, workspace: &str, close: &Record) -> Result<()> {
        self.closure_phase(workspace, Phase::VerifyingCleanup, None)?;
        self.closure_phase(workspace, Phase::Removing, None)?;
        if lock(&self.store)?
            .state
            .closures
            .get(workspace)
            .is_none_or(|close| close.phase != Phase::Removing)
        {
            return Ok(());
        }
        let removal = match close.selection.as_ref().filter(|s| !s.is_empty()) {
            Some(selection) => self.cleanup_selected(
                workspace,
                selection,
                close.confirm.as_deref(),
                &close.removal_request,
            ),
            None => self.remove_workspace(
                workspace,
                close.delete_checkout,
                close.discard_changes,
                close.confirm.as_deref(),
                &close.removal_request,
            ),
        };
        let mut result = removal.map_err(|mut error| {
            // Keep an admitted removal's stale-approval outcome if the retry
            // finds the checkout is still dirty before admitting a new removal.
            if error.code == "checkout_dirty"
                && close
                    .failure
                    .as_ref()
                    .is_some_and(|last| last.code == "checkout_changed")
            {
                "checkout_changed".clone_into(&mut error.code);
            }
            error
        })?;
        let mut interval = Duration::from_millis(30);
        while !matches!(
            result["operation"]["phase"].as_str(),
            Some("succeeded" | "failed" | "cancelled" | "recovery_required")
        ) {
            std::thread::sleep(interval);
            result = self.dispatch(crate::workspaces::model::Action::OperationProgress {
                operation: close.removal_request.clone(),
            })?;
            interval = interval.saturating_mul(2).min(Duration::from_secs(1));
        }
        if result["operation"]["phase"] != "succeeded" {
            // A removal that settled as failed because the checkout changed is
            // the same stale approval as one refused before admission. Every
            // other outcome, including unresolved cleanup, stays incomplete.
            if result["operation"]["phase"] == "failed"
                && let Some(stale) = result["operation"]["detail"]
                    .as_str()
                    .and_then(|code| stale_removal(code, &close.removal_request))
            {
                return Err(stale);
            }
            return Err(Error::new(
                "cleanup_incomplete",
                format!(
                    "workspace removal did not succeed; inspect operation {}",
                    close.removal_request
                ),
            ));
        }
        self.closure_phase(workspace, Phase::Succeeded, None)
    }

    fn drive_closure(self: &Arc<Self>, workspace: &str) -> Result<()> {
        let mut live = ClosureIndex::default();
        let mut interval = Duration::from_millis(30);
        loop {
            let mut store = lock(&self.store)?;
            let Some(close) = store.state.closures.get(workspace).cloned() else {
                return Ok(());
            };
            if !close.active() {
                return Ok(());
            }
            let root = store.state.executions.executions.get(&close.root_execution)
                .ok_or_else(|| Error::new("recovery_required", "the session receipt is missing; preserve the workspace and inspect recovery"))?;
            if root.phase == ExecutionPhase::RecoveryRequired {
                return Err(Error::new(
                    "recovery_required",
                    "recover the session's recorded generation before resuming workspace closure",
                ));
            }
            let draining = close.allow_self_stop || root.phase.terminal();
            let changed = live.refresh(&store.state, workspace);
            let selected: Vec<_> = live
                .executions
                .iter()
                .filter_map(|id| store.state.executions.executions.get(id))
                .filter(|execution| {
                    !execution.phase.terminal()
                        && execution.phase != ExecutionPhase::Stopping
                        && (draining || !close.family.contains(&execution.id))
                })
                .map(|execution| execution.id.clone())
                .collect();
            if !selected.is_empty() {
                store.update(|next| {
                    for execution in selected {
                        next.executions.cancel(&execution, "workspace_closing")?;
                    }
                    Ok(())
                })?;
            }
            let all_settled = live
                .executions
                .iter()
                .filter_map(|id| store.state.executions.executions.get(id))
                .all(|execution| execution.phase.terminal() && execution.references_released);
            let unverified = live
                .executions
                .iter()
                .filter_map(|id| store.state.executions.executions.get(id))
                .any(|execution| execution.phase == ExecutionPhase::RecoveryRequired);
            drop(store);
            if unverified {
                return Err(Error::new(
                    "recovery_required",
                    "owned execution cleanup is unverified; recover its exact generation before resuming closure",
                ));
            }
            self.start_execution_worker(workspace)?;
            if all_settled {
                return self.finish_workspace_closure(workspace, &close);
            }
            self.closure_phase(
                workspace,
                if draining {
                    Phase::DrainingSession
                } else {
                    Phase::AwaitingSessionExit
                },
                None,
            )?;
            interval = if changed {
                Duration::from_millis(30)
            } else {
                interval.saturating_mul(2).min(Duration::from_secs(1))
            };
            std::thread::sleep(interval);
        }
    }
}

/// Retained history is scanned once per registry revision, never per idle tick.
#[derive(Default)]
struct ClosureIndex {
    sequence: Option<u64>,
    executions: Vec<String>,
}

impl ClosureIndex {
    fn refresh(&mut self, state: &Registry, workspace: &str) -> bool {
        if self.sequence == Some(state.sequence) {
            return false;
        }
        self.executions = state
            .executions
            .executions
            .values()
            .filter(|execution| {
                execution.workspace_id == workspace
                    && (!execution.phase.terminal()
                        || !execution.references_released
                        || execution.phase == ExecutionPhase::RecoveryRequired)
            })
            .map(|execution| execution.id.clone())
            .collect();
        self.sequence = Some(state.sequence);
        true
    }
}

#[cfg(test)]
mod index_tests;

fn caller_family(
    state: &Registry,
    caller: &Caller,
    workspace: &str,
) -> Result<(String, Vec<String>)> {
    let hosting: Vec<_> = caller
        .hosts(state)
        .into_iter()
        .filter(|host| {
            state
                .executions
                .executions
                .get(&host.execution_id)
                .is_some_and(|execution| execution.workspace_id == workspace)
        })
        .collect();
    let root = hosting
        .iter()
        .find(|host| {
            !state
                .execution_hosts
                .get(&host.execution_id)
                .is_some_and(|parents| {
                    parents.iter().any(|parent| {
                        hosting
                            .iter()
                            .any(|host| host.execution_id == parent.execution_id)
                    })
                })
        })
        .ok_or_else(|| {
            Error::new(
                "caller_context_unverified",
                "verified enclosing session scope is unavailable; inspect hub status",
            )
        })?
        .execution_id
        .clone();
    let family = family(state, &root);
    assess(state, workspace, &family)?;
    Ok((root, family))
}

/// Records an accepted closure and cancels the workspace's unfinished
/// executions it stops: all of them, or those outside the caller's family.
fn begin_closure(state: &mut Registry, workspace: &str, close: &Record) -> Result<()> {
    let stop: Vec<_> = state
        .executions
        .executions
        .values()
        .filter(|execution| {
            execution.workspace_id == workspace
                && !execution.phase.terminal()
                && (close.allow_self_stop || !close.family.contains(&execution.id))
        })
        .map(|execution| execution.id.clone())
        .collect();
    for execution in stop {
        state.executions.cancel(&execution, "workspace_closing")?;
    }
    state.closures.insert(workspace.into(), close.clone());
    Ok(())
}

fn family(state: &Registry, root: &str) -> Vec<String> {
    state
        .executions
        .executions
        .values()
        .filter(|execution| {
            !execution.phase.terminal()
                && (execution.id == root
                    || state
                        .execution_hosts
                        .get(&execution.id)
                        .is_some_and(|parents| {
                            parents.iter().any(|parent| parent.execution_id == root)
                        }))
        })
        .map(|execution| execution.id.clone())
        .collect()
}

fn assess(state: &Registry, workspace: &str, family: &[String]) -> Result<()> {
    if family.len() > 128 {
        return Err(Error::new(
            "process_capacity",
            "session scope exceeds 128 executions",
        ));
    }
    for execution in state
        .executions
        .executions
        .values()
        .filter(|execution| !execution.phase.terminal())
    {
        if family.contains(&execution.id) && execution.workspace_id != workspace {
            return Err(Error::new(
                "closure_scope",
                format!(
                    "session termination would release execution {} in another workspace; settle that execution before closing",
                    execution.id
                ),
            ));
        }
        let attached = execution.nodes.iter().any(|node| {
            state.node_plans.get(node).is_some_and(|plan| {
                plan.services
                    .values()
                    .any(|service| service.terminal.is_some())
            })
        });
        if execution.workspace_id == workspace && attached && !family.contains(&execution.id) {
            return Err(Error::new(
                "runtime_active",
                format!(
                    "independent session execution {} is active; close it before removing this workspace",
                    execution.id
                ),
            ));
        }
    }
    Ok(())
}
