//! Offline observations of validated committed records, without a lifecycle owner.

pub(crate) mod diagnostics;
pub(crate) mod doctor;
pub(crate) mod logs;
pub(crate) mod status;

use super::{
    Action, Error, Result,
    model::{Operation, Phase, Registry, RuntimeState, Workspace},
    storage::Store,
};
use crate::integrations::agent_config::publication::checkout::{
    self as agent_setup, Outcome, Reason, SourceScope,
};
use serde_json::{Value, json};
use std::path::Path;

pub(crate) fn execution_record(execution: &crate::execution::graph::Execution) -> Value {
    let mut value = json!(execution);
    value
        .as_object_mut()
        .expect("execution object")
        .remove("request_digest");
    value
        .as_object_mut()
        .expect("execution object")
        .remove("configuration_digest");
    value
        .as_object_mut()
        .expect("execution object")
        .remove("finished");
    value
}

#[cfg(unix)]
pub(crate) fn execution_failure(result: &Value, root: &Path, state: &Registry) -> Option<Value> {
    let execution = &result["execution"];
    let phase = execution["phase"].as_str()?;
    if !matches!(phase, "failed" | "recovery_required") {
        return None;
    }
    let summary = execution["failure"].as_str();
    let failures = result["instances"].as_array()?.iter().filter(|instance| {
        instance["failure"].is_string()
            || (phase == "recovery_required" && instance["phase"] == "recovery_required")
    });
    let instance = failures
        .clone()
        .find(|instance| instance["failure"].as_str() == summary)
        .or_else(|| failures.into_iter().next());
    let operation = instance
        .and_then(|node| node["operation_id"].as_str())
        .or_else(|| result["startup_operation_id"].as_str())?;
    let project = super::project::root_of(root).display().to_string();
    let prefix = format!(
        "hub --project {}",
        crate::interface::output::shell_quote(&project)
    );
    let action = if let Some(node) = instance.filter(|node| {
        phase == "failed"
            && (node["borrowed"] == true
                || node["exit_code"].as_i64().is_some_and(|code| code != 0))
    }) {
        let workspace = node["workspace_id"].as_str()?;
        json!({"command":format!("{prefix} process logs --workspace {workspace} --operation {operation} --stream stderr"),
            "tool":"process_logs","arguments":{"project":project,"workspace":workspace,"operation":operation,"stream":"stderr"}})
    } else {
        json!({"command":format!("{prefix} operation show {operation}"),
            "tool":"operation_show","arguments":{"project":project,"id":operation}})
    };
    let observed = instance
        .and_then(|node| node["failure"].as_str())
        .or(summary)
        .unwrap_or("cleanup requires recovery");
    let mut diagnostic = json!({"target":instance.and_then(|node| node["target"].as_str()),
        "observed":observed,"operation_id":operation,"next":action});
    if let Some(message) = state
        .operations
        .get(operation)
        .and_then(|op| op.message.as_ref())
    {
        diagnostic["message"] = json!(message);
    }
    Some(diagnostic)
}

/// Verify plugin receipt identity without exposing literal command arguments.
pub(crate) fn execution_identity(
    state: &Registry,
    execution: &crate::execution::graph::Execution,
) -> Value {
    let command = execution
        .roots
        .get("command")
        .and_then(|generation| state.node_plans.get(generation))
        .and_then(|plan| plan.services.get("command"));
    let argv_digest = command.and_then(|node| {
        if let Some(maintenance) = &node.maintenance {
            return member_argv_digest(&maintenance.steps);
        }
        let command = &node.command;
        let mut argv = vec![command.program().to_string_lossy().into_owned()];
        argv.extend(command.arguments.clone());
        crate::execution::process::digest(&argv).ok()
    });
    let kinds: std::collections::BTreeMap<_, _> = execution
        .roots
        .iter()
        .filter_map(|(target, generation)| {
            state
                .executions
                .instances
                .get(generation)
                .map(|node| (target.clone(), node.kind))
        })
        .collect();
    json!({"argv_digest":argv_digest,"operation_digest":command.and_then(|node| node.maintenance.as_ref()).and_then(operation_digest),"root_kinds":kinds})
}

/// Identifies a container operation without the settings a recreation applies,
/// which can hold private values.
fn operation_digest(operation: &crate::execution::compose::Maintenance) -> Option<String> {
    crate::execution::process::digest(&crate::execution::compose::Maintenance {
        recreation: None,
        ..operation.clone()
    })
    .ok()
}

fn member_argv_digest(steps: &[crate::execution::compose::MemberStep]) -> Option<String> {
    match steps {
        [
            crate::execution::compose::MemberStep::Exec(argv)
            | crate::execution::compose::MemberStep::ExecAuto(argv),
        ] => crate::execution::process::digest(argv).ok(),
        _ => None,
    }
}

/// The state an offline view shows for a saved generation that is not
/// stopped: `cleanup_blocked` when cleanup recorded a blocker other than
/// processes still exiting, such as an unresolved port lease, which gone
/// processes do not settle; `stopped` once its recorded processes and Compose
/// objects are verifiably gone; `cleanup_blocked` when reconciliation left it
/// blocked; otherwise `stopping` until the next owner settles it.
pub(crate) fn offline_run_state(run: &crate::execution::process::model::Run) -> &'static str {
    let blocked = run.state == RuntimeState::RecoveryRequired;
    if run.state == RuntimeState::Stopped {
        "stopped"
    } else if blocked && run.has_cleanup_blocker() {
        "cleanup_blocked"
    } else if run.resources_gone() {
        "stopped"
    } else if blocked {
        "cleanup_blocked"
    } else {
        "stopping"
    }
}

/// What an offline view still shows as unfinished across generations:
/// `cleanup_blocked` before `stopping`, or `None` when all are stopped.
pub(crate) fn offline_pending<'a>(
    runs: impl IntoIterator<Item = &'a crate::execution::process::model::Run>,
) -> Option<&'static str> {
    let mut pending = None;
    for run in runs {
        match offline_run_state(run) {
            "cleanup_blocked" => return Some("cleanup_blocked"),
            "stopping" => pending = Some("stopping"),
            _ => {}
        }
    }
    pending
}

/// An unfinished execution, as the next owner will settle it: `cancelled`
/// with reason `interrupted` when every generation it holds is gone.
fn offline_execution(state: &Registry, execution: &crate::execution::graph::Execution) -> Value {
    let mut value = execution_record(execution);
    if !execution.phase.terminal()
        || execution.phase == crate::execution::graph::ExecutionPhase::RecoveryRequired
    {
        let pending = offline_pending(
            execution
                .nodes
                .iter()
                .chain(&execution.service_references)
                .filter_map(|generation| state.runs.get(generation)),
        );
        value["saved_phase"] = json!(execution.phase);
        value["phase"] = if let Some(pending) = pending {
            json!(pending)
        } else {
            value["reason"] = json!(execution.reason.as_deref().unwrap_or("interrupted"));
            json!(if execution.failure.is_some() {
                "failed"
            } else {
                "cancelled"
            })
        };
        value["reconciliation"] = json!("pending");
    }
    value
}

pub(crate) fn execution_command(
    state: &Registry,
    execution: &crate::execution::graph::Execution,
) -> Option<Value> {
    let kind = execution.command_kind.as_ref()?;
    let generation = &execution.roots["command"];
    let run = &state.runs[generation];
    let report = run.services["command"].report.as_ref();
    let failure = match run.failure_code() {
        Some(crate::execution::process::model::FailureCode::JobTimeout) => Some("timeout"),
        None => run.failure.as_deref(),
    };
    let mut view = json!({"id":generation,"execution_id":execution.id,"operation_id":generation,"kind":kind,"binding":execution.binding,"state":run.state,"phase":run.services["command"].phase,"exit_code":report.and_then(|report| report.exit_code),"signal":report.and_then(|report| report.signal),"failure":failure,"failure_code":run.failure_code(),"cleanup_errors":run.cleanup_errors,"timeout_ms":execution.timeout_ms});
    if report.is_some_and(|report| {
        report
            .issues
            .iter()
            .any(|issue| issue == crate::execution::compose::DIRECT_EXEC_FALLBACK)
    }) {
        view["direct_exec_fallback"] = json!(true);
    }
    Some(view)
}

pub(crate) fn instance_view(state: &Registry, generation: &str) -> Value {
    let book = &state.executions;
    let Some(instance) = book.instances.get(generation) else {
        return json!({"id":generation,"phase":"missing","failure":"runtime_missing"});
    };
    let waiting: Vec<_> = instance.dependencies.iter().filter_map(|(generation, condition)| {
        if instance.phase != crate::execution::graph::InstancePhase::Preparing { return None; }
        let Some(dependency) = book.instances.get(generation) else {
            return Some(json!({"generation_id":generation,"condition":condition,"phase":"missing","failure":"runtime_missing"}));
        };
        let pending = match condition {
            crate::features::configuration::model::Condition::Ready => dependency.phase != crate::execution::graph::InstancePhase::Ready,
            crate::features::configuration::model::Condition::Started => !dependency.started || !matches!(dependency.phase, crate::execution::graph::InstancePhase::Ready | crate::execution::graph::InstancePhase::Running | crate::execution::graph::InstancePhase::Starting | crate::execution::graph::InstancePhase::Degraded),
            crate::features::configuration::model::Condition::Completed => dependency.phase != crate::execution::graph::InstancePhase::Stopped || dependency.exit_code != Some(0) || dependency.failure.is_some() || !dependency.cleanup_errors.is_empty(),
        };
        pending.then(|| json!({"generation_id":generation,"target":dependency.target,"condition":condition,"phase":dependency.phase}))
    }).collect();
    let run = state.runs.get(generation);
    let plan = state.node_plans.get(generation);
    let service = plan.and_then(|plan| plan.services.get(&instance.target));
    let receipt = run
        .and_then(|run| run.services.get(&instance.target))
        .and_then(|s| s.report.as_ref())
        .and_then(|r| r.compose.as_ref());
    let mut view = json!({"id":instance.id,"creator_execution_id":instance.creator_execution,"target":instance.target,"kind":instance.kind,"workspace_id":instance.workspace_id,"phase":instance.phase,"exit_code":instance.exit_code,"failure":instance.failure,"failure_code":run.and_then(crate::execution::process::model::Run::failure_code),"cleanup_errors":instance.cleanup_errors,"owners":book.owners(generation),"waiting_for":waiting});
    if service.is_some_and(|service| service.compose.is_some()) {
        view["adapter"] = json!("compose");
    }
    if let Some(run) = run {
        view["operation_id"] = json!(run.operation_id);
        if !run.ports.is_empty() {
            view["ports"] = json!(
                run.ports
                    .iter()
                    .map(|(name, lease)| (name, lease.port))
                    .collect::<std::collections::BTreeMap<_, _>>()
            );
        }
        if !run.hooks.is_empty() {
            view["hooks"] = json!(run.hooks);
        }
    }
    if let Some(snapshot) = plan.and_then(|plan| plan.secrets.as_ref()) {
        view["secret_sources"] = json!(&snapshot.sources);
    }
    if let Some(compose) = service
        .and_then(|service| service.compose.as_ref())
        .filter(|compose| !compose.adaptations.is_empty())
    {
        view["compose_adaptations"] = json!(compose.adaptations);
    }
    if let Some(run) = run {
        let warnings = listener_warnings(run);
        if !warnings.is_empty() {
            view["listener_warnings"] = json!(warnings);
        }
    }
    if service.is_some_and(|service| service.borrowed) {
        view["borrowed"] = json!(true);
    }
    if let Some(receipt) = receipt {
        view["containers"] = json!(
            receipt
                .statuses
                .iter()
                .map(|(service, status)| (service, status.view()))
                .collect::<std::collections::BTreeMap<_, _>>()
        );
        view["paused"] = json!(receipt.paused());
        if receipt.paused()
            && !matches!(
                instance.phase,
                crate::execution::graph::InstancePhase::Stopping
                    | crate::execution::graph::InstancePhase::Stopped
                    | crate::execution::graph::InstancePhase::RecoveryRequired
            )
        {
            view["phase"] = json!("paused");
        }
    }
    view
}

pub(super) fn listener_warnings(
    run: &crate::execution::process::model::Run,
) -> std::collections::BTreeMap<&str, &str> {
    run.endpoints
        .iter()
        .filter_map(|(port, status)| {
            let warning = match status.as_str() {
                "unverified" => {
                    "the endpoint answered, but Hub could not verify listener ownership"
                }
                "verified_wildcard" => "Docker publishes this endpoint on all interfaces",
                "verified_wildcard_ipv6" => "Docker publishes this endpoint on all IPv6 interfaces",
                "verified_ipv6" => "this endpoint listens on IPv6 loopback ([::1])",
                _ => return None,
            };
            Some((port.as_str(), warning))
        })
        .collect()
}

#[cfg(unix)]
pub(crate) fn supports(action: &Action) -> bool {
    matches!(
        action,
        Action::ComposeRead {
            query: crate::execution::compose::Query::Select,
            ..
        } | Action::List { .. }
            | Action::Collection { .. }
            | Action::SelectWorkspace { .. }
            | Action::WorkflowContext { .. }
            | Action::Status { .. }
            | Action::WorkspaceRuntime { .. }
            | Action::Operation { .. }
            | Action::OperationProgress { .. }
            | Action::Execution { .. }
            | Action::TargetInputs { .. }
            | Action::CheckReplacement { .. }
            | Action::Recovery
            | Action::GatewayStatus
            | Action::Read { .. }
            | Action::ReadTail { .. }
            | Action::Logs { .. }
            | Action::LogPage { .. }
    )
}

/// These requests build a plan from committed state and never need a writer.
pub(crate) fn is_preview(action: &Action) -> bool {
    match action {
        Action::Planning { input, .. } => input.preview,
        Action::ForgetExecution { confirm, .. }
        | Action::Cleanup { confirm, .. }
        | Action::DataReset { confirm, .. }
        | Action::Remove {
            delete_checkout: true,
            confirm,
            ..
        } => confirm.is_none(),
        _ => false,
    }
}

pub(crate) fn inspect(root: &Path, action: &Action) -> Result<Value> {
    #[cfg(unix)]
    if let Action::CheckReplacement {
        execution,
        environment: None,
        config,
    } = action
    {
        use crate::execution::coordination::ReplacementEnvironment;
        // With no serving manager, selection and assessment use the same snapshot
        // and can read the caller's selected environment in this process.
        return super::engine::Engine::inspection(root)?.assess_compose_replacement(
            execution,
            ReplacementEnvironment::Caller,
            config.as_deref(),
        );
    }
    if is_preview(action)
        || matches!(
            action,
            Action::TargetInputs { .. } | Action::CheckReplacement { .. }
        )
    {
        let engine = std::sync::Arc::new(super::engine::Engine::inspection(root)?);
        return engine.dispatch(action.clone());
    }
    if matches!(action, Action::WorkspaceRuntime { .. }) {
        // The task reader already has the workspace's saved record.
        return Ok(json!({"live":false}));
    }
    let state = with_history(root, Store::snapshot(root)?, action)?;
    let mut value = inspect_state(root, &state, action)?;
    // `workspace show` lists the agents working in a current workspace.
    if matches!(action, Action::Status { .. })
        && let Some(workspace) = value["id"]
            .as_str()
            .and_then(|id| state.workspaces.get(id))
            .filter(|workspace| workspace.removal.is_none())
    {
        // A checkout being deleted has no setup to repair.
        if !super::removal::deletes_checkout(&value["removing"]) {
            observe_agent_setup(
                &mut value,
                root,
                workspace,
                &state.operations[&workspace.operation_id],
            );
        }
        value["agents"] =
            super::inspection::status::agents(root, workspace, state.planning.get(&workspace.id));
    }
    if matches!(action, Action::Status { .. }) {
        super::pagination::workspace_preview(&mut value);
    }
    super::storage::assessment::decorate(root, &mut value)?;
    Ok(value)
}

/// `state` with the retained history of the workspace holding the record
/// `action` names, when only that history holds it.
fn with_history(root: &Path, state: Registry, action: &Action) -> Result<Registry> {
    let id = match action {
        Action::Operation { operation } => Some(operation.as_str()),
        Action::Execution { execution } => Some(execution.as_str()),
        Action::Read { operation, .. } | Action::LogPage { operation, .. } => operation.as_deref(),
        _ => None,
    };
    match id {
        Some(id) => {
            Ok(super::storage::history::with_history_of(&state, root, id)?.unwrap_or(state))
        }
        None => Ok(state),
    }
}

/// Compose several read-only observations from the same committed snapshot.
#[expect(
    clippy::too_many_lines,
    reason = "One exhaustive read dispatch keeps live and offline request shapes aligned"
)]
pub(crate) fn inspect_state(root: &Path, state: &Registry, action: &Action) -> Result<Value> {
    match action {
        Action::ComposeRead {
            selection,
            query: crate::execution::compose::Query::Select,
        } => {
            let (generation, target) = crate::execution::compose::select_target(state, selection)?;
            Ok(json!({"generation_id":generation,"target":target}))
        }
        Action::LogPage {
            workspace,
            operation,
            service,
            stream,
            cursor,
            limit,
            tail,
        } => logs::page(
            root,
            state,
            &logs::Selection {
                workspace,
                operation: operation.as_deref(),
                service: service.as_deref(),
                stream,
            },
            cursor.as_deref(),
            *limit,
            *tail,
            true,
        ),
        Action::Collection {
            name,
            workspace,
            page,
            filters,
            removed,
            details,
        } => super::pagination::read(
            root,
            state,
            super::pagination::Query {
                name,
                workspace: workspace.as_deref(),
                page,
                filters,
                removed: *removed,
                details: *details,
            },
            None,
        ),
        Action::WorkflowContext {
            workspace,
            directory,
        } => {
            let workspace = crate::features::task::coordination::workflow_workspace(
                state,
                workspace.as_deref(),
                directory,
            )?;
            let document = crate::features::task::storage::load(root, state, workspace)?;
            Ok(json!({"workspace":workspace,"document":document}))
        }
        Action::SelectWorkspace { directory, routing } => {
            super::selection_view(state, directory, *routing)
        }
        Action::Read {
            workspace,
            operation,
            service,
            stream,
            ..
        }
        | Action::ReadTail {
            workspace,
            operation,
            service,
            stream,
            ..
        } => super::inspection::logs::read(
            root,
            state,
            &super::inspection::logs::Selection {
                workspace,
                operation: operation.as_deref(),
                service: service.as_deref(),
                stream,
            },
            match action {
                Action::Read { offset, .. } => super::inspection::logs::Position::From(*offset),
                Action::ReadTail { limit, .. } => super::inspection::logs::Position::Tail(*limit),
                _ => unreachable!("matched output read"),
            },
            true,
        ),
        Action::Logs {
            workspace,
            service,
            stream,
        } => super::inspection::logs::tail(
            root,
            state,
            &super::inspection::logs::Selection {
                workspace,
                operation: None,
                service: Some(service),
                stream,
            },
            true,
        ),
        Action::List { removed } => Ok(list(root, state, *removed)),
        Action::Status { workspace } => {
            let workspace = state.recorded_workspace(workspace)?;
            Ok(workspace_view(
                root,
                state,
                workspace,
                &state.operations[&workspace.operation_id],
            ))
        }
        Action::Operation { operation } | Action::OperationProgress { operation } => {
            inspect_operation(root, state, operation)
        }
        Action::Execution { execution } => offline_execution_view(state, execution),
        Action::Recovery => Ok(recovery(state)),
        Action::GatewayStatus => Ok(
            json!({"configured_port":state.gateway_port,"listening":null,"live":false,"observation":"offline"}),
        ),
        _ => Err(Error::new(
            "manager_unavailable",
            "this request needs a running manager",
        )),
    }
}

fn offline_execution_view(state: &Registry, id: &str) -> Result<Value> {
    let saved = state
        .executions
        .executions
        .get(id)
        .ok_or_else(|| Error::new("execution_missing", "execution is not registered"))?;
    let mut value = json!({"execution":offline_execution(state, saved),"invocation":execution_identity(state,saved),"live":false,"observation":"offline"});
    recorded_hooks(&mut value, state, saved);
    Ok(value)
}

fn recorded_hooks(
    value: &mut Value,
    state: &Registry,
    execution: &crate::execution::graph::Execution,
) {
    let instances: Vec<_> = execution
        .nodes
        .union(&execution.service_references)
        .filter(|id| {
            state
                .runs
                .get(id.as_str())
                .is_some_and(|run| !run.hooks.is_empty())
        })
        .map(|id| instance_view(state, id))
        .collect();
    if !instances.is_empty() {
        value["instances"] = json!(instances);
    }
}

/// Unfinished operations, runtimes and executions with their reconciliation plan.
fn recovery(state: &Registry) -> Value {
    let executions: Vec<_> = state
        .executions
        .executions
        .values()
        .filter(|execution| {
            !execution.phase.terminal()
                || execution.phase == crate::execution::graph::ExecutionPhase::RecoveryRequired
        })
        .map(execution_record)
        .collect();
    let mut value = json!({"operations":state.operations.values().filter(|operation| operation.phase.unsettled() && !crate::checkout::preparation::superseded(state, operation)).collect::<Vec<_>>(),"runtimes":state.runs.values().filter(|run| run.state != RuntimeState::Stopped).collect::<Vec<_>>(),"executions":executions,"live":false,"observation":"offline"});
    value["closures"] = json!(
        state
            .closures
            .values()
            .filter(|close| close.barrier())
            .collect::<Vec<_>>()
    );
    value["recovery_plan"] = super::recovery::plan(&value, None);
    value
}

fn list(root: &Path, state: &Registry, removed: bool) -> Value {
    let workspaces: Vec<_> = state
        .workspaces
        .values()
        .filter(|workspace| workspace.removal.is_none())
        .map(|workspace| {
            workspace_view(
                root,
                state,
                workspace,
                &state.operations[&workspace.operation_id],
            )
        })
        .collect();
    let tombstones: Vec<_> = state
        .workspaces
        .values()
        .filter(|workspace| removed && workspace.removal.is_some())
        .map(|workspace| {
            workspace_view(
                root,
                state,
                workspace,
                &state.operations[&workspace.operation_id],
            )
        })
        .collect();
    json!({"projects":state.projects.values().collect::<Vec<_>>(),"workspaces":workspaces,"tombstones":tombstones,"sequence":state.sequence,"live":false,"observation":"offline","write_failure":false})
}

/// Saved registration diagnostics need no live manager or filesystem observation.
pub(crate) fn registration_failure(
    value: &mut Value,
    root: &Path,
    workspace: &Workspace,
    operation: &Operation,
) {
    if let Some(hooks) = &operation.checkout_hooks {
        value["hooks"] = json!({"after_checkout":hooks.view(
            root,
            crate::checkout::hooks::retryable(operation) || crate::checkout::hooks::interrupted(operation),
            operation.phase == Phase::Cancelled
        )});
    }
    if let Some(setup) = recorded_agent_setup(root, &workspace.checkout.path, operation) {
        value["agent_setup"] = setup;
    }
    if matches!(operation.phase, Phase::RecoveryRequired | Phase::Failed)
        && let Some(code) = &operation.detail
    {
        value["failure"] = json!({"code": code, "message": operation.message});
        if !operation.failure_context.is_empty() {
            value["failure"]["context"] = json!(operation.failure_context);
        }
        if crate::checkout::preparation::retryable(workspace, operation) {
            value["retry_command"] = json!(crate::checkout::preparation::view::retry_command(
                root,
                &workspace.id
            ));
        }
    }
}

/// The setup decision recorded at the checkout's creation, with why Hub
/// withheld publication and the setup calls that settle it.
fn recorded_agent_setup(root: &Path, checkout: &Path, operation: &Operation) -> Option<Value> {
    let mut value = agent_setup_view(root, checkout, operation.checkout_agent_setup?);
    if let Some(reason) = &operation.checkout_agent_setup_reason {
        value["reason"] = json!(reason);
        if let Reason::InvalidSource { scope, path, .. } = reason {
            let affected = match scope {
                SourceScope::Project => super::project::root_of(root),
                SourceScope::Checkout => checkout,
            };
            let source = path
                .as_deref()
                .unwrap_or("the source named in the diagnostic");
            let mut action = json!({
                "kind": "fix_source",
                "project": affected,
                "message": format!("Fix {source} in {} before rerunning setup", affected.display()),
                "then": agent_setup::setup_action(affected),
            });
            if let Some(path) = path {
                action["path"] = json!(path);
            }
            if *scope == SourceScope::Project {
                let mut setup = agent_setup::setup_action(checkout);
                setup["prerequisites"] = json!(
                    "After project setup, apply any corrected private agent sources in the checkout before running checkout setup"
                );
                action["checkout_setup"] = setup;
            }
            value["next_action"] = action;
        } else {
            value["reason"]["message"] = json!(reason.message());
        }
    }
    Some(value)
}

/// Refresh setup only for explicit workspace inspection. Lists and operation
/// views render the recorded creation diagnostic.
pub(super) fn observe_agent_setup(
    value: &mut Value,
    root: &Path,
    workspace: &Workspace,
    operation: &Operation,
) {
    let recorded = operation.checkout_agent_setup;
    if recorded.is_none()
        && (operation.phase != Phase::Succeeded
            || !crate::checkout::preparation::managed(operation))
    {
        return;
    }
    let observed = super::storage::verify(&workspace.checkout)
        .ok()
        .and_then(|()| agent_setup::observe(&workspace.checkout.path, recorded));
    let status = match observed {
        Some(status) if Some(status) != recorded => status,
        None if recorded == Some(Outcome::Configured) => Outcome::PublicationFailed,
        _ => return,
    };
    value["agent_setup"] = agent_setup_view(root, &workspace.checkout.path, status);
}

fn agent_setup_view(root: &Path, checkout: &Path, status: Outcome) -> Value {
    let mut setup = json!({"status":status});
    if let Some(message) = status.message() {
        setup["message"] = json!(message);
        setup["next_action"] = agent_setup::setup_action(checkout);
    }
    if status == Outcome::ProjectReviewRequired {
        setup["project_review"] = agent_setup::setup_action(super::project::root_of(root));
    }
    setup
}

pub(super) fn workspace_view(
    root: &Path,
    state: &Registry,
    workspace: &Workspace,
    operation: &Operation,
) -> Value {
    let mut value = serde_json::to_value(workspace).expect("workspace serialization");
    crate::checkout::base::decorate(&mut value, operation);
    value["address"] = json!(state.address(workspace));
    if let Some(close) = state.closures.get(&workspace.id) {
        value["closure"] = close.offline_view(state);
    }
    value["work"] = crate::features::task::storage::summary(state, &workspace.id);
    value["observation"] = json!("offline");
    value["live"] = json!(false);
    value["saved_state"] = json!(workspace.state);
    value["checkout_observation"] = json!("unobserved");
    value["data_observation"] = json!("unobserved");
    let findings =
        super::storage::assessment::workspace(root, workspace, state.arguments(operation));
    if !findings.is_empty() {
        value["diagnostics"] = json!(findings);
    }
    registration_failure(&mut value, root, workspace, operation);
    if let Some(intent) = state
        .arguments(operation)
        .and_then(|arguments| arguments.gate.as_ref())
    {
        crate::checkout::gate::decorate(&mut value, intent, workspace.gate_receipt.as_ref(), false);
    }
    // Without a manager nothing runs; unsettled generations show what the
    // next owner's reconciliation will find.
    let live: Vec<_> = state
        .runs
        .live()
        .filter(|(_, run)| run.workspace_id == workspace.id)
        .map(|(_, run)| run)
        .collect();
    if workspace.state != RuntimeState::Stopped || !live.is_empty() {
        value["state"] = json!(offline_pending(live).unwrap_or("stopped"));
        value["reconciliation"] = json!("pending");
    }
    if workspace.removal.is_some() {
        value["state"] = json!("removed");
    }
    let executions: Vec<_> = state
        .executions
        .executions
        .find(super::model::Tag::Workspace, &workspace.id)
        .map(|(_, execution)| execution)
        .collect();
    let instances: Vec<_> = state
        .executions
        .instances
        .find(super::model::Tag::Workspace, &workspace.id)
        .map(|(_, instance)| instance)
        .collect();
    let retained = state.retained(&workspace.id);
    value["executions"] = json!(
        executions
            .iter()
            .take(16)
            .map(|execution| offline_execution(state, execution))
            .collect::<Vec<_>>()
    );
    value["instances"] = json!(
        instances
            .iter()
            .take(16)
            .map(|instance| {
                let mut value = instance_view(state, &instance.id);
                if instance.phase != crate::execution::graph::InstancePhase::Stopped {
                    value["saved_phase"] = json!(instance.phase);
                    value["phase"] = json!(
                        state
                            .runs
                            .get(&instance.id)
                            .map_or("stopping", offline_run_state)
                    );
                }
                value
            })
            .collect::<Vec<_>>()
    );
    crate::checkout::preparation::view::decorate(
        &mut value, root, workspace, operation, false, false,
    );
    super::removal::show_unfinished(
        &mut value,
        workspace,
        super::removal::unfinished(root, state, &workspace.id),
    );
    value["executions_total"] = json!(executions.len() + retained.executions);
    value["executions_tool"] = json!("process_list");
    value["instances_total"] = json!(instances.len() + retained.instances);
    value["instances_tool"] = json!("process_list");
    value
}

pub(super) fn restart_view(
    state: &Registry,
    operation: &crate::workspaces::model::Operation,
    live: bool,
) -> Value {
    json!({
        "operation":operation,
        "target":state.executions.instances.get(&operation.generation_id).map(|instance| &instance.target),
        "live":live,
        "observation":if live { "live" } else { "offline" },
    })
}

fn inspect_operation(root: &Path, state: &Registry, operation: &str) -> Result<Value> {
    if let Some(close) = state.closures.values().find(|close| close.id == operation) {
        return Ok(close.offline_view(state));
    }
    if let Some(record) = state.controls.get(operation) {
        let phase = if record.error.is_some() {
            super::model::Phase::Failed
        } else {
            match &record.action {
                super::manager::control::Action::StopExecution { execution, .. }
                    if matches!(
                        state.executions.executions[execution].phase,
                        crate::execution::graph::ExecutionPhase::Succeeded
                            | crate::execution::graph::ExecutionPhase::Failed
                            | crate::execution::graph::ExecutionPhase::Cancelled
                    ) =>
                {
                    super::model::Phase::Succeeded
                }
                super::manager::control::Action::RecoverGeneration { generation, .. }
                    if state.runs[generation].state == RuntimeState::Stopped
                        && state.runs[generation].ports_released =>
                {
                    super::model::Phase::Succeeded
                }
                super::manager::control::Action::RetireIfEmpty { .. }
                    if record.phase.terminal() =>
                {
                    record.phase
                }
                _ => super::model::Phase::RecoveryRequired,
            }
        };
        return Ok(
            json!({"operation_id":record.request_id,"admitting_manager_id":record.manager_id,"phase":phase,"error":record.error,"live":false,"observation":"offline"}),
        );
    }
    if let Some(workspace) = crate::features::agents::read::locate(state, operation) {
        let doc = crate::features::task::storage::load(root, state, workspace)?;
        if let Some(saved) = doc.agent_operations.get(operation) {
            let mut value = crate::features::agents::read::operation_view(
                &state.address(workspace),
                workspace,
                &doc,
                saved,
                false,
            );
            value["observation"] = json!("offline");
            return Ok(value);
        }
    }
    let operation = state
        .requests
        .get(operation)
        .map_or(operation, String::as_str);
    let Some(saved) = state.operations.get(operation) else {
        if let Some(mut found) = super::removal::forgets::lookup(root, operation)
            && (found.view.get("forgotten").is_some() || found.pending)
        {
            if found.pending && found.view.get("forgotten").is_none() {
                found.view["forgotten"] = json!({"forgotten": true});
            }
            found.view["live"] = json!(false);
            found.view["observation"] = json!("offline");
            return Ok(found.view);
        }
        return Err(Error::new(
            "operation_missing",
            "operation ID is not registered",
        ));
    };
    if saved.runtime_command.as_deref() == Some("restart_target") {
        return Ok(restart_view(state, saved, false));
    }
    let mut value = json!({"operation":saved,"workspace":workspace_view(root, state, &state.workspaces[&saved.workspace_id], saved),"live":false,"observation":"offline"});
    super::root::decorate(&mut value, saved);
    if let Some(recovery) = saved.failure_context.get("recovery") {
        value["recovery"] = recovery.clone();
    }
    if saved.runtime_command.as_deref() == Some("run_targets") {
        let execution = &state.executions.executions[&saved.generation_id];
        value["execution"] = offline_execution(state, execution);
        recorded_hooks(&mut value, state, execution);
    }
    if !saved.phase.terminal() {
        value["operation"]["reconciliation"] = json!("pending");
    } else if saved.phase == Phase::RecoveryRequired {
        value["operation"]["phase"] = json!("cleanup_blocked");
    }
    if let Some(preparation) = value["workspace"].get("preparation").cloned() {
        value["preparation"] = preparation;
    }
    if saved.cleanup.is_some()
        && let Some(found) = super::removal::forgets::lookup(root, operation)
        && let Some(error) = found.view.get("forget_error")
    {
        value["forget_error"] = error.clone();
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_invocation_digests_hash_literal_argv_and_controls_have_no_argv() {
        use crate::execution::compose::MemberStep::{Exec, Pause, Recreate, Restart, Resume};
        let argv = vec!["curl".into(), "http://127.0.0.1:3701".into()];
        assert_eq!(
            member_argv_digest(&[Exec(argv.clone())]),
            Some(crate::execution::process::digest(&argv).unwrap())
        );
        assert_ne!(
            member_argv_digest(&[Exec(argv)]),
            member_argv_digest(&[Exec(vec!["true".into()])])
        );
        for step in [
            Restart { wait_ready: true },
            Recreate { wait_ready: true },
            Pause,
            Resume { wait_ready: false },
        ] {
            assert_eq!(member_argv_digest(&[step]), None);
        }
    }

    #[test]
    fn a_recreations_digest_leaves_out_the_settings_it_applies() {
        let operation = |password: Option<&str>| {
            let mut value = json!({"generation":"g","target":"stack","service":"exporter",
                "steps":[{"recreate":{"wait_ready":true}}]});
            if let Some(password) = password {
                value["recreation"] = json!({"spec":{"environment":{"PASSWORD":password}},
                    "inputs":[],"deferred":[],"changed":["environment"],"waiting":[],
                    "applied":null,"compared_with":"record"});
            }
            operation_digest(&serde_json::from_value(value).unwrap()).unwrap()
        };
        assert_eq!(operation(Some("first")), operation(None));
        assert_eq!(operation(Some("second")), operation(None));
    }

    #[test]
    fn a_plain_list_request_keeps_the_wire_form_every_manager_reads() {
        assert_eq!(
            serde_json::to_value(Action::List { removed: false }).unwrap(),
            json!({"command":"list"})
        );
        assert_eq!(
            serde_json::to_value(Action::List { removed: true }).unwrap(),
            json!({"command":"list","removed":true})
        );
        assert_eq!(
            serde_json::from_value::<Action>(json!({"command":"list"})).unwrap(),
            Action::List { removed: false }
        );
    }

    #[test]
    fn offline_inspection_keeps_a_lease_blocker_after_the_processes_are_gone() {
        // No recorded processes remain, so every birth counts as gone.
        let run = |errors: &[&str]| -> crate::execution::process::model::Run {
            serde_json::from_value(json!({"id":"g","workspace_id":"w","operation_id":"o",
                "manager_id":"lost","plan_path":"plan","plan_digest":"d","inputs_digest":"d",
                "environment_digest":"d","environment_keys":[],"state":"recovery_required",
                "stop_requested":true,"services":{},"failure":null,"cleanup_errors":errors,
                "storage":null}))
            .unwrap()
        };
        assert_eq!(
            offline_run_state(&run(&["port_lease_mismatch"])),
            "cleanup_blocked"
        );
        assert_eq!(
            offline_run_state(&run(&["process_cleanup_pending", "port_lease_mismatch"])),
            "cleanup_blocked"
        );
        // Processes that were only exiting are settled once they are gone.
        assert_eq!(
            offline_run_state(&run(&["process_cleanup_pending"])),
            "stopped"
        );
    }

    /// A record from before setup reasons still shows its status; a recorded
    /// reason shows beside it, structured and as one line.
    #[test]
    fn agent_setup_shows_the_recorded_reason_and_reads_records_without_one() {
        let root = Path::new("/acme/.hub/local/state");
        let checkout = Path::new("/acme-feature");
        let mut record = json!({"id":"o","workspace_id":"w","generation_id":"g",
            "manager_id":"m","phase":"succeeded","cancellation_requested":false,
            "detail":null,"checkout_agent_setup":"checkout_review_required"});
        let operation: Operation = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(operation.checkout_agent_setup_reason, None);
        let view = recorded_agent_setup(root, checkout, &operation).unwrap();
        assert_eq!(view["status"], "checkout_review_required");
        assert_eq!(view["next_action"]["arguments"]["project"], json!(checkout));
        assert!(view.get("reason").is_none(), "{view}");

        record["checkout_agent_setup_reason"] = json!({"kind":"entry_differs",
            "integration":"acme","agents":["claude"],"path":".claude/settings.local.json",
            "tool":"mcp__acme__echo","approved_mode":"ask","proposed_mode":"allow"});
        let operation: Operation = serde_json::from_value(record).unwrap();
        let view = recorded_agent_setup(root, checkout, &operation).unwrap();
        let reason = &view["reason"];
        assert_eq!(reason["kind"], "entry_differs");
        assert_eq!(reason["approved_mode"], "ask");
        assert_eq!(reason["proposed_mode"], "allow");
        let message = reason["message"].as_str().unwrap();
        for part in [
            "mcp__acme__echo",
            "acme",
            "claude",
            "ask",
            "allow",
            ".claude/",
        ] {
            assert!(message.contains(part), "{message}");
        }
        let summary = crate::checkout::preparation::view::summary(&json!({
            "preparation":{"workspace_id":"w","outcome":"ready"},"agent_setup":view}))
        .unwrap();
        assert!(summary.contains(&format!("Why: {message}")), "{summary}");

        let mut project = serde_json::to_value(&operation).unwrap();
        project["checkout_agent_setup"] = json!("project_review_required");
        project["checkout_agent_setup_reason"] = json!({"kind":"project_not_approved"});
        let operation: Operation = serde_json::from_value(project).unwrap();
        let view = recorded_agent_setup(root, checkout, &operation).unwrap();
        assert_eq!(view["reason"]["kind"], "project_not_approved");
        assert_eq!(
            view["project_review"]["arguments"]["project"],
            json!("/acme")
        );
    }

    #[test]
    fn inspecting_an_absent_profile_does_not_initialize_it() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path().join("absent");
        let value = inspect(&root, &Action::List { removed: false }).unwrap();
        assert_eq!(value["workspaces"], json!([]));
        assert_eq!(value["live"], false);
        assert!(!root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn committed_snapshot_reads_share_no_writer_lease_and_do_not_repair_a_journal() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path().join("profile");
        let store = Store::open(&root).unwrap();
        let before = std::fs::read(root.join("journal.jsonl")).unwrap();
        assert_eq!(
            Store::snapshot(&root).unwrap().sequence,
            store.state.sequence
        );
        assert_eq!(std::fs::read(root.join("journal.jsonl")).unwrap(), before);
        std::fs::write(root.join("journal.jsonl"), b"incomplete").unwrap();
        assert_eq!(Store::snapshot(&root).unwrap_err().code, "corrupt_journal");
        assert_eq!(
            std::fs::read(root.join("journal.jsonl")).unwrap(),
            b"incomplete"
        );
    }
}
