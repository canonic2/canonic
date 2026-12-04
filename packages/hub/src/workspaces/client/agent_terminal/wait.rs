//! `hub agent watch`, `hub agent wait` and MCP `agent_wait`. A follower polls
//! the terminal owner's endpoint for the execution's milestones. It holds no
//! manager lock, execution worker or terminal input while it waits.

use super::{Error, Result, observe, owned, project};
use crate::{
    features::agents::{
        milestones,
        wait::{self, Budget, Mode, POLL, Request, Since},
    },
    workspaces::model::now,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// How long a closed terminal's exit status may take to be recorded.
const EXIT_STATUS_WAIT: Duration = Duration::from_secs(2);
/// The longest pause between polls while nothing changes.
const MAX_POLL: Duration = Duration::from_secs(1);

/// How following ended.
pub(crate) struct End {
    /// The milestone that ended it, or `None` at the timeout.
    pub(crate) milestone: Option<Value>,
    /// The owner's last snapshot: the terminal's current state.
    pub(crate) snapshot: Value,
    /// Where to resume: after the last milestone handled.
    pub(crate) cursor: Option<String>,
}

/// Follows `request` from the execution's owner, passing each milestone in
/// order to `handle`, until a milestone ends it, `cancelled` or the
/// timeout. The terminal exiting always ends it with `agent.exited`.
pub(crate) fn follow(
    root: &Path,
    request: &Request,
    mut handle: impl FnMut(&Value),
    cancelled: impl Fn() -> bool,
) -> Result<End> {
    let deadline = Instant::now() + request.timeout;
    let mut position: Option<(String, u64)> = None;
    let mut snapshot: Option<Value> = None;
    let mut closed_at: Option<Instant> = None;
    // Polls back off while nothing changes and reset on any milestone.
    let mut pause = POLL / 2;
    loop {
        if cancelled() {
            return Err(Error::new("request_cancelled", "the follow was cancelled"));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let asked = asked(position.as_ref(), &request.since)?;
        // The owner gets at least a short answer window, even at the deadline.
        let window = left.max(Duration::from_millis(50));
        let observed = match observe(root, &request.execution, &asked, window) {
            Ok(observed) => Some(observed),
            Err(error) if error.code == "terminal_busy" => None,
            Err(error) if error.code == "terminal_missing" => {
                Some(owner_gone(root, request, snapshot.take(), error)?)
            }
            Err(error) => return Err(error),
        };
        let mut changed = false;
        if let Some(mut observed) = observed {
            observed["execution"] = json!(request.execution);
            let epoch = observed["epoch"].as_str().map(str::to_owned);
            if let Some(epoch) = &epoch
                && position.is_none()
            {
                position = Some((epoch.clone(), observed["next"].as_u64().unwrap_or(0)));
                if let Some(pending) = observed
                    .get("pending")
                    .filter(|pending| pending.is_object())
                {
                    handle(pending);
                    if request.ends(pending) {
                        return Ok(end(Some(pending.clone()), observed, position.as_ref()));
                    }
                }
            }
            if observed["dropped"]
                .as_u64()
                .is_some_and(|dropped| dropped > 0)
            {
                handle(
                    &json!({"type": "watch.dropped", "total": observed["dropped"], "counts": {}, "reason": "journal_retention"}),
                );
            }
            for milestone in observed["milestones"].as_array().into_iter().flatten() {
                changed = true;
                if let (Some((_, seq)), Some((_, at))) = (
                    &mut position,
                    milestone["cursor"]
                        .as_str()
                        .and_then(milestones::parse_cursor),
                ) {
                    *seq = at;
                }
                handle(milestone);
                if request.ends(milestone) {
                    return Ok(end(Some(milestone.clone()), observed, position.as_ref()));
                }
            }
            let behind = observed["next"].as_u64() < observed["end"].as_u64();
            let expired = Instant::now() >= deadline;
            if observed["closed"] == true && observed["sealed"] == true && !behind {
                // A drained, ended terminal always ends the follow, with a
                // null status when the manager has none in time.
                let closed = *closed_at.get_or_insert_with(Instant::now);
                let status = exit_status(root, &request.execution);
                if status.is_some() || expired || closed.elapsed() >= EXIT_STATUS_WAIT {
                    let exited = exited(&observed, status, position.as_ref());
                    handle(&exited);
                    return Ok(end(Some(exited), observed, position.as_ref()));
                }
            }
            snapshot = Some(observed);
            if behind && !expired {
                continue;
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            // A timeout is never an error, even when the owner never answered.
            let snapshot = snapshot.unwrap_or_else(
                || json!({"execution": request.execution, "reason": "terminal_busy"}),
            );
            return Ok(end(None, snapshot, position.as_ref()));
        }
        pause = if changed {
            POLL
        } else {
            (pause * 2).min(MAX_POLL)
        };
        thread::sleep(pause.min(left));
    }
}

/// The owner request for milestones after `position`, or from `since` first.
fn asked(position: Option<&(String, u64)>, since: &Since) -> Result<Value> {
    Ok(match (position, since) {
        (Some((epoch, seq)), _) => json!({"since": seq, "epoch": epoch}),
        (None, Since::Now) => json!({"since": null}),
        (None, Since::Id(id)) => json!({"since_id": id}),
        (None, Since::Cursor(cursor)) => {
            let (epoch, seq) = milestones::parse_cursor(cursor).ok_or_else(|| {
                Error::new("invalid_cursor", "since is not a cursor from this feed")
            })?;
            json!({"since": seq, "epoch": epoch})
        }
    })
}

/// The snapshot once the owner has gone: the terminal ended and no milestone
/// is left to read. The last snapshot's own milestones were already handled.
fn owner_gone(
    root: &Path,
    request: &Request,
    snapshot: Option<Value>,
    error: Error,
) -> Result<Value> {
    let mut last = snapshot.unwrap_or_else(|| json!({}));
    if last.get("workspace_id").is_none() {
        let known = owned::execution(root, &request.execution).map_err(|_| error)?;
        last["workspace_id"] = known["execution"]["workspace_id"].clone();
    }
    if let Value::Object(fields) = &mut last {
        for handled in ["milestones", "pending", "dropped", "epoch", "next", "end"] {
            fields.remove(handled);
        }
    }
    last["closed"] = json!(true);
    last["sealed"] = json!(true);
    Ok(last)
}

fn end(milestone: Option<Value>, snapshot: Value, position: Option<&(String, u64)>) -> End {
    End {
        milestone,
        snapshot,
        cursor: cursor(position),
    }
}

fn cursor(position: Option<&(String, u64)>) -> Option<String> {
    position.map(|(epoch, seq)| milestones::cursor(epoch, *seq))
}

/// `agent.exited`, which only a follower can journal: the owner has no exit
/// status, and may be gone.
fn exited(snapshot: &Value, status: Option<u8>, position: Option<&(String, u64)>) -> Value {
    json!({
        "type": "agent.exited",
        "id": format!("agent.exited:{}", snapshot["execution"].as_str().unwrap_or_default()),
        "occurred_at": now(),
        "workspace_id": snapshot["workspace_id"],
        "execution": snapshot["execution"],
        "agent_kind": snapshot["kind"],
        "source": "terminal",
        "cursor": cursor(position),
        "exit_status": status,
    })
}

/// The ended execution's exit status, once the manager records it.
fn exit_status(root: &Path, execution: &str) -> Option<u8> {
    let view = owned::execution(root, execution).ok()?;
    super::super::terminal_phase(&view["execution"]).then(|| super::super::exit_status(&view))
}

fn attach_command(root: &Path, execution: &str) -> String {
    project::command(root, &format!("agent attach {execution}"))
}

/// `hub agent wait` and MCP `agent_wait`: one result, with each milestone
/// seen on the way passed to `progress`. Returns the result and its exit
/// status.
pub(crate) fn wait(
    root: &Path,
    request: &Request,
    progress: impl FnMut(&Value),
    cancelled: impl Fn() -> bool,
) -> Result<(Value, u8)> {
    debug_assert_eq!(request.mode, Mode::Wait);
    let started = Instant::now();
    let end = follow(root, request, progress, cancelled)?;
    let mut result = wait::result(
        end.milestone.as_ref(),
        &end.snapshot,
        end.cursor.as_deref(),
        started.elapsed(),
    );
    if result["state"] == "attention"
        && (end.milestone.is_none() || result["milestone"]["source"] == "terminal")
    {
        result["attach_command"] = json!(attach_command(root, &request.execution));
    }
    let code = end
        .milestone
        .as_ref()
        .map_or(wait::TIMEOUT_EXIT, wait::exit_code);
    Ok((result, code))
}

/// `hub agent watch`: each selected milestone as one line through `line`,
/// within the output budget, then `watch.ended`. Returns the exit status.
pub(crate) fn watch(
    root: &Path,
    request: &Request,
    mut line: impl FnMut(&Value),
    cancelled: impl Fn() -> bool,
) -> Result<u8> {
    debug_assert_eq!(request.mode, Mode::Watch);
    let mut budget = Budget::new(Instant::now());
    // Whether the latest settled turn failed, whatever the filter shows.
    let mut failed = false;
    let end = follow(
        root,
        request,
        |milestone| {
            let now = Instant::now();
            if milestone["type"] == "agent.turn_settled" {
                failed = milestone["outcome"] == "failed";
            }
            if milestone["type"] == "watch.dropped" {
                line(milestone);
                return;
            }
            if !request.selects(milestone) {
                return;
            }
            if budget.admit(milestone, now) {
                if let Some(dropped) = budget.dropped(now, true) {
                    line(&dropped);
                }
                line(milestone);
            } else if let Some(dropped) = budget.dropped(now, false) {
                line(&dropped);
            }
        },
        cancelled,
    )?;
    if let Some(dropped) = budget.dropped(Instant::now(), true) {
        line(&dropped);
    }
    let (reason, code) = match &end.milestone {
        // An agent whose last turn failed did not end normally, even when
        // its process exits 0.
        Some(milestone) if milestone["type"] == "agent.exited" => (
            "exited",
            if failed {
                wait::FAILURE_EXIT
            } else {
                wait::exit_code(milestone)
            },
        ),
        Some(_) => ("done", 0),
        None => ("timeout", wait::TIMEOUT_EXIT),
    };
    line(&wait::ended(reason, code, end.cursor.as_deref()));
    Ok(code)
}
