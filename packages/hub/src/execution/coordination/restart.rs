//! Admission and durable outcomes for restarting a process service in place.

use super::{
    Engine, Error, Phase, Result, Run, RuntimeState, Value, executions::accepted_invocation, lock,
    select_workspace, storage,
};
use crate::execution::graph::{Execution, ExecutionPhase};
use crate::features::configuration::graph::TargetKind;
use crate::workspaces::model::{Operation, Registry, valid_id};

impl Engine {
    pub(crate) fn restart_target(
        &self,
        workspace: &str,
        execution: &str,
        target: &str,
        request: &str,
    ) -> Result<Value> {
        if !valid_id(request) {
            return Err(Error::new(
                "request_id",
                "request ID must be 32 lowercase hex digits",
            ));
        }
        let store = lock(&self.store)?;
        let state = &store.state;
        state.refuse_retained_request(request)?;
        let workspace = select_workspace(state, workspace)?;
        let execution = state
            .executions
            .executions
            .get(execution)
            .filter(|execution| execution.workspace_id == workspace.id)
            .ok_or_else(|| {
                Error::new("execution_missing", "select an execution in this workspace")
            })?;
        let generation = execution
            .service_references
            .iter()
            .find(|id| state.executions.instances[*id].target == target)
            .ok_or_else(|| {
                Error::new(
                    "restart_target",
                    "this execution does not reference the selected service",
                )
            })?;
        if let Some(previous) = state.requested_operation(request) {
            if previous.runtime_command.as_deref() != Some("restart_target")
                || previous.runtime_id.as_ref() != Some(generation)
            {
                return Err(Error::new(
                    "request_conflict",
                    "request ID already belongs to another operation",
                ));
            }
            drop(store);
            return self.operation(request);
        }
        crate::workspaces::closure::admit(state, &workspace.id)?;
        check_target(state, execution, generation, &self.manager_id)?;
        if crate::workspaces::removal::retention::full(state, 0) {
            return Err(Error::new(
                "operation_capacity",
                "retained outcome capacity cannot hold another restart operation",
            ));
        }
        let generation = generation.clone();
        storage::Store::commit_released(store, |state| {
            state.operations.insert(
                request.into(),
                Operation {
                    runtime_id: Some(generation.clone()),
                    runtime_command: Some("restart_target".into()),
                    ..accepted_invocation(request, &workspace.id, &generation, &self.manager_id)
                },
            );
            state.requests.insert(request.into(), request.into());
            state
                .runs
                .get_mut(&generation)
                .expect("admitted target")
                .restart = Some(request.into());
            Ok(())
        })?;
        self.operation(request)
    }
}

fn check_target(
    state: &Registry,
    execution: &Execution,
    generation: &str,
    manager: &str,
) -> Result<()> {
    let run = &state.runs[generation];
    let instance = &state.executions.instances[generation];
    if execution.manager_id != manager
        || execution.references_released
        || !matches!(
            execution.phase,
            ExecutionPhase::Running | ExecutionPhase::Waiting
        )
        || run.manager_id != manager
        || run.stop_requested
        || !matches!(run.state, RuntimeState::Running | RuntimeState::Degraded)
        || !instance.started
        || instance.kind != TargetKind::Service
    {
        return Err(Error::new(
            "restart_target",
            "select a started service in a live execution",
        ));
    }
    if run.restart.is_some() {
        return Err(Error::new(
            "restart_pending",
            "this service already has a pending restart",
        ));
    }
    let plan = &state.node_plans[generation];
    let service = &plan.services[&instance.target];
    if service.borrowed || service.compose.is_some() {
        return Err(Error::new(
            "restart_target",
            "select a process service, or pass --service for a Compose member",
        ));
    }
    if plan.secrets.is_some() {
        return Err(Error::new(
            "restart_target",
            "this service consumed a launch-time secret snapshot; start a new execution to obtain fresh inputs",
        ));
    }
    if !state.executions.service_dependencies_ready(generation) {
        return Err(Error::new(
            "restart_dependencies",
            "the selected service's dependencies must be ready before restarting it",
        ));
    }
    Ok(())
}

/// Commit a restart transition with the generation observation that proves it.
pub(super) fn publish(
    state: &mut Registry,
    observed: &Run,
    run_phase: Option<Phase>,
    restart_phase: Option<Phase>,
) {
    let (phase, detail) = match restart_phase {
        Some(phase) => (
            phase,
            (phase == Phase::Failed).then_some("replacement did not become ready"),
        ),
        None if run_phase.is_some_and(Phase::terminal)
            && matches!(
                observed.state,
                RuntimeState::Stopped | RuntimeState::RecoveryRequired
            ) =>
        {
            let phase = if observed.stop_requested && observed.state == RuntimeState::Stopped {
                Phase::Cancelled
            } else {
                Phase::Failed
            };
            (phase, Some("service stopped before restart completed"))
        }
        None => return,
    };
    let run = state
        .runs
        .get_mut(&observed.id)
        .expect("restart generation");
    let Some(id) = &run.restart else {
        return;
    };
    let operation = state.operations.get_mut(id).expect("restart operation");
    operation.phase = phase;
    if phase == Phase::EffectPending {
        run.hooks.clear();
    } else {
        run.restart = None;
        operation.detail = observed
            .failure
            .clone()
            .or_else(|| detail.map(str::to_owned));
    }
}
