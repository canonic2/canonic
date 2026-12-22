//! CLI controls that remain usable independently of ordinary IPC versions.

use super::{Duration, Error, Path, Result, Value, json, model};
use crate::workspaces::{
    closure::caller,
    manager::{
        control::{self, Action as Control},
        transport,
    },
    wait_for_stopped_executions,
};
use std::time::Instant;

pub(in crate::workspaces) fn status(root: &Path) -> Result<Value> {
    transport::control(root, &Control::Identity, None)
}

/// No manager runs: none answers, or the Hub directory is too long for one to
/// have ever bound its socket.
fn absent(error: &Error) -> bool {
    matches!(error.code.as_str(), "manager_unavailable" | "socket_path")
}

/// A manager refuses controls once its drain has settled: it owns no work
/// and is exiting, so callers treat it like an absent one.
fn not_serving(error: &Error) -> bool {
    absent(error) || error.code == "manager_draining"
}

/// The observed incarnation stopped accepting controls or was replaced after
/// status. Never retry its mutation against the successor.
fn exit_race(error: &Error) -> bool {
    not_serving(error) || error.code == "stale_manager"
}

/// One page of blockers bounds `manager status`; `total` and `continuation`
/// say when more exist.
const STATUS_BLOCKERS: usize = 16;

/// A manager from an older Hub build refuses Hub's controls; the runtime's
/// built-in controls still reach it.
fn outdated(error: &Error) -> bool {
    error.code == "manager_outdated"
}

/// Status of a manager from an older Hub build, from the runtime's built-in
/// status control, which it answers while draining too. Its blockers keep
/// that build's shape; `waiting` describes its unfinished executions from
/// committed state.
fn older_status(root: &Path) -> Result<Value> {
    let status = transport::built_in(root, "status", None)?;
    let identity = &status["identity"];
    let draining = matches!(
        status["lifetime"]["state"].as_str(),
        Some("draining" | "exiting")
    );
    Ok(json!({
        "manager_id": identity["manager_id"],
        "binary_version": identity["build"],
        "protocol": identity["protocol"],
        "supported_protocol": model::IPC_VERSION,
        "outdated": true,
        "draining": draining,
        "lifecycle": status["lifetime"]["state"],
        "blockers": status["blockers"],
        "waiting": waiting(root),
        // A draining manager needs no further command: it exits once the
        // processes `waiting` names end.
        "recovery_command": (!draining)
            .then(|| crate::workspaces::project::command(root, "manager drain")),
    }))
}

/// What a manager waits for: its unfinished executions, with their
/// workspaces and live processes, read from committed state without
/// reaching the manager. The error when that state cannot be read.
fn waiting(root: &Path) -> Value {
    match crate::workspaces::storage::Store::snapshot(root) {
        Ok(state) => crate::workspaces::manager::processes::waiting(&state),
        Err(error) => json!({"error":{"code":error.code,"message":error.message}}),
    }
}

/// `hub manager status`: identity plus the first bounded blocker page.
pub(in crate::workspaces) fn manager_status(root: &Path) -> Result<Value> {
    let mut identity = match status(root) {
        Err(error) if outdated(&error) => return older_status(root),
        other => other?,
    };
    identity["blockers"] = blockers(|action| transport::control(root, action, None))
        .unwrap_or_else(|error| json!({"error":{"code":error.code,"message":error.message}}));
    identity["blockers_total"] = identity["blockers"]["items_total"].clone();
    identity["blockers_tool"] = json!("manager_blocker_list");
    if let Some(object) = identity["blockers"].as_object_mut() {
        object.remove("continuation");
    }
    Ok(identity)
}

fn blockers(mut request: impl FnMut(&Control) -> Result<Value>) -> Result<Value> {
    let page = request(&Control::BlockerPage {
        page: crate::features::pagination::Arguments {
            cursor: None,
            limit: Some(STATUS_BLOCKERS as u64),
        },
    });
    match page {
        Err(error) if error.code == "manager_control_unsupported" => {
            let mut legacy = request(&Control::Blockers {
                cursor: None,
                limit: STATUS_BLOCKERS,
            })?;
            legacy["items_total"] = legacy["total"].take();
            Ok(legacy)
        }
        other => other,
    }
}

/// How long `hub manager stop` waits for work that already ended to settle.
const SETTLE_WAIT: Duration = Duration::from_secs(10);
const SETTLE_BLOCKERS: usize = 128;

/// What keeps a manager that refused to retire busy.
enum Held {
    /// Work that is still running, or cleanup that needs attention.
    Active,
    /// Only work that already ended, whose cleanup or bookkeeping remains.
    Ending,
    /// Nothing the manager lists: work that settled since the refusal, but
    /// also a request in flight or a handover.
    Unlisted,
}

/// Reads what holds incarnation `manager`. Right after an `agent_run` turn
/// returns, its execution is `stopping` while its generation can still read
/// `starting`, so the execution decides.
fn held(root: &Path, manager: &str, deadline: Instant) -> Held {
    let blockers = Control::Blockers {
        cursor: None,
        limit: SETTLE_BLOCKERS,
    };
    let Ok(page) = transport::observe_manager(root, manager, &blockers, deadline) else {
        return Held::Unlisted;
    };
    let ended = |item: &Value| match item["kind"].as_str() {
        Some("execution") => item["phase"] == "stopping",
        Some("generation") => item["state"] != "recovery_required",
        _ => false,
    };
    match page["items"].as_array() {
        Some(items) if items.is_empty() => Held::Unlisted,
        Some(items) if page["continuation"].is_null() && items.iter().all(ended) => Held::Ending,
        _ => Held::Active,
    }
}

/// `hub manager stop`: retires an idle manager, after a bounded wait for work
/// that already ended to settle; with no manager running, or one exiting after
/// its drain settled, it reports the manager stopped without starting one.
pub(in crate::workspaces) fn shutdown(root: &Path) -> Result<Value> {
    let identity = match status(root) {
        Ok(identity) => identity,
        Err(error) if not_serving(&error) => {
            return Ok(json!({"shutdown":true,"running":false}));
        }
        Err(error) if outdated(&error) => return retire_older(root, error),
        Err(error) => return Err(error),
    };
    let manager = manager_id(&identity)?;
    let retire = Control::RetireIfEmpty {
        manager_id: manager.into(),
    };
    let deadline = Instant::now() + SETTLE_WAIT;
    let mut delay = Duration::from_millis(20);
    // An unlisted hold gets one more attempt, or the whole wait once ended
    // work was seen.
    let (mut ending, mut retried) = (false, false);
    loop {
        let busy = match transport::control(root, &retire, None) {
            Ok(_) => break,
            Err(error) if exit_race(&error) => {
                return Ok(json!({"shutdown":true,"running":false}));
            }
            Err(error) if error.code == "manager_busy" => error,
            Err(error) => return Err(error),
        };
        match held(root, manager, deadline) {
            Held::Ending => ending = true,
            Held::Unlisted if ending || !retried => retried = true,
            Held::Unlisted | Held::Active => return Err(busy),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(busy);
        }
        std::thread::sleep(delay.min(remaining));
        delay = (delay * 2).min(Duration::from_millis(500));
    }
    Ok(
        json!({"shutdown":true,"retained_workspaces":identity["retained_workspaces"],"retained_recovery":identity["retained_recovery"]}),
    )
}

/// `hub manager stop` for a manager from an older Hub build: retires it when
/// idle; one that owns work keeps it and `refusal` names the drain command.
fn retire_older(root: &Path, refusal: Error) -> Result<Value> {
    let older = older_status(root)?;
    match transport::built_in(root, "retire_if_empty", older["manager_id"].as_str()) {
        Ok(reply) if reply["retired"] == true => Ok(json!({"shutdown":true,"running":false})),
        Ok(_) => Err(refusal),
        Err(error) if exit_race(&error) => Ok(json!({"shutdown":true,"running":false})),
        Err(error) => Err(error),
    }
}

/// How long `hub manager drain` waits for the manager to exit.
const DRAIN_WAIT: Duration = Duration::from_mins(1);
const DRAIN_PROGRESS_INTERVAL: Duration = Duration::from_secs(5);
const DRAIN_PROBE_LIMIT: Duration = Duration::from_secs(1);

/// `hub manager drain`: refuses new work, stops the executions the manager
/// owns, finishes admitted work and waits a bounded time for it to exit.
/// With no manager running, it reports the manager stopped; one already
/// exiting after its drain settled is waited for like a drained one.
pub(in crate::workspaces) fn drain(
    root: &Path,
    progress: Option<&mut dyn FnMut(&Value)>,
    wait: Option<&crate::workspaces::Wait<'_>>,
) -> Result<Value> {
    let interrupted = || wait.is_some_and(|wait| (wait.stopped)());
    check_drain_wait(interrupted)?;
    let identity = match status(root) {
        Ok(identity) => {
            // Only a serving manager has executions a drain could stop.
            crate::workspaces::closure::caller::refuse_hosted_drain(root)?;
            check_drain_wait(interrupted)?;
            if let Err(error) = transport::drain(root, manager_id(&identity)?)
                && !exit_race(&error)
            {
                return Err(error);
            }
            identity
        }
        Err(error) if absent(&error) => {
            return Ok(json!({"drained":true,"running":false}));
        }
        // The runtime's own drain stops an older Hub build's work the same way.
        Err(error) if outdated(&error) => {
            crate::workspaces::closure::caller::refuse_hosted_drain(root)?;
            let older = older_status(root)?;
            check_drain_wait(interrupted)?;
            if let Err(error) = transport::built_in(root, "drain", older["manager_id"].as_str())
                && !exit_race(&error)
            {
                return Err(error);
            }
            older
        }
        // Its drain has settled, so any manager that answers later is a successor.
        Err(error) if not_serving(&error) => json!({"manager_id":null}),
        Err(error) => return Err(error),
    };
    let started = Instant::now();
    let deadline = started + DRAIN_WAIT;
    let deadline = wait
        .and_then(|wait| wait.deadline)
        .map_or(deadline, |caller| caller.min(deadline));
    wait_for_drain(root, &identity, started, deadline, interrupted, progress)
}

fn check_drain_wait(interrupted: impl FnOnce() -> bool) -> Result<()> {
    if interrupted() {
        return Err(Error::new("cancelled", "Manager drain wait interrupted"));
    }
    Ok(())
}

fn wait_for_drain(
    root: &Path,
    identity: &Value,
    started: Instant,
    deadline: Instant,
    interrupted: impl Fn() -> bool,
    mut progress: Option<&mut dyn FnMut(&Value)>,
) -> Result<Value> {
    let manager = identity["manager_id"].as_str();
    let sample = |until| {
        manager.map_or(Ok(Value::Null), |manager| {
            blockers(|action| transport::observe_manager(root, manager, action, until))
        })
    };
    let drained = || {
        Ok(
            json!({"drained":true,"running":false,"retained_workspaces":identity["retained_workspaces"]}),
        )
    };
    // Reserve time for a final blocker page while leaving the rest of the
    // budget for exit observation. A short caller wait reserves less time.
    let reserve = (deadline.saturating_duration_since(started) / 10).min(DRAIN_PROBE_LIMIT);
    let report_at = deadline.checked_sub(reserve).unwrap_or(deadline);
    let mut final_blockers = None;
    check_drain_wait(&interrupted)?;
    let mut next_progress = started + DRAIN_PROGRESS_INTERVAL;
    if let Some(report) = progress.as_mut() {
        report(&json!({"manager_drain": "waiting"}));
    }
    let mut delay = Duration::from_millis(20);
    loop {
        check_drain_wait(&interrupted)?;
        let now = Instant::now();
        if now >= deadline {
            return Ok(json!({"drained":false,"running":true,"draining":true,
                "blockers":final_blockers,"waiting":waiting(root)}));
        }
        if now >= report_at && final_blockers.is_none() {
            let observed = sample(deadline);
            check_drain_wait(&interrupted)?;
            if observed
                .as_ref()
                .is_err_and(|error| error.code == "stale_manager")
            {
                return drained();
            }
            final_blockers = Some(observed.unwrap_or(Value::Null));
            continue;
        }
        let until = if final_blockers.is_some() {
            deadline
        } else {
            report_at
        };
        if transport::drain_exited(root, manager, (now + DRAIN_PROBE_LIMIT).min(until))
            .unwrap_or(false)
        {
            return drained();
        }
        check_drain_wait(&interrupted)?;
        let now = Instant::now();
        if now < report_at
            && now >= next_progress
            && let Some(report) = progress.as_mut()
        {
            let observed = sample((now + DRAIN_PROBE_LIMIT).min(report_at));
            check_drain_wait(&interrupted)?;
            if observed
                .as_ref()
                .is_err_and(|error| error.code == "stale_manager")
            {
                return drained();
            }
            let blockers = observed.unwrap_or(Value::Null);
            let error = blockers["items"].as_array().and_then(|items| {
                items
                    .iter()
                    .find_map(|item| item["cleanup_errors"][0].as_str())
            });
            report(&json!({
                "manager_drain": "cleanup",
                "elapsed_seconds": started.elapsed().as_secs(),
                "blockers_total": blockers["items_total"],
                "cleanup_error": error,
            }));
            next_progress = Instant::now() + DRAIN_PROGRESS_INTERVAL;
        }
        std::thread::sleep(delay.min(until.saturating_duration_since(Instant::now())));
        delay = (delay * 2).min(Duration::from_secs(1));
    }
}

pub(in crate::workspaces) fn stop(
    root: &Path,
    execution: &str,
    bounded: bool,
    allow_self_stop: bool,
) -> Result<Value> {
    let mut result = match status(root) {
        Ok(identity) => {
            let request_id = model::id()?;
            let result = caller::stop(
                root,
                caller::Action::Execution {
                    request: control::Request {
                        control_version: control::VERSION,
                        request_id: request_id.clone(),
                        action: Control::StopExecution {
                            execution: execution.into(),
                            manager_id: manager_id(&identity)?.into(),
                        },
                    },
                },
                allow_self_stop,
            )?;
            // A reconciled execution answers with its view, not a control outcome.
            if result.get("execution").is_some() {
                wait_for_stopped_executions(root, result, bounded)?
            } else {
                wait(root, &request_id, result, bounded)?
            }
        }
        Err(error) if error.code == "manager_unavailable" && root.join("format.json").exists() => {
            let result = caller::stop_execution_in_process(root, execution.into())?;
            wait_for_stopped_executions(root, result, bounded)?
        }
        Err(error) => return Err(error),
    };
    result["execution_id"] = json!(execution);
    Ok(result)
}

fn manager_id(identity: &Value) -> Result<&str> {
    identity["manager_id"]
        .as_str()
        .ok_or_else(|| Error::new("control_frame", "manager incarnation missing"))
}

fn outcome_error(result: &Value) -> Result<()> {
    if let Some(fields) = result["error"].as_object() {
        let mut error = Error::new(
            fields
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("control_error"),
            fields
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("control operation failed"),
        );
        error.context = fields
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "code" | "message"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        return Err(error);
    }
    Ok(())
}

fn wait(root: &Path, request_id: &str, mut result: Value, bounded: bool) -> Result<Value> {
    let deadline = bounded.then(|| std::time::Instant::now() + Duration::from_secs(5));
    loop {
        outcome_error(&result)?;
        let phase = result["phase"].as_str().unwrap_or("unknown");
        let finished = matches!(
            phase,
            "succeeded" | "failed" | "cancelled" | "recovery_required"
        );
        if finished || deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            result["stop_outcome"] = json!(if phase == "recovery_required" || phase == "failed" {
                "recovery_required"
            } else if !finished {
                "pending"
            } else {
                "stopped"
            });
            result["control_operation_id"] = json!(request_id);
            return Ok(result);
        }
        std::thread::sleep(Duration::from_millis(30));
        result = transport::control(
            root,
            &Control::Operation {
                operation: request_id.into(),
            },
            None,
        )?;
    }
}
