//! Target admission and durable execution transactions around the native guards.

mod commands;
mod conflicts;
mod recreate;
mod schedule;

use super::{Engine, Error, Result, RuntimeState, lock, storage};
use crate::execution::graph::{self, ExecutionPhase, InstancePhase};
use crate::execution::process::model::{Observation, Plan, Run};
use crate::execution::routing::ports;
use crate::execution::{compose, process, secrets};
use crate::features::configuration;
use crate::workspaces::manager::admission::Pin;
use crate::workspaces::model::{Operation, Phase, Registry, Tag, id, valid_id};
use crate::workspaces::project;
use crate::workspaces::removal::retention;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const PLANNING_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub(crate) enum ReplacementEnvironment<'a> {
    Keys,
    Caller,
    Supplied(&'a BTreeMap<String, String>),
}

impl Engine {
    pub(crate) fn recover_execution_record(
        &self,
        execution: &str,
        generation: &str,
    ) -> Result<Value> {
        if execution != generation {
            return Err(Error::new(
                "stale_generation",
                "execution recovery identity differs",
            ));
        }
        let store = lock(&self.store)?;
        let saved = store
            .state
            .executions
            .executions
            .get(execution)
            .ok_or_else(|| Error::new("execution_missing", "execution is not registered"))?;
        if saved.manager_id == self.manager_id && !saved.phase.terminal() {
            return Err(Error::new(
                "runtime_active",
                "stop the active execution before recovery",
            ));
        }
        let pending: Vec<_> = saved
            .nodes
            .union(&saved.service_references)
            .filter(|id| store.state.executions.instances[*id].phase != InstancePhase::Stopped)
            .cloned()
            .collect();
        if !pending.is_empty() {
            let mut steps: Vec<_> = pending
                .iter()
                .map(|id| {
                    let operation = store
                        .state
                        .runs
                        .get(id)
                        .map_or(id.as_str(), |run| run.operation_id.as_str());
                    crate::workspaces::recovery::step(&saved.workspace_id, operation, id)
                })
                .collect();
            let mut coordinator =
                crate::workspaces::recovery::step(&saved.workspace_id, execution, generation);
            coordinator["depends_on"] = json!(pending);
            steps.push(coordinator);
            return Err(crate::workspaces::recovery::generations_pending(
                json!({"step_count":steps.len(),"steps":steps,"truncated":false}),
            ));
        }
        storage::Store::commit_released(store, |state| {
            settle_recovered_executions(state, &self.manager_id);
            Ok(())
        })?;
        self.execution_view(execution)
    }

    pub(crate) fn stop_workspace_executions(&self, selector: &str, request: &str) -> Result<Value> {
        self.stop_workspace_executions_guarded(selector, request, None, None)
    }

    pub(crate) fn stop_workspace_executions_guarded(
        &self,
        selector: &str,
        request: &str,
        caller: Option<&crate::workspaces::closure::caller::Caller>,
        reviewed_stops: Option<&[String]>,
    ) -> Result<Value> {
        if !valid_id(request) {
            return Err(Error::new(
                "request_id",
                "request ID must be 32 lowercase hex digits",
            ));
        }
        let workspace = self.runtime_workspace(selector)?;
        let admission = self.workspace_lock(&workspace.id)?;
        let _admission = lock(&admission)?;
        let store = lock(&self.store)?;
        if let Some(operation) = store.state.operations.get(request) {
            crate::workspaces::closure::caller::acknowledged(&store.state, request, caller)?;
            if operation.workspace_id != workspace.id
                || operation.runtime_command.as_deref() != Some("stop_executions")
            {
                return Err(Error::new(
                    "request_conflict",
                    "request ID names another operation",
                ));
            }
            drop(store);
            return self.operation(request);
        }
        // A settled stop retried by its own request reads from history, with
        // the same acknowledgement check as one still in the registry.
        if store.state.history.get(request).is_some_and(|entry| {
            entry.kind == crate::workspaces::model::HistoryKind::Stop
                && entry.workspace_id == workspace.id
        }) {
            let (state, root) = (store.state.clone(), store.root.clone());
            drop(store);
            let view = storage::history::with_history_of(&state, &root, request)?.unwrap_or(state);
            crate::workspaces::closure::caller::acknowledged(&view, request, caller)?;
            return self.operation(request);
        }
        if store.state.request_known(request) || store.state.controls.contains_key(request) {
            return Err(Error::new(
                "request_conflict",
                "request ID names another operation",
            ));
        }
        let root = store.root.clone();
        let stopping = storage::Store::commit_released(store, |state| {
            let selected = crate::workspaces::removal::running_work(state, &workspace.id);
            crate::workspaces::removal::validate_reviewed_stops(&selected, reviewed_stops)?;
            if let Some(caller) = caller {
                caller.check(state, &selected, &root)?;
            }
            let executions = state.executions.cancel_workspace(&workspace.id)?;
            state.operations.insert(
                request.into(),
                Operation {
                    phase: Phase::EffectPending,
                    runtime_command: Some("stop_executions".into()),
                    ..accepted_invocation(request, &workspace.id, request, &self.manager_id)
                },
            );
            state.requests.insert(request.into(), request.into());
            state.stop_sets.insert(request.into(), executions);
            crate::workspaces::closure::caller::record_ack(state, request, caller);
            settle_stop_operations(state);
            retention::retire_stops(state, &root, &workspace.id);
            Ok(state
                .executions
                .instances
                .live()
                .filter(|(_, instance)| instance.workspace_id == workspace.id)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>())
        })?;
        self.withdraw_admitted_stops(&stopping);
        self.operation(request)
    }

    /// Stop admission ends browser access at once; each generation's driver
    /// withdraws again before releasing leases and records the route states.
    fn withdraw_admitted_stops(&self, generations: &[String]) {
        for generation in generations {
            if let Err(error) = self.gateway.withdraw(generation) {
                eprintln!("hub manager: withdraw routes for {generation}: {error}");
            }
        }
    }

    pub(crate) fn target_inputs(
        &self,
        selector: &str,
        targets: &[String],
        file: Option<&Path>,
    ) -> Result<Value> {
        let workspace = self.runtime_workspace(selector)?;
        self.runtime_checkout(&workspace)?;
        let failed = |error| config_failure(error, &workspace.checkout.path, file, targets, false);
        let config = configuration::load_at(&workspace.checkout.path, file, &BTreeMap::new())
            .map_err(|error| failed(Error::new("runtime_configuration", error.to_string())))?;
        let selected = config
            .recipe
            .graph()
            .and_then(|graph| graph.selection_order(targets, false))
            .map_err(|error| failed(graph_error(&error)))?;
        Ok(json!({"keys":target_environment_keys(&config, selected)}))
    }

    pub(crate) fn execution_view(&self, id: &str) -> Result<Value> {
        // The latest committed version, with the history that retains `id`,
        // read without the store's lock.
        let version = self.version_with(id)?;
        let store = &*version;
        let execution = store
            .state
            .executions
            .executions
            .get(id)
            .ok_or_else(|| Error::new("execution_missing", "execution is not registered"))?;
        let instances: Vec<_> = execution
            .nodes
            .union(&execution.service_references)
            .map(|generation| {
                let missing = || {
                    Error::new(
                        "runtime_missing",
                        format!("generation {generation} is missing from the execution's records"),
                    )
                };
                let instance = store
                    .state
                    .executions
                    .instances
                    .get(generation)
                    .ok_or_else(missing)?;
                let run = store.state.runs.get(generation).ok_or_else(missing)?;
                let mut value =
                    crate::workspaces::inspection::instance_view(&store.state, generation);
                value["reused"] = json!(instance.creator_execution != execution.id);
                value["signal"] = json!(run.services.values().find_map(|observation| {
                    observation.report.as_ref().and_then(|report| report.signal)
                }));
                Ok(value)
            })
            .collect::<Result<_>>()?;
        let operation = store
            .state
            .operations
            .get(&execution.operation_id)
            .ok_or_else(|| {
                Error::new(
                    "operation_missing",
                    "execution's startup operation is missing",
                )
            })?;
        let mut result = json!({"execution":crate::workspaces::inspection::execution_record(execution),"instances":instances,"startup_operation_id":execution.operation_id,"operation":operation,"live":true});
        if let Some(diagnostic) =
            crate::workspaces::inspection::execution_failure(&result, &store.root, &store.state)
        {
            result["failure_diagnostic"] = diagnostic;
        }
        result["invocation"] =
            crate::workspaces::inspection::execution_identity(&store.state, execution);
        result["owner_attached"] = json!(lock(&self.execution_owners)?.contains_key(&execution.id));
        if let Some(close) = store.state.closures.get(&execution.workspace_id) {
            result["closure"] = close.view(&store.state);
        }
        if let Some(command) =
            crate::workspaces::inspection::execution_command(&store.state, execution)
        {
            result["command"] = command;
        }
        // The saved recovery phase also covers work still settling normally.
        // Keep stop waiters pending until cleanup finishes or records a blocker.
        if execution.manager_id != self.manager_id
            && (!execution.phase.terminal()
                || (execution.phase == ExecutionPhase::RecoveryRequired
                    && execution
                        .nodes
                        .union(&execution.service_references)
                        .all(|generation| !store.state.runs[generation].has_cleanup_blocker())))
        {
            result["execution"]["phase"] = json!("stopping");
        }
        Ok(result)
    }

    /// The view of the execution `request` already names, when it is a retry
    /// with the same arguments; a conflict when it names something else.
    /// `digests` are the ones those arguments may have been recorded under.
    fn retried_run(&self, request: &str, digests: &[String]) -> Result<Option<Value>> {
        let store = lock(&self.store)?;
        if let Some(execution) = store.state.executions.executions.get(request) {
            if !digests.contains(&execution.request_digest) {
                return Err(Error::new(
                    "request_conflict",
                    "execution request arguments differ",
                ));
            }
            drop(store);
            return self.execution_view(request).map(Some);
        }
        if store
            .state
            .history
            .get(request)
            .is_some_and(|entry| entry.kind == crate::workspaces::model::HistoryKind::Execution)
        {
            let (state, root) = (store.state.clone(), store.root.clone());
            drop(store);
            return self
                .retained_retry(&state, &root, request, digests)
                .map(Some);
        }
        if store.state.request_known(request) {
            return Err(Error::new(
                "request_conflict",
                "request ID names another operation",
            ));
        }
        Ok(None)
    }

    /// A settled execution retried by its own request: its view from history
    /// when the arguments match, a conflict otherwise.
    fn retained_retry(
        &self,
        state: &Registry,
        root: &Path,
        request: &str,
        digests: &[String],
    ) -> Result<Value> {
        let retained = storage::history::with_history_of(state, root, request)?;
        let same = retained.as_ref().is_some_and(|retained| {
            retained
                .executions
                .executions
                .get(request)
                .is_some_and(|execution| digests.contains(&execution.request_digest))
        });
        if !same {
            return Err(Error::new(
                "request_conflict",
                "execution request arguments differ",
            ));
        }
        self.execution_view(request)
    }

    pub(crate) fn stop_execution(&self, id: &str, reason: &str) -> Result<Value> {
        self.stop_execution_guarded(id, reason, None)
    }

    pub(crate) fn stop_execution_guarded(
        &self,
        id: &str,
        reason: &str,
        caller: Option<&crate::workspaces::closure::caller::Caller>,
    ) -> Result<Value> {
        let store = lock(&self.store)?;
        if let Some(caller) = caller {
            caller.check(&store.state, &[id.to_owned()], &store.root)?;
        }
        storage::Store::commit_released(store, |state| {
            state.executions.cancel(id, reason).map(drop)
        })?;
        self.execution_view(id)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one field of the run request the manager admits"
    )]
    pub(crate) fn run_targets(
        self: &Arc<Self>,
        selector: &str,
        targets: &[String],
        request: &str,
        detach: bool,
        show_private: bool,
        environment: &BTreeMap<String, String>,
        overrides: &BTreeMap<String, String>,
        file: Option<&Path>,
        reviewed_startup: Option<&str>,
    ) -> Result<Value> {
        let deadline = Instant::now() + PLANNING_TIMEOUT;
        if !valid_id(request) {
            return Err(Error::new(
                "request_id",
                "request ID must be 32 lowercase hex digits",
            ));
        }
        let workspace = self.runtime_workspace(selector)?;
        #[cfg(test)]
        self.pause_runtime_admission()?;
        let admission = self.workspace_lock(&workspace.id)?;
        let _admission = lock(&admission)?;
        let workspace = self.runtime_workspace_by_id(&workspace.id)?;
        let mut digest = run_digest(&workspace.id, targets, detach, environment, overrides, file)?;
        if let Some(expected) = reviewed_startup {
            digest = process::digest(&(&digest, expected))?;
        }
        if let Some(retried) = self.retried_run(request, std::slice::from_ref(&digest))? {
            return Ok(retried);
        }
        if !detach && !lock(&self.execution_owners)?.contains_key(request) {
            return Err(Error::new(
                "execution_owner_missing",
                "establish the foreground owner connection before admission",
            ));
        }
        self.runtime_checkout(&workspace)?;
        let failed = |error| config_failure(error, &workspace.checkout.path, file, targets, false);
        let config = configuration::load_at(&workspace.checkout.path, file, overrides)
            .map_err(|error| failed(Error::new("runtime_configuration", error.to_string())))?;
        if let Some(expected) = reviewed_startup {
            let current = match targets {
                [target] if file.is_none() && overrides.is_empty() => {
                    Some(config.target_fingerprint(target)?)
                }
                _ => None,
            };
            if current.as_deref() != Some(expected) {
                return Err(failed(Error::new(
                    "startup_configuration_changed",
                    "The workspace startup configuration changed after review. Review `hub setup` or start the target explicitly.",
                )));
            }
        }
        if config.recipe.version != 2 {
            return Err(failed(Error::new(
                "configuration_version",
                "explicit target execution requires project configuration version 2",
            )));
        }
        let selected = config
            .recipe
            .select(targets, detach)
            .map_err(|error| failed(graph_error(&error)))?;
        loop {
            let TargetResources {
                root,
                root_id,
                before,
            } = self.target_resources(&workspace, &selected)?;
            let planned = TargetPlanner::new(TargetPlanInputs {
                engine: self,
                workspace: &workspace,
                config: &config,
                selected: &selected,
                environment,
                request,
                detach,
                check_only: false,
                show_private,
                deadline,
                root,
                root_id,
                before,
            })?
            .build()?;
            #[cfg(test)]
            self.pause_runtime_commit()?;
            let admitted = self.admit_targets(
                TargetCommitContext {
                    workspace: &workspace,
                    config: &config,
                    selected: &selected,
                    request,
                    digest: &digest,
                    detach,
                    environment,
                    file,
                    deadline,
                },
                planned,
            );
            match admitted {
                // A service this plan was going to reuse finished stopping while
                // it was being planned. Plan again to start a new generation;
                // the planning deadline still bounds the request.
                Err(error) if error.code == "generation_conflict" => {}
                admitted => return admitted,
            }
        }
    }

    /// Freeze the incoming Compose models while the existing execution can still serve.
    /// Retain no candidate resources and start no targets or configured commands.
    pub(crate) fn assess_compose_replacement(
        &self,
        execution: &str,
        environment: ReplacementEnvironment<'_>,
        file: Option<&Path>,
    ) -> Result<Value> {
        let deadline = Instant::now() + PLANNING_TIMEOUT;
        let version = self.version_with(execution)?;
        let old = version
            .state
            .executions
            .executions
            .get(execution)
            .ok_or_else(|| Error::new("execution_missing", "execution is not registered"))?;
        if old.command_kind.is_some() {
            return Err(replacement_selection_error(
                &version.root,
                execution,
                "ad_hoc_execution",
                "Compose replacement preflight requires a configured target execution. This execution is an ad hoc command. To stop it, use an ordinary stop.",
                &[],
            ));
        }
        let workspace = self.runtime_workspace_by_id(&old.workspace_id)?;
        let admission = self.workspace_lock(&workspace.id)?;
        let admission = lock(&admission)?;
        check_preflight_deadline(deadline)?;
        self.runtime_checkout(&workspace)?;
        let targets = old.roots.keys().cloned().collect::<Vec<_>>();
        let failed = |error| config_failure(error, &workspace.checkout.path, file, &targets, false);
        let config = configuration::load_at(&workspace.checkout.path, file, &BTreeMap::new())
            .map_err(|error| failed(Error::new("runtime_configuration", error.to_string())))?;
        let target_graph = config
            .recipe
            .graph()
            .map_err(|error| failed(graph_error(&error)))?;
        let selected = target_graph.select(&targets, true).map_err(|error| {
            missing_replacement_target_error(target_graph, &targets, &version.root, execution)
                .unwrap_or_else(|| failed(graph_error(&error)))
        })?;
        let inherited;
        let environment = match environment {
            ReplacementEnvironment::Keys => {
                return Ok(
                    json!({"keys":target_environment_keys(&config, selected.order.iter().map(String::as_str))}),
                );
            }
            ReplacementEnvironment::Caller => {
                let keys =
                    target_environment_keys(&config, selected.order.iter().map(String::as_str));
                inherited = crate::workspaces::client::inherited(&keys)?;
                &inherited
            }
            ReplacementEnvironment::Supplied(environment) => environment,
        };
        let version = self.version();
        let before = live_service_generations(&version.state, &workspace.id, &selected);
        let prepared = TargetPlanner::new(TargetPlanInputs {
            engine: self,
            workspace: &workspace,
            config: &config,
            selected: &selected,
            environment,
            request: execution,
            detach: true,
            check_only: true,
            show_private: false,
            deadline,
            root: version.root.clone(),
            root_id: version.root_id.clone(),
            before,
        })?
        .build()?;
        check_replacement_engines(&version.state, old, &prepared, &version.root)?;
        drop(admission);
        let mut groups = Vec::new();
        for plan in prepared.plans.values() {
            groups.extend(compose::planned_volume_inventory(plan, deadline, &|| {
                self.stopping.load(std::sync::atomic::Ordering::SeqCst)
            })?);
        }
        check_preflight_deadline(deadline)?;
        if groups.is_empty() {
            return Err(replacement_selection_error(
                &version.root,
                execution,
                "no_compose_targets",
                "The incoming execution has no Compose targets to check. To stop the current execution, use an ordinary stop.",
                &[],
            ));
        }
        let ok = groups
            .iter()
            .flat_map(|group| group["volumes"].as_array().into_iter().flatten())
            .all(|volume| volume["blocker"] == false);
        Ok(json!({"execution":execution,"workspace_id":workspace.id,"ok":ok,"groups":groups}))
    }
    fn admit_targets(
        self: &Arc<Self>,
        context: TargetCommitContext<'_>,
        mut planned: TargetPlans,
    ) -> Result<Value> {
        let TargetCommitContext {
            workspace,
            config,
            selected,
            request,
            digest,
            detach,
            environment,
            file,
            deadline,
        } = context;
        let mut store = lock(&self.store)?;
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst)
            || (!detach && !lock(&self.execution_owners)?.contains_key(request))
        {
            return Err(Error::new(
                "execution_owner_lost",
                "manager is draining or the foreground client disconnected during planning",
            ));
        }
        let operation_id = id()?;
        let configuration_digest = process::digest(&config.recipe)?;
        let root = store.root.clone();
        check_preflight_deadline(deadline)?;
        let retired = store.update(|state| {
            if !detach {
                crate::workspaces::closure::caller::record_hosts(self, state, request)?;
            }
            state
                .executions
                .admit_into(&graph::Admission {
                    id: request,
                    operation_id: &operation_id,
                    workspace: &workspace.id,
                    manager: &self.manager_id,
                    request_digest: digest,
                    detached: detach,
                    selection: selected,
                    fingerprints: &planned.fingerprints,
                    generations: &planned.generations,
                })
                .map_err(|error| conflicts::describe(error, state, &planned, &root, file))?;
            let created: Vec<String> = state
                .executions
                .instances
                .originals()
                .into_iter()
                .flatten()
                .filter(|(_, original)| original.is_none())
                .map(|(generation, _)| generation.clone())
                .collect();
            register_target_nodes(
                state,
                &created,
                &mut planned.plans,
                workspace,
                &self.manager_id,
                &planned.directory,
                environment,
            )?;
            state
                .executions
                .executions
                .get_mut(request)
                .expect("admitted execution")
                .configuration_digest = Some(configuration_digest);
            state
                .workspaces
                .get_mut(&workspace.id)
                .expect("workspace")
                .paths = std::mem::take(&mut planned.paths);
            state.operations.insert(
                operation_id.clone(),
                accepted_invocation(&operation_id, &workspace.id, request, &self.manager_id),
            );
            state.requests.insert(request.into(), operation_id.clone());
            state
                .requests
                .insert(operation_id.clone(), operation_id.clone());
            check_preflight_deadline(deadline)?;
            Ok(retention::retire(state, &root, &workspace.id))
        })?;
        let admitted_plans = || {
            planned
                .generations
                .values()
                .filter_map(|id| store.state.node_plans.get(id).map(Arc::as_ref))
        };
        planned.snapshots.admit(admitted_plans());
        planned.secret_snapshots.admit(admitted_plans());
        let claimed = claim_admission(store, request, planned.leases);
        retention::delete_folders(&retired);
        self.start_execution_worker(&workspace.id)?;
        claimed?;
        self.execution_view(request)
    }

    fn target_resources(
        &self,
        workspace: &crate::workspaces::model::Workspace,
        selected: &configuration::graph::Selection,
    ) -> Result<TargetResources> {
        let store = lock(&self.store)?;
        let current = &store.state.workspaces[&workspace.id];
        if current.state != RuntimeState::Stopped
            || current.data_receipt.is_none()
            || crate::workspaces::removal::pending_cleanup(&store.state, &workspace.id, None)
        {
            return Err(Error::new(
                "workspace_unavailable",
                "registration or cleanup must finish before target execution",
            ));
        }
        if store.state.runs.live().any(|(_, run)| {
            run.workspace_id == workspace.id
                && !store.state.executions.instances.contains_key(&run.id)
        }) {
            return Err(Error::new(
                "legacy_runtime_active",
                "stop and reconcile existing runtime work before target execution",
            ));
        }
        Ok(TargetResources {
            root: store.root.clone(),
            root_id: store.root_id.clone(),
            before: live_service_generations(&store.state, &workspace.id, selected),
        })
    }
}

fn live_service_generations(
    state: &Registry,
    workspace: &str,
    selected: &configuration::graph::Selection,
) -> BTreeMap<String, String> {
    let mut before = BTreeMap::new();
    for (_, instance) in state.executions.instances.live().filter(|(_, instance)| {
        instance.workspace_id == workspace
            && instance.kind == configuration::graph::TargetKind::Service
            && selected.nodes.contains_key(&instance.target)
    }) {
        before
            .entry(instance.target.clone())
            .or_insert_with(|| instance.id.clone());
    }
    before
}

/// Keep scheduling and cancellation serialized after intent publication until
/// every probe has closed or claim failure is durably cancelled.
pub(super) fn claim_admission(
    mut store: std::sync::MutexGuard<'_, storage::Store>,
    request: &str,
    leases: Vec<ports::Selection>,
) -> Result<()> {
    if let Err(error) = leases.into_iter().try_for_each(ports::Selection::claim) {
        store.update(|state| {
            state.executions.cancel(request, "port_claim_failed")?;
            state
                .executions
                .executions
                .get_mut(request)
                .expect("admitted execution")
                .failure = Some(error.code.clone());
            Ok(())
        })?;
        return Err(error);
    }
    Ok(())
}

/// The `--request-id` retry identity. Invocation overrides join it; without
/// them the identity keeps its override-free form.
fn run_digest(
    workspace: &str,
    targets: &[String],
    detach: bool,
    environment: &BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
    file: Option<&std::path::Path>,
) -> Result<String> {
    match (overrides.is_empty(), file) {
        (true, None) => process::digest(&(workspace, targets, detach, environment)),
        (false, None) => process::digest(&(workspace, targets, detach, environment, overrides)),
        (_, Some(file)) => {
            process::digest(&(workspace, targets, detach, environment, overrides, file))
        }
    }
}

/// Managed per-instance/command identities are canonicalized; dependency
/// fingerprints and raw launch definitions retain their exact semantic inputs.
fn fingerprint(plan: &Plan, dependencies: &BTreeMap<String, String>) -> Result<String> {
    let (value, ports, generation) = fingerprint_inputs(plan)?;
    process::digest(&(value, ports, generation, dependencies))
}

/// The same normalized input values drive the fingerprint and conflict diagnostics.
fn fingerprint_inputs(plan: &Plan) -> Result<(Value, Value, Option<&String>)> {
    let service = plan.services.values().next().expect("one planned node");
    let mut value = serde_json::to_value(service)
        .map_err(|_| Error::new("execution_plan", "node fingerprint cannot be encoded"))?;
    if let Some(compose) = &service.compose {
        compose.fingerprint(&mut value["compose"]);
    }
    if let Some(secrets) = &plan.secrets {
        value["process_secrets"] = json!(secrets.fingerprint());
    }
    canonicalize(&mut value, &plan.generation_id);
    let mut ports = serde_json::to_value(&plan.ports)
        .map_err(|_| Error::new("execution_plan", "node fingerprint cannot be encoded"))?;
    without_identities(&mut ports);
    Ok((value, ports, (!service.job).then_some(&plan.generation_id)))
}

/// Folder bindings count by path: a lease or folder read back from storage
/// carries no runtime identity, so identities never distinguish two nodes.
fn without_identities(value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(without_identities),
        Value::Object(values) => {
            if values.contains_key("path") {
                values.remove("identity");
            }
            values.values_mut().for_each(without_identities);
        }
        _ => {}
    }
}

fn canonicalize(value: &mut Value, generation: &str) {
    match value {
        Value::String(text) => *text = text.replace(generation, "<instance>"),
        Value::Array(values) => {
            for value in values {
                canonicalize(value, generation);
            }
        }
        Value::Object(values) => {
            values.remove("HUB_EXECUTION_ID");
            if values.contains_key("path") {
                values.remove("identity");
            }
            for value in values.values_mut() {
                canonicalize(value, generation);
            }
        }
        _ => {}
    }
}

pub(super) fn observe_target(state: &mut Registry, run: &Run) -> Result<()> {
    let instance = observed_target(state, run)?;
    state.executions.instances.insert(run.id.clone(), instance);
    Ok(())
}

/// The instance [`observe_target`] would record, without changing `state`.
pub(super) fn observed_target(state: &Registry, run: &Run) -> Result<graph::Instance> {
    let instance = &state.executions.instances[&run.id];
    let observation = &run.services[&instance.target];
    let phase = match run.state {
        RuntimeState::Stopped if run.ports_released => InstancePhase::Stopped,
        RuntimeState::RecoveryRequired => InstancePhase::RecoveryRequired,
        RuntimeState::Stopping => InstancePhase::Stopping,
        RuntimeState::Degraded => InstancePhase::Degraded,
        _ if observation.phase == "ready" => InstancePhase::Ready,
        _ if observation.phase == "running" => InstancePhase::Running,
        _ if matches!(
            observation.phase.as_str(),
            "starting" | "restarting" | "launching"
        ) =>
        {
            InstancePhase::Starting
        }
        _ => instance.phase,
    };
    let code = observation
        .report
        .as_ref()
        .and_then(|report| report.exit_code);
    state.executions.observed(
        &run.id,
        phase,
        code,
        run.failure.clone(),
        run.cleanup_errors.clone(),
    )
}

pub(super) fn settle_recovered_executions(state: &mut Registry, manager: &str) {
    let resolved: Vec<_> = state
        .executions
        .executions
        .live()
        .map(|(_, execution)| execution)
        .filter(|execution| {
            (execution.phase == ExecutionPhase::RecoveryRequired
                || (execution.manager_id != manager && !execution.phase.terminal()))
                && execution
                    .nodes
                    .iter()
                    .chain(&execution.service_references)
                    .all(|generation| {
                        state.executions.instances[generation].phase == InstancePhase::Stopped
                    })
        })
        .map(|execution| execution.id.clone())
        .collect();
    for id in resolved {
        let execution = state
            .executions
            .executions
            .get_mut(&id)
            .expect("resolved execution");
        execution.references_released = true;
        // Losing the owner interrupts an execution; it is not the target's failure.
        if execution.manager_id != manager {
            execution.reason.get_or_insert_with(|| "interrupted".into());
        }
        execution.phase = if execution.failure.is_some() {
            ExecutionPhase::Failed
        } else if execution.reason.as_deref() == Some("completed") {
            ExecutionPhase::Succeeded
        } else {
            ExecutionPhase::Cancelled
        };
        let operation = state
            .operations
            .get_mut(&execution.operation_id)
            .expect("execution operation");
        if operation.phase.unsettled() {
            operation.phase = match execution.phase {
                ExecutionPhase::Succeeded => Phase::Succeeded,
                ExecutionPhase::Cancelled => Phase::Cancelled,
                _ => Phase::Failed,
            };
            operation.detail.clone_from(&execution.failure);
        }
    }
    state.executions.draining_workspaces.retain(|workspace| {
        state
            .executions
            .instances
            .live()
            .any(|(_, instance)| &instance.workspace_id == workspace)
    });
    settle_stop_operations(state);
}

/// Workspace-wide stops whose operation has not settled.
fn unsettled_stops(state: &Registry) -> impl Iterator<Item = (&String, &Operation)> {
    state
        .operations
        .live()
        .filter(|(id, _)| state.stop_sets.contains_key(*id))
}

fn stop_outcome(phases: impl Iterator<Item = ExecutionPhase>) -> Option<(Phase, Option<String>)> {
    let mut blocked = false;
    let mut pending = false;
    for phase in phases {
        blocked |= phase == ExecutionPhase::RecoveryRequired;
        pending |= !phase.terminal();
    }
    if blocked {
        Some((
            Phase::RecoveryRequired,
            Some("execution_cleanup_unverified".into()),
        ))
    } else {
        (!pending).then_some((Phase::Succeeded, None))
    }
}

/// A retried workspace-wide stop refers only to the set captured at admission.
fn settle_stop_operations(state: &mut Registry) {
    let unsettled: Vec<_> = unsettled_stops(state).map(|(id, _)| id.clone()).collect();
    for operation in unsettled {
        let phases = state.stop_sets[&operation]
            .iter()
            .map(|id| state.executions.executions[id].phase);
        if let Some((phase, detail)) = stop_outcome(phases) {
            let saved = state
                .operations
                .get_mut(&operation)
                .expect("stop operation");
            saved.phase = phase;
            saved.detail = detail;
        }
    }
}

impl Engine {
    pub(crate) fn start_execution_worker(self: &Arc<Self>, workspace: &str) -> Result<()> {
        if self.reserve_execution_worker(workspace)? {
            self.spawn_execution_worker(workspace);
        }
        Ok(())
    }

    fn reserve_execution_worker(&self, workspace: &str) -> Result<bool> {
        let mut workers = lock(&self.execution_workers)?;
        if workers.contains(workspace) {
            return Ok(false);
        }
        self.pins.pin(Pin::Worker(workspace.into()))?;
        workers.insert(workspace.into());
        Ok(true)
    }

    fn release_execution_worker(&self, workspace: &str) -> Result<()> {
        let mut workers = lock(&self.execution_workers)?;
        workers.remove(workspace);
        self.pins.unpin(&Pin::Worker(workspace.into()));
        Ok(())
    }

    /// Drops a finished scheduler's hold on the manager, unless a scheduler
    /// reserved for the workspace since then holds it now.
    fn unpin_finished_worker(&self, workspace: &str) -> Result<()> {
        let workers = lock(&self.execution_workers)?;
        if !workers.contains(workspace) {
            self.pins.unpin(&Pin::Worker(workspace.into()));
        }
        Ok(())
    }

    fn spawn_execution_worker(self: &Arc<Self>, workspace: &str) {
        let owner = Arc::clone(self);
        let workspace = workspace.to_owned();
        std::thread::spawn(move || {
            if let Err(error) = owner.drive_executions(&workspace) {
                owner.scheduler_failed(&workspace, &error);
            }
        });
    }

    fn scheduler_failed(&self, workspace: &str, error: &Error) {
        eprintln!("hub manager: execution scheduler: {error}");
        if let Err(record) = self.fail_execution_scheduler(workspace, error) {
            eprintln!("hub manager: recording scheduler failure: {record}");
            // Unknown current ownership keeps the worker reservation pinned.
            return;
        }
        let _ = self.release_execution_worker(workspace);
    }

    pub(super) fn check_initial_launch(&self, workspace: &str, launch: Result<()>) -> Result<()> {
        launch.inspect_err(|error| self.scheduler_failed(workspace, error))
    }

    pub(super) fn fail_execution_scheduler(&self, workspace: &str, error: &Error) -> Result<()> {
        let mut store = lock(&self.store)?;
        let workers = lock(&self.execution_node_workers)?;
        store.update(|state| {
            let failed: Vec<String> = state
                .executions
                .executions
                .find(crate::workspaces::model::Tag::Workspace, workspace)
                .filter(|(_, execution)| !execution.phase.terminal())
                .map(|(id, _)| id.clone())
                .collect();
            for id in failed {
                let execution = state.executions.executions.get_mut(&id).expect("execution");
                execution.phase = ExecutionPhase::RecoveryRequired;
                execution.reason = Some("scheduler_failed".into());
                execution.failure.get_or_insert_with(|| error.code.clone());
                let operation = state
                    .operations
                    .get_mut(&execution.operation_id)
                    .expect("startup operation");
                if !operation.phase.terminal() {
                    operation.phase = Phase::RecoveryRequired;
                    operation.detail.clone_from(&execution.failure);
                }
            }
            let active: Vec<String> = state
                .executions
                .instances
                .find(crate::workspaces::model::Tag::Workspace, workspace)
                .filter(|(_, instance)| instance.phase != InstancePhase::Stopped)
                .map(|(id, _)| id.clone())
                .collect();
            for id in active {
                let instance = state.executions.instances.get_mut(&id).expect("instance");
                let run = state.runs.get_mut(&id).expect("node run");
                run.stop_requested = true;
                run.failure.get_or_insert_with(|| error.code.clone());
                instance.failure.clone_from(&run.failure);
                if !workers.contains(&id) {
                    instance.phase = InstancePhase::RecoveryRequired;
                    run.state = RuntimeState::RecoveryRequired;
                    state.operations.get_mut(&id).expect("node operation").phase =
                        Phase::RecoveryRequired;
                }
            }
            Ok(())
        })
    }

    /// Each 50 ms pass schedules the live closure against borrowed state and
    /// clones the registry only to commit a change; see [`schedule`].
    fn drive_executions(self: &Arc<Self>, workspace: &str) -> Result<()> {
        let mut live = schedule::LiveIndex::new();
        loop {
            // Read before the pass, so a run published during it wakes the next.
            let seen = self.run_changes.current();
            let Some(pass_guard) = self.succession.enter() else {
                return self.release_execution_worker(workspace);
            };
            let (launches, unstarted, finished) = {
                let mut store = lock(&self.store)?;
                let rebuilt = live.refresh(&store.state, workspace);
                let mut pass = schedule::schedule(&store.state, &live, workspace)?;
                let mut retired = Vec::new();
                let mut pending = None;
                if pass.changed(&store.state) || schedule::retires(&live, rebuilt, &pass) {
                    // The commit recording a finished execution moves settled
                    // work to history; a pass that changes nothing commits nothing.
                    let root = store.root.clone();
                    let (folders, queued) = store.update_pending(|state| {
                        pass.apply(state);
                        Ok(retention::retire(state, &root, workspace))
                    })?;
                    retired = folders;
                    pending = Some(queued);
                }
                let launches = pass
                    .launches
                    .iter()
                    .map(|generation| store.state.node_plans[generation].clone())
                    .collect();
                let finished = self.finished_owners(&store.state, workspace, false)?;
                if !pass.active {
                    // Work admitted from here reserves a new scheduler; this
                    // one keeps holding the manager until its last pass is
                    // durable, without the store held during the flush.
                    lock(&self.execution_workers)?.remove(workspace);
                }
                drop(store);
                // Folders, routes, owners and launches follow the durable
                // pass; other workspaces' commits share its flush meanwhile.
                if !pass.active {
                    // This pass relinquished the workspace reservation. A
                    // successor may already own it, so errors here belong
                    // only to this pass and must not take the failure path
                    // for the current scheduler.
                    let finish = (|| -> Result<()> {
                        if let Some(pending) = pending {
                            pending.wait()?;
                        }
                        self.unpin_finished_worker(workspace)?;
                        retention::delete_folders(&retired);
                        self.withdraw_admitted_stops(&pass.withdrawn);
                        self.close_execution_owners(&finished)
                    })();
                    if let Err(error) = finish {
                        eprintln!("hub manager: finishing execution scheduler: {error}");
                    }
                    return Ok(());
                }
                if let Some(pending) = pending {
                    pending.wait()?;
                }
                retention::delete_folders(&retired);
                self.withdraw_admitted_stops(&pass.withdrawn);
                (launches, pass.unstarted, finished)
            };
            self.close_execution_owners(&finished)?;
            self.clean_unstarted_targets(&unstarted)?;
            self.launch_nodes(launches)?;
            drop(pass_guard);
            let changed = self.run_changes.wait(seen, Duration::from_millis(50));
            crate::interface::trace::count(
                if changed {
                    "scheduler.change_wakes"
                } else {
                    "scheduler.interval_wakes"
                },
                1,
            );
        }
    }

    /// Foreground owners of the workspace's finished executions, found through the
    /// owner table rather than the workspace's retained history. The caller holds
    /// the store lock, which precedes the owner table's lock.
    pub(super) fn finished_owners(
        &self,
        state: &Registry,
        workspace: &str,
        released: bool,
    ) -> Result<Vec<String>> {
        Ok(lock(&self.execution_owners)?
            .keys()
            .filter(|id| {
                state
                    .executions
                    .executions
                    .get(*id)
                    .is_some_and(|execution| {
                        execution.workspace_id == workspace
                            && execution.phase.terminal()
                            && (execution.references_released || !released)
                    })
            })
            .cloned()
            .collect())
    }

    pub(crate) fn launch_nodes(self: &Arc<Self>, launches: Vec<Arc<Plan>>) -> Result<()> {
        for plan in launches {
            let run = lock(&self.store)?.state.runs[&plan.generation_id].clone();
            // Adopted guards already own their exact live gateway entries.
            // Reserving them again would suspend and close retained streams.
            if run.services.values().all(|service| service.guard.is_none()) {
                self.reserve_routes(&run);
            }
            self.pins.pin(Pin::Node(plan.generation_id.clone()))?;
            lock(&self.execution_node_workers)?.insert(plan.generation_id.clone());
            let owner = Arc::clone(self);
            std::thread::spawn(move || {
                let generation = plan.generation_id.clone();
                if let Err(error) = owner.drive_attempt(&generation, &plan)
                    && let Err(record) = owner.runtime_error(&generation, &error)
                {
                    eprintln!("hub manager: target {generation}: {error}; recording: {record}");
                }
                // Unpin under the same guard: a relaunch after the removal
                // pins the generation again rather than reusing this hold.
                if let Ok(mut workers) = lock(&owner.execution_node_workers) {
                    workers.remove(&generation);
                    owner.pins.unpin(&Pin::Node(generation.clone()));
                }
                let needs_recovery = lock(&owner.store).is_ok_and(|store| {
                    store
                        .state
                        .runs
                        .get(&generation)
                        .is_some_and(|run| run.state == RuntimeState::RecoveryRequired)
                });
                if needs_recovery {
                    owner.reconcile_blocked_runtime();
                }
            });
        }

        Ok(())
    }

    fn clean_unstarted_targets(&self, generations: &[String]) -> Result<()> {
        if generations.is_empty() {
            return Ok(());
        }
        let mut runs: Vec<_> = {
            let store = lock(&self.store)?;
            generations
                .iter()
                .map(|generation| store.state.runs[generation].clone())
                .collect()
        };
        // Stop intent is already durable. Release each exact reservation before
        // one aggregate outcome publication; a crash can only require idempotent
        // receipt recovery, never replay a launch. No guard exists for these nodes.
        for run in &mut runs {
            if run.storage.is_some() || run.services.values().any(|service| service.guard.is_some())
            {
                return Err(Error::new(
                    "runtime_active",
                    "unstarted cleanup encountered a guard receipt",
                ));
            }
            let plan = lock(&self.store)?.state.node_plans.get(&run.id).cloned();
            if let Some(plan) = plan {
                compose::cleanup_inputs(&plan, &process::plan::project_of(&run.plan_path)?)?;
            }
            run.cleanup_errors.extend(ports::release(&run.ports));
            run.ports_released = run.cleanup_errors.is_empty();
            run.state = if run.ports_released {
                RuntimeState::Stopped
            } else {
                RuntimeState::RecoveryRequired
            };
        }
        storage::Store::commit_released(lock(&self.store)?, |state| {
            for run in runs {
                let saved = &state.runs[&run.id];
                if saved.manager_id != self.manager_id
                    || !saved.stop_requested
                    || saved.storage.is_some()
                {
                    return Err(Error::new(
                        "stale_generation",
                        "unstarted cleanup ownership changed",
                    ));
                }
                let operation = state
                    .operations
                    .get_mut(&run.operation_id)
                    .expect("node operation");
                operation.phase = if run.ports_released {
                    Phase::Cancelled
                } else {
                    Phase::RecoveryRequired
                };
                operation.detail.clone_from(&run.failure);
                observe_target(state, &run)?;
                state.runs.insert(run.id.clone(), run);
            }
            settle_recovered_executions(state, &self.manager_id);
            Ok(())
        })
    }

    pub(crate) fn close_execution_owners(&self, finished: &[String]) -> Result<()> {
        if finished.is_empty() {
            return Ok(());
        }
        let mut owners = lock(&self.execution_owners)?;
        for execution in finished {
            if let Some(owner) = owners.remove(execution) {
                owner.close();
                self.pins.unpin(&Pin::Owner(execution.clone()));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct NodeRegistration<'a> {
    workspace: &'a crate::workspaces::model::Workspace,
    manager: &'a str,
    directory: &'a std::path::Path,
    environment_digest: &'a str,
    environment_keys: &'a [String],
    inputs_digest: &'a str,
    owns_ports: bool,
}

/// The accepted operation of a target invocation, before any of its nodes runs.
/// Other runtime operations override the fields that differ.
pub(super) fn accepted_invocation(
    id: &str,
    workspace: &str,
    request: &str,
    manager: &str,
) -> Operation {
    Operation {
        id: id.into(),
        workspace_id: workspace.into(),
        generation_id: request.into(),
        manager_id: manager.into(),
        arguments: None,
        phase: Phase::Accepted,
        cancellation_requested: false,
        detail: None,
        message: None,
        failure_context: BTreeMap::new(),
        checkout_hooks: None,
        checkout_agent_setup: None,
        checkout_agent_setup_reason: None,
        runtime_id: None,
        runtime_command: Some("run_targets".into()),
        root_workspace: None,
        cleanup: None,
    }
}

/// Registers the node of each instance `created` admitted; the book in
/// `state` already holds the admitted instances.
fn register_target_nodes(
    state: &mut Registry,
    created: &[String],
    plans: &mut BTreeMap<String, Plan>,
    workspace: &crate::workspaces::model::Workspace,
    manager: &str,
    directory: &std::path::Path,
    environment: &BTreeMap<String, String>,
) -> Result<()> {
    let mut environment_metadata = None;
    let instances = &state.executions.instances;
    for (generation, plan) in plans.iter_mut() {
        for operation in plan
            .services
            .values_mut()
            .filter_map(|service| service.maintenance.as_mut())
        {
            let instance = &instances[generation];
            operation.generation = instance
                .service_references
                .iter()
                .find(|id| instances[*id].target == operation.target)
                .cloned()
                .ok_or_else(|| {
                    Error::new(
                        "compose_target",
                        "container command has no source service reference",
                    )
                })?;
        }
    }
    for generation in created {
        let fingerprint = state.executions.instances[generation].fingerprint.clone();
        let plan = plans
            .remove(generation)
            .ok_or_else(|| Error::new("execution_plan", "new instance plan is missing"))?;
        let (environment_digest, environment_keys) = match &mut environment_metadata {
            Some(metadata) => metadata,
            slot @ None => slot.insert((
                process::digest(environment)?,
                environment.keys().cloned().collect::<Vec<_>>(),
            )),
        };
        register_node(
            state,
            NodeRegistration {
                workspace,
                manager,
                directory,
                environment_digest,
                environment_keys,
                inputs_digest: &fingerprint,
                owns_ports: true,
            },
            plan,
        )?;
    }
    Ok(())
}

fn register_node(state: &mut Registry, context: NodeRegistration<'_>, plan: Plan) -> Result<()> {
    let NodeRegistration {
        workspace,
        manager,
        directory,
        environment_digest,
        environment_keys,
        inputs_digest,
        owns_ports,
    } = context;
    let generation = plan.generation_id.clone();
    let target = plan
        .services
        .keys()
        .next()
        .expect("one node service")
        .clone();
    let ports = if owns_ports {
        plan.ports.clone()
    } else {
        BTreeMap::new()
    };
    let routes = if owns_ports {
        plan.routes()
    } else {
        BTreeMap::new()
    };
    state.operations.insert(
        generation.clone(),
        Operation {
            runtime_id: Some(generation.clone()),
            runtime_command: Some("target".into()),
            ..accepted_invocation(&generation, &workspace.id, &generation, manager)
        },
    );
    state
        .requests
        .insert(generation.clone(), generation.clone());
    state.runs.insert(
        generation.clone(),
        Run {
            id: generation.clone(),
            workspace_id: workspace.id.clone(),
            operation_id: generation.clone(),
            manager_id: manager.into(),
            plan_path: directory
                .join("generations")
                .join(&generation)
                .join("plan.json"),
            plan_digest: process::plan::digest(
                &plan,
                &process::plan::project_of(
                    &directory
                        .join("generations")
                        .join(&generation)
                        .join("plan.json"),
                )?,
            )?,
            inputs_digest: inputs_digest.into(),
            environment_digest: environment_digest.into(),
            environment_keys: environment_keys.to_vec(),
            state: RuntimeState::Starting,
            stop_requested: false,
            restart: None,
            services: BTreeMap::from([(target, Observation::default())]),
            failure: None,
            failure_code: None,
            cleanup_errors: Vec::new(),
            storage: None,
            ports_released: ports.is_empty(),
            ports,
            endpoints: BTreeMap::new(),
            next_generation: None,
            previous_generation: None,
            attempt: None,
            routes,
            consumer: None,
            hooks: BTreeMap::new(),
        },
    );
    state.node_plans.insert(generation, Arc::new(plan));
    Ok(())
}

pub(crate) fn target_environment_keys<'a>(
    config: &configuration::Configuration,
    selected: impl Iterator<Item = &'a str>,
) -> Value {
    let mut keys: BTreeSet<String> = process::plan::BASELINE
        .iter()
        .map(|key| (*key).into())
        .chain(config.recipe.inherit_env.requested())
        .collect();
    for name in selected {
        if let Some(service) = config.recipe.services.get(name) {
            keys.extend(service.inherit_env.requested());
        }
        if let Some(command) = config.recipe.commands.get(name) {
            keys.extend(command.inherit_env.requested());
        }
    }
    json!(keys)
}

struct TargetPlanInputs<'a> {
    engine: &'a Engine,
    workspace: &'a crate::workspaces::model::Workspace,
    config: &'a configuration::Configuration,
    selected: &'a configuration::graph::Selection,
    environment: &'a BTreeMap<String, String>,
    request: &'a str,
    detach: bool,
    check_only: bool,
    show_private: bool,
    deadline: Instant,
    root: std::path::PathBuf,
    root_id: String,
    before: BTreeMap<String, String>,
}
struct TargetPlans {
    snapshots: compose::PendingInputs,
    secret_snapshots: secrets::Pending,
    directory: std::path::PathBuf,
    paths: BTreeMap<String, crate::workspaces::model::Binding>,
    generations: BTreeMap<String, String>,
    plans: BTreeMap<String, Plan>,
    leases: Vec<ports::Selection>,
    fingerprints: BTreeMap<String, String>,
}
fn graph_error(error: &configuration::graph::Error) -> Error {
    Error::new(
        "target_graph",
        format!("{}: {}", error.field, error.message),
    )
}

fn check_replacement_engines(
    state: &Registry,
    old: &graph::Execution,
    prepared: &TargetPlans,
    state_root: &Path,
) -> Result<()> {
    let current_groups = old
        .nodes
        .union(&old.service_references)
        .filter_map(|generation| state.node_plans.get(generation))
        .flat_map(|plan| &plan.services)
        .filter_map(|(target, service)| Some((target, service.compose.as_ref()?)));
    for (target, current) in current_groups {
        let incoming = prepared
            .generations
            .get(target)
            .and_then(|generation| prepared.plans.get(generation))
            .and_then(|plan| plan.services.get(target))
            .and_then(|service| service.compose.as_ref())
            .ok_or_else(|| {
                replacement_selection_error(
                    state_root,
                    &old.id,
                    "missing_compose_target",
                    format!("The incoming execution no longer includes the Compose target {target}. To proceed without preflight, stop this execution, then run the intended targets."),
                    &[target],
                )
            })?;
        compose::same_replacement_engine(current, incoming)?;
    }
    Ok(())
}

fn missing_replacement_target_error(
    target_graph: &configuration::graph::Graph,
    targets: &[String],
    state_root: &Path,
    execution: &str,
) -> Option<Error> {
    let missing: Vec<_> = targets
        .iter()
        .map(String::as_str)
        .filter(|target| !target_graph.contains_target(target))
        .collect();
    if missing.is_empty() {
        return None;
    }
    Some(replacement_selection_error(
        state_root,
        execution,
        "missing_root_targets",
        format!(
            "Compose replacement preflight requires the original execution targets. The incoming configuration is missing {}. To proceed without preflight, stop this execution, then run the intended targets.",
            missing.join(", ")
        ),
        &missing,
    ))
}

fn replacement_selection_error(
    state_root: &Path,
    execution: &str,
    reason: &str,
    message: impl Into<String>,
    missing_targets: &[&str],
) -> Error {
    let mut error = Error::new("compose_selection", message);
    let next = json!({
        "command": project::command(state_root, &format!("process stop --execution {execution}")),
        "tool": "process_stop",
        "arguments": {"project": project::root_of(state_root), "execution": execution}
    });
    error.context.extend([
        ("execution".into(), json!(execution)),
        ("reason".into(), json!(reason)),
        ("next".into(), next),
    ]);
    if !missing_targets.is_empty() {
        error
            .context
            .insert("missing_targets".into(), json!(missing_targets));
    }
    error
}

fn config_failure(
    mut error: Error,
    checkout: &Path,
    file: Option<&Path>,
    targets: &[String],
    plan: bool,
) -> Error {
    use crate::interface::output::shell_quote;
    if let [target] = targets {
        error
            .context
            .entry("target".into())
            .or_insert_with(|| json!(target));
    }
    if error.code == "compose_project_changed" {
        return error;
    }
    let project = checkout.display().to_string();
    let mut command = format!("hub --project {}", shell_quote(&project));
    let mut arguments = json!({"project": project});
    let tool = if error.code.starts_with("compose_engine") || error.code == "compose_unavailable" {
        command.push_str(" doctor");
        "doctor"
    } else {
        if let Some(file) = file {
            write!(
                command,
                " --config {}",
                shell_quote(&file.display().to_string())
            )
            .expect("writing to a string");
            arguments["config"] = json!(file);
        }
        if error.code == "secret_grant_approval"
            && let Some(grant) = error.context.get("grant").and_then(Value::as_str)
        {
            error.context.insert("next".into(), json!({"command":format!("{command} secret approve {} --dry-run", shell_quote(grant))}));
            return error;
        }
        if plan || error.code == "target_graph" {
            command.push_str(" config plan");
            if error.code != "target_graph" {
                for target in targets {
                    command.push(' ');
                    command.push_str(&shell_quote(target));
                }
                arguments["targets"] = json!(targets);
            }
            "config_plan"
        } else {
            command.push_str(" config check");
            "config_check"
        }
    };
    error
        .context
        .entry("next".into())
        .or_insert_with(|| json!({"command":command,"tool":tool,"arguments":arguments}));
    error
}

struct TargetPlanner<'a> {
    hooks_approved: bool,
    snapshots: compose::PendingInputs,
    secret_snapshots: secrets::Pending,
    secret_resolver: secrets::Resolver<'a>,
    protected_environment: Option<BTreeMap<String, String>>,
    inputs: TargetPlanInputs<'a>,
    directory: std::path::PathBuf,
    paths: BTreeMap<String, crate::workspaces::model::Binding>,
    generations: BTreeMap<String, String>,
    plans: BTreeMap<String, Plan>,
    leases: Vec<ports::Selection>,
    fingerprints: BTreeMap<String, String>,
    ports: BTreeMap<String, process::model::PortLease>,
    fixed_ports: BTreeSet<u16>,
}
impl<'a> TargetPlanner<'a> {
    fn new(inputs: TargetPlanInputs<'a>) -> Result<Self> {
        let workspace = inputs.workspace;
        let directory = inputs.root.join("workspaces").join(&workspace.data_id);
        if !storage::matches_identity(&directory, workspace.data_receipt.as_ref())? {
            return Err(Error::new(
                "path_replaced",
                "private workspace data was replaced",
            ));
        }
        let paths = process::plan::owned_paths(&directory)?;
        if !workspace.paths.is_empty()
            && !crate::workspaces::model::Binding::same_map(&workspace.paths, &paths)
        {
            return Err(Error::new("path_replaced", "managed paths were replaced"));
        }
        let fixed_ports = inputs
            .selected
            .nodes
            .keys()
            .filter_map(|name| inputs.config.recipe.services.get(name))
            .flat_map(|service| service.ports.values().filter_map(|port| port.fixed))
            .collect();
        let environment =
            configuration::secrets::environment(&inputs.config.recipe, &inputs.selected.order)
                .map_err(|message| Error::new("secret_environment", message))?;
        let approved_revision =
            secrets::preflight(inputs.config, environment, &workspace.checkout.path)?;
        if approved_revision.is_some() {
            for target in inputs.selected.nodes.keys() {
                let Some(service) = inputs.config.recipe.services.get(target) else {
                    continue;
                };
                let field = if service.env_file.is_some() {
                    "env_file"
                } else if service.compose_env_file.is_some() {
                    "compose_env_file"
                } else {
                    continue;
                };
                return Err(Error::new(
                    "secret_protected",
                    format!(
                        "services/{target}/{field}: a protected launch requires a reviewed environment. Use declared secret inputs and committed Hub env settings."
                    ),
                ));
            }
        }
        let protected_environment = approved_revision
            .is_some()
            .then(secrets::protected_environment)
            .transpose()?;
        let secret_resolver = secrets::Resolver::new(
            (
                crate::workspaces::project::root_of(&inputs.root),
                &workspace.project_id,
            ),
            &workspace.checkout.path,
            environment,
            approved_revision,
            &inputs.config.recipe.secret_grants,
        );
        let hooks = &inputs.config.recipe.hooks;
        let project = crate::workspaces::project::root_of(&inputs.root);
        let hooks_approved = hooks.allow_commands
            || (project != workspace.checkout.path
                && hooks
                    .target_events()
                    .any(|(_, actions)| !actions.is_empty())
                && configuration::load(project, &BTreeMap::new())
                    .is_ok_and(|config| config.recipe.hooks.allow_commands));
        Ok(Self {
            hooks_approved,
            snapshots: compose::PendingInputs::default(),
            secret_snapshots: secrets::Pending::default(),
            secret_resolver,
            protected_environment,
            inputs,
            directory,
            paths,
            fixed_ports,
            generations: BTreeMap::new(),
            plans: BTreeMap::new(),
            leases: Vec::new(),
            fingerprints: BTreeMap::new(),
            ports: BTreeMap::new(),
        })
    }
    fn build(mut self) -> Result<TargetPlans> {
        for name in self.inputs.selected.order.clone() {
            self.freeze(&name).map_err(|error| {
                let file = self
                    .inputs
                    .config
                    .location
                    .as_ref()
                    .filter(|location| location.explicit)
                    .map(|location| location.base.as_path());
                config_failure(
                    error,
                    &self.inputs.workspace.checkout.path,
                    file,
                    std::slice::from_ref(&name),
                    true,
                )
            })?;
        }
        Ok(TargetPlans {
            snapshots: self.snapshots,
            secret_snapshots: self.secret_snapshots,
            directory: self.directory,
            paths: self.paths,
            generations: self.generations,
            plans: self.plans,
            leases: self.leases,
            fingerprints: self.fingerprints,
        })
    }
    #[expect(
        clippy::too_many_lines,
        reason = "One node freezes its port, provider, sandbox and resource receipts under the same planning owner"
    )]
    fn freeze(&mut self, name: &String) -> Result<()> {
        let Self {
            hooks_approved,
            inputs,
            directory,
            generations,
            plans,
            leases,
            fingerprints,
            ports,
            fixed_ports,
            snapshots,
            secret_resolver,
            secret_snapshots,
            protected_environment,
            ..
        } = self;
        let inputs = &*inputs;
        let deadline = inputs.deadline;
        let cancelled = || check_planning_owner(inputs, deadline).is_err();
        check_planning_owner(inputs, deadline)?;
        let TargetPlanInputs {
            engine,
            workspace,
            config,
            selected,
            environment,
            request,
            root_id,
            before,
            ..
        } = inputs;
        let existing = before.get(name);
        let generation = existing.map_or_else(id, |generation| Ok(generation.clone()))?;
        let mut existing_ports = BTreeMap::new();
        let owned = if let Some(generation) = existing {
            existing_ports = lock(&engine.store)?.state.runs[generation].ports.clone();
            existing_ports
                .iter()
                .filter(|(port, _)| {
                    config
                        .recipe
                        .services
                        .get(name)
                        .is_some_and(|service| service.ports.contains_key(*port))
                })
                .map(|(port, lease)| (port.clone(), lease.clone()))
                .collect()
        } else {
            let selection = ports::Selection::allocate_node(
                &config.recipe,
                name,
                root_id,
                &workspace.id,
                &generation,
                fixed_ports,
            )?;
            let owned = selection.leases.clone();
            leases.push(selection);
            owned
        };
        let borrowed = dependency_ports(&selected.visible_ports[name], &owned, ports)?;
        let resolved_port_env = resolved_port_environment(selected, name, ports);
        let mut admitted = None;
        let guarded = config.recipe.services.get(name).map_or_else(
            || {
                config
                    .recipe
                    .sandbox_for(config.recipe.commands[name].sandbox.as_ref())
                    .is_some()
            },
            |service| {
                service.kind != configuration::model::Kind::Compose
                    && config
                        .recipe
                        .sandbox_for(service.sandbox.as_ref())
                        .is_some()
            },
        );
        let mut plan = process::plan::build_node(
            process::plan::Context {
                root_id: root_id.clone(),
                project_id: workspace.project_id.clone(),
                workspace_id: workspace.id.clone(),
                generation_id: generation.clone(),
                checkout: workspace.checkout.clone(),
                git_entries: super::sandbox_git_entries(workspace.gate_receipt.as_ref(), guarded)?,
                data: directory.clone(),
            },
            &config.recipe,
            protected_environment.as_ref().unwrap_or(environment),
            owned,
            &process::plan::NodeBindings {
                hooks_approved: *hooks_approved,
                inspection_docker: None,
                resolved_port_env,
                target: name,
                execution: config
                    .recipe
                    .commands
                    .contains_key(name)
                    .then_some(*request),
                borrowed,
                borrowed_env: selected
                    .borrowed_env(&config.recipe, name)
                    .map_err(|error| {
                        Error::new(
                            "dependency_endpoint",
                            format!("{}: {}", error.field, error.message),
                        )
                    })?,
            },
        )?;
        let resolved = compose::resolve_generation(
            &mut plan,
            &cancelled,
            inputs.show_private,
            |declarations| {
                if let Some(port) = declarations.keys().find(|port| {
                    ports.contains_key(*port)
                        || config
                            .recipe
                            .services
                            .values()
                            .any(|service| service.ports.contains_key(*port))
                }) {
                    return Err(Error::new(
                        "compose_ports",
                        format!(
                            "automatic port {port} conflicts with another port. To allow this: set a distinct ports.NAME.container_port mapping"
                        ),
                    ));
                }
                if existing.is_some() {
                    return declarations.iter().map(|(name, declaration)| {
                    existing_ports.get(name).filter(|lease| declaration.fixed.is_none_or(|port| lease.port == port))
                        .cloned().map(|lease| (name.clone(), lease)).ok_or_else(|| {
                        Error::new("compose_ports", format!("active generation lacks the automatic lease {name}. No override: stop the active execution before replacing it."))
                    })
                }).collect();
                }
                if let Some((name, port)) = declarations.iter().find_map(|(name, declaration)| {
                    declaration
                        .fixed
                        .filter(|port| fixed_ports.contains(port))
                        .map(|port| (name, port))
                }) {
                    return Err(Error::new(
                        "compose_ports",
                        format!(
                            "{name}: replica range overlaps configured fixed port {port}. To allow this: choose another ports.NAME.fixed range."
                        ),
                    ));
                }
                let selection = ports::Selection::allocate_publications(
                name, declarations, root_id, &workspace.id, &generation, fixed_ports,
            ).map_err(|mut error| {
                if declarations.values().any(|port| port.fixed.is_some()) {
                    error.message.push_str(". To allow this: choose a free contiguous range with ports.NAME.fixed or retry for a different dynamic range.");
                }
                error
            })?;
                let owned = selection.leases.clone();
                leases.push(selection);
                Ok(owned)
            },
        );
        snapshots.track(&plan);
        resolved?;
        ports.extend(plan.ports.clone());
        if !inputs.check_only
            && let Some(declaration) = config.recipe.secrets.get(name)
            && declaration.has_inputs()
        {
            secrets::check_destinations(&plan.services[name], name, declaration)?;
            if existing.is_none() {
                secrets::check_checkout_files(&workspace.checkout, declaration)?;
            }
            let prepared = secret_resolver.resolve(
                name,
                declaration,
                &|| check_planning_owner(inputs, deadline),
                deadline,
            )?;
            secrets::check_environment_size(&plan.services[name], &prepared.values)?;
            plan.secrets = Some(secret_snapshots.stage(
                crate::workspaces::project::root_of(&inputs.root),
                &workspace.checkout.path,
                prepared,
            )?);
        }
        if plan
            .services
            .values()
            .any(|service| service.compose.is_some())
        {
            let store = lock(&engine.store)?;
            let archived =
                storage::history::generation_history(&store.state, &store.root, &workspace.id)?;
            compose::retain_volumes(
                &mut plan,
                store
                    .state
                    .runs
                    .find(Tag::Workspace, &workspace.id)
                    .map(|(_, run)| run)
                    .chain(archived.iter().flat_map(|bundle| bundle.runs.values())),
                &workspace.released_volumes,
            )?;
            if !inputs.check_only {
                admitted = existing.and_then(|id| store.state.node_plans.get(id).cloned());
            }
            drop(store);
            if let Some(admitted) = &admitted {
                compose::keep_admitted_results(&mut plan, admitted);
            }
            if existing.is_none() && !inputs.check_only {
                let checked = compose::check_planned_volumes(&plan, deadline, &cancelled);
                check_planning_owner(inputs, deadline)?;
                checked?;
            }
        }
        let dependencies: BTreeMap<_, _> = selected.nodes[name]
            .depends_on
            .keys()
            .map(|dependency| (dependency.clone(), fingerprints[dependency].clone()))
            .collect();
        let fingerprint = match &admitted {
            Some(admitted) => {
                let group = directory.join("generations").join(&generation).join(name);
                recreate::reuse_fingerprint(admitted, &plan, &group, &dependencies)?
            }
            None => fingerprint(&plan, &dependencies)?,
        };
        fingerprints.insert(name.clone(), fingerprint);
        generations.insert(name.clone(), generation.clone());
        plans.insert(generation, plan);
        Ok(())
    }
}

struct TargetResources {
    root: std::path::PathBuf,
    root_id: String,
    before: BTreeMap<String, String>,
}

#[derive(Clone, Copy)]
struct TargetCommitContext<'a> {
    workspace: &'a crate::workspaces::model::Workspace,
    config: &'a configuration::Configuration,
    selected: &'a configuration::graph::Selection,
    request: &'a str,
    digest: &'a str,
    detach: bool,
    environment: &'a BTreeMap<String, String>,
    file: Option<&'a Path>,
    deadline: Instant,
}

fn check_preflight_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(Error::new(
            "execution_preflight_timeout",
            "selected closure preflight exceeded thirty seconds; no execution was admitted",
        ));
    }
    Ok(())
}

fn check_planning_owner(inputs: &TargetPlanInputs<'_>, deadline: Instant) -> Result<()> {
    check_preflight_deadline(deadline)?;
    if inputs
        .engine
        .stopping
        .load(std::sync::atomic::Ordering::SeqCst)
        || (!inputs.detach && !lock(&inputs.engine.execution_owners)?.contains_key(inputs.request))
    {
        return Err(Error::new(
            "execution_owner_lost",
            "foreground owner disconnected during preflight",
        ));
    }

    Ok(())
}

pub(crate) fn resolved_port_environment(
    selection: &configuration::graph::Selection,
    target: &str,
    ports: &BTreeMap<String, process::model::PortLease>,
) -> BTreeMap<String, String> {
    let ready: BTreeSet<_> = selection.ready_dependencies(target).collect();
    ports
        .iter()
        .filter(|(key, lease)| {
            ready.contains(lease.service.as_str())
                && !selection.visible_ports[target].contains(*key)
        })
        .map(|(key, lease)| (key.clone(), lease.port.to_string()))
        .collect()
}

fn dependency_ports(
    visible: &BTreeSet<String>,
    owned: &BTreeMap<String, process::model::PortLease>,
    ports: &BTreeMap<String, process::model::PortLease>,
) -> Result<BTreeMap<String, process::model::PortLease>> {
    visible
        .iter()
        .filter(|port| !owned.contains_key(*port))
        .map(|name| {
            ports
                .get(name)
                .cloned()
                .map(|port| (name.clone(), port))
                .ok_or_else(|| {
                    Error::new(
                        "dependency_endpoint",
                        "selected dependency port is not bound",
                    )
                })
        })
        .collect::<Result<BTreeMap<_, _>>>()
}
