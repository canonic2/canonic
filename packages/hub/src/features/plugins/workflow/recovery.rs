//! Reconcile receipts and explicitly associate unknown runs without replaying effects.

use super::{
    Error, Files, Location, Operation, Phase, Result, Value, Verb, Workspace, adapter, finish,
    load, phase, process, save, service, view, workspaces,
};

pub(super) fn reconcile(
    project: &Location,
    workspace: Option<&str>,
    id: &str,
    external_run: Option<&str>,
    interrupted: &dyn Fn() -> bool,
) -> Result<Value> {
    let (workspace, doc, mut operation) = load(project, workspace, id)?;
    if operation.phase == Phase::Abandoned {
        return Ok(view(&operation));
    }
    if operation.active() || operation.external.is_none() && operation.workflow.is_some() {
        match process::inspect(&project.state, &workspace.id, &operation) {
            Ok(report) if process::finished(&report.execution) => {
                let result = finish(project, &workspace.id, &mut operation, &report)?;
                if external_run.is_none() {
                    return Ok(result);
                }
            }
            Ok(report) if report.execution["live"] == true => {
                operation.phase = Phase::Running;
                return Ok(view(&operation));
            }
            Err(error) if error.code == "plugin_execution_mismatch" => return Err(error),
            Err(error)
                if operation.phase == Phase::Pending && error.code == "execution_missing" =>
            {
                return Ok(view(&operation));
            }
            _ => {
                operation.phase = Phase::Unknown;
                operation.failure =
                    Some("runtime receipt is absent or unsettled; no workflow was replayed".into());
            }
        }
    }
    if operation.target.is_some() || operation.workflow.is_none() {
        save(
            project,
            &workspace.id,
            &mut operation,
            false,
            Vec::new(),
            Some(&doc),
        )?;
        return Ok(view(&operation));
    }
    let run_id = external_run.map(str::to_owned).or_else(|| {
        operation
            .external
            .as_ref()
            .map(|outcome| outcome.run_id.clone())
    });
    let Some(run_id) = run_id else {
        save(
            project,
            &workspace.id,
            &mut operation,
            false,
            Vec::new(),
            Some(&doc),
        )?;
        return Ok(view(&operation));
    };
    if operation
        .external
        .as_ref()
        .is_some_and(|outcome| outcome.run_id != run_id)
    {
        return Err(Error::new(
            "plugin_operation",
            "cannot replace a known external run identity",
        ));
    }
    observe(project, &workspace, operation, run_id, interrupted)
}

fn observe(
    project: &Location,
    workspace: &Workspace,
    mut operation: Operation,
    run_id: String,
    interrupted: &dyn Fn() -> bool,
) -> Result<Value> {
    workspaces::storage::verify(&workspace.checkout)?;
    let adapter = adapter(&operation.binding.plugin)?;
    let files = Files::new(&workspace.checkout.path, &operation.binding.root)?;
    let mut request = operation.workflow.clone().expect("workflow checked above");
    request.verb = Verb::Status;
    request.external_run = Some(run_id);
    request.inputs.clear();
    let command = adapter.workflow(&files, &request, &operation.options)?;
    let root = workspace.checkout.path.join(&files.root);
    let argv = service::env_argv(
        &adapter.environment(&root, &operation.binding.work),
        &command,
    );
    let probe = Operation {
        id: workspaces::model::id()?,
        argv,
        timeout_ms: 30000,
        ..operation.clone()
    };
    let report = process::run(
        &project.state,
        &workspace.id,
        &probe,
        || Ok(()),
        interrupted,
    )?;
    if !process::finished(&report.execution) || report.truncated || report.exit_code != 0 {
        return Err(Error::new(
            "plugin_outcome_unknown",
            "external status could not be read; the original operation was not replayed",
        ));
    }
    let outcome = adapter.outcome(&report.stdout, &request)?;
    operation.phase = phase(&outcome.status, true);
    operation.failure.clone_from(&outcome.error);
    operation.external = Some(outcome);
    save(
        project,
        &workspace.id,
        &mut operation,
        false,
        Vec::new(),
        None,
    )?;
    Ok(view(&operation))
}

pub(super) fn abandon(
    project: &Location,
    workspace: Option<&str>,
    id: &str,
    reason: &str,
) -> Result<Value> {
    if reason.trim().is_empty() || reason.len() > 4096 {
        return Err(Error::new(
            "plugin_operation",
            "abandonment requires a bounded nonempty reason",
        ));
    }
    let (workspace, doc, mut operation) = load(project, workspace, id)?;
    if !operation.active() {
        return Err(Error::new(
            "plugin_operation",
            "only pending, running or unknown operations can be abandoned",
        ));
    }
    if process::inspect(&project.state, &workspace.id, &operation).is_ok_and(|report| {
        report.execution["live"] == true && !process::finished(&report.execution)
    }) {
        return Err(Error::new(
            "plugin_busy",
            "stop the active Hub execution before abandoning its receipt",
        ));
    }
    operation.phase = Phase::Abandoned;
    operation.failure = Some(reason.into());
    save(
        project,
        &workspace.id,
        &mut operation,
        false,
        Vec::new(),
        Some(&doc),
    )?;
    Ok(view(&operation))
}
