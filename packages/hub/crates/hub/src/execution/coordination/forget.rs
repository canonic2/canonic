//! Explicit release of an exact blocked execution after operator cleanup.

use super::{CleanupAttempt, executions::observe_target};
use crate::execution::{
    graph::{Execution, ExecutionPhase, InstancePhase},
    process::{digest, model::Run},
    routing::ports,
};
use crate::features::configuration::graph::TargetKind;
use crate::workspaces::{
    engine::{Engine, lock},
    manager::processes,
    model::{Error, Phase, Registry, Result, RuntimeState},
    storage::Store,
};
use serde_json::{Value, json};

impl Engine {
    pub(crate) fn forget_execution(&self, id: &str, confirm: Option<&str>) -> Result<Value> {
        let workspace = {
            let version = self.version_with(id)?;
            let execution = version
                .state
                .executions
                .executions
                .get(id)
                .ok_or_else(missing)?;
            execution.workspace_id.clone()
        };
        let admission = self.workspace_lock(&workspace)?;
        let _admission = lock(&admission)?;
        let mut store = lock(&self.store)?;
        let execution = store
            .state
            .executions
            .executions
            .get(id)
            .ok_or_else(missing)?;
        let operation = execution.operation_id.clone();
        let forgotten = || json!({"execution_id":id,"forgotten":true,"operation_id":operation});
        if store.state.operations[&operation]
            .failure_context
            .get("manual_release")
            .is_some_and(|record| record["released"] == true)
        {
            return Ok(forgotten());
        }
        let runs = candidates(&store.state, execution)?;
        let digest = digest(&(id, &runs))?;
        if confirm.is_none() {
            drop(store);
            let leftovers: Vec<_> = runs
                .iter()
                .map(|run| {
                    let containers: Vec<_> = run
                        .services
                        .values()
                        .filter_map(|service| service.report.as_ref()?.compose.as_ref())
                        .flat_map(|receipt| receipt.containers.values().map(|object| &object.id))
                        .collect();
                    json!({"generation":run.id,"processes":processes::live(run),
                    "containers":containers,"cleanup_errors":run.cleanup_errors,
                    "ports":run.ports.keys().collect::<Vec<_>>()})
                })
                .collect();
            return Ok(
                json!({"execution_id":id,"confirmation_required":true,"digest":digest,
                "leftovers":leftovers,"operation_id":operation}),
            );
        }
        if confirm != Some(digest.as_str()) {
            return Err(Error::new(
                "review_changed",
                "Cleanup evidence changed. No override: preview process forget again.",
            ));
        }
        let workers = lock(&self.execution_node_workers)?;
        let mut pending = lock(&self.runtime_recoveries)?;
        for run in &runs {
            let attempt = pending.get(&run.id);
            if attempt.is_some() || workers.contains(&run.id) {
                return Err(cleanup_active(run, attempt));
            }
        }
        let attempt = CleanupAttempt::new("manual_release", "verifying_leftovers")?;
        let evidence = json!({"released":false,"digest":digest,"generations":runs.iter().map(|run|
            json!({"id":run.id,"cleanup_errors":run.cleanup_errors})).collect::<Vec<_>>()});
        store.update(|state| {
            state
                .operations
                .get_mut(&operation)
                .expect("execution operation")
                .failure_context
                .insert("manual_release".into(), evidence);
            Ok(())
        })?;
        pending.extend(runs.iter().map(|run| (run.id.clone(), attempt.clone())));
        drop(pending);
        drop(workers);
        drop(store);

        let released = self.release_forgotten(id, &operation, runs.as_slice());
        {
            let mut pending = lock(&self.runtime_recoveries)?;
            for run in &runs {
                pending.remove(&run.id);
            }
        }
        released?;
        self.run_changes.notify();
        Ok(forgotten())
    }

    fn release_forgotten(&self, id: &str, operation: &str, runs: &[Run]) -> Result<()> {
        for run in runs {
            processes::require_inactive(run)?;
        }
        for run in runs {
            self.cleanup_progress(&run.id, "releasing_receipts")?;
            self.gateway.withdraw(&run.id)?;
            let errors = ports::release_confirmed(&run.ports);
            if !errors.is_empty() {
                return Err(Error::new(
                    "port_lease_mismatch",
                    format!(
                        "could not release exact leases for {} ({}). No override: inspect the retained lease receipts.",
                        run.id,
                        errors.join(", ")
                    ),
                ));
            }
        }
        Store::commit_released(lock(&self.store)?, |state| {
            for old in runs {
                let mut run = state.runs[&old.id].clone();
                if run != *old {
                    return Err(Error::new(
                        "stale_generation",
                        "Cleanup evidence changed. No override: review the current generation.",
                    ));
                }
                run.state = RuntimeState::Stopped;
                run.ports_released = true;
                run.cleanup_errors.clear();
                for status in run.endpoints.values_mut() {
                    *status = "released".into();
                }
                for route in run.routes.values_mut() {
                    route.state = "withdrawn".into();
                }
                observe_target(state, &run)?;
                state.runs.insert(run.id.clone(), run);
                state
                    .operations
                    .get_mut(&old.operation_id)
                    .expect("generation operation")
                    .phase = Phase::Failed;
            }
            let execution = state
                .executions
                .executions
                .get_mut(id)
                .ok_or_else(missing)?;
            execution.references_released = true;
            execution.phase = ExecutionPhase::Failed;
            execution.reason = Some("manual_release".into());
            let operation = state
                .operations
                .get_mut(operation)
                .expect("execution operation");
            operation.phase = Phase::Failed;
            operation
                .failure_context
                .get_mut("manual_release")
                .expect("manual release intent")["released"] = json!(true);
            super::executions::settle_recovered_executions(state, &self.manager_id);
            Ok(())
        })?;
        for run in runs {
            crate::execution::process::temporary::retire(&run.plan_path);
        }
        Ok(())
    }
}

fn missing() -> Error {
    Error::new(
        "execution_missing",
        "Execution is absent. No override: select an exact execution from status.",
    )
}

fn cleanup_active(run: &Run, attempt: Option<&CleanupAttempt>) -> Error {
    let worker = if attempt.is_some() {
        "cleanup attempt"
    } else {
        "runtime worker"
    };
    let mut error = Error::new(
        "runtime_active",
        format!(
            "Generation {} still has an active {worker}. Inspect its operation and retry after the worker finishes.",
            run.id
        ),
    );
    error.context.insert("generation_id".into(), json!(run.id));
    error
        .context
        .insert("operation_id".into(), json!(run.operation_id));
    if let Some(attempt) = attempt {
        error
            .context
            .insert("cleanup_attempt".into(), json!(attempt));
    } else {
        error
            .context
            .insert("cleanup_worker".into(), json!("runtime_worker"));
    }
    error
}

fn candidates(state: &Registry, execution: &Execution) -> Result<Vec<Run>> {
    if execution.phase.finished() && execution.references_released {
        return Err(Error::new(
            "cleanup_settled",
            "This execution's cleanup already finished and its claims have been released.",
        ));
    }
    if execution.phase != ExecutionPhase::RecoveryRequired {
        return Err(Error::new(
            "runtime_active",
            "Only blocked cleanup can be forgotten. No override: stop active executions first.",
        ));
    }
    let selected: std::collections::BTreeSet<_> = execution
        .nodes
        .union(&execution.service_references)
        .collect();
    let mut runs = Vec::new();
    for generation in &selected {
        let instance = &state.executions.instances[*generation];
        if instance.phase == InstancePhase::Stopped {
            continue;
        }
        let owners = state.executions.owners(generation);
        let shared = owners
            .iter()
            .any(|owner| owner != &execution.id && !selected.contains(owner));
        if instance.phase == InstancePhase::RecoveryRequired && !shared {
            runs.push(state.runs[*generation].clone());
        } else if !shared || instance.phase == InstancePhase::RecoveryRequired {
            return Err(Error::new(
                "runtime_active",
                format!(
                    "generation {generation} is active or shares unresolved cleanup. No override: settle its current owners first."
                ),
            ));
        }
    }
    runs.sort_by_key(|run| state.executions.instances[&run.id].kind == TargetKind::Service);
    Ok(runs)
}
