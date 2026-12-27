//! Workspace registration, durable operations and the local lifecycle owner.

pub(crate) mod base64;
pub(crate) mod checkouts;
#[cfg(unix)]
pub(crate) mod client;
pub(crate) mod closure;
pub(crate) mod direct;
pub(crate) mod engine;
pub(crate) mod inspection;
pub(crate) mod manager;
pub(crate) mod model;
pub(crate) mod pagination;
pub(crate) mod project;
mod reconciliation;
pub(crate) mod recovery;
mod relocation;
pub(crate) mod removal;
mod root;
pub(crate) mod storage;

#[cfg(unix)]
pub(crate) use client::owned;
#[cfg(unix)]
use closure::caller;
use inspection::status;
#[cfg(unix)]
use manager::transport;
pub(crate) use model::{Action, Error, Result};
use removal::assessment;

pub(crate) use crate::features::task::coordination::saved_summary;

use crate::interface::cli::WorkspaceCommand;
use std::path::{Path, PathBuf};

/// A verified native image held by the caller's active MCP worker generation.
pub(crate) type ManagerImage<'a> = (&'a str, &'a Path);

#[cfg(unix)]
pub(crate) fn start_workspace_mcp_target(
    root: &Path,
    workspace: &str,
    target: &str,
    fingerprint: &str,
) -> Result<String> {
    let (operation, action) = client::targets::run_action(
        root,
        workspace,
        &[target.into()],
        None,
        true,
        false,
        &std::collections::BTreeMap::new(),
        None,
        None,
        Some(fingerprint),
    )?;
    request(root, action, true)?;
    Ok(operation)
}

/// One committed workspace/content snapshot for workflow-plugin inspection.
pub(crate) fn workflow_context(
    project: &project::Location,
    selector: Option<&str>,
) -> Result<(model::Workspace, crate::features::task::model::Document)> {
    let action = Action::WorkflowContext {
        workspace: selector.map(str::to_owned),
        directory: project::working_directory()?,
    };
    // This is a typed internal snapshot, before public Gate policy redaction.
    #[cfg(unix)]
    let mut value = transport::request_with(&project.state, action, false, true)?;
    #[cfg(not(unix))]
    let mut value = inspection::inspect(&project.state, &action)?;
    Ok((
        serde_json::from_value(value["workspace"].take())?,
        serde_json::from_value(value["document"].take())?,
    ))
}

/// Plugin binding edits share content admission, CAS, history and reclamation.
pub(crate) fn workflow_apply(
    root: &Path,
    input: crate::features::task::model::Input,
) -> Result<serde_json::Value> {
    #[cfg(unix)]
    let _local = transport::Local::enter();
    request(
        root,
        crate::features::task::coordination::action("plugin_apply".into(), input),
        root.join("format.json").exists(),
    )
}

/// Whether a polled operation moved: its phase, preparation, copy position or
/// removal results.
fn waiting_changed(previous: &serde_json::Value, next: &serde_json::Value) -> bool {
    previous["operation"]["phase"] != next["operation"]["phase"]
        || previous["preparation"]["outcome"] != next["preparation"]["outcome"]
        || previous["preparation"]["step"] != next["preparation"]["step"]
        || previous["copying"] != next["copying"]
        || previous["operation"]["cleanup"]["results"] != next["operation"]["cleanup"]["results"]
}

/// What an unfinished removal or data reset is doing, from the results it has
/// recorded so far. `None` for other operations and settled ones.
pub(crate) fn removal_step(view: &serde_json::Value) -> Option<&'static str> {
    let operation = &view["operation"];
    let cleanup = &operation["cleanup"];
    if !cleanup.is_object()
        || !matches!(
            operation["phase"].as_str(),
            Some("accepted" | "effect_pending")
        )
    {
        // A removal that also forgets says so from its admission, so this is
        // the current step only once its deletions have settled.
        return (view["forget_pending"] == true).then_some("Forgetting the workspace record");
    }
    Some(if cleanup["kind"] == "reset" {
        "Deleting workspace data"
    } else if cleanup["delete_checkout"] == true && cleanup["results"]["checkout"].is_null() {
        "Removing the checkout"
    } else {
        "Finishing the removal"
    })
}

/// Names the call that follows a deletion still running when its wait ended, so
/// the caller does not repeat the removal.
#[cfg(unix)]
fn follow_pending(result: &mut serde_json::Value, project: &Path) {
    if removal_step(result).is_some()
        && let Some(operation) = result["operation"]["id"].as_str()
    {
        result["next_actions"] = serde_json::json!([removal::stop_operation_action(
            project,
            operation,
            "The deletion continues; follow it instead of repeating the removal.",
        )]);
    }
}

/// The current copy of a live operation view: matches finished, their total
/// and the path being copied. Saved views carry none.
pub(crate) fn copy_position(view: &serde_json::Value) -> Option<(u64, u64, &str)> {
    let copying = &view["copying"];
    Some((
        copying["done"].as_u64()?,
        copying["total"].as_u64()?,
        copying["path"].as_str()?,
    ))
}

/// When callers such as MCP tools stop observing. One deadline covers the whole
/// call, so slow admission and earlier items of a batch shorten what follows.
/// `stopped` ends the wait early while the admitted operation continues.
pub(crate) struct Wait<'a> {
    /// `None` when the limit is beyond the clock's range.
    deadline: Option<std::time::Instant>,
    /// When following an admitted operation ends, at most `deadline`.
    follow: Option<std::time::Instant>,
    stopped: &'a (dyn Fn() -> bool + Sync),
}

impl<'a> Wait<'a> {
    pub(crate) fn new(limit: std::time::Duration, stopped: &'a (dyn Fn() -> bool + Sync)) -> Self {
        let deadline = std::time::Instant::now().checked_add(limit);
        Self {
            deadline,
            follow: deadline,
            stopped,
        }
    }

    /// Follows an admitted operation only until `end`. Admission keeps the
    /// whole limit, so work the user took long to confirm still starts.
    #[must_use]
    pub(crate) fn following_until(mut self, end: std::time::Instant) -> Self {
        self.follow = Some(self.deadline.map_or(end, |deadline| deadline.min(end)));
        self
    }

    /// Refuses to start a deletion nobody waits for any more.
    pub(crate) fn admit_deletion(&self) -> Result<()> {
        self.admit(
            "the request was cancelled before a deletion started, so nothing was deleted; a confirmed removal may already have stopped the workspace's running work",
            "the call reached its time limit before a deletion started, so nothing was deleted for this workspace, though a confirmed removal may already have stopped its running work; review it again",
        )
    }

    /// Refuses to start a preparation when the call has no time left to return
    /// its handle, such as the later items of a large batch.
    pub(crate) fn admit_preparation(&self) -> Result<()> {
        self.admit(
            "the request was cancelled before this workspace was recorded, so nothing changed for it",
            "the call reached its time limit before this workspace was recorded, so nothing changed for it; call again for this workspace",
        )
    }

    fn admit(&self, cancelled: &str, expired: &str) -> Result<()> {
        if (self.stopped)() {
            return Err(Error::new("cancelled", cancelled));
        }
        if self
            .deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            return Err(Error::new("wait_expired", expired));
        }
        Ok(())
    }
}

/// Whether the command's operation can outlive it and so needs a manager:
/// explicit `--no-wait`, a confirmed removal, which can queue behind others and
/// must stay cancellable meanwhile, and a confirmed data reset whose caller stops
/// observing at a deadline. Creation and preparation always use a manager.
pub(crate) fn outlives_command(
    command: &crate::interface::cli::Command,
    wait: Option<&Wait<'_>>,
) -> bool {
    use crate::interface::cli::{Command, WorkspaceCommand};
    let Command::Workspace { command } = command else {
        return false;
    };
    match command {
        WorkspaceCommand::Attach { no_wait, .. } => *no_wait,
        WorkspaceCommand::Remove {
            no_wait, confirm, ..
        } => *no_wait || confirm.is_some(),
        WorkspaceCommand::DataReset {
            no_wait, confirm, ..
        } => *no_wait || (wait.is_some() && confirm.is_some()),
        _ => false,
    }
}

/// How long a `--json` command queues behind other Gate removals.
const REMOVAL_QUEUE: std::time::Duration = std::time::Duration::from_mins(10);

/// The time one more attempt can take: Gate waits this long for a busy source,
/// so a queue with less left gives up instead of outliving its caller's limit.
const QUEUE_ATTEMPT: std::time::Duration = std::time::Duration::from_secs(20);

/// One command's wait for its Gate source. A busy source refuses a removal
/// before recording it, so the command repeats the same request until its turn.
/// A caller's [`Wait`] bounds it; a person otherwise waits until Ctrl+C and a
/// script for [`REMOVAL_QUEUE`].
struct RemovalQueue<'a> {
    deadline: Option<std::time::Instant>,
    wait: Option<&'a Wait<'a>>,
}

impl<'a> RemovalQueue<'a> {
    fn new(json: bool, wait: Option<&'a Wait<'a>>) -> Self {
        Self {
            deadline: wait.map_or_else(
                || json.then(|| std::time::Instant::now() + REMOVAL_QUEUE),
                |wait| wait.deadline,
            ),
            wait,
        }
    }

    fn run<T>(&self, call: impl FnMut() -> Result<T>) -> Result<T> {
        use std::sync::atomic::{AtomicBool, Ordering};
        // One notice for the whole command, however many workspaces it removes.
        static ANNOUNCED: AtomicBool = AtomicBool::new(false);
        crate::checkout::gate::queued(
            || {
                if self.deadline.is_none() && !ANNOUNCED.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "hub: waiting for another Gate operation in this project to finish; Ctrl+C stops waiting"
                    );
                }
                Ok(self
                    .deadline
                    .is_some_and(|deadline| std::time::Instant::now() + QUEUE_ATTEMPT >= deadline)
                    || self.wait.is_some_and(|wait| (wait.stopped)()))
            },
            call,
        )
    }
}

pub(crate) fn command(
    cli: &crate::interface::cli::Cli,
    progress: &mut dyn FnMut(&serde_json::Value),
) -> Result<serde_json::Value> {
    command_waiting(cli, Some(progress), None)
}

/// Rejects any multi-item command that bypassed batch dispatch so `.first()`
/// lookups in [`command_waiting`] can never silently drop extra selectors.
fn ensure_single_selector(command: &crate::interface::cli::Command) -> Result<()> {
    use crate::interface::cli::{Command, OperationCommand, ProcessCommand};
    let multi = match command {
        Command::Workspace {
            command: WorkspaceCommand::Create { names, .. },
        } => names.len() > 1,
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    workspace,
                    workspaces,
                    ..
                }
                | WorkspaceCommand::Show {
                    workspace,
                    workspaces,
                }
                | WorkspaceCommand::Prepare {
                    workspace,
                    workspaces,
                    ..
                }
                | WorkspaceCommand::DataReset {
                    workspace,
                    workspaces,
                    ..
                },
        } => workspace.len() + workspaces.len() > 1,
        Command::Process {
            command:
                ProcessCommand::Stop {
                    workspace,
                    execution,
                    ..
                },
        } => workspace.len() > 1 || execution.len() > 1,
        Command::Operation {
            command: OperationCommand::Show { ids } | OperationCommand::Cancel { ids, .. },
        } => ids.len() > 1,
        Command::Agent {
            command:
                crate::features::agents::api::Command::Show { agents, .. }
                | crate::features::agents::api::Command::Stop { agents, .. },
        } => agents.len() > 1,
        _ => false,
    };
    if multi {
        return Err(Error::new(
            "invocation",
            "multiple targets must be dispatched through the multi-item batch path",
        ));
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "CLI mapping shares one bounded operation polling path for registration and runtime commands"
)]
pub(crate) fn command_waiting(
    cli: &crate::interface::cli::Cli,
    mut progress: Option<&mut dyn FnMut(&serde_json::Value)>,
    wait: Option<&Wait<'_>>,
) -> Result<serde_json::Value> {
    use crate::interface::cli::{
        Command, GatewayCommand, ManagerCommand, OperationCommand, ProcessCommand,
    };
    ensure_single_selector(&cli.command)?;
    let outlives = outlives_command(&cli.command, wait);
    let prepares = matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::Create { .. }
                | WorkspaceCommand::Attach { .. }
                | WorkspaceCommand::Prepare { .. }
        }
    );
    let admission = wait.filter(|_| outlives || prepares);
    if let Some(wait) = admission {
        if prepares {
            wait.admit_preparation()?;
        } else {
            wait.admit_deletion()?;
        }
    }
    if let Command::Trace { command } = &cli.command
        && command.all_projects()
    {
        return command.run(None);
    }
    let project = if matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::Create { .. }
        }
    ) {
        project::for_creation(&cli.root, cli.root_explicit)?
    } else {
        location(cli)?
    };
    let root = project.state.clone();
    let queue = RemovalQueue::new(cli.json, wait);
    if matches!(cli.command, Command::Status) {
        return status::inspect(cli, &project);
    }
    // Without a manager, this command's operations run and settle in-process.
    #[cfg(unix)]
    let _local = transport::Local::enter();
    if let Command::Workspace {
        command:
            WorkspaceCommand::Remove {
                workspace,
                workspaces: _,
                removal,
                dry_run,
                confirm,
                request_id,
                no_wait,
                allow_self_stop,
            },
    } = &cli.command
    {
        removal
            .validate()
            .map_err(|message| Error::new("invocation", message))?;
        if *dry_run {
            if removal.chosen()
                || confirm.is_some()
                || request_id.is_some()
                || *no_wait
                || *allow_self_stop
            {
                return Err(Error::new(
                    "invocation",
                    "remove --dry-run cannot combine --keep, --discard-changes, --forget, confirmation, request IDs, --no-wait or --allow-self-stop",
                ));
            }
            return assessment::inspect(
                cli,
                &root,
                &select(&root, workspace.first().map(String::as_str))?,
                &queue,
            );
        }
    }
    #[cfg(unix)]
    match &cli.command {
        Command::Manager {
            command: ManagerCommand::Status,
        } => return client::controls::manager_status(&root),
        Command::Manager {
            command: ManagerCommand::Stop,
        } => return client::controls::shutdown(&root),
        Command::Manager {
            command: ManagerCommand::Drain,
        } => return client::controls::drain(&root, progress, wait),
        Command::Process {
            command: ProcessCommand::Stats { selection },
        } => {
            return request(
                &root,
                Action::ComposeRead {
                    selection: container_selection(&root, selection)?,
                    query: crate::execution::compose::Query::Stats,
                },
                false,
            );
        }
        Command::Process {
            command:
                ProcessCommand::Logs {
                    workspace,
                    execution: Some(execution),
                    target,
                    service,
                    since,
                    tail,
                    stream,
                    cursor,
                    limit,
                    ..
                },
        } => {
            return request(
                &root,
                Action::ComposeRead {
                    selection: crate::execution::compose::Selection {
                        workspace: select(&root, workspace.as_deref())?,
                        execution: execution.clone(),
                        target: target.clone(),
                        service: service.clone(),
                    },
                    query: crate::execution::compose::Query::Logs {
                        since: since.clone(),
                        tail: *tail,
                        stream: stream.clone(),
                        cursor: cursor.clone(),
                        limit: *limit,
                    },
                },
                false,
            );
        }
        Command::Process {
            command:
                ProcessCommand::Stop {
                    execution,
                    allow_self_stop,
                    check_replacement,
                    ..
                },
        } if !execution.is_empty() => {
            let execution = &execution[0];
            let assessment = if *check_replacement {
                let assessment =
                    check_compose_replacement(&root, execution, cli.config.as_deref())?;
                crate::execution::compose::require_replacement(&assessment)?;
                Some(assessment)
            } else {
                None
            };
            let mut result = client::controls::stop(&root, execution, cli.json, *allow_self_stop)?;
            if let Some(assessment) = assessment {
                result["replacement"] = assessment;
            }
            return Ok(result);
        }
        Command::Process {
            command:
                ProcessCommand::Stop {
                    workspace,
                    request_id,
                    allow_self_stop,
                    ..
                },
        } => {
            let workspace = select(&root, workspace.first().map(String::as_str))?;
            let result = caller::stop(
                &root,
                caller::Action::Workspace {
                    workspace,
                    request_id: request_id.clone().map_or_else(model::id, Ok)?,
                    reviewed_stops: None,
                },
                *allow_self_stop,
            )?;
            return wait_for_stopped_executions(&root, result, cli.json);
        }
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    workspace,
                    removal,
                    confirm,
                    no_wait: false,
                    allow_self_stop,
                    request_id,
                    ..
                },
        } => {
            let workspace = select(&root, workspace.first().map(String::as_str))?;
            if let Some(result) = queue.run(|| {
                close_from_inside(
                    &root,
                    &workspace,
                    removal,
                    confirm.as_deref(),
                    *allow_self_stop,
                    request_id.as_deref(),
                )
            })? {
                return Ok(result);
            }
        }
        _ => {}
    }
    if matches!(
        cli.command,
        Command::Manager {
            command: ManagerCommand::Start
        }
    ) {
        serve(&root)?;
        return Ok(serde_json::json!({"stopped":true}));
    }
    let workspace_collection = |name: &str, workspace: Option<&str>, page| {
        select(&root, workspace).map(|workspace| Action::Collection {
            name: name.into(),
            workspace: Some(workspace),
            page,
            filters: crate::features::task::filter::Filters::default(),
            removed: false,
            details: false,
        })
    };
    let action = match &cli.command {
        Command::Manager {
            command:
                ManagerCommand::Blocker {
                    command: crate::interface::cli::BlockerCommand::List { page },
                },
        } => Action::Collection {
            name: "manager_blocker_list".into(),
            workspace: None,
            page: page.clone(),
            filters: crate::features::task::filter::Filters::default(),
            removed: false,
            details: false,
        },
        Command::Agent {
            command:
                crate::features::agents::api::Command::Report {
                    kind,
                    text,
                    selection,
                },
        } => {
            let workspace = select(&root, selection.workspace.as_deref())?;
            let mut input = crate::features::agents::messages::report(workspace, kind, text)?;
            input.project = Some(project.root.clone());
            crate::features::task::coordination::action("agent_report".into(), input)
        }
        #[cfg(target_os = "macos")]
        Command::Agent {
            command: crate::features::agents::api::Command::Interrupt { execution },
        } => return client::agent_terminal::control::interrupt(&root, execution),
        #[cfg(target_os = "macos")]
        Command::Agent {
            command:
                crate::features::agents::api::Command::Answer {
                    execution,
                    question,
                    option,
                },
        } => return client::agent_terminal::control::answer(&root, execution, question, option),
        Command::Agent { command } => {
            if let crate::features::agents::api::Command::Start {
                tags,
                resume,
                end_on_done,
                ..
            } = command
            {
                if !tags.is_empty() {
                    return Err(Error::new(
                        "invalid_arguments",
                        "Launch tags are supported for Hub-managed terminals and foreground relays",
                    ));
                }
                if resume.is_some() || *end_on_done {
                    return Err(Error::new(
                        "invalid_arguments",
                        "resume and end_on_done are supported only for a terminal Hub opens itself: use macOS, omit host and name an agent kind Hub can start",
                    ));
                }
            }
            let (name, mut input) = command.input()?;
            input.project = Some(project.root.clone());
            // The registry is read only for a command that names one agent.
            let named = input
                .id
                .as_deref()
                .map(|id| storage::Store::snapshot(&root).map(|state| (id, state)))
                .transpose()?;
            if input.workspace.is_empty() {
                input.workspace = match named.as_ref().and_then(|(id, state)| {
                    crate::features::agents::read::execution_workspace(state, id)
                }) {
                    Some(workspace) => workspace.to_owned(),
                    None => select(&root, None)?,
                };
            }
            #[cfg(target_os = "macos")]
            if name == "agent_message"
                && let Some((id, state)) = &named
                && crate::features::agents::read::execution_workspace(state, id)
                    == Some(
                        &crate::execution::coordination::select_workspace(state, &input.workspace)?
                            .id,
                    )
            {
                if let Some(execution) = crate::features::agents::read::live_terminal(state, id) {
                    return client::agent_terminal::message(&root, state, execution, &input);
                }
                if crate::features::agents::read::is_ended(state, id) {
                    return Err(client::agent_terminal::ended());
                }
            }
            if crate::features::agents::api::read_only(name) {
                let mut value = crate::features::agents::read::inspect(&root, name, &input)?;
                storage::assessment::decorate(&root, &mut value)?;
                return Ok(value);
            }
            // A kind Hub cannot start needs no manager: only its terminal command.
            if name == "agent_start"
                && let Some(value) = crate::features::agents::read::start_fallback(&root, &input)?
            {
                return Ok(value);
            }
            Action::Agent {
                name: name.into(),
                input: Box::new(input),
            }
        }
        Command::Report { command } => return command.run(&root),
        Command::Trace { command } => return command.run(Some(&root)),
        Command::Planning(command) => {
            let (name, mut input) = command.input()?;
            input.project = Some(project.root.clone());
            let task_summary = crate::features::task::coordination::is_summary(&name, &input);
            if input.all {
                if name != "task_step_next" || !input.workspace.is_empty() {
                    return Err(Error::new(
                        "task_invalid",
                        "--all is only valid for task step next without a workspace",
                    ));
                }
            } else if input.workspace.is_empty() && !(cfg!(unix) && task_summary) {
                input.workspace = select(&root, None)?;
            }
            if crate::features::task::api::read_only(&name) {
                let mut value = crate::features::task::coordination::inspect(&root, &name, &input)?;
                storage::assessment::decorate(&root, &mut value)?;
                return Ok(value);
            }
            crate::features::task::coordination::action(name, input)
        }
        // Keeping every resource without forgetting is a plain registration removal.
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    workspace,
                    removal,
                    confirm,
                    request_id,
                    ..
                },
        } if !removal.selection().is_empty() => {
            let workspace = select(&root, workspace.first().map(String::as_str))?;
            if let Some(confirm) = confirm
                && !nothing_to_stop(&root, &workspace, removal.reviewed_stops.as_deref())?
            {
                stop_before_removal(
                    &root,
                    &workspace,
                    &removal.selection(),
                    confirm,
                    removal.reviewed_stops.as_deref(),
                    cli.json,
                    &queue,
                )?;
            }
            Action::Cleanup {
                workspace,
                selection: removal.selection(),
                confirm: confirm.clone(),
                request_id: request_id.clone().map_or_else(model::id, Ok)?,
            }
        }
        Command::Process {
            command: ProcessCommand::Stop { execution, .. },
        } if !execution.is_empty() => Action::StopExecution {
            execution: execution[0].clone(),
            reason: None,
        },
        Command::Process {
            command: ProcessCommand::Forget { execution, confirm },
        } => Action::ForgetExecution {
            execution: execution.clone(),
            confirm: confirm.clone(),
        },
        Command::Process {
            command:
                ProcessCommand::Stop {
                    workspace,
                    request_id,
                    ..
                },
        } => Action::StopWorkspace {
            workspace: select(&root, workspace.first().map(String::as_str))?,
            request_id: request_id.clone().map_or_else(model::id, Ok)?,
        },
        Command::Process {
            command:
                ProcessCommand::Logs {
                    workspace,
                    service,
                    operation,
                    stream,
                    cursor,
                    limit,
                    tail,
                    ..
                },
        } => Action::LogPage {
            workspace: select(&root, workspace.as_deref())?,
            service: service.clone(),
            operation: operation.clone(),
            stream: stream.clone(),
            cursor: cursor.clone(),
            limit: *limit,
            tail: *tail,
        },
        Command::Workspace {
            command:
                WorkspaceCommand::Create {
                    initial,
                    names,
                    path,
                    branch,
                    existing_branch,
                    from,
                    source,
                    copy_source,
                    no_fetch,
                    repo_from,
                    request_id,
                    provider,
                    no_copy,
                    ..
                },
        } => {
            let name = names
                .first()
                .ok_or_else(|| Error::new("invocation", "select at least one workspace"))?;
            let (settings, uses_gate) =
                creation_settings(&project.root, cli.config.as_deref(), provider.as_deref())?;
            Action::Create {
                selection: Some(crate::checkout::base::Request {
                    base: settings.base.clone(),
                    bases: settings.bases.clone(),
                    no_fetch: *no_fetch,
                    caller: cli.root.canonicalize()?,
                    source: source.clone(),
                    copy_source: copy_source.clone(),
                    default_copy_source: settings.copy_source.clone(),
                }),
                initial: initial.normalized()?,
                name: name.clone(),
                project: project.root.clone(),
                destination: match path {
                    Some(path) => path.clone(),
                    None => default_destination(&project.root, name, uses_gate, settings.location)?,
                },
                branch: existing_branch
                    .clone()
                    .or_else(|| branch.clone())
                    .unwrap_or_else(|| name.clone()),
                new_branch: existing_branch.is_none(),
                revision: from.clone(),
                repo_from: repo_from.clone(),
                request_id: request_id.clone().map_or_else(model::id, Ok)?,
                gate: uses_gate,
                copy: if *no_copy {
                    Vec::new()
                } else {
                    settings.copy_patterns()
                },
            }
        }
        Command::Workspace {
            command:
                WorkspaceCommand::Prepare {
                    workspace,
                    operation,
                    generation,
                    from,
                    repo_from,
                    request_id,
                    ..
                },
        } => {
            let (workspace, operation, generation) = crate::checkout::preparation::pin(
                &root,
                workspace.first().map(String::as_str),
                operation.as_deref(),
                generation.as_deref(),
            )?;
            let selection = model::PreparationRequest {
                operation,
                generation,
                from: from.clone(),
                repo_from: repo_from.clone(),
            };
            let request_id = match request_id {
                Some(id) => id.clone(),
                None => crate::checkout::preparation::request_id(&selection)?,
            };
            Action::Prepare {
                workspace,
                selection,
                request_id,
            }
        }
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    workspace,
                    request_id,
                    ..
                },
        } => Action::Remove {
            workspace: select(&root, workspace.first().map(String::as_str))?,
            delete_checkout: false,
            discard_changes: false,
            confirm: None,
            request_id: request_id.clone().map_or_else(model::id, Ok)?,
        },
        Command::Workspace {
            command:
                WorkspaceCommand::DataReset {
                    workspace,
                    confirm,
                    request_id,
                    ..
                },
        } => Action::DataReset {
            workspace: select(&root, workspace.first().map(String::as_str))?,
            confirm: confirm.clone(),
            request_id: request_id.clone().map_or_else(model::id, Ok)?,
        },
        Command::Workspace {
            command:
                WorkspaceCommand::Attach {
                    initial,
                    name,
                    path,
                    request_id,
                    provider,
                    ..
                },
        } => Action::Attach {
            initial: initial.normalized()?,
            name: name.clone(),
            project: project.root.clone(),
            checkout: path.clone(),
            request_id: request_id.clone().map_or_else(model::id, Ok)?,
            gate: provider == "gate",
        },
        Command::Workspace {
            command:
                WorkspaceCommand::List {
                    removed,
                    filters,
                    page,
                    details,
                },
        } => Action::Collection {
            name: "workspace_list".into(),
            workspace: None,
            page: page.clone(),
            filters: filters.clone(),
            removed: *removed,
            details: *details,
        },
        Command::Process {
            command:
                ProcessCommand::List {
                    workspace,
                    page,
                    running,
                },
        } => {
            let name = if *running {
                "process_list_running"
            } else {
                "process_list"
            };
            workspace_collection(name, workspace.as_deref(), page.clone())?
        }
        Command::Operation {
            command: OperationCommand::List { workspace, page },
        } => workspace_collection("operation_list", workspace.as_deref(), page.clone())?,
        Command::Workspace {
            command: WorkspaceCommand::Show { workspace, .. },
        } => Action::Status {
            workspace: select(&root, workspace.first().map(String::as_str))?,
        },
        Command::Operation {
            command: OperationCommand::Show { ids },
        } => Action::Operation {
            operation: ids
                .first()
                .ok_or_else(|| Error::new("invocation", "select at least one operation"))?
                .clone(),
        },
        Command::Operation {
            command:
                OperationCommand::Cancel {
                    ids,
                    generation,
                    reason,
                },
        } => Action::Cancel {
            operation: ids
                .first()
                .ok_or_else(|| Error::new("invocation", "select at least one operation"))?
                .clone(),
            generation: generation.clone(),
            reason: reason.clone(),
            origin: model::Origin::current(),
        },
        Command::Manager { .. } => Action::Ping,
        Command::Process {
            command: ProcessCommand::Gateway { command },
        } => match command {
            GatewayCommand::Enable { port } => Action::GatewayEnable { port: *port },
            GatewayCommand::Disable => Action::GatewayDisable,
            GatewayCommand::Status => Action::GatewayStatus,
        },
        Command::Process {
            command: ProcessCommand::Url { workspace, page },
        } => workspace_collection("process_url", workspace.as_deref(), page.clone())?,
        _ => return Err(Error::new("invocation", "not a workspace command")),
    };
    if let Action::Create {
        name,
        request_id,
        gate: true,
        ..
    } = &action
    {
        model::creation_arguments(name, request_id)?;
    }
    // Inspection may start an existing owner's transport, but never initializes
    // an absent state profile. A manager status probe never launches a process.
    let launch = matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::Attach { .. } | WorkspaceCommand::Create { .. }
        } | Command::Process {
            command: ProcessCommand::Gateway {
                command: GatewayCommand::Enable { .. }
            }
        }
    ) || (root.join("format.json").exists()
        && !matches!(cli.command, Command::Manager { .. }));
    let mut result =
        queue.run(|| request_with(&root, action.clone(), launch, !outlives, admission))?;
    // An in-process operation ends with this command, so it is always followed
    // to its outcome and Ctrl+C ends it like any interrupted owner.
    #[cfg(unix)]
    let local = transport::local_active();
    #[cfg(not(unix))]
    let local = false;
    let stop = matches!(
        cli.command,
        Command::Process {
            command: ProcessCommand::Stop { .. }
        }
    );
    if stop && (result.get("execution").is_some() || result["stop_requested"] == true) {
        return wait_for_stopped_executions(&root, result, cli.json);
    }
    // Confirmed deletion may take longer than registration or startup admission.
    let cleanup = matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::Remove {
                confirm: Some(_),
                no_wait: false,
                ..
            } | WorkspaceCommand::DataReset {
                confirm: Some(_),
                no_wait: false,
                ..
            }
        }
    );
    let mut polled_preparation = false;
    if cleanup
        || (!cli.json && stop)
        || matches!(
            cli.command,
            Command::Workspace {
                command: WorkspaceCommand::Attach { no_wait: false, .. }
                    | WorkspaceCommand::Create { no_wait: false, .. }
                    | WorkspaceCommand::Prepare { no_wait: false, .. }
            }
        )
    {
        // Scripts get a bounded wait; a person waits for the outcome and may
        // stop waiting with Ctrl+C, which leaves the operation running.
        let deadline = if !cli.json || local {
            None
        } else if let Some(wait) = wait {
            wait.follow
        } else {
            Some(
                std::time::Instant::now()
                    + std::time::Duration::from_secs(if cleanup { 120 } else { 5 }),
            )
        };
        // A reporting wait backs off while nothing changes; a short script
        // wait keeps its fine-grained polling.
        let mut delay = std::time::Duration::from_millis(if deadline.is_some() && wait.is_none() {
            10
        } else {
            100
        });
        let interrupted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(unix)]
        if deadline.is_none() && !local {
            signal_hook::flag::register(
                signal_hook::consts::SIGINT,
                std::sync::Arc::clone(&interrupted),
            )?;
        }
        if let Some(report) = progress.as_mut() {
            report(&result);
        }
        while (result["recovery_pending"] == true
            || result["forget_pending"] == true
            || matches!(
                result["operation"]["phase"].as_str(),
                Some("accepted" | "effect_pending")
            ))
            && deadline.is_none_or(|deadline| std::time::Instant::now() < deadline)
        {
            if interrupted.load(std::sync::atomic::Ordering::SeqCst)
                || wait.is_some_and(|wait| (wait.stopped)())
            {
                result["detached"] = serde_json::json!(true);
                break;
            }
            std::thread::sleep(deadline.map_or(delay, |deadline| {
                delay.min(deadline.saturating_duration_since(std::time::Instant::now()))
            }));
            let operation = result["operation"]["id"]
                .as_str()
                .ok_or_else(|| Error::new("protocol_frame", "operation handle missing"))?
                .into();
            let next = request(&root, Action::OperationProgress { operation }, false)?;
            if wait.is_some() {
                delay = if waiting_changed(&result, &next) {
                    std::time::Duration::from_millis(100)
                } else {
                    (delay * 2).min(std::time::Duration::from_secs(1))
                };
            }
            result = next;
            polled_preparation = result.get("preparation").is_some();
            if let Some(report) = progress.as_mut() {
                report(&result);
            }
        }
    }
    #[cfg(unix)]
    if cleanup || outlives {
        follow_pending(&mut result, project::root_of(&root));
    }
    refresh_preparation(&mut result, polled_preparation, |operation| {
        request(&root, Action::Operation { operation }, false)
    })?;
    // Claude Code keeps a record for each folder it ran in, and Hub records
    // its trust there for a checkout it created. Remove the deleted checkout's
    // record from this caller's profile, the one its agent starts used.
    // Only when this confirmed request's own operation deleted the checkout:
    // the removed-workspace record says `deleted` forever, and a later
    // workspace may own that folder by the time its record is forgotten.
    #[cfg(target_os = "macos")]
    if let Command::Workspace {
        command: WorkspaceCommand::Remove {
            confirm: Some(_), ..
        },
    } = &cli.command
        && let deleted = &result["operation"]["cleanup"]["results"]["checkout"]
        && deleted["deleted"].as_u64().unwrap_or(0) + deleted["absent"].as_u64().unwrap_or(0) > 0
        && deleted["failed"].as_array().is_none_or(Vec::is_empty)
        && let Some(checkout) = result["workspace"]["checkout"].as_str().map(Path::new)
        && let Err(error) = crate::features::agents::claude::profile::forget_checkout(checkout)
    {
        result["claude_profile_error"] =
            serde_json::json!({"code":error.code,"message":error.message});
    }
    // Current-workspace listings omit saved removal records unless requested.
    if matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::List { removed: false, .. }
        }
    ) {
        result["tombstones"] = serde_json::json!([]);
    }
    if let Command::Workspace {
        command: WorkspaceCommand::Remove { removal, .. },
    } = &cli.command
        && !removal.selection().is_empty()
    {
        assessment::outcomes(
            &mut result,
            removal.selection().data,
            project::root_of(&root),
        );
    }
    // A remove saved from inside the workspace waits for its session to exit.
    #[cfg(unix)]
    if matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::Show { .. }
        }
    ) && result["closure"].is_null()
        && let Some(id) = result["id"].as_str()
    {
        match direct::observation(&root, id) {
            Ok(Some(observation)) => {
                result["closure"] = observation.clone();
                if matches!(
                    observation["state"].as_str(),
                    Some("awaiting_session_exit" | "removing")
                ) {
                    result["closing"] = observation;
                }
            }
            Ok(None) => {}
            Err(error) => {
                result["closing_observation"] = serde_json::json!({"state":"unknown","code":error.code,"message":error.message});
            }
        }
    }
    observe_shield(&cli.command, &mut result);
    storage::assessment::decorate(&root, &mut result)?;
    Ok(result)
}

/// Adds whether Shield enforces the checkout to `workspace show`, to a
/// finished creation and to the operation that a waiting caller follows
/// instead, beside Hub's own agent setup. Shield is asked live, once, so the
/// readiness follows Shield's setup when a person completes it.
fn observe_shield(command: &crate::interface::cli::Command, result: &mut serde_json::Value) {
    use crate::interface::cli::{Command, OperationCommand};
    let view = match command {
        Command::Workspace {
            command: WorkspaceCommand::Show { .. },
        } => result,
        // Attachment runs no Shield setup (an attached folder is the user's
        // own), so it asks Shield nothing; `hub setup` registers its folder
        // this way and reports Shield's setup itself.
        Command::Workspace {
            command:
                WorkspaceCommand::Create { no_wait: false, .. }
                | WorkspaceCommand::Prepare { no_wait: false, .. },
        }
        | Command::Operation {
            command: OperationCommand::Show { .. },
        } if result["operation"]["phase"] == "succeeded" => {
            let Some(workspace) = result.get_mut("workspace") else {
                return;
            };
            workspace
        }
        _ => return,
    };
    // A checkout being deleted has no enforcement to set up.
    if removal::deletes_checkout(&view["removing"]) {
        return;
    }
    // Shield runs independently of the checkout's Hub publication.
    let Some(checkout) = view["checkout"]["path"].as_str().map(Path::new) else {
        return;
    };
    if let Some(report) = crate::integrations::shield::readiness(checkout) {
        view["shield"] = report.view(checkout);
    }
}

fn refresh_preparation(
    result: &mut serde_json::Value,
    polled: bool,
    inspect: impl FnOnce(String) -> Result<serde_json::Value>,
) -> Result<()> {
    if polled
        && result["detached"] != true
        && result["operation"]["phase"] == "succeeded"
        && let Some(operation) = result["operation"]["id"].as_str()
    {
        let observed = inspect(operation.into())?;
        result["preparation"] = observed["preparation"].clone();
        result["workspace"]["preparation"] = observed["workspace"]["preparation"].clone();
    }
    Ok(())
}

/// `remove` from inside one of the workspace's own direct sessions. It stops the
/// workspace's other executions, checks the request and saves it to run when the
/// session exits; with `allow_self_stop` it also ends the session now. A
/// removal that deletes resources returns its preview for confirmation as usual. `None`
/// when this process is not inside the workspace, so ordinary removal applies.
#[cfg(unix)]
fn close_from_inside(
    root: &Path,
    selector: &str,
    removal: &crate::interface::cli::RemovalOptions,
    confirm: Option<&str>,
    allow_self_stop: bool,
    request_id: Option<&str>,
) -> Result<Option<serde_json::Value>> {
    // The workspace closes after this session exits, so its record stays for
    // the session's own result; a later removal by ID forgets it.
    let mut selection = removal.selection();
    selection.history = false;
    let observed = caller::context(root)?;
    if observed["hosting"]
        .as_array()
        .is_some_and(|hosts| !hosts.is_empty())
    {
        let state = storage::Store::snapshot(root)?;
        let selected = crate::execution::coordination::select_workspace(&state, selector).ok();
        if !selected.is_some_and(|workspace| {
            observed["hosting"].as_array().is_some_and(|hosts| {
                hosts
                    .iter()
                    .any(|host| host["workspace_id"] == workspace.id)
            })
        }) {
            return Ok(None);
        }
        if removal.forget {
            return Err(Error::new(
                "invocation",
                "a workspace closed from inside keeps its record; drop --forget, then forget it from outside with hub workspace remove -w WORKSPACE_ID",
            ));
        }
        return transport::caller_request(
            root,
            caller::Request {
                caller_version: 2,
                hints: caller::Hints::inherited(),
                allow_self_stop,
                action: caller::Action::Close {
                    workspace: selector.into(),
                    delete_checkout: false,
                    discard_changes: selection.discard_changes,
                    // Keeping everything is a plain close, as before selections existed.
                    selection: (!selection.is_empty()).then_some(selection),
                    reviewed_stops: removal.reviewed_stops.clone(),
                    confirm: confirm.map(str::to_owned),
                    request_id: request_id.map_or_else(model::id, |id| Ok(id.into()))?,
                },
            },
        )
        .map(Some);
    }
    legacy_close_from_inside(root, selector)
}

#[cfg(unix)]
fn legacy_close_from_inside(root: &Path, selector: &str) -> Result<Option<serde_json::Value>> {
    if !root.join("format.json").exists() {
        return Ok(None);
    }
    let state = storage::Store::snapshot(root)?;
    let Ok(selected) = crate::execution::coordination::select_workspace(&state, selector) else {
        return Ok(None);
    };
    direct::refuse_legacy(root, &selected.id)?;
    Ok(None)
}

/// Whether a removal of `selector` has no running work to stop, now or in its
/// review. The confirmed removal then recomputes the inventory and refuses a
/// changed one or newly started work itself.
fn nothing_to_stop(root: &Path, selector: &str, reviewed: Option<&[String]>) -> Result<bool> {
    let state = storage::Store::snapshot(root)?;
    Ok(reviewed.is_none_or(<[String]>::is_empty)
        && state
            .live_workspace(selector)
            .is_ok_and(|workspace| removal::running_work(&state, &workspace.id).is_empty()))
}

/// Rechecks the review before stopping the workspace's running executions and
/// waits for them to stop before removal admission.
#[cfg(unix)]
fn stop_before_removal(
    root: &Path,
    selector: &str,
    selection: &model::CleanupSelection,
    confirm: &str,
    reviewed_stops: Option<&[String]>,
    bounded: bool,
    queue: &RemovalQueue<'_>,
) -> Result<()> {
    // Stop only the exact workspace the removal resolves, and only while this
    // confirmation still matches its review.
    let preview = queue.run(|| {
        request(
            root,
            Action::Cleanup {
                workspace: selector.into(),
                selection: selection.clone(),
                confirm: None,
                request_id: model::id()?,
            },
            false,
        )
    })?;
    let (Some(digest), Some(workspace)) =
        (preview["digest"].as_str(), preview["workspace_id"].as_str())
    else {
        return Ok(());
    };
    // The manager lists the running work in the same read that computed the
    // digest; nothing to stop needs no second registry read.
    let running = preview["stops"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let project = project::root_of(root);
    // Every refusal names the running work and repeats exactly this removal,
    // never a broader one, as its retry.
    let retry = removal::retry_action(project, workspace, "remove", Some(selection));
    if let Err(changed) = removal::validate_reviewed_stops(&running, reviewed_stops) {
        return Err(removal::running_work_error(
            &changed.code,
            changed.message,
            &running,
            [removal::stop_action(project, workspace), retry],
        ));
    }
    if running.is_empty() {
        // The confirmed removal reports a changed inventory itself.
        return Ok(());
    }
    if digest != confirm {
        return Err(removal::running_work_error(
            "inventory_changed",
            "the workspace's files changed after the removal review, so nothing was stopped or removed; review the removal again. If its running work keeps writing them, stop it with process_stop first",
            &running,
            [removal::stop_action(project, workspace), retry],
        ));
    }
    // Check cleanup-inventory compatibility before stopping running work so an
    // older serving manager is never stopped only to refuse the confirmation.
    transport::require_removal_inventory(root)?;
    // The review above can outlast the call; then nobody waits for this stop.
    queue.wait.map_or(Ok(()), Wait::admit_deletion)?;
    let result = caller::stop(
        root,
        caller::Action::Workspace {
            workspace: workspace.into(),
            request_id: model::id()?,
            reviewed_stops: reviewed_stops.map(<[String]>::to_vec),
        },
        false,
    )?;
    // The stop is accepted: a refusal from here on must point at it.
    let operation = result["operation"]["id"].as_str().map(str::to_owned);
    let follow = |prerequisites: &str| {
        operation.as_deref().map_or_else(
            || removal::stop_action(project, workspace),
            |operation| removal::stop_operation_action(project, operation, prerequisites),
        )
    };
    let stopped = match wait_for_stopped_executions(root, result, bounded) {
        Ok(stopped) => stopped,
        Err(error) => {
            return Err(removal::running_work_error(
                "runtime_active",
                format!(
                    "the workspace's stop was accepted but could not be observed ({}: {}), so nothing was removed; follow the stop, then review the removal again",
                    error.code, error.message
                ),
                &running,
                [follow("Wait until the stop succeeds."), retry],
            ));
        }
    };
    match stopped["stop_outcome"].as_str() {
        Some("stopped") => Ok(()),
        Some("recovery_required") => Err(removal::running_work_error(
            "runtime_active",
            "the workspace's stop needs recovery, so nothing was removed; inspect the stop and recover its executions, then review the removal again",
            &running,
            [
                follow(
                    "The stop settles as recovery_required; resolve the blockers it reports before retrying.",
                ),
                retry,
            ],
        )),
        outcome => Err(removal::running_work_error(
            "runtime_active",
            format!(
                "the workspace's running work did not stop in time ({}), so nothing was removed; wait for the stop to finish, then review the removal again",
                outcome.unwrap_or("unknown"),
            ),
            &running,
            [follow("Wait until the stop succeeds."), retry],
        )),
    }
}

#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "matches the Unix signature")]
fn stop_before_removal(
    _: &Path,
    _: &str,
    _: &model::CleanupSelection,
    _: &str,
    _: Option<&[String]>,
    _: bool,
    _: &RemovalQueue<'_>,
) -> Result<()> {
    Ok(())
}

fn wait_for_stopped_executions(
    root: &Path,
    mut result: serde_json::Value,
    bounded: bool,
) -> Result<serde_json::Value> {
    use serde_json::{Value, json};
    let ids: Vec<String> = result["execution"]["id"].as_str().map_or_else(
        || {
            result["executions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        },
        |id| vec![id.into()],
    );
    let deadline = bounded.then(|| std::time::Instant::now() + std::time::Duration::from_secs(5));
    loop {
        let mut pending = false;
        let mut uncertain = false;
        for execution in &ids {
            let observed = request(
                root,
                Action::Execution {
                    execution: execution.clone(),
                },
                false,
            )?;
            let phase = observed["execution"]["phase"].as_str().unwrap_or("unknown");
            pending |= !matches!(
                phase,
                "succeeded" | "failed" | "cancelled" | "recovery_required" | "cleanup_blocked"
            );
            uncertain |= matches!(phase, "recovery_required" | "cleanup_blocked");
            if result.get("execution").is_some() {
                result = observed;
            }
        }
        if !pending || deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            result["stop_outcome"] = json!(if uncertain {
                "recovery_required"
            } else if pending {
                "pending"
            } else {
                "stopped"
            });
            return Ok(result);
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

fn creation_settings(
    root: &Path,
    config: Option<&Path>,
    provider: Option<&str>,
) -> Result<(crate::features::configuration::model::Checkout, bool)> {
    let settings = checkout_settings(root, config)?;
    let uses_gate = gate_provider(root, settings.as_ref(), provider)?;
    Ok((settings.unwrap_or_default(), uses_gate))
}

#[cfg(all(test, unix))]
pub(crate) fn default_checkout(
    root: &Path,
    config: Option<&Path>,
    name: &str,
    provider: Option<&str>,
) -> Result<PathBuf> {
    let (settings, uses_gate) = creation_settings(root, config, provider)?;
    default_destination(root, name, uses_gate, settings.location)
}

/// The project's statically parsed checkout settings; nothing runs.
fn checkout_settings(
    root: &Path,
    config: Option<&Path>,
) -> Result<Option<crate::features::configuration::model::Checkout>> {
    if !crate::features::configuration::location::configured(root, config) {
        return Ok(None);
    }
    let config =
        crate::features::configuration::load_at(root, config, &std::collections::BTreeMap::new())
            .map_err(|error| Error::new("runtime_configuration", error.to_string()))?;
    Ok(Some(config.recipe.checkout.clone()))
}

/// Whether `create` uses Gate: an explicit `--provider`, else `checkout.provider`
/// in the project configuration, else whether the project is a Gate worktree.
pub(crate) fn gate(root: &Path, config: Option<&Path>, provider: Option<&str>) -> Result<bool> {
    let settings = if provider.is_some() {
        None
    } else {
        checkout_settings(root, config)?
    };
    gate_provider(root, settings.as_ref(), provider)
}

fn gate_provider(
    root: &Path,
    settings: Option<&crate::features::configuration::model::Checkout>,
    provider: Option<&str>,
) -> Result<bool> {
    use crate::features::configuration::model::Provider;
    if let Some(provider) = provider {
        return Ok(provider == "gate");
    }
    match settings.map(|checkout| &checkout.provider) {
        None => Ok(project::gate_project(root)),
        Some(Provider::Git) => Ok(false),
        Some(Provider::Gate) => Ok(true),
        Some(Provider::Directory) => Err(Error::new(
            "creation_arguments",
            "the checkout provider in hub.yml is directory; register folders with hub workspace attach NAME PATH",
        )),
    }
}

pub(crate) fn plain_folder(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The default checkout for `create NAME`: `<repository>-NAME` beside the
/// repository's working root, or `<source>/.gate/worktrees/NAME` for the nested
/// Gate layout. Gate checks and creates its own container.
fn default_destination(
    root: &Path,
    name: &str,
    gate: bool,
    location: crate::features::configuration::model::Location,
) -> Result<PathBuf> {
    use crate::features::configuration::model::Location;
    model::workspace_name(name)?;
    if !plain_folder(name) {
        return Err(Error::new(
            "creation_arguments",
            "the name is not a plain folder name; pass --path",
        ));
    }
    let top = match (gate, location) {
        (true, Location::Gate) => {
            return Ok(crate::checkout::gate::container(&root.canonicalize()?).join(name));
        }
        (true, Location::Sibling) => root.canonicalize()?,
        (false, Location::Gate) => {
            return Err(Error::new(
                "creation_arguments",
                "checkout.location gate needs the Gate provider. Pass --path or --provider gate",
            ));
        }
        (false, Location::Sibling) => {
            let [top, _] = crate::checkout::git::source_boundaries(root)?;
            top.path
        }
    };
    let parent = top.parent().ok_or_else(|| {
        Error::new(
            "creation_arguments",
            "the repository has no parent folder; pass --path",
        )
    })?;
    let repository = top
        .file_name()
        .map_or_else(|| "checkout".into(), |n| n.to_string_lossy().into_owned());
    let mut component = format!("{repository}-{name}");
    if component.len() > 255 {
        let suffix = crate::interface::hash::digest(component.as_bytes());
        let mut end = 238;
        while !component.is_char_boundary(end) {
            end -= 1;
        }
        component.truncate(end);
        component.push('-');
        component.push_str(&suffix[..16]);
    }
    Ok(parent.join(component))
}

/// Parses `run --set-env` values before any manager request; the manager's
/// recipe validation then refuses reserved or unsupported names.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn run_overrides(
    values: &[String],
) -> Result<std::collections::BTreeMap<String, String>> {
    crate::overrides(values).map_err(|error| Error::new("invocation", error.to_string()))
}

/// Runs foreground and streaming commands that manage their own output and status.
#[expect(
    clippy::too_many_lines,
    reason = "one match dispatches every streaming and terminal command"
)]
pub(crate) fn interactive(cli: &crate::interface::cli::Cli) -> Result<(serde_json::Value, u8)> {
    let root = state_root(cli)?;
    #[cfg(unix)]
    {
        use crate::interface::cli::{Command, ProcessCommand};
        // A batch over every workspace reports an empty selection itself.
        if matches!(
            cli.command,
            Command::Shell { .. }
                | Command::Process {
                    command: ProcessCommand::Run { .. }
                        | ProcessCommand::Exec {
                            all_workspaces: false,
                            ..
                        }
                }
        ) {
            storage::require_workspaces(&root)?;
        }
        if let Command::Shell {
            workspace,
            execution,
            shell,
            timeout_ms,
            secret_profile,
            command,
        } = &cli.command
        {
            let argv =
                if command.is_empty() {
                    vec![shell.clone().unwrap_or_else(|| {
                        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
                    })]
                } else {
                    command.clone()
                };
            let workspace = select(&root, workspace.as_deref())?;
            // A shell that borrows no services runs on this terminal.
            return client::attached(
                &root,
                &workspace,
                &argv,
                None,
                *timeout_ms,
                execution.as_deref(),
                cli.config.as_deref(),
                true,
                !std::io::IsTerminal::is_terminal(&std::io::stdin()),
                secret_profile.as_deref(),
            );
        }
        let Command::Process { command } = &cli.command else {
            return Err(Error::new("invocation", "not a command invocation"));
        };
        match command {
            ProcessCommand::Pause {
                selection,
                timeout_ms,
                request_id,
            }
            | ProcessCommand::Resume {
                selection,
                timeout_ms,
                request_id,
                ..
            } => {
                let selected = container_selection(&root, selection)?;
                let step = if let ProcessCommand::Resume { wait_ready, .. } = command {
                    crate::execution::compose::MemberStep::Resume {
                        wait_ready: *wait_ready,
                    }
                } else {
                    crate::execution::compose::MemberStep::Pause
                };
                let member = member_control(&root, &selected, step)?;
                client::targets::ad_hoc(
                    &root,
                    &selected.workspace,
                    &["docker".into()],
                    None,
                    *timeout_ms,
                    request_id.as_deref(),
                    Some(&selected.execution),
                    cli.config.as_deref(),
                    !cli.json,
                    Some(&member),
                )
            }
            ProcessCommand::Run {
                workspace,
                targets,
                request_id,
                detach,
                show_private,
                set_env,
            } => client::targets::run(
                &root,
                &select(&root, workspace.as_deref())?,
                targets,
                request_id.as_deref(),
                *detach,
                &run_overrides(set_env)?,
                cli.config.as_deref(),
                !cli.json,
                *show_private,
            ),
            ProcessCommand::Exec {
                all_workspaces: true,
                dry_run,
                jobs,
                timeout_ms,
                command,
                ..
            } => client::batch_exec::run(
                &root,
                &client::batch_exec::Options {
                    argv: command,
                    config: cli.config.as_deref(),
                    timeout_ms: *timeout_ms,
                    dry_run: *dry_run,
                    jobs: *jobs,
                    json: cli.json,
                },
            ),
            // Without borrowed services, a request ID or captured JSON output,
            // nothing needs a supervisor: run the command on this terminal.
            ProcessCommand::Exec {
                workspace,
                execution: None,
                target: None,
                service: None,
                cwd,
                timeout_ms,
                request_id: None,
                command,
                ..
            } if !cli.json => client::attached(
                &root,
                &select(&root, workspace.as_deref())?,
                command,
                cwd.as_deref(),
                *timeout_ms,
                None,
                cli.config.as_deref(),
                false,
                !(std::io::IsTerminal::is_terminal(&std::io::stdin())
                    && std::io::IsTerminal::is_terminal(&std::io::stdout())
                    && std::io::IsTerminal::is_terminal(&std::io::stderr())),
                None,
            ),
            ProcessCommand::Exec {
                workspace,
                execution: Some(execution),
                target: Some(target),
                service: Some(service),
                timeout_ms,
                request_id,
                command,
                ..
            } => client::targets::ad_hoc(
                &root,
                &select(&root, workspace.as_deref())?,
                &["docker".into()],
                None,
                *timeout_ms,
                request_id.as_deref(),
                Some(execution),
                cli.config.as_deref(),
                !cli.json,
                Some(&crate::execution::compose::MemberRequest {
                    target: target.clone(),
                    service: Some(service.clone()),
                    steps: vec![crate::execution::compose::MemberStep::Exec(command.clone())],
                }),
            ),
            ProcessCommand::Restart {
                workspace,
                execution,
                target,
                service: None,
                timeout_ms,
                request_id,
                ..
            } => client::targets::restart(
                &root,
                &select(&root, workspace.as_deref())?,
                execution,
                target,
                *timeout_ms,
                request_id.as_deref(),
            ),
            ProcessCommand::Restart {
                workspace,
                execution,
                target,
                service: Some(service),
                wait_ready,
                timeout_ms,
                request_id,
            }
            | ProcessCommand::Recreate {
                workspace,
                execution,
                target,
                service,
                wait_ready,
                timeout_ms,
                request_id,
            } => client::targets::ad_hoc(
                &root,
                &select(&root, workspace.as_deref())?,
                &["docker".into()],
                None,
                *timeout_ms,
                request_id.as_deref(),
                Some(execution),
                cli.config.as_deref(),
                !cli.json,
                Some(&crate::execution::compose::MemberRequest {
                    target: target.clone(),
                    service: Some(service.clone()),
                    steps: vec![if matches!(command, ProcessCommand::Recreate { .. }) {
                        crate::execution::compose::MemberStep::Recreate {
                            wait_ready: *wait_ready,
                        }
                    } else {
                        crate::execution::compose::MemberStep::Restart {
                            wait_ready: *wait_ready,
                        }
                    }],
                }),
            ),
            ProcessCommand::Exec {
                workspace,
                execution,
                cwd,
                timeout_ms,
                request_id,
                command,
                target: None,
                service: None,
                ..
            } => client::targets::ad_hoc(
                &root,
                &select(&root, workspace.as_deref())?,
                command,
                cwd.as_deref(),
                *timeout_ms,
                request_id.as_deref(),
                execution.as_deref(),
                cli.config.as_deref(),
                !cli.json,
                None,
            ),
            ProcessCommand::Logs {
                workspace,
                service,
                operation,
                stream,
                follow,
                cursor,
                limit,
                execution,
                target,
                since,
                tail,
            } => {
                let workspace = select(&root, workspace.as_deref())?;
                if let Some(execution) = execution {
                    return follow_container(
                        &root,
                        &crate::execution::compose::Selection {
                            workspace,
                            execution: execution.clone(),
                            target: target.clone(),
                            service: service.clone(),
                        },
                        since.as_deref(),
                        *tail,
                        stream,
                        (cursor.as_deref(), *limit),
                        cli.json,
                    );
                }
                if let (Some(operation), false) = (operation, *follow) {
                    return operation_tail(&root, &workspace, operation, stream, cli.json);
                }
                client::follow(
                    &root,
                    &workspace,
                    service.as_deref(),
                    operation.as_deref(),
                    stream,
                    cli.json,
                    (cursor.as_deref(), *limit, *tail),
                )
            }
            _ => Err(Error::new("invocation", "not a command invocation")),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (cli, root);
        Err(Error::new(
            "unsupported_platform",
            "commands require a Unix host",
        ))
    }
}

#[cfg(unix)]
fn container_selection(
    root: &Path,
    selection: &crate::interface::cli::ContainerSelection,
) -> Result<crate::execution::compose::Selection> {
    Ok(crate::execution::compose::Selection {
        workspace: select(root, selection.workspace.as_deref())?,
        execution: selection.execution.clone(),
        target: selection.target.clone(),
        service: selection.service.clone(),
    })
}

/// CLI and MCP controls resolve the same frozen target before command admission.
#[cfg(unix)]
pub(crate) fn member_control(
    root: &Path,
    selection: &crate::execution::compose::Selection,
    step: crate::execution::compose::MemberStep,
) -> Result<crate::execution::compose::MemberRequest> {
    let value = request(
        root,
        Action::ComposeRead {
            selection: selection.clone(),
            query: crate::execution::compose::Query::Select,
        },
        false,
    )?;
    Ok(crate::execution::compose::MemberRequest {
        target: value["target"]
            .as_str()
            .ok_or_else(|| Error::new("compose_target", "target selection missing"))?
            .into(),
        service: selection.service.clone(),
        steps: vec![step],
    })
}

#[cfg(unix)]
fn follow_container(
    root: &Path,
    selection: &crate::execution::compose::Selection,
    since: Option<&str>,
    tail: Option<u64>,
    stream: &str,
    page: (Option<&str>, Option<u64>),
    json: bool,
) -> Result<(serde_json::Value, u8)> {
    let mut started = false;
    let read = |cursor: Option<&str>| {
        request(
            root,
            Action::ComposeRead {
                selection: selection.clone(),
                query: crate::execution::compose::Query::Logs {
                    since: since.map(str::to_owned),
                    tail,
                    stream: stream.into(),
                    cursor: cursor.map(str::to_owned),
                    limit: page.1,
                },
            },
            false,
        )
    };
    client::follow_pages(
        &selection.workspace,
        json,
        page.0,
        std::time::Duration::from_millis(500),
        |cursor| match read(cursor) {
            Ok(value) => {
                started = true;
                Ok(value)
            }
            Err(error)
                if started
                    && matches!(
                        error.code.as_str(),
                        "execution_missing" | "compose_not_running"
                    ) =>
            {
                Ok(serde_json::json!({"bytes":"","running":false,"next_cursor":null}))
            }
            Err(error) => Err(error),
        },
    )
}

/// `process logs --operation` without `--follow`: a bounded tail like a service's,
/// printed as its raw bytes or as one JSON result.
#[cfg(unix)]
fn operation_tail(
    root: &Path,
    workspace: &str,
    operation: &str,
    stream: &str,
    json: bool,
) -> Result<(serde_json::Value, u8)> {
    let (bytes, truncated) =
        owned::TailReader::new(root).tail(workspace, None, Some(operation), stream, 64 * 1024)?;
    if json {
        return Ok((
            serde_json::json!({"workspace":workspace,"operation":operation,"stream":stream,
                "tail_only":truncated,"text":String::from_utf8_lossy(&bytes)}),
            0,
        ));
    }
    std::io::Write::write_all(&mut std::io::stdout(), &bytes)?;
    Ok((serde_json::json!({"streamed":true}), 0))
}

/// Resolves an explicit selector, or the one registered checkout containing the
/// current directory. Ambiguity refuses rather than guessing a workspace.
pub(crate) fn select(root: &Path, explicit: Option<&str>) -> Result<String> {
    if let Some(workspace) = explicit {
        return Ok(workspace.to_owned());
    }
    select_directory(root, project::working_directory()?)
}

pub(crate) fn select_directory(root: &Path, here: PathBuf) -> Result<String> {
    // Selection needs committed IDs and paths only, without reports, repository
    // observations or replaying durable history when a manager is available.
    // Without one, selection reads committed records and starts nothing.
    let selected = request(
        root,
        Action::SelectWorkspace {
            directory: here,
            routing: false,
        },
        false,
    )?;
    selected["workspace"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::new("protocol_frame", "workspace selection handle missing"))
}

/// The registered ID of the workspace [`select`] names, so work confirmed later
/// cannot reach a new workspace that reuses its name. A removed workspace's ID stays
/// as given for the command's own tombstone result.
pub(crate) fn select_id(root: &Path, explicit: Option<&str>) -> Result<String> {
    let Some(selector) = explicit else {
        return select(root, None);
    };
    select_in(&storage::Store::snapshot(root)?, selector)
}

/// [`select_id`] for an explicit selector in a registry the caller already read.
pub(crate) fn select_in(state: &model::Registry, selector: &str) -> Result<String> {
    match crate::execution::coordination::select_workspace(state, selector) {
        Ok(workspace) => Ok(workspace.id),
        Err(_) if state.workspaces.contains_key(selector) => Ok(selector.to_owned()),
        Err(error) => Err(error),
    }
}

pub(crate) fn sync_secrets(
    cli: &crate::interface::cli::Cli,
    workspace: Option<&str>,
    target: &str,
    file: &str,
) -> Result<serde_json::Value> {
    if cli.config.is_some() {
        return Err(Error::new(
            "secret_configuration",
            "secret sync requires the workspace's default configuration",
        ));
    }
    let root = state_root(cli)?;
    let id = select_id(&root, workspace)?;
    let state = storage::Store::snapshot(&root)?;
    let workspace = crate::execution::coordination::select_workspace(&state, &id)?;
    crate::execution::secrets::sync_file(
        (project::root_of(&root), &workspace.project_id),
        &workspace.checkout,
        target,
        file,
    )
}

pub(crate) fn selection_view(
    state: &model::Registry,
    here: &Path,
    routing: bool,
) -> Result<serde_json::Value> {
    let id = select_registered(state, here)?;
    let mut selection = serde_json::json!({"workspace":id});
    if routing {
        selection["address"] = serde_json::json!(state.address(&state.workspaces[&id]));
        selection["gateway_configured"] = serde_json::json!(state.gateway_port.is_some());
    }
    Ok(selection)
}

pub(crate) fn select_registered(state: &model::Registry, here: &Path) -> Result<String> {
    let containing: Vec<_> = state
        .workspaces
        .values()
        .filter(|workspace| workspace.removal.is_none())
        .filter_map(|workspace| {
            let path = &workspace.checkout.path;
            here.starts_with(path)
                .then(|| (path.components().count(), workspace.id.as_str()))
        })
        .collect();
    // A workspace stored inside another workspace's checkout, such as a Hub workspace in its
    // source's .gate/worktrees, wins over the enclosing checkout. Selection is by
    // recorded path, so a missing or replaced inner checkout is still selected
    // and reports its own condition instead of falling back to its source.
    let deepest = containing.iter().map(|(depth, _)| *depth).max();
    let matches: Vec<_> = containing
        .into_iter()
        .filter(|(depth, _)| Some(*depth) == deepest)
        .map(|(_, id)| id)
        .collect();
    // Retained managed checkouts keep their link after removal. Their deeper
    // binding still refuses, even when the project root is now registered.
    let removed = state
        .workspaces
        .values()
        .filter(|workspace| {
            let Some(removal) = &workspace.removal else {
                return false;
            };
            let path = &workspace.checkout.path;
            let managed = workspace.provider == "git"
                || state
                    .operations
                    .get(&workspace.operation_id)
                    .and_then(|operation| operation.arguments.as_ref())
                    .is_some_and(engine::creates_gate_workspace);
            here.starts_with(path)
                && managed
                && removal.checkout != "deleted"
                && deepest.is_none_or(|depth| path.components().count() > depth)
        })
        .max_by_key(|workspace| workspace.checkout.path.components().count());
    if let Some(removed) = removed {
        let mut error = Error::new(
            "workspace_removed",
            format!(
                "this checkout belongs to removed workspace {}; delete what it kept with hub workspace remove {}, or name another workspace",
                removed.id, removed.id
            ),
        );
        error
            .context
            .insert("workspace_id".into(), serde_json::json!(removed.id));
        return Err(error);
    }
    match matches.as_slice() {
        [one] => Ok((*one).to_owned()),
        [] => Err(Error::new(
            "workspace_selection",
            "no registered checkout contains the current directory; name a workspace",
        )),
        _ => Err(Error::new(
            "workspace_selection",
            "several workspaces contain the current directory; name one",
        )),
    }
}

/// The project `cli` selects or discovers. Creating or attaching a workspace
/// can establish a project, so an explicit folder names it exactly.
pub(crate) fn location(cli: &crate::interface::cli::Cli) -> Result<project::Location> {
    use crate::interface::cli::{Command, WorkspaceCommand};
    let establishes = matches!(
        cli.command,
        Command::Workspace {
            command: WorkspaceCommand::Create { .. } | WorkspaceCommand::Attach { .. }
        }
    );
    if cli.root_explicit && establishes {
        project::exact(&cli.root)
    } else {
        project::locate(&cli.root, cli.root_explicit)
    }
}

/// The project state of the project `cli` selects or discovers.
pub(crate) fn state_root(cli: &crate::interface::cli::Cli) -> Result<PathBuf> {
    Ok(location(cli)?.state)
}

pub(crate) fn request(root: &Path, action: Action, launch: bool) -> Result<serde_json::Value> {
    request_with(root, action, launch, true, None)
}

#[cfg(unix)]
pub(crate) fn check_compose_replacement(
    root: &Path,
    execution: &str,
    config: Option<&Path>,
) -> Result<serde_json::Value> {
    let check = |environment| {
        request(
            root,
            Action::CheckReplacement {
                execution: execution.into(),
                environment,
                config: config.map(Path::to_path_buf),
            },
            false,
        )
    };
    let view = check(None)?;
    match view.get("keys") {
        Some(keys) => check(Some(client::inherited(keys)?)),
        None => Ok(view),
    }
}

/// Whether the profile's manager answers, without starting one.
#[cfg(unix)]
pub(crate) fn manager_available(root: &Path) -> bool {
    client::controls::status(root).is_ok()
}

/// [`request`], where `local` false keeps the work in a manager so it can
/// continue after this command returns. `wait` bounds the admission; a
/// request it cuts off is looked up by its ID.
fn request_with(
    root: &Path,
    action: Action,
    launch: bool,
    local: bool,
    wait: Option<&Wait<'_>>,
) -> Result<serde_json::Value> {
    #[cfg(unix)]
    return transport::request_waiting(root, action, launch, local, wait).map(|mut value| {
        crate::checkout::gate::public_view(&mut value);
        value
    });
    #[cfg(not(unix))]
    {
        let _ = (root, action, launch, local, wait);
        Err(Error::new(
            "unsupported_platform",
            "workspace management requires a Unix host",
        ))
    }
}

pub(crate) fn serve(root: &Path) -> Result<()> {
    #[cfg(unix)]
    return transport::serve(root);
    #[cfg(not(unix))]
    {
        let _ = root;
        Err(Error::new(
            "unsupported_platform",
            "workspace management requires a Unix host",
        ))
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
