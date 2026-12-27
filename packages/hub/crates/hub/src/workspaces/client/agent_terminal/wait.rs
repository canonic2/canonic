//! `hub agent watch`, `hub agent wait` and MCP `agent_wait`. A follower polls
//! the terminal owner's endpoint for the execution's milestones. It holds no
//! manager lock, execution worker or terminal input while it waits.

use super::{Error, NOT_OBSERVABLE, Result, execution_exit_status, observe, owned};
use crate::{
    features::agents::{
        TERMINAL_OBSERVATION_HINT, attach_command, milestones,
        wait::{self, Budget, Mode, POLL, Request, Since},
    },
    workspaces::{model::now, project},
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
    let mut dropped = 0;
    // Polls back off while nothing changes and reset on any milestone.
    let mut pause = POLL / 2;
    loop {
        if cancelled() {
            return Err(Error::new("request_cancelled", "the follow was cancelled"));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let asked = asked(position.as_ref(), request)?;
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
                let start = cursor(position.as_ref());
                if let Some(pending) = observed
                    .get("pending")
                    .filter(|pending| pending.is_object())
                {
                    let mut pending = pending.clone();
                    if request.mode == Mode::Watch {
                        // It was asked before this watch began, which
                        // continues from its start, not from the prompt.
                        pending["cursor"] = json!(start);
                    }
                    handle(&pending);
                    if request.ends(&pending) {
                        return Ok(end(Some(pending), observed, position.as_ref()));
                    }
                }
                // After the prompt: a watch killed between the two lines must
                // not have printed a cursor that skips it.
                if request.mode == Mode::Watch {
                    handle(&wait::started(request.since.text().or(start.as_deref())));
                }
            }
            // While a follower catches up, each reply repeats the messages
            // lost further on.
            let before = std::mem::replace(&mut dropped, observed["dropped"].as_u64().unwrap_or(0));
            if dropped > before {
                handle(
                    &json!({"type": "watch.dropped", "total": dropped - before, "counts": {}, "reason": "journal_retention"}),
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
                let status = execution_exit_status(root, &request.execution);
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

/// The owner request for milestones after `position`, or from the request's
/// `since` first.
fn asked(position: Option<&(String, u64)>, request: &Request) -> Result<Value> {
    let mut asked = match (position, &request.since) {
        (Some((epoch, seq)), _) => json!({"since": seq, "epoch": epoch}),
        (None, Since::Now) => json!({"since": null}),
        (None, Since::Id(id)) => json!({"since_id": id}),
        (None, Since::Cursor(cursor)) => {
            let (epoch, seq) = milestones::parse_cursor(cursor).ok_or_else(|| {
                Error::new("invalid_cursor", "since is not a cursor from this feed")
            })?;
            json!({"since": seq, "epoch": epoch})
        }
    };
    if request.messages() {
        asked["messages"] = json!(true);
    }
    Ok(asked)
}

/// The snapshot once the owner has gone: the terminal ended and no milestone
/// is left to read. The last snapshot's own milestones were already handled.
/// A still-active execution never fabricates `agent.exited`, even when an
/// earlier poll already captured a snapshot.
fn owner_gone(
    root: &Path,
    request: &Request,
    snapshot: Option<Value>,
    error: Error,
) -> Result<Value> {
    let had_snapshot = snapshot.is_some();
    let mut last = snapshot.unwrap_or_else(|| json!({}));
    match owned::execution(root, &request.execution) {
        Ok(known) => {
            // Active phases (or an offline projection whose saved phase is active)
            // cannot be reported as exited just because the endpoint disappeared;
            // `stopping` and terminal phases proceed to settle into `agent.exited`.
            let active_phase = if known["live"] == false {
                known["execution"]["saved_phase"].as_str()
            } else {
                known["execution"]["phase"].as_str()
            };
            if matches!(
                active_phase,
                Some("accepted" | "planning" | "waiting" | "running")
            ) {
                let phase = active_phase.unwrap_or("running");
                let mut unavailable = Error::new(
                    "terminal_missing",
                    format!(
                        "execution {} is still {phase}, but its terminal endpoint is unavailable; inspect with agent_show or process_list",
                        request.execution
                    ),
                );
                unavailable.context.insert(
                    "workspace_id".into(),
                    known["execution"]["workspace_id"].clone(),
                );
                unavailable.context.insert("state".into(), json!(phase));
                return Err(unavailable);
            }
            if last.get("workspace_id").is_none() {
                last["workspace_id"] = known["execution"]["workspace_id"].clone();
            }
        }
        Err(lookup) if lookup.code == "execution_missing" => {
            if !had_snapshot {
                return Err(error);
            }
        }
        Err(lookup) => return Err(lookup),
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
    let unobservable = result["state"] == "unknown"
        && (result["reason"] == NOT_OBSERVABLE || result["milestone"]["reason"] == NOT_OBSERVABLE);
    // An `agent_run` turn's prompts go to its caller, not to a terminal.
    let screen_prompt = result["state"] == "attention"
        && end.snapshot["relay"] != true
        && (end.milestone.is_none() || result["milestone"]["source"] == "terminal");
    if unobservable {
        result["observation_hint"] = json!(TERMINAL_OBSERVATION_HINT);
    }
    if screen_prompt || unobservable {
        result["attach_command"] = json!(attach_command(root, &request.execution));
    }
    let code = end
        .milestone
        .as_ref()
        .map_or(wait::TIMEOUT_EXIT, wait::exit_code);
    Ok((result, code))
}

/// `hub agent watch`: each selected milestone as one line through `line`,
/// within the output budget, between `watch.started` and `watch.ended`.
/// Returns the exit status. `json` is part of the command that resumes it.
pub(crate) fn watch(
    root: &Path,
    request: &Request,
    json: bool,
    mut line: impl FnMut(&Value),
    cancelled: impl Fn() -> bool,
) -> Result<u8> {
    debug_assert_eq!(request.mode, Mode::Watch);
    let mut budget = Budget::new(Instant::now());
    // Kept apart, so an agent that writes a lot never hides a report.
    let mut messages = Budget::new(Instant::now());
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
            if matches!(
                milestone["type"].as_str(),
                Some("watch.started" | "watch.dropped")
            ) {
                line(milestone);
                return;
            }
            if !request.selects(milestone) {
                return;
            }
            let budget = if milestone["type"] == milestones::MESSAGE {
                &mut messages
            } else {
                &mut budget
            };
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
    for budget in [&mut budget, &mut messages] {
        if let Some(dropped) = budget.dropped(Instant::now(), true) {
            line(&dropped);
        }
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
    let cursor = end.cursor.as_deref();
    let mut ended = wait::ended(reason, code, cursor);
    // An exited terminal has nothing left to follow.
    if reason != "exited" {
        ended["resume"] = json!(request.resume(project::root_of(root), json, cursor));
    }
    line(&ended);
    Ok(code)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::{Listener, relay_feed, socket_path};
    use super::*;
    use crate::execution::graph::{Execution, ExecutionPhase, Instance, InstancePhase};
    use crate::execution::process::{
        model::{
            Command, Executable, GenerationReceipt, Plan, Run, Service, Terminal, TerminalPlan,
        },
        plan,
    };
    use crate::features::agents::milestones::{Event, Journal, MESSAGE, Source};
    use crate::features::configuration::graph::TargetKind;
    use crate::workspaces::{
        engine::{Engine, lock},
        model::{RuntimeState, id},
        storage,
    };
    use std::collections::{BTreeMap, BTreeSet};

    /// A registered Codex command execution whose one terminal plan uses
    /// protocol pipes when `pipe` is set.
    #[expect(
        clippy::too_many_lines,
        reason = "test fixture constructs full validated execution registry state"
    )]
    pub(crate) fn execution_fixture(
        pipe: bool,
        phase: ExecutionPhase,
    ) -> (tempfile::TempDir, std::path::PathBuf, String, String) {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let root = temp.path().join("profile");
        let engine = Engine::open(&root).unwrap();
        let operation = engine
            .reserve("watch".into(), &checkout, &checkout, &id().unwrap())
            .unwrap()
            .0;
        let generation = id().unwrap();
        let execution_id = id().unwrap();
        let mut store = lock(&engine.store).unwrap();
        let data = store.root.join("workspaces").join(&operation.workspace_id);
        storage::directory(&data).unwrap();
        storage::directory(&data.join("generations")).unwrap();
        let directory = data.join("generations").join(&generation);
        storage::directory(&directory).unwrap();
        storage::directory(&directory.join("command")).unwrap();
        let binding = storage::binding(&checkout).unwrap();
        let plan = Plan {
            version: 1,
            root_id: store.root_id.clone(),
            workspace_id: operation.workspace_id.clone(),
            generation_id: generation.clone(),
            checkout: binding.clone(),
            services: BTreeMap::from([(
                "command".into(),
                Service {
                    borrowed: false,
                    hooks: BTreeMap::new(),
                    hook_sandbox: None,
                    maintenance: None,
                    compose: None,
                    docker_listener: None,
                    command: Command {
                        executable: Executable {
                            path: checkout.join("codex"),
                            device: 0,
                            inode: 0,
                        },
                        arguments: Vec::new(),
                        cwd: binding,
                        environment: BTreeMap::new(),
                        program: Some("codex".into()),
                        sandbox: None,
                    },
                    job: true,
                    follow_process_groups: pipe,
                    allow_unverified_listener: false,
                    dependencies: BTreeMap::new(),
                    probe: None,
                    deadline_ms: 0,
                    ports: Vec::new(),
                    route: None,
                    routes: BTreeMap::new(),
                    terminal: Some(TerminalPlan {
                        socket: directory.join("tty.sock"),
                        token_digest: "token".into(),
                        size: Terminal {
                            rows: 24,
                            cols: 80,
                            pipe,
                        },
                    }),
                },
            )]),
            secrets: None,
            ports: BTreeMap::new(),
            inputs: None,
        };
        let plan_path = directory.join("plan.json");
        let plan_digest = plan::digest(&plan, &plan::project_of(&plan_path).unwrap()).unwrap();
        plan::write(&plan_path, &plan, &plan_digest).unwrap();
        let receipt = GenerationReceipt {
            root_id: store.root_id.clone(),
            workspace_id: operation.workspace_id.clone(),
            generation_id: generation.clone(),
            plan_digest: plan_digest.clone(),
            root: storage::binding(&store.root).unwrap(),
            data: storage::binding(&data).unwrap(),
            directory: storage::binding(&directory).unwrap(),
            services: BTreeMap::from([(
                "command".into(),
                storage::binding(&directory.join("command")).unwrap(),
            )]),
            paths: BTreeMap::new(),
        };
        plan::write_receipt(&plan_path, &receipt).unwrap();
        let manager_id = id().unwrap();
        let request_digest = "a".repeat(64);
        let workspace_id = operation.workspace_id.clone();
        let operation_id = id().unwrap();
        let run_operation_id = id().unwrap();
        let mut exec_op = operation.clone();
        exec_op.id = operation_id.clone();
        exec_op.generation_id = execution_id.clone();
        exec_op.runtime_id = None;
        exec_op.runtime_command = Some("run_targets".into());
        exec_op.arguments = None;
        let mut run_op = operation;
        run_op.id = run_operation_id.clone();
        run_op.generation_id = generation.clone();
        run_op.runtime_id = Some(generation.clone());
        run_op.runtime_command = Some("target".into());
        run_op.arguments = None;
        store
            .update(|state| {
                state
                    .operations
                    .insert(operation_id.clone(), exec_op.clone());
                state
                    .operations
                    .insert(run_operation_id.clone(), run_op.clone());
                state
                    .requests
                    .insert(operation_id.clone(), operation_id.clone());
                state
                    .requests
                    .insert(run_operation_id.clone(), run_operation_id.clone());
                state
                    .requests
                    .insert(execution_id.clone(), operation_id.clone());
                state
                    .node_plans
                    .insert(generation.clone(), plan.clone().into());
                state.runs.insert(
                    generation.clone(),
                    Run {
                        id: generation.clone(),
                        workspace_id: workspace_id.clone(),
                        operation_id: run_operation_id.clone(),
                        manager_id: manager_id.clone(),
                        plan_path: plan_path.clone(),
                        plan_digest: plan_digest.clone(),
                        inputs_digest: "b".repeat(64),
                        environment_digest: "c".repeat(64),
                        environment_keys: Vec::new(),
                        state: if phase == ExecutionPhase::Succeeded {
                            RuntimeState::Stopped
                        } else {
                            RuntimeState::Running
                        },
                        stop_requested: false,
                        restart: None,
                        services: BTreeMap::new(),
                        hooks: BTreeMap::new(),
                        failure: None,
                        failure_code: None,
                        cleanup_errors: Vec::new(),
                        storage: Some(receipt.clone()),
                        ports: BTreeMap::new(),
                        endpoints: BTreeMap::new(),
                        ports_released: false,
                        next_generation: None,
                        previous_generation: None,
                        attempt: None,
                        routes: BTreeMap::new(),
                        consumer: None,
                    },
                );
                state.executions.instances.insert(
                    generation.clone(),
                    Instance {
                        started: true,
                        id: generation.clone(),
                        creator_execution: execution_id.clone(),
                        workspace_id: workspace_id.clone(),
                        manager_id: manager_id.clone(),
                        target: "command".into(),
                        kind: TargetKind::Command,
                        fingerprint: "d".repeat(64),
                        dependencies: BTreeMap::new(),
                        service_references: BTreeSet::new(),
                        phase: if phase == ExecutionPhase::Succeeded {
                            InstancePhase::Stopped
                        } else {
                            InstancePhase::Running
                        },
                        exit_code: (phase == ExecutionPhase::Succeeded).then_some(0),
                        failure: None,
                        cleanup_errors: Vec::new(),
                    },
                );
                state.executions.executions.insert(
                    execution_id.clone(),
                    Execution {
                        id: execution_id.clone(),
                        operation_id: operation_id.clone(),
                        workspace_id: workspace_id.clone(),
                        manager_id: manager_id.clone(),
                        request_digest: request_digest.clone(),
                        detached: false,
                        phase,
                        roots: BTreeMap::from([("command".into(), generation.clone())]),
                        nodes: BTreeSet::from([generation.clone()]),
                        service_references: BTreeSet::new(),
                        references_released: false,
                        reason: None,
                        failure: None,
                        configuration_digest: None,
                        command_kind: None,
                        timeout_ms: None,
                        binding: None,
                        agent_kind: Some("codex".into()),
                        finished: None,
                    },
                );
                Ok(())
            })
            .unwrap();
        let root_path = store.root.clone();
        (temp, root_path, execution_id, workspace_id)
    }

    #[test]
    fn a_watch_that_catches_up_reports_a_loss_once_and_never_hides_a_report() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let (execution, epoch) = ("e".repeat(32), "a".repeat(32));
        let mut journal = Journal::new(epoch.clone(), &execution, "workspace", "claude");
        // Several replies of notes come before the messages that were lost.
        for _ in 0..300 {
            let note = json!({"text": "x".repeat(500)});
            journal.push(Event::new("task.note_added", Source::Task, note));
        }
        for _ in 0..600 {
            let message = json!({"text": "Working."});
            journal.push(Event::new(MESSAGE, Source::Transcript, message));
        }
        for kind in ["progress", "done"] {
            let report = json!({"kind": kind});
            journal.push(Event::new("agent.report", Source::Report, report));
        }
        let socket = socket_path(temp.path(), &execution).unwrap();
        std::fs::create_dir(socket.parent().unwrap()).unwrap();
        let _owner = relay_feed::serve(
            relay_feed::Feed::new(temp.path(), "workspace", "claude", None, journal),
            Listener::bind(socket).unwrap(),
            None,
        )
        .unwrap();
        let request = Request::new(
            Mode::Watch,
            &execution,
            &[],
            &[MESSAGE.to_owned(), "agent.report".to_owned()],
            Some(&format!("{epoch}.0")),
            Some(10_000),
        )
        .unwrap();
        let mut lines = Vec::new();
        let code = watch(
            temp.path(),
            &request,
            true,
            |line| lines.push(line.clone()),
            || false,
        )
        .unwrap();
        assert_eq!(code, 0, "{lines:?}");
        let lost: Vec<_> = lines
            .iter()
            .filter(|line| line["reason"] == "journal_retention")
            .map(|line| &line["total"])
            .collect();
        assert_eq!(lost, [88]);
        // The messages use up their own output limit, not the reports'.
        let folded: u64 = lines
            .iter()
            .filter_map(|line| line["counts"][MESSAGE].as_u64())
            .sum();
        assert!(folded > 0, "{lines:?}");
        let reports: Vec<_> = lines
            .iter()
            .filter(|line| line["type"] == "agent.report")
            .map(|line| &line["kind"])
            .collect();
        assert_eq!(reports, ["progress", "done"]);
    }

    #[test]
    fn owner_gone_refuses_running_executions_instead_of_emitting_exited() {
        // Whether a terminal or a foreground `agent_run` turn over pipes.
        for pipe in [false, true] {
            let (_temp, root, id, workspace_id) = execution_fixture(pipe, ExecutionPhase::Running);
            let request = Request::new(Mode::Watch, &id, &[], &[], None, Some(1000)).unwrap();
            for prior in [
                None,
                Some(json!({"workspace_id": workspace_id, "kind": "codex"})),
            ] {
                let error = owner_gone(
                    &root,
                    &request,
                    prior,
                    Error::new("terminal_missing", "the agent terminal is unavailable"),
                )
                .unwrap_err();
                assert_eq!(error.code, "terminal_missing", "{error:?}");
                assert!(error.message.contains("still running"), "{error:?}");
            }
        }

        for (pipe, settled) in [
            (false, ExecutionPhase::Stopping),
            (false, ExecutionPhase::Succeeded),
            (true, ExecutionPhase::Succeeded),
        ] {
            let (_temp, root, id, workspace_id) = execution_fixture(pipe, settled);
            let request = Request::new(Mode::Watch, &id, &[], &[], None, Some(1000)).unwrap();
            let ended = owner_gone(
                &root,
                &request,
                None,
                Error::new("terminal_missing", "the agent terminal is unavailable"),
            )
            .unwrap();
            assert_eq!(ended["closed"], true);
            assert_eq!(ended["sealed"], true);
            assert_eq!(ended["workspace_id"], workspace_id);
        }
    }
}
