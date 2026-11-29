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

pub(in crate::workspaces) fn status(root: &Path) -> Result<Value> {
    transport::control(root, &Control::Identity, None)
}

/// A manager refuses controls once its drain has settled: it owns no work
/// and is exiting, so callers treat it like an absent one.
fn not_serving(error: &Error) -> bool {
    matches!(
        error.code.as_str(),
        "manager_unavailable" | "manager_draining"
    )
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
    identity["blockers"] = blockers(root)
        .unwrap_or_else(|error| json!({"error":{"code":error.code,"message":error.message}}));
    identity["blockers_total"] = identity["blockers"]["items_total"].clone();
    identity["blockers_tool"] = json!("manager_blocker_list");
    if let Some(object) = identity["blockers"].as_object_mut() {
        object.remove("continuation");
    }
    Ok(identity)
}

fn blockers(root: &Path) -> Result<Value> {
    let page = transport::control(
        root,
        &Control::BlockerPage {
            page: crate::features::pagination::Arguments {
                cursor: None,
                limit: Some(STATUS_BLOCKERS as u64),
            },
        },
        None,
    );
    match page {
        Err(error) if error.code == "manager_control_unsupported" => {
            let mut legacy = transport::control(
                root,
                &Control::Blockers {
                    cursor: None,
                    limit: STATUS_BLOCKERS,
                },
                None,
            )?;
            legacy["items_total"] = legacy["total"].take();
            Ok(legacy)
        }
        other => other,
    }
}

/// `hub manager stop`: retires an idle manager; with no manager running, or
/// one exiting after its drain settled, it reports the manager stopped
/// without starting one.
pub(in crate::workspaces) fn shutdown(root: &Path) -> Result<Value> {
    let identity = match status(root) {
        Ok(identity) => identity,
        Err(error) if not_serving(&error) => {
            return Ok(json!({"shutdown":true,"running":false}));
        }
        Err(error) if outdated(&error) => return retire_older(root, error),
        Err(error) => return Err(error),
    };
    match transport::control(
        root,
        &Control::RetireIfEmpty {
            manager_id: manager_id(&identity)?.into(),
        },
        None,
    ) {
        Ok(_) => {}
        Err(error) if exit_race(&error) => {
            return Ok(json!({"shutdown":true,"running":false}));
        }
        Err(error) => return Err(error),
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

/// `hub manager drain`: refuses new work, stops the executions the manager
/// owns, finishes admitted work and waits a bounded time for it to exit.
/// With no manager running, it reports the manager stopped; one already
/// exiting after its drain settled is waited for like a drained one.
pub(in crate::workspaces) fn drain(root: &Path) -> Result<Value> {
    let identity = match status(root) {
        Ok(identity) => {
            // Only a serving manager has executions a drain could stop.
            crate::workspaces::closure::caller::refuse_hosted_drain(root)?;
            if let Err(error) = transport::drain(root, manager_id(&identity)?)
                && !exit_race(&error)
            {
                return Err(error);
            }
            identity
        }
        Err(error) if error.code == "manager_unavailable" => {
            return Ok(json!({"drained":true,"running":false}));
        }
        // The runtime's own drain stops an older Hub build's work the same way.
        Err(error) if outdated(&error) => {
            crate::workspaces::closure::caller::refuse_hosted_drain(root)?;
            let older = older_status(root)?;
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
    let deadline = std::time::Instant::now() + DRAIN_WAIT;
    let mut delay = Duration::from_millis(20);
    loop {
        // The runtime's own identity answers without Hub state. A manager
        // finishing its exit can drop the probe; only absence or a successor
        // proves the drained incarnation is gone.
        if transport::exited(root, identity["manager_id"].as_str()).unwrap_or(false) {
            return Ok(
                json!({"drained":true,"running":false,"retained_workspaces":identity["retained_workspaces"]}),
            );
        }
        if std::time::Instant::now() >= deadline {
            let mut result = json!({"drained":false,"running":true,"draining":true});
            result["blockers"] = blockers(root).unwrap_or(Value::Null);
            result["waiting"] = waiting(root);
            return Ok(result);
        }
        std::thread::sleep(delay);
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
