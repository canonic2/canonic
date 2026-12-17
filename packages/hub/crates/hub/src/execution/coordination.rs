//! Workspace-owner runtime admission, cancellation/stop requests and redacted inspection.

#[cfg(unix)]
mod driver;
#[cfg(unix)]
pub(crate) mod executions;
#[cfg(unix)]
mod forget;
#[cfg(unix)]
mod restart;
#[cfg(target_os = "macos")]
pub(crate) use driver::application_exit_observed;
#[cfg(unix)]
pub(crate) use executions::ReplacementEnvironment;
#[cfg(all(test, target_os = "macos"))]
mod tests;

#[cfg(unix)]
use crate::execution::process::model::Plan;
use crate::execution::process::model::Run;
use crate::workspaces::engine::{Engine, lock};
use crate::workspaces::manager::admission::Pin;
#[cfg(unix)]
use crate::workspaces::model::Phase;
use crate::workspaces::model::{
    Error, Operation, Registry, Result, RuntimeState, Workspace, id, now,
};
#[cfg(unix)]
use crate::workspaces::storage;
use serde_json::{Value, json};

#[cfg(not(unix))]
impl Engine {
    #[expect(clippy::unused_self, reason = "keeps the Unix recovery signature")]
    pub(crate) fn recover_runtime(
        &self,
        _operation: &str,
        _generation: &str,
        _settle: bool,
    ) -> Result<()> {
        Err(Error::new(
            "runtime_platform",
            "native process recovery requires macOS",
        ))
    }
}
#[cfg(unix)]
use std::collections::BTreeMap;
use std::sync::Arc;

/// The in-flight claim on a generation's cleanup. A completed recovery stores
/// its final observation on the existing operation receipt.
#[derive(Clone, serde::Serialize)]
pub(crate) struct CleanupAttempt {
    id: String,
    kind: &'static str,
    started_at: u64,
    last_progress_at: u64,
    stage: &'static str,
}

impl CleanupAttempt {
    fn new(kind: &'static str, stage: &'static str) -> Result<Self> {
        let started_at = now();
        Ok(Self {
            id: id()?,
            kind,
            started_at,
            last_progress_at: started_at,
            stage,
        })
    }

    fn progress(&mut self, stage: &'static str) {
        self.stage = stage;
        self.last_progress_at = now();
    }
}

/// Provider Git metadata is needed only by the optional write guard.
pub(crate) fn sandbox_git_entries(
    receipt: Option<&crate::checkout::gate::Receipt>,
    guarded: bool,
) -> Result<Vec<std::path::PathBuf>> {
    if !guarded {
        return Ok(Vec::new());
    }
    receipt
        .map(crate::checkout::gate::git_entries)
        .transpose()
        .map(Option::unwrap_or_default)
}

/// The one live workspace `selector` names, for runtime and command admission.
pub(crate) fn select_workspace(
    state: &crate::workspaces::model::Registry,
    selector: &str,
) -> Result<Workspace> {
    let matches: Vec<_> = state
        .workspaces
        .values()
        .filter(|s| s.removal.is_none() && state.selects(s, selector))
        .collect();
    if matches.is_empty() && state.workspaces.contains_key(selector) {
        return Err(Error::new("workspace_removed", "the workspace is removed"));
    }
    if matches.len() != 1 {
        return Err(Error::new(
            "workspace_selection",
            "select one unambiguous workspace",
        ));
    }
    Ok(matches[0].clone())
}

/// The checkout's version 2 recipe for exec and shell, from `file` when given,
/// or an empty one without project configuration.
#[cfg(unix)]
pub(crate) fn command_recipe(
    workspace: &Workspace,
    file: Option<&std::path::Path>,
) -> Result<crate::features::configuration::model::Recipe> {
    let checkout = &workspace.checkout.path;
    let recipe = if crate::features::configuration::location::configured(checkout, file) {
        crate::features::configuration::load_at(checkout, file, &BTreeMap::new())
            .map_err(|error| Error::new("runtime_configuration", error.to_string()))?
            .recipe
            .into_recipe()
    } else {
        serde_json::from_value(json!({"version":2})).expect("empty recipe")
    };
    if recipe.version != 2 {
        return Err(Error::new(
            "configuration_version",
            "ad hoc execution requires project configuration version 2 when hub.yml is present",
        ));
    }
    Ok(recipe)
}

/// Verifies a workspace's checkout against its provider receipt before a command runs.
#[cfg(unix)]
pub(crate) fn verify_checkout(
    workspace: &Workspace,
    operation: &crate::workspaces::model::Operation,
) -> Result<()> {
    let _traced = crate::interface::trace::span("checkout.verify");
    storage::verify(&workspace.checkout)?;
    if let Some(receipt) = &workspace.git_receipt {
        let intent = operation
            .attach()
            .git
            .as_ref()
            .ok_or_else(|| Error::new("git_unreceipted", "provider intent missing"))?;
        crate::checkout::git::inspect(intent, receipt)?;
    }
    if let Some(receipt) = &workspace.gate_receipt {
        // Runtime admission verifies native bindings without repository policy work.
        let intent = operation
            .attach()
            .gate
            .as_ref()
            .ok_or_else(|| Error::new("gate_unreceipted", "provider intent missing"))?;
        crate::checkout::gate::inspect_runtime(intent, receipt)?;
    }
    Ok(())
}

/// Deadline for a recorded ad hoc command: the caller's, or none. Without one
/// the command runs until it exits or is cancelled; the persisted sentinel
/// `NO_DEADLINE_MS` keeps the field's `u64` encoding every build reads.
#[cfg(unix)]
pub(crate) fn recorded_command_timeout(timeout_ms: Option<u64>) -> Result<u64> {
    match timeout_ms {
        None => Ok(NO_DEADLINE_MS),
        Some(0) => Err(Error::new(
            "command_timeout",
            "timeout_ms must be at least 1; omit it for no deadline",
        )),
        Some(timeout_ms) => Ok(timeout_ms),
    }
}

/// The recorded deadline that means "no deadline". Graph inspection reports it
/// as an absent timeout, and deadline comparisons never reach it.
#[cfg(unix)]
pub(crate) const NO_DEADLINE_MS: u64 = u64::MAX;

#[cfg(unix)]
pub(crate) fn unavailable_checkout(mut error: Error) -> Error {
    error
        .context
        .insert("checkout_error".into(), json!(error.code));
    error.code = "workspace_unavailable".into();
    error
}

/// The exact operation and generation, rechecked when the worker takes over.
fn recovery_operation<'a>(
    state: &'a Registry,
    operation: &str,
    generation: &str,
) -> Result<&'a Operation> {
    let op = state
        .operations
        .get(operation)
        .ok_or_else(|| Error::new("operation_missing", "operation ID is not registered"))?;
    let independent_run = state.runs.get(generation).is_some_and(|run| {
        run.consumer.is_some() || state.executions.instances.contains_key(generation)
    });
    if op.generation_id != generation
        || (!independent_run
            && state.workspaces[&op.workspace_id].runtime_id.as_deref() != Some(generation))
    {
        return Err(Error::new(
            "stale_generation",
            "recovery generation differs",
        ));
    }
    Ok(op)
}

impl Engine {
    fn check_recovery_owner(&self, run: &Run) -> Result<()> {
        if run.manager_id == self.manager_id
            && matches!(
                run.state,
                RuntimeState::Starting
                    | RuntimeState::Running
                    | RuntimeState::Degraded
                    | RuntimeState::Stopping
            )
        {
            return Err(Error::new(
                "runtime_active",
                "use stop for this owner's active generation",
            ));
        }
        Ok(())
    }

    pub(crate) fn request_runtime_recovery(
        self: &Arc<Self>,
        operation: &str,
        generation: &str,
        settle: bool,
    ) -> Result<Value> {
        {
            let store = lock(&self.store)?;
            recovery_operation(&store.state, operation, generation)?;
            let run = &store.state.runs[generation];
            #[cfg(unix)]
            if lock(&self.execution_node_workers)?.contains(generation) {
                return Err(Error::new(
                    "runtime_active",
                    "this generation still has a runtime worker; wait for cleanup to settle",
                ));
            }
            let mut pending = lock(&self.runtime_recoveries)?;
            if pending.contains_key(generation)
                || (run.state == RuntimeState::Stopped && run.ports_released)
            {
                drop(pending);
                drop(store);
                return self.operation(operation);
            }
            self.check_recovery_owner(run)?;
            if pending.len() >= 8 {
                return Err(Error::new(
                    "runtime_capacity",
                    "eight runtime recoveries are already pending",
                ));
            }
            let attempt = CleanupAttempt::new("reconciliation", "checking_receipts")?;
            self.pins.pin(Pin::Recovery(generation.into()))?;
            pending.insert(generation.into(), attempt);
            let owner = Arc::clone(self);
            let operation = operation.to_owned();
            let generation = generation.to_owned();
            std::thread::spawn(move || {
                if let Err(error) = owner.recover_runtime(&operation, &generation, settle)
                    && let Err(record_error) =
                        owner.record_runtime_recovery_failure(&generation, &error)
                {
                    eprintln!(
                        "hub manager: {error}; recording runtime recovery failure: {record_error}"
                    );
                }
                // Unpin under the same guard so a successor claims its own hold.
                if let Ok(mut pending) = lock(&owner.runtime_recoveries) {
                    pending.remove(&generation);
                    owner.pins.unpin(&Pin::Recovery(generation));
                }
                owner.run_changes.notify();
            });
        }
        self.operation(operation)
    }

    #[cfg(unix)]
    fn cleanup_progress(&self, generation: &str, stage: &'static str) -> Result<()> {
        if let Some(attempt) = lock(&self.runtime_recoveries)?.get_mut(generation) {
            attempt.progress(stage);
        }
        Ok(())
    }

    fn completed_recovery(&self, generation: &str, mut value: Value) -> Result<Value> {
        if let Some(mut attempt) = lock(&self.runtime_recoveries)?.get(generation).cloned() {
            attempt.progress("finished");
            value["attempt"] = json!(attempt);
        }
        Ok(value)
    }

    fn record_runtime_recovery_failure(&self, generation: &str, error: &Error) -> Result<()> {
        let recovery = self.completed_recovery(
            generation,
            json!({"status":"recovery_failed","error":error,
                "next_action":"Inspect the reported error and the retained receipts. Hub retries cleanup automatically."}),
        )?;
        let mut store = lock(&self.store)?;
        store.update(|state| {
            let target = state.executions.instances.contains_key(generation);
            let run = state
                .runs
                .get_mut(generation)
                .ok_or_else(|| Error::new("runtime_missing", "recovery generation missing"))?;
            let command = run.consumer.is_some() || target;
            if !command
                && state.workspaces[&run.workspace_id].runtime_id.as_deref() != Some(generation)
            {
                return Err(Error::new("stale_generation", "recovery owner changed"));
            }
            if run.state == RuntimeState::Stopped {
                return Ok(());
            }
            if !run.cleanup_errors.contains(&error.code) {
                run.cleanup_errors.push(error.code.clone());
            }
            run.state = RuntimeState::RecoveryRequired;
            save_recovery(
                state
                    .operations
                    .get_mut(&run.operation_id)
                    .expect("runtime operation"),
                recovery,
            );
            if !command {
                state
                    .workspaces
                    .get_mut(&run.workspace_id)
                    .expect("runtime workspace")
                    .state = RuntimeState::RecoveryRequired;
            }
            Ok(())
        })
    }

    #[cfg(unix)]
    pub(crate) fn runtime_checkout(&self, workspace: &Workspace) -> Result<()> {
        let operation = lock(&self.store)?.state.operations[&workspace.operation_id].clone();
        verify_checkout(workspace, &operation)
    }

    #[cfg(unix)]
    pub(crate) fn runtime_workspace(&self, selector: &str) -> Result<Workspace> {
        if let Some(id) = crate::workspaces::model::exact_workspace_id(selector) {
            return self.runtime_workspace_by_id(id);
        }
        select_workspace(&lock(&self.store)?.state, selector)
    }

    /// Revalidate a previously selected identity without interpreting it as a name.
    #[cfg(unix)]
    pub(crate) fn runtime_workspace_by_id(&self, id: &str) -> Result<Workspace> {
        let store = lock(&self.store)?;
        crate::workspaces::closure::admit(&store.state, id)?;
        store
            .state
            .workspaces
            .get(id)
            .filter(|workspace| workspace.removal.is_none())
            .cloned()
            .ok_or_else(|| {
                Error::new(
                    "workspace_removed",
                    "the selected workspace was removed or its saved history was deleted",
                )
            })
    }

    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn pause_runtime_admission(&self) -> Result<()> {
        let pause = lock(&self.runtime_admission_pause)?.clone();
        if let Some(pause) = pause {
            pause.wait();
            pause.wait();
        }
        Ok(())
    }

    pub(crate) fn runtime_view(&self, view: &mut Value, run: Option<&Run>) {
        if let Some(run) = run {
            view["generation_id"] = json!(run.id);
            view["runtime"] = json!(run);
            // Browser URLs only for routes the gateway serves right now.
            if let Some(port) = self.gateway.listening_port() {
                let urls: serde_json::Map<_, _> = run
                    .routes
                    .iter()
                    .filter(|(_, route)| self.gateway.live(&route.host, &run.id))
                    .map(|(service, route)| {
                        (
                            service.clone(),
                            json!(format!("http://{}:{port}/", route.host)),
                        )
                    })
                    .collect();
                if !urls.is_empty() {
                    view["urls"] = Value::Object(urls);
                }
            }
            // A lost owner's generation is being settled by this owner.
            if run.manager_id != self.manager_id && run.state != RuntimeState::Stopped {
                view["state"] = json!("stopping");
            }
        }
    }

    pub(crate) fn runtime_logs(
        &self,
        selector: &str,
        service: &str,
        stream: &str,
    ) -> Result<Value> {
        let store = self.version();
        crate::workspaces::inspection::logs::tail(
            &store.root,
            &store.state,
            &crate::workspaces::inspection::logs::Selection {
                workspace: selector,
                operation: None,
                service: Some(service),
                stream,
            },
            false,
        )
    }
}

/// Retain the last changed diagnosis and its attempt. Live retries have
/// their own in-memory attempt and do not rewrite an unchanged diagnosis.
fn save_recovery(operation: &mut Operation, recovery: Value) {
    let previous = operation
        .failure_context
        .get("recovery")
        .and_then(Value::as_object);
    if let Some((previous, next)) = previous.zip(recovery.as_object())
        && previous
            .iter()
            .all(|(key, value)| key == "attempt" || next.get(key) == Some(value))
        && next
            .keys()
            .all(|key| key == "attempt" || previous.contains_key(key))
    {
        return;
    }
    operation
        .failure_context
        .insert("recovery".into(), recovery);
}
