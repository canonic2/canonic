//! Explicit workflow/check coordination; durable intents precede existing runtime effects.

use super::{
    adapter,
    api::{self, Effect, WorkflowCommand},
    files::Files,
    model::{Invocation, Verb},
    operations::{Operation, Phase},
    process, service,
};
use crate::features::task;
use crate::features::task::model::{Change, Document, Input};
use crate::interface::cli::Cli;
use crate::workspaces;
use crate::workspaces::model::Workspace;
use crate::workspaces::project::Location;
use crate::workspaces::{Error, Result};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod recovery;

#[derive(Serialize)]
enum Action {
    Run {
        plugin: String,
        workflow: String,
        inputs: BTreeMap<String, String>,
    },
    Resume {
        operation: String,
        inputs: BTreeMap<String, String>,
    },
    Check {
        plugin: String,
        target: String,
        check: String,
        parent: Option<String>,
    },
}

pub(super) fn execute(cli: &Cli, command: &api::Command) -> Result<Value> {
    execute_with(cli, command, &|| false)
}

#[expect(
    clippy::too_many_lines,
    reason = "Workflow command variants share project lookup and batch execution"
)]
pub(crate) fn execute_with(
    cli: &Cli,
    command: &api::Command,
    interrupted: &dyn Fn() -> bool,
) -> Result<Value> {
    let project = workspaces::project::locate(&cli.root, cli.root_explicit)?;
    match command {
        api::Command::Check {
            plugin,
            target,
            check,
            effect,
            workflow_operation,
        } => begin(
            &project,
            Action::Check {
                plugin: plugin.clone(),
                target: target.clone(),
                check: check.clone(),
                parent: workflow_operation.clone(),
            },
            effect,
            interrupted,
        ),
        api::Command::Workflow { command } => match command {
            WorkflowCommand::Run {
                plugin,
                workflow,
                effect,
                inputs,
            } => begin(
                &project,
                Action::Run {
                    plugin: plugin.clone(),
                    workflow: workflow.clone(),
                    inputs: inputs_map(inputs)?,
                },
                effect,
                interrupted,
            ),
            WorkflowCommand::Resume {
                operation,
                effect,
                inputs,
            } => begin(
                &project,
                Action::Resume {
                    operation: operation.clone(),
                    inputs: inputs_map(inputs)?,
                },
                effect,
                interrupted,
            ),
            WorkflowCommand::List { workspace, page } => {
                let (workspace, doc) =
                    workspaces::workflow_context(&project, workspace.as_deref())?;
                let scope =
                    crate::features::pagination::scope("plugin_workflow_list", &workspace.id)?;
                let start = crate::features::pagination::start(&scope, page)?;
                let mut result = crate::features::pagination::collect(
                    &scope,
                    page,
                    doc.workflow_operations
                        .iter()
                        .filter(|(id, _)| {
                            start
                                .as_ref()
                                .is_none_or(|start| id.as_bytes() > start.as_slice())
                        })
                        .map(|(id, op)| (id.as_bytes().to_vec(), op)),
                    |op| Ok(workflow_summary(op)),
                    "plugin_workflow_show",
                )?;
                result["workspace_id"] = json!(workspace.id);
                result["revision"] = json!(doc.revision);
                Ok(result)
            }
            WorkflowCommand::Show {
                operations,
                workspace,
            } => {
                crate::interface::batch::validate_items(operations, "operation")?;
                if operations.len() == 1 {
                    let (_, _, operation) = load(&project, workspace.as_deref(), &operations[0])?;
                    return Ok(json!({"workflow_operation":operation}));
                }
                let outcomes =
                    crate::interface::batch::parallel_map(None, operations.clone(), |op_id| {
                        let result = load(&project, workspace.as_deref(), &op_id)
                            .map(|(_, _, operation)| json!({"workflow_operation":operation}));
                        crate::interface::batch::ItemOutcome::from_workspace_result(op_id, result)
                    });
                Ok(crate::interface::batch::envelope(outcomes))
            }
            WorkflowCommand::Reconcile {
                operation,
                workspace,
                external_run,
            } => recovery::reconcile(
                &project,
                workspace.as_deref(),
                operation,
                external_run.as_deref(),
                interrupted,
            ),
            WorkflowCommand::Abandon {
                operations,
                workspace,
                reason,
            } => {
                crate::interface::batch::validate_items(operations, "operation")?;
                if operations.len() == 1 {
                    return recovery::abandon(
                        &project,
                        workspace.as_deref(),
                        &operations[0],
                        reason,
                    );
                }
                // Preflight every operation exists before abandoning any.
                for op_id in operations {
                    load(&project, workspace.as_deref(), op_id)?;
                }
                let outcomes =
                    crate::interface::batch::parallel_map(None, operations.clone(), |op_id| {
                        let result =
                            recovery::abandon(&project, workspace.as_deref(), &op_id, reason);
                        crate::interface::batch::ItemOutcome::from_workspace_result(op_id, result)
                    });
                Ok(crate::interface::batch::envelope(outcomes))
            }
        },
        _ => Err(Error::new("invocation", "not a plugin operation")),
    }
}

fn workflow_summary(op: &Operation) -> Value {
    json!({"id":op.id,"plugin":op.binding.plugin,"binding":op.binding.id,"phase":op.phase,"external_run":op.external.as_ref().map(|r| &r.run_id),"target":op.target,"parent":op.parent,"evidence":op.evidence})
}

fn inputs_map(values: &[String]) -> Result<BTreeMap<String, String>> {
    if values.len() > 32 || values.iter().map(String::len).sum::<usize>() > 16384 {
        return Err(Error::new(
            "plugin_workflow",
            "workflow inputs exceed their bounds",
        ));
    }
    let mut inputs = BTreeMap::new();
    for value in values {
        let (key, value) = value
            .split_once('=')
            .ok_or_else(|| Error::new("plugin_workflow", "--input requires KEY=VALUE"))?;
        if key.is_empty() || inputs.insert(key.into(), value.into()).is_some() {
            return Err(Error::new(
                "plugin_workflow",
                "workflow input names must be nonempty and unique",
            ));
        }
    }
    Ok(inputs)
}

#[expect(
    clippy::too_many_lines,
    reason = "One accepted intent spans snapshot selection, pure preparation, durable reserve and owned execution"
)]
fn begin(
    project: &Location,
    action: Action,
    effect: &Effect,
    interrupted: &dyn Fn() -> bool,
) -> Result<Value> {
    if !workspaces::model::valid_id(&effect.request_id)
        || !(1..=3_600_000).contains(&effect.timeout_ms)
    {
        return Err(Error::new(
            "plugin_operation",
            "request_id must be 32 lowercase hex digits and timeout_ms must be 1–3600000",
        ));
    }
    let signature = task::digest(&(
        &action,
        &effect.read.binding,
        effect.timeout_ms,
        &effect.if_digest,
    ))?;
    let (workspace, document) =
        workspaces::workflow_context(project, effect.read.workspace.as_deref())?;
    if let Some(existing) = document.workflow_operations.get(&effect.request_id) {
        return retry(existing, &signature);
    }
    if document.workflow_expired.contains(&effect.request_id) {
        return Err(Error::new(
            "plugin_operation_expired",
            "operation receipt expired; inspect the external run before using a new ID",
        ));
    }
    let (binding, workflow, target, parent, external, check) = intent(&document, action, effect)?;
    let plugin = adapter(&binding.plugin)?;
    let context = service::context_binding(project, &workspace, &document, &binding, None)?;
    if [effect.if_digest.as_ref(), effect.reviewed_digest.as_ref()]
        .into_iter()
        .flatten()
        .any(|digest| context["digest"] != *digest)
    {
        return Err(Error::new(
            "plugin_context_stale",
            "external context changed; inspect and prepare again",
        ));
    }
    if workspace.removal.is_some() {
        return Err(Error::new(
            "workspace_removed",
            "removed workspaces cannot start plugin effects",
        ));
    }
    let options: BTreeMap<_, _> = context["options"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.clone(), value.as_str().unwrap_or_default().to_owned()))
        .collect();
    let argv = if let Some(workflow) = &workflow {
        if !plugin.supports_workflows() {
            return Err(Error::new(
                "plugin_unsupported",
                "adapter has no workflow capability",
            ));
        }
        let files = Files::new(&workspace.checkout.path, &binding.root)?;
        let command = plugin.workflow(&files, workflow, &options)?;
        let prepared = service::prepare_context(
            project,
            &binding.plugin,
            &command,
            effect
                .reviewed_digest
                .as_deref()
                .or(effect.if_digest.as_deref()),
            context.clone(),
        )?;
        serde_json::from_value(prepared["argv"].clone())?
    } else {
        let config =
            crate::features::configuration::load(&workspace.checkout.path, &BTreeMap::new())
                .map_err(|error| Error::new("plugin_check", error.to_string()))?;
        let target = target.as_ref().expect("check target");
        if !config.recipe.commands.contains_key(target) {
            return Err(Error::new(
                "plugin_check",
                "select a finite named Hub command, not a service",
            ));
        }
        vec![target.clone()]
    };
    if effect
        .reviewed_argv
        .as_ref()
        .is_some_and(|reviewed| *reviewed != argv)
    {
        return Err(Error::new(
            "plugin_context_stale",
            "workflow program or arguments changed; review and confirm them again",
        ));
    }
    let mut operation = Operation {
        id: effect.request_id.clone(),
        version: 0,
        binding,
        signature,
        source_digest: context["digest"].as_str().unwrap_or_default().into(),
        workflow,
        target,
        check,
        parent,
        options,
        argv,
        timeout_ms: effect.timeout_ms,
        phase: Phase::Pending,
        external,
        evidence: Vec::new(),
        failure: None,
        created_at: workspaces::model::now(),
        updated_at: workspaces::model::now(),
    };
    if effect.dry_run {
        return Ok(
            json!({"dry_run":true,"workspace_id":workspace.id,"workflow_operation":operation}),
        );
    }
    if interrupted() {
        return Err(Error::new(
            "cancelled",
            "request ended before plugin admission",
        ));
    }
    if let Err(error) = save(
        project,
        &workspace.id,
        &mut operation,
        true,
        Vec::new(),
        Some(&document),
    ) {
        if error.code == "plugin_operation_conflict" {
            let (_, _, existing) = load(project, Some(&workspace.id), &operation.id)?;
            return retry(&existing, &operation.signature);
        }
        return Err(error);
    }
    let accepted = operation.clone();
    let result = process::run(
        &project.state,
        &workspace.id,
        &accepted,
        || {
            operation.phase = Phase::Running;
            save(
                project,
                &workspace.id,
                &mut operation,
                false,
                Vec::new(),
                None,
            )
        },
        interrupted,
    );
    match result {
        Ok(report) => finish(project, &workspace.id, &mut operation, &report),
        Err(error) => {
            operation.phase = Phase::Unknown;
            operation.failure = Some(error.code);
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
    }
}

type Intent = (
    super::Binding,
    Option<Invocation>,
    Option<String>,
    Option<String>,
    Option<super::model::Outcome>,
    Option<String>,
);

/// A plugin check records evidence only on a check of open work: never on a
/// done step, which would need reopening first.
fn open_check(doc: &Document, id: &str) -> Result<()> {
    use crate::features::task::model::{Scope, StepStatus};
    let check = doc.check(id).ok_or_else(|| {
        Error::new(
            "task_not_found",
            format!("task check {id} does not exist; read the task's checks"),
        )
    })?;
    if let Scope::Step { step_id } = &check.scope
        && doc
            .steps
            .get(step_id)
            .is_some_and(|step| step.status == StepStatus::Done)
    {
        return Err(Error::new(
            "task_precondition",
            format!("check {id} belongs to done step {step_id}; reopen the step first"),
        ));
    }
    Ok(())
}

fn intent(doc: &Document, action: Action, effect: &Effect) -> Result<Intent> {
    match action {
        Action::Run {
            plugin,
            workflow,
            inputs,
        } => Ok((
            service::selected(doc, &plugin, effect.read.binding.as_deref())?.clone(),
            Some(Invocation {
                verb: Verb::Run,
                workflow,
                external_run: None,
                inputs,
            }),
            None,
            None,
            None,
            None,
        )),
        Action::Resume { operation, inputs } => {
            let parent = doc.workflow_operations.get(&operation).ok_or_else(|| {
                Error::new("plugin_operation", "parent operation is not retained")
            })?;
            if !matches!(parent.phase, Phase::Paused | Phase::Failed) || parent.workflow.is_none() {
                return Err(Error::new(
                    "plugin_operation",
                    "reconcile first; only a known paused/failed workflow can resume",
                ));
            }
            let external = parent.external.as_ref().ok_or_else(|| {
                Error::new(
                    "plugin_outcome_unknown",
                    "external run ID is unknown; reconcile it explicitly",
                )
            })?;
            super::operations::latest_attempt(doc, parent)?;
            super::operations::unsettled_attempt(doc, &parent.binding, &external.run_id)?;
            if effect
                .read
                .binding
                .as_ref()
                .is_some_and(|id| id != &parent.binding.id)
            {
                return Err(Error::new(
                    "plugin_binding",
                    "resume must retain the accepted feature binding",
                ));
            }
            Ok((
                parent.binding.clone(),
                Some(Invocation {
                    verb: Verb::Resume,
                    workflow: external.workflow_id.clone(),
                    external_run: Some(external.run_id.clone()),
                    inputs,
                }),
                None,
                Some(operation),
                Some(external.clone()),
                None,
            ))
        }
        Action::Check {
            plugin,
            target,
            check,
            parent,
        } => {
            open_check(doc, &check)?;
            let binding = service::selected(doc, &plugin, effect.read.binding.as_deref())?.clone();
            let external = parent
                .as_ref()
                .map(|id| {
                    let parent = doc.workflow_operations.get(id).ok_or_else(|| {
                        Error::new("plugin_operation", "related workflow is not retained")
                    })?;
                    if parent.binding != binding {
                        return Err(Error::new(
                            "plugin_binding",
                            "check and workflow must use the same feature binding",
                        ));
                    }
                    Ok(parent.external.clone())
                })
                .transpose()?
                .flatten();
            Ok((binding, None, Some(target), parent, external, Some(check)))
        }
    }
}

fn retry(existing: &Operation, signature: &str) -> Result<Value> {
    if existing.signature != signature {
        return Err(Error::new(
            "request_id",
            "plugin operation ID was accepted with different inputs",
        ));
    }
    Ok(view(existing))
}

/// The tool's reported status; a failed command cannot complete or pause a run.
fn phase(status: &str, succeeded: bool) -> Phase {
    match status {
        "completed" if succeeded => Phase::Completed,
        "paused" if succeeded => Phase::Paused,
        "failed" => Phase::Failed,
        "aborted" => Phase::Aborted,
        _ => Phase::Unknown,
    }
}

fn view(operation: &Operation) -> Value {
    let failed = matches!(
        operation.phase,
        Phase::Failed | Phase::Aborted | Phase::Unknown
    );
    json!({"execution_id":operation.id,"workflow_operation":operation,"exit_status":u8::from(failed)})
}

fn load(
    project: &Location,
    workspace: Option<&str>,
    id: &str,
) -> Result<(Workspace, Document, Operation)> {
    let (workspace, doc) = workspaces::workflow_context(project, workspace)?;
    let operation = doc.workflow_operations.get(id).cloned().ok_or_else(|| {
        Error::new(
            "plugin_operation",
            "operation is not retained in this workspace",
        )
    })?;
    Ok((workspace, doc, operation))
}

fn save(
    project: &Location,
    workspace: &str,
    operation: &mut Operation,
    new: bool,
    mut changes: Vec<Change>,
    snapshot: Option<&Document>,
) -> Result<()> {
    let mut doc = match snapshot {
        Some(doc) => std::borrow::Cow::Borrowed(doc),
        None => std::borrow::Cow::Owned(workspaces::workflow_context(project, Some(workspace))?.1),
    };
    let no_content_changes = changes.is_empty();
    operation.updated_at = workspaces::model::now();
    changes.push(Change { op: "plugin_operation_write".into(), fields: json!({"operation":operation,"expected_version":if new { None } else { Some(operation.version) }}), key: None });
    for attempt in 0..3 {
        if !new
            && no_content_changes
            && let Some(previous) = doc.workflow_operations.get(&operation.id)
        {
            let mut candidate = operation.clone();
            candidate.updated_at = previous.updated_at;
            if candidate == *previous {
                *operation = candidate;
                return Ok(());
            }
        }
        let input = Input {
            workspace: workspace.into(),
            if_revision: Some(doc.revision),
            changes: changes.clone(),
            ..Input::default()
        };
        match workspaces::workflow_apply(&project.state, input) {
            Ok(_) => {
                if !new {
                    operation.version += 1;
                }
                return Ok(());
            }
            Err(error) if error.code == "task_conflict" => {
                if attempt < 2 {
                    doc = std::borrow::Cow::Owned(
                        workspaces::workflow_context(project, Some(workspace))?.1,
                    );
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(Error::new(
        "task_conflict",
        "the task is changing; inspect the accepted operation before retrying",
    ))
}

fn finish(
    project: &Location,
    workspace: &str,
    operation: &mut Operation,
    report: &process::Report,
) -> Result<Value> {
    let mut changes = Vec::new();
    if !process::finished(&report.execution) {
        operation.phase = Phase::Unknown;
        operation.failure = Some("runtime outcome remains unsettled".into());
    } else if let Some(request) = &operation.workflow {
        let outcome = if report.truncated {
            Err(Error::new(
                "plugin_outcome_unknown",
                "workflow JSON output was truncated",
            ))
        } else {
            adapter(&operation.binding.plugin)?.outcome(&report.stdout, request)
        };
        match outcome {
            Ok(outcome) => {
                operation.phase = phase(&outcome.status, report.exit_code == 0);
                operation.failure.clone_from(&outcome.error);
                operation.external = Some(outcome);
            }
            Err(error) => {
                operation.phase = Phase::Unknown;
                operation.failure = Some(error.message);
            }
        }
    } else {
        operation.phase = if report.exit_code == 0 {
            Phase::Completed
        } else {
            Phase::Failed
        };
        operation.failure =
            (report.exit_code != 0).then(|| format!("Hub target exited {}", report.exit_code));
        if let Some(check) = operation.check.clone()
            && operation.evidence.is_empty()
        {
            // The coordinator names the entry, so a retried publication
            // recognizes it instead of appending a duplicate.
            let evidence = workspaces::model::id()?;
            changes.push(Change {
                op: "plugin_check_evidence".into(),
                key: None,
                fields: json!({"check_id":check,"evidence":{
                    "id":evidence,
                    "summary":format!("Hub command {}: exit {}",operation.target.as_deref().unwrap_or_default(),report.exit_code),
                    "recorded_at":workspaces::model::now(),
                    "execution_id":operation.id,
                }}),
            });
            operation.evidence = vec![evidence];
        }
    }
    match save(project, workspace, operation, false, changes.clone(), None) {
        // The task check moved to done work, or went away, while the command
        // ran: settle the outcome without evidence and say why.
        Err(error)
            if !changes.is_empty()
                && matches!(
                    error.code.as_str(),
                    "task_precondition" | "task_not_found" | "task_referenced"
                ) =>
        {
            operation.evidence.clear();
            operation.failure = Some(format!(
                "{}evidence was not recorded: {}",
                operation
                    .failure
                    .as_ref()
                    .map_or(String::new(), |failure| format!("{failure}; ")),
                error.message
            ));
            save(project, workspace, operation, false, Vec::new(), None)?;
        }
        result => result?,
    }
    Ok(view(operation))
}

pub(super) fn tool(name: &str, value: &Value) -> Option<crate::interface::cli::Command> {
    let text = |key: &str| value[key].as_str().map(str::to_owned);
    let workspace = text("workspace");
    let effect = Effect {
        reviewed_digest: None,
        reviewed_argv: None,
        read: api::Read {
            workspace: workspace.clone(),
            binding: text("binding"),
        },
        request_id: text("request_id").unwrap_or_default(),
        timeout_ms: value["timeout_ms"].as_u64().unwrap_or(600_000),
        dry_run: value["dry_run"] == true,
        if_digest: text("if_digest"),
    };
    let inputs = value["inputs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let operation = text("operation").unwrap_or_default();
    let list_or_single = |single: &str, plural: &str| -> Vec<String> {
        if let Some(items) = value[plural].as_array() {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        } else {
            text(single).into_iter().collect()
        }
    };
    let command = match name {
        "plugin_workflow_run" => WorkflowCommand::Run {
            plugin: text("plugin").unwrap_or_default(),
            workflow: text("workflow").unwrap_or_default(),
            effect,
            inputs,
        },
        "plugin_workflow_resume" => WorkflowCommand::Resume {
            operation,
            effect,
            inputs,
        },
        "plugin_workflow_list" => WorkflowCommand::List {
            workspace,
            page: crate::features::pagination::Arguments::from_json(value),
        },
        "plugin_workflow_show" => WorkflowCommand::Show {
            operations: list_or_single("operation", "operations"),
            workspace,
        },
        "plugin_workflow_reconcile" => WorkflowCommand::Reconcile {
            operation,
            workspace,
            external_run: text("external_run"),
        },
        "plugin_workflow_abandon" => WorkflowCommand::Abandon {
            operations: list_or_single("operation", "operations"),
            workspace,
            reason: text("reason").unwrap_or_default(),
        },
        "plugin_check" => {
            return Some(crate::interface::cli::Command::Plugin {
                command: api::Command::Check {
                    plugin: text("plugin").unwrap_or_default(),
                    target: text("target").unwrap_or_default(),
                    check: text("check").unwrap_or_default(),
                    effect,
                    workflow_operation: text("workflow_operation"),
                },
            });
        }
        _ => return None,
    };
    Some(crate::interface::cli::Command::Plugin {
        command: api::Command::Workflow { command },
    })
}

#[cfg(all(test, unix))]
#[test]
fn confirmed_workflow_refuses_changed_arguments_with_the_same_context() {
    use crate::workspaces::{engine::Engine, model::id};
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let checkout = temp.path().join("checkout");
    fs::create_dir_all(checkout.join(".specify/scripts/bash")).unwrap();
    fs::write(
        checkout.join(".specify/scripts/bash/common.sh"),
        include_str!("../../../tests/fixtures/plugins/spec-kit-v1.3.1/common.sh"),
    )
    .unwrap();
    fs::create_dir_all(checkout.join("specs/001-api")).unwrap();
    fs::write(checkout.join("specs/001-api/spec.md"), "# API\n").unwrap();
    let project = Location {
        root: checkout.clone(),
        state: temp.path().join("state"),
        linked_checkout: None,
    };
    super::configuration::write(
        &project.root,
        &super::configuration::Selection {
            schema_version: 1,
            plugin: "speckit".into(),
            enabled: true,
            roots: vec![".".into()],
            options: BTreeMap::new(),
        },
        false,
    )
    .unwrap();

    let engine = std::sync::Arc::new(Engine::open(&project.state).unwrap());
    let operation = engine
        .reserve("acme".into(), &checkout, &checkout, &id().unwrap())
        .unwrap()
        .0;
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    engine
        .planning(
            "plugin_apply",
            &Input {
                workspace: operation.workspace_id.clone(),
                if_revision: Some(0),
                changes: vec![Change {
                    op: "plugin_binding_add".into(),
                    fields: json!({"plugin":"speckit","root":".","work":"specs/001-api"}),
                    key: None,
                }],
                ..Input::default()
            },
        )
        .unwrap();
    drop(engine);

    let mut effect = Effect {
        reviewed_digest: None,
        reviewed_argv: None,
        read: api::Read {
            workspace: Some(operation.workspace_id),
            binding: None,
        },
        request_id: id().unwrap(),
        timeout_ms: 1000,
        dry_run: true,
        if_digest: None,
    };
    let run = |value: &str| Action::Run {
        plugin: "speckit".into(),
        workflow: "review".into(),
        inputs: BTreeMap::from([("verdict".into(), value.into())]),
    };
    let preview = begin(&project, run("approved"), &effect, &|| false).unwrap();
    let preview = &preview["workflow_operation"];
    effect.reviewed_digest = Some(preview["source_digest"].as_str().unwrap().into());
    effect.reviewed_argv = Some(serde_json::from_value(preview["argv"].clone()).unwrap());
    effect.dry_run = false;
    // Stop before provider admission if the reviewed arguments are accepted.
    let unchanged = begin(&project, run("approved"), &effect, &|| true).unwrap_err();
    assert_eq!(unchanged.code, "cancelled");
    let changed = begin(&project, run("changed"), &effect, &|| true).unwrap_err();
    assert_eq!(changed.code, "plugin_context_stale");
    assert!(
        changed.message.contains("program or arguments"),
        "{changed}"
    );
}
