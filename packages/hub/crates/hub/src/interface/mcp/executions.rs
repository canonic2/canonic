//! Executions this connection owns: foreground `process_run` and
//! `process_exec`, `process_stop` and operation output tails.
//!
//! Owners are held until `process_stop` releases them, their execution ends or
//! the connection closes; dropping an owner lets the manager stop the execution.

use super::commands::Arguments;
use super::envelopes;
use crate::interface::cli::Cli;
use crate::workspaces;
#[cfg(unix)]
use crate::workspaces::owned;
use canonic_mcp_kit::stdio::Context;
use serde_json::Value;
#[cfg(any(unix, test))]
use serde_json::json;
use std::path::Path;
#[cfg(unix)]
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Mutex, PoisonError},
};
use std::{
    thread,
    time::{Duration, Instant},
};

/// How often waits re-read execution and registry state.
const POLL: Duration = Duration::from_millis(50);
/// The longest wait between observations while the manager answers offline.
const OFFLINE_POLL: Duration = Duration::from_secs(1);
/// The default `process_run` readiness wait.
#[cfg(unix)]
pub(super) const DEFAULT_WAIT_MS: u64 = 120_000;
/// The default `process_exec` command deadline.
#[cfg(unix)]
pub(super) const DEFAULT_EXEC_TIMEOUT_MS: u64 = 600_000;
#[cfg(unix)]
const DEFAULT_OUTPUT_BYTES: u64 = 16_384;

#[cfg(windows)]
pub(super) fn run(
    _: &Owners,
    _: &Path,
    _: &Value,
    _: &Context,
    _: Option<workspaces::ManagerImage<'_>>,
) -> Value {
    unsupported()
}
#[cfg(windows)]
pub(super) fn exec(_: &workspaces::project::Location, _: &Value, _: &Context) -> Value {
    unsupported()
}
#[cfg(windows)]
fn unsupported() -> Value {
    envelopes::failure(
        2,
        "unsupported_platform",
        "Foreground execution is not supported by Hub's runtime on this host",
    )
}
#[cfg(windows)]
pub(super) fn restart(_: &Path, _: &Value, _: &Context) -> Value {
    unsupported()
}
#[cfg(windows)]
pub(super) fn stop(_: &Owners, _: &Path, cli: &Cli, _: &Value) -> Value {
    crate::envelope(cli)
}

/// Bounded step observations, never a completion percentage: at most 32
/// notifications per call, each different from the one before. Executions send
/// fixed messages, which keep recipe names, command output and errors out of
/// notifications.
#[derive(Default)]
pub(super) struct Phases {
    last: Option<String>,
    count: u32,
}

impl Phases {
    pub(super) fn emit(&mut self, message: &str, mut send: impl FnMut(f64, &str)) {
        if self.last.as_deref() == Some(message) || self.count >= 32 {
            return;
        }
        self.last = Some(message.to_owned());
        self.count += 1;
        send(f64::from(self.count), message);
    }

    #[cfg(any(unix, test))]
    fn observe(&mut self, result: &Value, send: impl FnMut(f64, &str)) {
        if result["live"] == false {
            return;
        }
        let message = match result["execution"]["phase"].as_str() {
            Some("accepted" | "planning") => "Starting execution",
            Some("waiting") => "Waiting for dependencies and readiness",
            Some("stopping") => "Cleaning up execution resources",
            Some("running") if ready(result) => "Services ready",
            Some("running") => {
                if result["instances"].as_array().is_some_and(|instances| {
                    instances.iter().any(|instance| {
                        instance["kind"] == "service"
                            && matches!(instance["phase"].as_str(), Some("preparing" | "starting"))
                    })
                }) {
                    "Waiting for service readiness"
                } else {
                    "Executing"
                }
            }
            _ => return,
        };
        self.emit(message, send);
    }
}

pub(super) fn report(context: &Context) -> impl FnMut(f64, &str) + '_ {
    |count, message| {
        context.progress(count, None, Some(message));
    }
}

/// A client-provided execution ID is unique only within its project.
#[cfg(unix)]
type OwnerKey = (PathBuf, String);

/// Foreground owners held by this connection, by project state root and execution ID.
#[derive(Default)]
#[cfg(unix)]
pub(super) struct Owners(Mutex<BTreeMap<OwnerKey, owned::Owned>>);

#[derive(Default)]
#[cfg(windows)]
pub(super) struct Owners;

#[cfg(unix)]
impl Owners {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<OwnerKey, owned::Owned>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hold(&self, root: &Path, owner: owned::Owned) {
        // A retry's channel cannot replace the manager's original owner.
        self.lock()
            .entry((root.to_path_buf(), owner.execution().to_owned()))
            .or_insert(owner);
    }

    /// Releases one execution's owner; the manager stops it if it still runs.
    fn release(&self, root: &Path, execution: String) {
        self.lock().remove(&(root.to_path_buf(), execution));
    }

    /// Releases committed terminal owners; a connected owner outlives a
    /// temporary loss of coordinator observations.
    fn prune(&self, root: &Path) {
        let held: Vec<_> = self
            .lock()
            .keys()
            .filter(|(project, _)| project == root)
            .cloned()
            .collect();
        for key in held {
            let result = owned::execution(root, &key.1);
            let connected = self.lock().get(&key).is_some_and(owned::Owned::connected);
            let keep = match result {
                Ok(result) => {
                    !finished(&result) || (owned::pending_projection(&result) && connected)
                }
                Err(_) => connected,
            };
            if !keep {
                self.lock().remove(&key);
            }
        }
    }
}

/// Starts targets owned by this connection, or detached, and waits for readiness.
#[cfg(unix)]
pub(super) fn run(
    owners: &Owners,
    root: &Path,
    arguments: &Value,
    context: &Context,
    image: Option<workspaces::ManagerImage<'_>>,
) -> Value {
    let get = Arguments(arguments);
    let workspace = match workspaces::select(root, get.text("workspace").as_deref()) {
        Ok(workspace) => workspace,
        Err(error) => return envelopes::workspace_error(&error),
    };
    let targets = get.strings("targets");
    let request_id = get.text("request_id");
    let overrides = match workspaces::run_overrides(&get.strings("set_env")) {
        Ok(overrides) => overrides,
        Err(error) => return envelopes::workspace_error(&error),
    };
    let mut phases = Phases::default();
    phases.emit("Starting execution", report(context));
    let wait_ms = get.integer("wait_ms");
    let show_private = get.flag("show_private");
    if get.flag("detach") {
        let mut result = match owned::detach(
            root,
            &workspace,
            &targets,
            request_id.as_deref(),
            show_private,
            &overrides,
            get.path("config").as_deref(),
            image,
        ) {
            Ok(result) => result,
            Err(error) => return envelopes::workspace_error(&error),
        };
        let Some(wait_ms) = wait_ms else {
            owned::add_run_output(root, &workspace, &mut result, show_private);
            return envelopes::success(2, result);
        };
        let execution = result["execution"]["id"]
            .as_str()
            .expect("admitted execution ID")
            .to_owned();
        if let Err(envelope) = wait_for_run(root, &mut result, wait_ms, context, phases, || {
            owned::execution(root, &execution)
        }) {
            result["wait_error"] = envelope["error"].clone();
        }
        owned::add_run_output(root, &workspace, &mut result, show_private);
        return run_view(result, "manager");
    }
    owners.prune(root);
    let (mut result, owner) = match owned::run(
        root,
        &workspace,
        &targets,
        request_id.as_deref(),
        show_private,
        &overrides,
        get.path("config").as_deref(),
        image,
    ) {
        Ok(admitted) => admitted,
        Err(error) => return envelopes::workspace_error(&error),
    };
    let waited = wait_for_run(
        root,
        &mut result,
        wait_ms.unwrap_or(DEFAULT_WAIT_MS),
        context,
        phases,
        || owner.observe(root),
    );
    match waited {
        Ok(()) => {
            if !finished(&result) {
                owners.hold(root, owner);
            }
            owned::add_run_output(root, &workspace, &mut result, show_private);
            run_view(result, "connection")
        }
        Err(envelope) => {
            if context.check().is_err() {
                return cancelled();
            }
            owners.hold(root, owner);
            envelope
        }
    }
}

#[cfg(unix)]
fn wait_for_run(
    root: &Path,
    result: &mut Value,
    wait_ms: u64,
    context: &Context,
    mut phases: Phases,
    mut read: impl FnMut() -> workspaces::Result<Value>,
) -> Result<(), Value> {
    let until = wait_until(wait_ms, context);
    let mut delay = POLL;
    phases.observe(result, report(context));
    while !finished(result) && !ready(result) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if context.check().is_err() {
            return Err(wait_cancelled());
        }
        thread::sleep(delay.min(left));
        if context.check().is_err() {
            return Err(wait_cancelled());
        }
        match read() {
            // A saved view cannot show progress: poll more slowly while the
            // manager drains, and stop once it is gone.
            Ok(next) if owned::pending_projection(&next) || unsettled_offline(&next) => {
                if !workspaces::manager_available(root) {
                    return Err(manager_gone());
                }
            }
            Ok(next) if next != *result => {
                *result = next;
                phases.observe(result, report(context));
                delay = POLL;
                continue;
            }
            Err(error) if error.code != "manager_handover" => {
                return Err(envelopes::workspace_error(&error));
            }
            _ => {}
        }
        delay = (delay * 2).min(OFFLINE_POLL);
    }
    Ok(())
}

fn wait_until(wait_ms: u64, context: &Context) -> Instant {
    Instant::now()
        + Duration::from_millis(wait_ms).min(
            context
                .control()
                .remaining()
                .saturating_sub(super::WAIT_MARGIN),
        )
}

/// Observe a durable operation without taking ownership of it or starting a manager.
pub(super) fn wait_for_operation(root: &Path, arguments: &Value, context: &Context) -> Value {
    let get = Arguments(arguments);
    let operation = get.required("id");
    let until = wait_until(get.integer("wait_ms").unwrap_or(0), context);
    let mut delay = POLL;
    let mut phases = Phases::default();
    loop {
        if context.check().is_err() {
            return wait_cancelled();
        }
        let view = match workspaces::request(
            root,
            workspaces::Action::Operation {
                operation: operation.clone(),
            },
            false,
        ) {
            Ok(view) => view,
            Err(error) => return envelopes::workspace_error(&error),
        };
        let phase = view["phase"]
            .as_str()
            .or_else(|| view["operation"]["phase"].as_str());
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || !matches!(phase, Some("accepted" | "effect_pending")) {
            return envelopes::success(2, view);
        }
        #[cfg(unix)]
        if view["observation"] == "offline" && !workspaces::manager_available(root) {
            return envelopes::success(2, view);
        }
        phases.emit("Waiting for operation to settle", report(context));
        thread::sleep(delay.min(left));
        delay = (delay * 2).min(OFFLINE_POLL);
    }
}

fn wait_cancelled() -> Value {
    envelopes::failure(2, "cancelled", "the request ended before the wait finished")
}

#[cfg(unix)]
fn run_view(mut result: Value, owner: &str) -> Value {
    if finished(&result) {
        result["exit_status"] = json!(owned::exit_status(&result));
    } else {
        result["ready"] = json!(ready(&result));
        result["owner"] = json!(owner);
    }
    envelopes::success(2, result)
}

/// Runs one command owned by this connection and returns its status and output tails.
#[cfg(unix)]
pub(super) fn exec(
    project: &workspaces::project::Location,
    arguments: &Value,
    context: &Context,
) -> Value {
    let linked = project
        .linked_checkout
        .as_ref()
        .filter(|_| arguments["project"].is_string() && !arguments["workspace"].is_string());
    exec_inner(&project.state, arguments, context, "exec", linked)
}

#[cfg(unix)]
pub(super) fn restart(root: &Path, arguments: &Value, context: &Context) -> Value {
    if arguments.get("service").is_none() {
        let get = Arguments(arguments);
        let (Some(execution), Some(target)) = (get.text("execution"), get.text("target")) else {
            return envelopes::failure(2, "invocation", "restart requires execution and target");
        };
        let workspace = match workspaces::select(root, get.text("workspace").as_deref()) {
            Ok(workspace) => workspace,
            Err(error) => return envelopes::workspace_error(&error),
        };
        return match workspaces::client::wait_for_restart(
            root,
            &workspace,
            &execution,
            &target,
            get.integer("timeout_ms"),
            get.text("request_id").as_deref(),
            || context.check().is_err(),
        ) {
            Ok((result, 0)) => envelopes::success(2, result),
            Ok((result, _)) => {
                let mut error =
                    serde_json::from_value::<workspaces::Error>(result["wait_error"].clone())
                        .unwrap_or_else(|_| {
                            workspaces::Error::new(
                                "restart_incomplete",
                                crate::interface::output::restart_summary(&result),
                            )
                        });
                error
                    .context
                    .insert("operation_id".into(), result["operation"]["id"].clone());
                error.context.insert(
                    "operation_phase".into(),
                    result["operation"]["phase"].clone(),
                );
                envelopes::workspace_error(&error)
            }
            Err(error) => envelopes::workspace_error(&error),
        };
    }
    exec_inner(root, arguments, context, "restart", None)
}

pub(super) fn control(root: &Path, arguments: &Value, context: &Context, resume: bool) -> Value {
    #[cfg(unix)]
    {
        exec_inner(
            root,
            arguments,
            context,
            if resume { "resume" } else { "pause" },
            None,
        )
    }
    #[cfg(windows)]
    {
        let _ = (root, arguments, context, resume);
        unsupported()
    }
}

#[cfg(unix)]
fn container_command(
    root: &Path,
    workspace: &str,
    arguments: &Value,
    operation: &str,
) -> Result<Option<crate::execution::compose::MemberRequest>, Value> {
    let get = Arguments(arguments);
    let binding = get.text("execution");
    let container = if matches!(operation, "pause" | "resume") {
        let Some(execution) = binding else {
            return Err(envelopes::failure(2, "invocation", "execution required"));
        };
        let selection = crate::execution::compose::Selection {
            workspace: workspace.into(),
            execution,
            target: get.text("target"),
            service: get.text("service"),
        };
        let step = if operation == "pause" {
            crate::execution::compose::MemberStep::Pause
        } else {
            crate::execution::compose::MemberStep::Resume {
                wait_ready: get.flag("wait_ready"),
            }
        };
        match workspaces::member_control(root, &selection, step) {
            Ok(member) => Some(member),
            Err(error) => return Err(envelopes::workspace_error(&error)),
        }
    } else if operation == "restart"
        || arguments.get("target").is_some()
        || arguments.get("service").is_some()
    {
        let (Some(target), Some(service), Some(_)) =
            (get.text("target"), get.text("service"), binding.as_deref())
        else {
            return Err(envelopes::workspace_error(&workspaces::Error::new(
                "invocation",
                "container operations require execution, target and service",
            )));
        };
        Some(crate::execution::compose::MemberRequest {
            target,
            service: Some(service),
            steps: vec![if operation == "restart" {
                crate::execution::compose::MemberStep::Restart {
                    wait_ready: arguments["wait_ready"] == true,
                }
            } else {
                crate::execution::compose::MemberStep::Exec(get.strings("command"))
            }],
        })
    } else {
        None
    };
    Ok(container)
}

#[cfg(unix)]
fn exec_inner(
    root: &Path,
    arguments: &Value,
    context: &Context,
    operation: &str,
    linked: Option<&workspaces::project::LinkedCheckout>,
) -> Value {
    let get = Arguments(arguments);
    let workspace = match linked {
        Some(linked) => linked_exec_workspace(root, linked),
        None => workspaces::select(root, get.text("workspace").as_deref()),
    };
    let workspace = match workspace {
        Ok(workspace) => workspace,
        Err(error) => return envelopes::workspace_error(&error),
    };
    let timeout = get.integer("timeout_ms").unwrap_or(DEFAULT_EXEC_TIMEOUT_MS);
    let mut phases = Phases::default();
    phases.emit("Starting execution", report(context));
    let binding = get.text("execution");
    let container = match container_command(root, &workspace, arguments, operation) {
        Ok(container) => container,
        Err(error) => return error,
    };
    let argv = container
        .as_ref()
        .map_or_else(|| get.strings("command"), |_| vec!["docker".into()]);
    let admission = owned::exec(
        root,
        &workspace,
        &argv,
        Some(timeout),
        get.text("request_id").as_deref(),
        binding.as_deref(),
        get.path("config").as_deref(),
        container.as_ref(),
    );
    let (result, owner, tails) = match admission {
        Ok(admitted) => admitted,
        Err(error) => return envelopes::workspace_error(&error),
    };
    phases.observe(&result, report(context));
    let mut result = match wait_for_exec(
        result,
        || {
            let next = owner.observe(root)?;
            phases.observe(&next, report(context));
            Ok(next)
        },
        || context.check().is_err(),
        || !workspaces::manager_available(root),
    ) {
        Ok(result) => result,
        Err(envelope) => return envelope,
    };
    drop(owner);
    result["exit_status"] = json!(owned::exit_status(&result));
    let generation = result["execution"]["roots"]
        .as_object()
        .and_then(|roots| roots.values().next())
        .and_then(Value::as_str)
        .map(str::to_owned);
    let limit = get.integer("output_bytes").unwrap_or(DEFAULT_OUTPUT_BYTES);
    if let Some(generation) = generation {
        for stream in ["stdout", "stderr"] {
            result[stream] = match tails.tail(&workspace, None, Some(&generation), stream, limit) {
                Ok((bytes, truncated)) => output(&bytes, truncated),
                Err(error) => json!({"error": error}),
            };
        }
    }
    envelopes::success(2, result)
}

#[cfg(unix)]
fn linked_exec_workspace(
    root: &Path,
    linked: &workspaces::project::LinkedCheckout,
) -> workspaces::Result<String> {
    // A copied link can still name a live workspace. Check its path and the
    // server's default against the same committed registry.
    let state = workspaces::storage::Store::snapshot(root)?;
    if !state
        .workspaces
        .get(&linked.workspace_id)
        .is_some_and(|workspace| {
            workspace.removal.is_none() && workspace.checkout.path == linked.path
        })
    {
        return Err(workspaces::Error::new(
            "workspace_link",
            "The project path does not match its registered workspace checkout. Pass workspace explicitly to select a registered checkout.",
        ));
    }

    let here = workspaces::selection_directory()?;
    match workspaces::select_registered(&state, &here) {
        Ok(selected) if selected == linked.workspace_id => Ok(selected),
        _ => {
            let mut error = workspaces::Error::new(
                "workspace_required",
                "The server's working directory does not select the checkout named by project. Pass workspace explicitly.",
            );
            error
                .context
                .insert("workspace_id".into(), json!(linked.workspace_id));
            Err(error)
        }
    }
}

/// Keep the command's caller-owned channel alive while observing completion.
/// Transport interruptions do not establish that the command failed. A saved
/// (offline) view cannot show progress, so polling slows while the manager
/// drains and ends when `gone` reports it stopped. A saved view that shows
/// the execution settled is its outcome.
#[cfg(any(unix, test))]
fn wait_for_exec(
    mut result: Value,
    mut read: impl FnMut() -> workspaces::Result<Value>,
    mut interrupted: impl FnMut() -> bool,
    mut gone: impl FnMut() -> bool,
) -> Result<Value, Value> {
    let mut delay = POLL;
    while !finished(&result) {
        if interrupted() {
            return Err(cancelled());
        }
        thread::sleep(delay);
        match read() {
            Ok(next) if unsettled_offline(&next) => {
                if gone() {
                    return Err(manager_gone());
                }
                delay = (delay * 2).min(OFFLINE_POLL);
            }
            Ok(next) => {
                delay = if next == result {
                    (delay * 2).min(OFFLINE_POLL)
                } else {
                    POLL
                };
                result = next;
            }
            Err(error)
                if matches!(
                    error.code.as_str(),
                    "manager_capacity"
                        | "manager_handover"
                        | "manager_draining"
                        | "manager_unavailable"
                        | "io_error"
                        | "protocol_frame"
                ) =>
            {
                delay = (delay * 2).min(OFFLINE_POLL);
            }
            Err(error) => return Err(envelopes::workspace_error(&error)),
        }
    }
    Ok(result)
}

/// Stops through the CLI command, then releases this connection's owner.
#[cfg(unix)]
pub(super) fn stop(owners: &Owners, root: &Path, cli: &Cli, arguments: &Value) -> Value {
    let envelope = crate::envelope(cli);
    if envelope["ok"] != true {
        return envelope;
    }
    match Arguments(arguments).text("execution") {
        Some(execution) => owners.release(root, execution),
        None => owners.prune(root),
    }
    envelope
}

/// Whether a view came from saved state, because the manager did not answer,
/// and shows the execution still unsettled. A settled phase in saved state is
/// committed, so it is the outcome even after the manager exits.
#[cfg(any(unix, test))]
fn unsettled_offline(result: &Value) -> bool {
    result["live"] == false && !finished(result)
}

/// The outcome when the manager stops before the execution settles.
#[cfg(any(unix, test))]
fn manager_gone() -> Value {
    envelopes::workspace_error(&workspaces::Error::new(
        "manager_unavailable",
        "the manager stopped before the execution finished, so its outcome is unknown; inspect it with status before retrying",
    ))
}

#[cfg(any(unix, test))]
fn finished(result: &Value) -> bool {
    matches!(
        result["execution"]["phase"].as_str(),
        Some("succeeded" | "failed" | "cancelled" | "recovery_required")
    )
}

/// Whether the execution is running and every root is a service whose
/// instance is ready, as the manager requires before `exec` may borrow it.
#[cfg(any(unix, test))]
fn ready(result: &Value) -> bool {
    if result["execution"]["phase"] != "running" {
        return false;
    }
    let Some(roots) = result["execution"]["roots"]
        .as_object()
        .filter(|roots| !roots.is_empty())
    else {
        return false;
    };
    let instances = result["instances"].as_array();
    roots.values().all(|generation| {
        instances.into_iter().flatten().any(|instance| {
            instance["id"] == *generation
                && instance["kind"] == "service"
                && instance["phase"] == "ready"
        })
    })
}

#[cfg(unix)]
fn output(bytes: &[u8], truncated: bool) -> Value {
    json!({"text": String::from_utf8_lossy(bytes), "truncated": truncated})
}

#[cfg(any(unix, test))]
fn cancelled() -> Value {
    envelopes::failure(
        2,
        "cancelled",
        "the request ended before the execution finished; this connection released it, so the manager stops it",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_tracks_observed_phases_without_poll_duplicates() {
        let mut phases = Phases::default();
        let mut messages = Vec::new();
        let mut send = |count, message: &str| messages.push((count, message.to_owned()));
        phases.emit("Starting execution", &mut send);
        for phase in [
            "accepted",
            "waiting",
            "waiting",
            "running",
            "stopping",
            "succeeded",
        ] {
            phases.observe(&json!({"execution":{"phase":phase}}), &mut send);
        }
        phases.observe(
            &json!({"execution":{"phase":"running"},"live":false}),
            &mut send,
        );
        assert_eq!(
            messages,
            vec![
                (1.0, "Starting execution".into()),
                (2.0, "Waiting for dependencies and readiness".into()),
                (3.0, "Executing".into()),
                (4.0, "Cleaning up execution resources".into()),
            ]
        );
    }

    #[test]
    fn progress_readiness_is_observed_and_notifications_are_bounded() {
        let mut phases = Phases::default();
        let mut messages = Vec::new();
        let mut view = json!({"execution":{"phase":"running","roots":{"web":"g1"}},
            "instances":[{"id":"g1","kind":"service","phase":"starting"}]});
        phases.observe(&view, |_, message| messages.push(message.to_owned()));
        view["instances"][0]["phase"] = json!("ready");
        phases.observe(&view, |_, message| messages.push(message.to_owned()));
        assert_eq!(
            messages,
            ["Waiting for service readiness", "Services ready"]
        );
        for _ in 0..100 {
            phases.emit("Executing", |_, message| messages.push(message.to_owned()));
            phases.emit("Waiting for service readiness", |_, message| {
                messages.push(message.to_owned());
            });
        }
        assert_eq!(messages.len(), 32);
    }

    #[test]
    fn exec_retries_temporary_status_errors_until_completion() {
        for code in [
            "manager_capacity",
            "manager_draining",
            "manager_unavailable",
            "io_error",
            "protocol_frame",
        ] {
            let running = json!({"execution":{"phase":"running"}});
            let completed = json!({"execution":{"phase":"succeeded"}});
            let mut reads = [
                Err(workspaces::Error::new(code, "temporary status failure")),
                Ok(completed.clone()),
            ]
            .into_iter();
            let result = wait_for_exec(
                running,
                || reads.next().expect("only the planned status reads"),
                || false,
                || false,
            );
            assert_eq!(result, Ok(completed), "{code}");
            assert!(reads.next().is_none());
        }
    }

    #[test]
    fn exec_keeps_waiting_through_offline_views_while_the_manager_answers() {
        let offline = json!({"execution":{"phase":"running"},"live":false});
        let completed = json!({"execution":{"phase":"succeeded"}});
        let mut reads = [Ok(offline.clone()), Ok(offline), Ok(completed.clone())].into_iter();
        let checks = std::cell::Cell::new(0);
        let result = wait_for_exec(
            json!({"execution":{"phase":"running"}}),
            || reads.next().expect("only the planned status reads"),
            || false,
            || {
                checks.set(checks.get() + 1);
                false
            },
        );
        assert_eq!(result, Ok(completed));
        assert_eq!(checks.get(), 2, "each offline view checks the manager");
    }

    #[test]
    fn exec_stops_with_an_explicit_outcome_when_the_manager_is_gone() {
        let mut reads = [Ok(json!({"execution":{"phase":"running"},"live":false}))].into_iter();
        let result = wait_for_exec(
            json!({"execution":{"phase":"running"}}),
            || reads.next().expect("one offline view, then no more reads"),
            || false,
            || true,
        );
        assert_eq!(result, Err(manager_gone()));
        assert!(reads.next().is_none());
    }

    #[test]
    fn exec_returns_a_completion_saved_before_the_manager_exited() {
        let saved = json!({"execution":{"phase":"succeeded"},"live":false});
        let mut reads = [Ok(saved.clone())].into_iter();
        let result = wait_for_exec(
            json!({"execution":{"phase":"running"}}),
            || reads.next().expect("one saved view"),
            || false,
            || true,
        );
        assert_eq!(result, Ok(saved));
        assert!(unsettled_offline(
            &json!({"execution":{"phase":"running"},"live":false})
        ));
        for phase in ["succeeded", "failed", "cancelled", "recovery_required"] {
            assert!(
                !unsettled_offline(&json!({"execution":{"phase":phase},"live":false})),
                "{phase}"
            );
        }
    }

    #[test]
    fn exec_status_retries_still_observe_cancellation_and_deadlines() {
        let reads = std::cell::Cell::new(0);
        let result = wait_for_exec(
            json!({"execution":{"phase":"running"}}),
            || {
                reads.set(reads.get() + 1);
                Err(workspaces::Error::new("manager_capacity", "try again"))
            },
            || reads.get() == 1,
            || false,
        );
        assert_eq!(result, Err(cancelled()));
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn exec_does_not_retry_permanent_status_errors() {
        let error = workspaces::Error::new("protocol_version", "incompatible manager");
        let expected = envelopes::workspace_error(&error);
        let mut reads = [Err(error)].into_iter();
        let result = wait_for_exec(
            json!({"execution":{"phase":"running"}}),
            || reads.next().expect("one permanent failure"),
            || false,
            || false,
        );
        assert_eq!(result, Err(expected));
        assert!(reads.next().is_none());
    }

    #[test]
    fn readiness_needs_every_root_to_be_a_ready_service() {
        let mut result = json!({
            "execution":{"phase":"running","roots":{"web":"g1","api":"g2"}},
            "instances":[{"id":"g1","kind":"service","phase":"ready"},{"id":"g2","kind":"service","phase":"starting"}]
        });
        assert!(!ready(&result));
        assert!(!finished(&result));
        result["instances"][1]["phase"] = json!("ready");
        assert!(ready(&result));
        result["instances"][1]["kind"] = json!("command");
        assert!(!ready(&result));
        result["execution"]["phase"] = json!("failed");
        assert!(finished(&result));
        assert!(!ready(&json!({"execution":{"roots":{}}})));
    }
}
