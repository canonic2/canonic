//! Independently versioned manager controls; none can launch application work.

use crate::workspaces::model::{Error, Phase, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) control_version: u32,
    #[expect(
        clippy::struct_field_names,
        reason = "Frozen control wire field is request_id"
    )]
    pub(crate) request_id: String,
    pub(crate) action: Action,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cursor {
    pub(crate) stamp: String,
    pub(crate) offset: usize,
}

fn page_size() -> usize {
    64
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Identity,
    BlockerPage {
        page: crate::features::pagination::Arguments,
    },
    Blockers {
        cursor: Option<Cursor>,
        #[serde(default = "page_size")]
        limit: usize,
    },
    StopExecution {
        execution: String,
        manager_id: String,
    },
    RecoveryInspect {
        generation: Option<String>,
        cursor: Option<Cursor>,
        #[serde(default = "page_size")]
        limit: usize,
    },
    RecoverGeneration {
        generation: String,
        operation: String,
    },
    Operation {
        operation: String,
    },
    RetireIfEmpty {
        manager_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub(crate) request_id: String,
    pub(crate) manager_id: String,
    pub(crate) action: Action,
    pub(crate) phase: Phase,
    pub(crate) error: Option<Error>,
}

#[cfg(unix)]
mod owner {
    use super::{Action, Cursor, Error, Phase, Record, Request, Result, VERSION, Value, json};
    use crate::execution::graph::{ExecutionPhase, InstancePhase};
    use crate::execution::process;
    use crate::workspaces::engine::{Engine, lock};
    use crate::workspaces::model::{HistoryKind, Registry, RuntimeState, valid_id};
    use crate::workspaces::storage::history;
    use std::sync::Arc;

    impl Engine {
        #[cfg(test)]
        pub(crate) fn control(self: &Arc<Self>, request: &Request) -> Result<Value> {
            self.control_guarded(request, None)
        }

        pub(crate) fn control_guarded(
            self: &Arc<Self>,
            request: &Request,
            caller: Option<&crate::workspaces::closure::caller::Caller>,
        ) -> Result<Value> {
            if request.control_version != VERSION {
                return Err(Error::new("control_version", "unsupported control version"));
            }
            if !valid_id(&request.request_id) {
                return Err(Error::new(
                    "request_id",
                    "control request ID must be 32 lowercase hex digits",
                ));
            }
            match &request.action {
                Action::Identity => self.control_identity(),
                Action::BlockerPage { page } => {
                    let store = lock(&self.store)?;
                    crate::workspaces::pagination::read(
                        &store.root,
                        &store.state,
                        crate::workspaces::pagination::Query {
                            name: "manager_blocker_list",
                            workspace: None,
                            page,
                            filters: &crate::features::task::filter::Filters::default(),
                            removed: false,
                        },
                        Some(&self.manager_id),
                    )
                }
                Action::Blockers { cursor, limit } => {
                    self.control_inventory(false, None, cursor.as_ref(), *limit)
                }
                Action::RecoveryInspect {
                    generation,
                    cursor,
                    limit,
                } => self.control_inventory(true, generation.as_deref(), cursor.as_ref(), *limit),
                Action::Operation { operation } => self.control_operation(operation),
                // The runtime's own exact-incarnation control retires a manager.
                Action::RetireIfEmpty { .. } => Err(Error::new(
                    "control_action",
                    "retirement uses the runtime's retire_if_empty control",
                )),
                _ => self.control_mutation(request, caller),
            }
        }

        pub(crate) fn control_identity(&self) -> Result<Value> {
            use canonic_process_kit::core::State;
            let handover = crate::workspaces::manager::handover::succession::status(self, true)?;
            let store = lock(&self.store)?;
            let lifetime = self.pins.admission().snapshot();
            let remaining = (lifetime.state == State::Idle)
                .then(|| *lock(&self.idle_deadline).ok()?)
                .flatten()
                .map(|deadline| {
                    u64::try_from(
                        deadline
                            .saturating_duration_since(std::time::Instant::now())
                            .as_millis(),
                    )
                    .unwrap_or(u64::MAX)
                });
            let lifecycle = match lifetime.state {
                State::Starting => "starting",
                State::Serving => "serving",
                State::Idle => "idle_grace",
                State::Draining | State::Exiting => "draining",
            };
            let lifecycle_events = lock(&self.diagnostics)?.view();
            Ok(
                json!({"manager_id":self.manager_id,"binary_version":env!("CARGO_PKG_VERSION"),"protocol":crate::workspaces::model::IPC_VERSION,"state_version":crate::workspaces::model::STATE_VERSION,"control_version":VERSION,"control_endpoint":"control.sock","lifecycle":lifecycle,"active_requests":lifetime.work + lifetime.observers,"root_id":store.root_id,"state_capability":self.state_binding.capability(),"sequence":store.state.sequence,"retained_workspaces":store.state.workspaces.len(),"retained_recovery":store.state.runs.live().count(),"idle_remaining_ms":remaining,"lifecycle_events":lifecycle_events,"handover":handover}),
            )
        }

        fn control_inventory(
            &self,
            recovery: bool,
            generation: Option<&str>,
            cursor: Option<&Cursor>,
            limit: usize,
        ) -> Result<Value> {
            if limit == 0 || limit > 128 {
                return Err(Error::new(
                    "control_limit",
                    "page size must be 1 through 128",
                ));
            }
            // The latest committed version; only live and unreleased records
            // are read, whatever history the registry retains.
            let version = self.version();
            let state = &version.state;
            let mut records = Vec::new();
            if !recovery {
                for (_, execution) in state
                    .executions
                    .executions
                    .live()
                    .filter(|(_, execution)| !execution.phase.terminal())
                {
                    records.push(json!({"kind":"execution","id":execution.id,"workspace_id":execution.workspace_id,"manager_id":execution.manager_id,"phase":execution.phase,"detached":execution.detached,"roots":execution.roots}));
                }
                for (_, operation) in state.operations.live().filter(|(_, operation)| {
                    !operation.phase.terminal() && operation.runtime_command.is_none()
                }) {
                    records.push(json!({"kind":"operation","id":operation.id,"workspace_id":operation.workspace_id,"generation_id":operation.generation_id,"phase":operation.phase}));
                }
            }
            let runs: std::collections::BTreeMap<&String, &crate::execution::process::model::Run> =
                match generation {
                    Some(generation) => state.runs.get_key_value(generation).into_iter().collect(),
                    None => state
                        .runs
                        .live()
                        .chain(
                            state
                                .runs
                                .find(crate::workspaces::model::Tag::Unreleased, ""),
                        )
                        .collect(),
                };
            for run in runs.into_values().filter(|run| {
                if generation.is_some() {
                    true
                } else if recovery {
                    run.state == RuntimeState::RecoveryRequired
                        || (run.manager_id != self.manager_id && run.state != RuntimeState::Stopped)
                } else {
                    run.state != RuntimeState::Stopped || !run.ports_released
                }
            }) {
                let guards: Vec<_> = run
                    .services
                    .values()
                    .filter_map(|observation| observation.guard.as_ref())
                    .collect();
                let escaped_count: usize = run
                    .services
                    .values()
                    .filter_map(|observation| observation.report.as_ref())
                    .map(|report| report.escaped_members.len())
                    .sum();
                records.push(json!({"kind":"generation","id":run.id,"workspace_id":run.workspace_id,"manager_id":run.manager_id,"operation_id":run.operation_id,"state":run.state,"failure":run.failure,"cleanup_errors":run.cleanup_errors,"guards":guards,"escaped_count":escaped_count,"ports_released":run.ports_released,
                    "recovery":state.operations.get(&run.operation_id).and_then(|op| op.failure_context.get("recovery"))}));
            }
            if generation.is_some() && records.is_empty() {
                return Err(Error::new(
                    "runtime_missing",
                    "generation is not registered",
                ));
            }
            let lifetime = self.pins.admission().snapshot();
            let requests = lifetime.work + lifetime.observers;
            let draining = matches!(
                lifetime.state,
                canonic_process_kit::core::State::Draining
                    | canonic_process_kit::core::State::Exiting
            );
            let workers = json!({"requests":requests,"recoveries":lock(&self.runtime_recoveries)?.len(),"execution_workers":lock(&self.execution_workers)?.len(),"node_workers":lock(&self.execution_node_workers)?.len(),"foreground_owners":lock(&self.execution_owners)?.len()});
            let stamp = process::digest(&(&self.manager_id, state.sequence, &records, &workers))?;
            if cursor.is_some_and(|cursor| cursor.stamp != stamp || cursor.offset > records.len()) {
                return Err(Error::new(
                    "stale_cursor",
                    "blocker inventory changed; restart pagination",
                ));
            }
            let start = cursor.map_or(0, |cursor| cursor.offset);
            let end = (start + limit).min(records.len());
            Ok(
                json!({"manager_id":self.manager_id,"sequence":state.sequence,"stamp":stamp,"total":records.len(),"items":&records[start..end],"workers":workers,"draining":draining,"continuation":(end<records.len()).then_some(Cursor {stamp:stamp.clone(),offset:end})}),
            )
        }

        pub(crate) fn control_operation(&self, operation: &str) -> Result<Value> {
            let version = self.version();
            if control_is_archived(&version.state, operation) {
                let view = archived_control(&version.state, &version.root, operation)?;
                return self.control_outcome(&view, operation);
            }
            self.control_outcome(&version.state, operation)
        }

        /// A control's outcome as `state` records it.
        fn control_outcome(&self, state: &Registry, operation: &str) -> Result<Value> {
            let record = state.controls.get(operation).ok_or_else(|| {
                Error::new("operation_missing", "control operation is not registered")
            })?;
            let mut phase = record.phase;
            let mut blockers = Value::Null;
            let mut recovery = Value::Null;
            if record.error.is_none() {
                match &record.action {
                    Action::StopExecution { execution, .. } => {
                        let execution = &state.executions.executions[execution];
                        phase = match execution.phase {
                            ExecutionPhase::Cancelled
                            | ExecutionPhase::Succeeded
                            | ExecutionPhase::Failed => Phase::Succeeded,
                            ExecutionPhase::RecoveryRequired => Phase::RecoveryRequired,
                            _ => Phase::EffectPending,
                        };
                        blockers = if phase == Phase::Succeeded {
                            json!([])
                        } else {
                            json!(
                                execution
                                    .service_references
                                    .iter()
                                    .filter(|generation| state.executions.instances[*generation]
                                        .phase
                                        != InstancePhase::Stopped)
                                    .collect::<Vec<_>>()
                            )
                        };
                    }
                    Action::RecoverGeneration { generation, .. } => {
                        let run = &state.runs[generation];
                        phase = if lock(&self.runtime_recoveries)?.contains_key(generation) {
                            Phase::EffectPending
                        } else if run.state == RuntimeState::Stopped && run.ports_released {
                            Phase::Succeeded
                        } else {
                            Phase::RecoveryRequired
                        };
                        blockers = json!(run.cleanup_errors);
                        recovery = state
                            .operations
                            .get(&run.operation_id)
                            .and_then(|op| op.failure_context.get("recovery"))
                            .cloned()
                            .unwrap_or(Value::Null);
                    }
                    Action::RetireIfEmpty { manager_id } if manager_id != &self.manager_id => {
                        phase = Phase::Succeeded;
                    }
                    _ => {}
                }
            }
            Ok(
                json!({"operation_id":record.request_id,"admitting_manager_id":record.manager_id,"phase":phase,"error":record.error,"blockers":blockers,"recovery":recovery,"shutdown":matches!(record.action, Action::RetireIfEmpty { .. }) && phase == Phase::Succeeded,"retained_workspaces":state.workspaces.len()}),
            )
        }

        fn control_mutation(
            self: &Arc<Self>,
            request: &Request,
            caller: Option<&crate::workspaces::closure::caller::Caller>,
        ) -> Result<Value> {
            let mut store = lock(&self.store)?;
            // A finished control moved to history with its execution is
            // retried against its archived record, with the same checks.
            if control_is_archived(&store.state, &request.request_id) {
                let (state, root) = (store.state.clone(), store.root.clone());
                drop(store);
                let view = archived_control(&state, &root, &request.request_id)?;
                let record = &view.controls[&request.request_id];
                retried_control(&view, record, request, caller)?;
                return self.control_outcome(&view, &request.request_id);
            }
            if let Some(record) = store.state.controls.get(&request.request_id) {
                retried_control(&store.state, record, request, caller)?;
                let resume = record.phase == Phase::Accepted
                    && matches!(record.action, Action::RecoverGeneration { .. });
                let id = request.request_id.clone();
                drop(store);
                if resume
                    && let Action::RecoverGeneration {
                        generation,
                        operation,
                    } = &request.action
                {
                    self.request_runtime_recovery(operation, generation, false)?;
                }
                return self.control_operation(&id);
            }
            if store.state.request_known(&request.request_id) {
                return Err(Error::new(
                    "request_conflict",
                    "request ID names an ordinary operation",
                ));
            }
            if let Some(execution) = self.predecessor_stop(&store.state, &request.action) {
                // Reconciliation settles the previous owner's execution.
                // Report its outcome without recording a new stop intent.
                drop(store);
                return self.execution_view(execution);
            }
            if store.state.controls.len() + store.state.operations.len() >= 4096 {
                return Err(Error::new(
                    "runtime_capacity",
                    "retained operation capacity reached",
                ));
            }
            let root = store.root.clone();
            store.update(|state| {
                if let Action::StopExecution { execution, .. } = &request.action {
                    if let Some(caller) = caller {
                        caller.check(state, std::slice::from_ref(execution), &root)?;
                    }
                    crate::workspaces::closure::caller::record_ack(
                        state,
                        &request.request_id,
                        caller,
                    );
                }
                self.apply_control_intent(state, &request.action)?;
                state.controls.insert(
                    request.request_id.clone(),
                    Record {
                        request_id: request.request_id.clone(),
                        manager_id: self.manager_id.clone(),
                        action: request.action.clone(),
                        phase: Phase::Accepted,
                        error: None,
                    },
                );
                Ok(())
            })?;
            drop(store);
            let outcome = match &request.action {
                Action::RecoverGeneration {
                    generation,
                    operation,
                } => self
                    .request_runtime_recovery(operation, generation, false)
                    .map(|_| ()),
                _ => Ok(()),
            };
            let mut store = lock(&self.store)?;
            store.update(|state| {
                let record = state
                    .controls
                    .get_mut(&request.request_id)
                    .expect("admitted control");
                record.phase = if outcome.is_ok() {
                    Phase::Succeeded
                } else {
                    Phase::Failed
                };
                record.error = outcome.err();
                Ok(())
            })?;
            drop(store);
            self.control_operation(&request.request_id)
        }

        fn predecessor_stop<'a>(&self, state: &Registry, action: &'a Action) -> Option<&'a str> {
            let Action::StopExecution {
                execution,
                manager_id,
            } = action
            else {
                return None;
            };
            (manager_id == &self.manager_id
                && state
                    .executions
                    .executions
                    .get(execution)
                    .is_some_and(|saved| {
                        saved.manager_id != self.manager_id && saved.phase.terminal()
                    }))
            .then_some(execution)
        }

        fn apply_control_intent(
            &self,
            state: &mut crate::workspaces::model::Registry,
            action: &Action,
        ) -> Result<()> {
            match action {
                Action::StopExecution {
                    execution,
                    manager_id,
                } => {
                    let execution_record =
                        state.executions.executions.get(execution).ok_or_else(|| {
                            Error::new("execution_missing", "execution is not registered")
                        })?;
                    if manager_id != &self.manager_id || manager_id != &execution_record.manager_id
                    {
                        return Err(Error::new(
                            "stale_manager",
                            "execution belongs to another admitting incarnation; inspect recovery",
                        ));
                    }
                    state.executions.cancel(execution, "user_stop")?;
                }
                Action::RecoverGeneration {
                    generation,
                    operation,
                } => {
                    let run = state.runs.get(generation).ok_or_else(|| {
                        Error::new("runtime_missing", "generation is not registered")
                    })?;
                    if &run.operation_id != operation {
                        return Err(Error::new(
                            "stale_operation",
                            "recovery operation no longer owns this exact generation",
                        ));
                    }
                    if run.manager_id == self.manager_id
                        && !matches!(
                            run.state,
                            RuntimeState::Stopped | RuntimeState::RecoveryRequired
                        )
                    {
                        return Err(Error::new(
                            "runtime_active",
                            "stop an active execution before recovery",
                        ));
                    }
                }
                _ => {
                    return Err(Error::new(
                        "control_action",
                        "not a mutating control action",
                    ));
                }
            }

            Ok(())
        }
    }

    fn control_is_archived(state: &Registry, request: &str) -> bool {
        !state.controls.contains_key(request)
            && state
                .history
                .get(request)
                .is_some_and(|entry| entry.kind == HistoryKind::Control)
    }

    /// Reads the bundle of the finished control without holding the store lock.
    fn archived_control(
        state: &Registry,
        root: &std::path::Path,
        request: &str,
    ) -> Result<Registry> {
        history::with_history_of(state, root, request)?
            .filter(|view| view.controls.contains_key(request))
            .ok_or_else(|| {
                Error::new(
                    "corrupt_history",
                    "a control's retained history is missing; preserve the state folder",
                )
            })
    }

    /// Checks a retried control against its recorded one: the same arguments
    /// and, for a stop, the same self-stop acknowledgement.
    fn retried_control(
        state: &Registry,
        record: &Record,
        request: &Request,
        caller: Option<&crate::workspaces::closure::caller::Caller>,
    ) -> Result<()> {
        if matches!(request.action, Action::StopExecution { .. }) {
            crate::workspaces::closure::caller::acknowledged(state, &request.request_id, caller)?;
        }
        if process::digest(&record.action)? != process::digest(&request.action)? {
            return Err(Error::new(
                "request_conflict",
                "control request ID names different arguments",
            ));
        }
        Ok(())
    }
}
