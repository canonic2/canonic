//! Agent requests against a deterministic host peer: admission, receipts,
//! cancellation, recovery and their independence from task revisions.

use super::*;
use crate::features::agents::model::{HostInfo, Observation};
use crate::features::task::model::Change;
use std::sync::Arc;

mod requests;

const PROMPT: &str = "Explicit user prompt";

#[test]
fn agent_list_pages_by_identity_and_refuses_foreign_refresh_query() {
    let fixture = Fixture::new();
    for number in 0..4 {
        let mut peer = Peer::new(&fixture.workspace);
        peer.info.id = format!("host-{number}");
        fixture.run("agent_start", &fixture.start(false), &mut peer);
    }
    let root = fixture.temp.path().join("profile");
    let mut input = fixture.input();
    input.page.limit = Some(2);
    let first = crate::features::agents::read::inspect(&root, "agent_list", &input).unwrap();
    assert_eq!(first["agents"].as_array().unwrap().len(), 2);
    input.page.cursor = first["next_cursor"].as_str().map(str::to_owned);
    let last = crate::features::agents::read::inspect(&root, "agent_list", &input).unwrap();
    assert_eq!(last["agents"].as_array().unwrap().len(), 2);
    assert!(last["next_cursor"].is_null());
    let ids: Vec<_> = first["agents"]
        .as_array()
        .unwrap()
        .iter()
        .chain(last["agents"].as_array().unwrap())
        .map(|agent| agent["id"].as_str().unwrap())
        .collect();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    input.refresh = true;
    assert_eq!(
        crate::features::agents::read::inspect(&root, "agent_list", &input)
            .unwrap_err()
            .code,
        "invalid_cursor"
    );
}

/// An ad hoc execution of `workspace` in `phase`, recording `kind` as an
/// agent terminal does.
fn terminal(
    workspace: &str,
    phase: crate::execution::graph::ExecutionPhase,
    kind: Option<&str>,
) -> crate::execution::graph::Execution {
    let id = crate::workspaces::model::id().unwrap();
    crate::execution::graph::Execution {
        id: id.clone(),
        operation_id: id,
        workspace_id: workspace.into(),
        manager_id: "manager".into(),
        request_digest: "fixture".into(),
        detached: false,
        phase,
        roots: std::collections::BTreeMap::new(),
        nodes: std::collections::BTreeSet::new(),
        service_references: std::collections::BTreeSet::new(),
        references_released: phase.finished(),
        reason: None,
        failure: None,
        configuration_digest: None,
        command_kind: Some("exec".into()),
        timeout_ms: None,
        binding: None,
        agent_kind: kind.map(str::to_owned),
        finished: None,
    }
}

/// `agent show` finds only an ended agent terminal among unlisted executions.
fn assert_shown_by_id(
    fixture: &Fixture,
    root: &std::path::Path,
    state: &crate::workspaces::model::Registry,
    execution: &crate::execution::graph::Execution,
) {
    let mut input = fixture.input();
    input.id = Some(execution.id.clone());
    let shown = read::inspect_registry(root, state, "agent_show", &input);
    let ended = execution.phase.finished();
    if ended {
        // An ended terminal stays inspectable, with how it ended.
        let agent = &shown.unwrap()["agent"];
        assert_eq!(agent["ended"], true, "{agent}");
        assert_eq!(agent["state"], "succeeded", "{agent}");
        assert_eq!(agent["terminal_lookup"]["execution"], execution.id);
        assert!(agent.get("attach_command").is_none(), "{agent}");
    } else {
        assert_eq!(shown.unwrap_err().code, "agent_not_found");
    }
    #[cfg(target_os = "macos")]
    assert_eq!(read::is_ended(state, &execution.id), ended);
    // The exact ID selects its own workspace, whichever that is.
    assert_eq!(
        read::execution_workspace(state, &execution.id),
        Some(execution.workspace_id.as_str())
    );
}

#[test]
fn agent_list_pages_live_agent_terminals_after_host_thread_records() {
    use crate::execution::graph::ExecutionPhase;
    let fixture = Fixture::new();
    for number in 0..2 {
        let mut peer = Peer::new(&fixture.workspace);
        peer.info.id = format!("host-{number}");
        fixture.run("agent_start", &fixture.start(false), &mut peer);
    }
    let workspace = fixture.workspace.id.as_str();
    let listed = [
        terminal(workspace, ExecutionPhase::Running, Some("claude")),
        terminal(workspace, ExecutionPhase::Accepted, Some("codex")),
        // Its process may still run while recovery is pending.
        terminal(workspace, ExecutionPhase::RecoveryRequired, Some("gemini")),
    ];
    let unlisted = [
        // A shell or an execution an earlier release admitted, an ended
        // terminal and another workspace's terminal are not this list's.
        terminal(workspace, ExecutionPhase::Running, None),
        terminal(workspace, ExecutionPhase::Succeeded, Some("claude")),
        terminal("other", ExecutionPhase::Running, Some("claude")),
    ];
    // Committing a terminal needs the node, run and operation records only a
    // real admission builds, which the integration tests cover; the listing
    // reads these from the committed host-thread state plus the terminals.
    let root = fixture.temp.path().join("profile");
    let mut state = crate::workspaces::storage::Store::snapshot(&root).unwrap();
    for execution in listed.iter().chain(&unlisted) {
        state
            .executions
            .executions
            .insert(execution.id.clone(), execution.clone());
    }
    let list = |input: &Input| {
        crate::features::agents::read::inspect_registry(&root, &state, "agent_list", input)
    };
    for execution in &unlisted {
        assert_shown_by_id(&fixture, &root, &state, execution);
    }
    let mut expected: Vec<_> = listed.iter().collect();
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    for limit in [1, 2, 3, 5] {
        let mut input = fixture.input();
        input.page.limit = Some(limit);
        let mut entries = Vec::new();
        loop {
            let page = list(&input).unwrap();
            let items = page["agents"].as_array().unwrap();
            assert!(u64::try_from(items.len()).unwrap() <= limit, "{page}");
            entries.extend(items.iter().cloned());
            match page["next_cursor"].as_str() {
                Some(cursor) => input.page.cursor = Some(cursor.into()),
                None => break,
            }
        }
        let sources: Vec<_> = entries.iter().map(|entry| &entry["source"]).collect();
        assert_eq!(
            sources,
            [
                "host_thread",
                "host_thread",
                "terminal",
                "terminal",
                "terminal"
            ],
            "limit {limit}"
        );
        for (entry, execution) in entries[2..].iter().zip(&expected) {
            assert_eq!(entry["execution"], execution.id);
            assert_eq!(entry["kind"], json!(execution.agent_kind));
            assert_eq!(entry["state"], json!(execution.phase));
            assert_eq!(entry["workspace_id"], workspace);
            // No owner listens for these, so a running one has closed.
            if cfg!(target_os = "macos") && execution.phase == ExecutionPhase::Running {
                assert_eq!(entry["terminal_closed"], true, "{entry}");
                assert!(entry.get("attach_command").is_none(), "{entry}");
                assert_eq!(
                    entry["stop_tool"]["arguments"]["execution"], execution.id,
                    "{entry}"
                );
                continue;
            }
            assert!(
                entry["attach_command"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!(" agent attach {}", execution.id)),
                "{entry}"
            );
        }
    }
    // A terminal cursor from another query refuses.
    let mut input = fixture.input();
    input.page.limit = Some(3);
    let first = list(&input).unwrap();
    assert_eq!(first["agents"][2]["source"], "terminal");
    input.page.cursor = first["next_cursor"].as_str().map(str::to_owned);
    input.refresh = true;
    assert_eq!(list(&input).unwrap_err().code, "invalid_cursor");
}

struct Fixture {
    temp: assert_fs::TempDir,
    engine: Arc<Engine>,
    workspace: Workspace,
}

impl Fixture {
    fn new() -> Self {
        // macOS socket paths cannot fit a long, per-workspace TMPDIR.
        let temp = if cfg!(target_os = "macos") {
            assert_fs::TempDir::new_in("/private/tmp")
        } else {
            assert_fs::TempDir::new()
        }
        .unwrap();
        let source = temp.path().join("source");
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        let engine = Arc::new(Engine::open(&temp.path().join("profile")).unwrap());
        let (op, _) = engine
            .reserve_attachment(
                "acme".into(),
                &source,
                &checkout,
                &crate::workspaces::model::id().unwrap(),
                None,
            )
            .unwrap();
        engine.work(&op.id, &op.generation_id, true).unwrap();
        let workspace = lock(&engine.store).unwrap().state.workspaces[&op.workspace_id].clone();
        Self {
            temp,
            engine,
            workspace,
        }
    }

    fn document(&self) -> Document {
        let store = lock(&self.engine.store).unwrap();
        task::storage::load(&store.root, &store.state, &self.workspace).unwrap()
    }

    fn input(&self) -> Input {
        Input {
            workspace: self.workspace.id.clone(),
            kind: Some("codex".into()),
            request_id: Some(crate::workspaces::model::id().unwrap()),
            ..Default::default()
        }
    }

    /// A start, followed by a turn when `prompt`.
    fn start(&self, prompt: bool) -> Input {
        Input {
            prompt: prompt.then(|| PROMPT.into()),
            ..self.input()
        }
    }

    /// A message to the workspace's only agent at its current sequence.
    fn message(&self) -> Input {
        let doc = self.document();
        let agent = doc.agents.values().next().unwrap();
        Input {
            id: Some(agent.id.clone()),
            if_operation_sequence: Some(agent.operation_sequence),
            prompt: Some(PROMPT.into()),
            kind: None,
            ..self.input()
        }
    }

    fn run(&self, name: &str, input: &Input, peer: &mut dyn Backend) -> Value {
        settled(
            self.engine
                .agent_run(&self.workspace, name, input, "codex", peer),
        )
    }

    fn edit_goal(&self, goal: &str) -> Value {
        let revision = self.document().revision;
        self.engine
            .planning(
                "update",
                &task::model::Input {
                    workspace: self.workspace.id.clone(),
                    if_revision: Some(revision),
                    changes: vec![Change {
                        op: "update".into(),
                        fields: json!({"goal":goal}),
                        key: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap()
    }
}

/// The settled operation of a request, whether it succeeded or failed.
fn settled(result: Result<Value>) -> Value {
    match result {
        Ok(value) => value,
        Err(error) => {
            assert!(
                error.context.contains_key("operation"),
                "unsettled error: {error:?}"
            );
            json!({"operation":error.context["operation"],"agent":error.context["agent"],"error":error.code,"terminal_command":error.context.get("terminal_command")})
        }
    }
}

struct Peer {
    info: HostInfo,
    workspace: std::path::PathBuf,
    requests: Vec<&'static str>,
    lose_reply: bool,
    start_error: Option<Error>,
    send_error: Option<Error>,
    inspect_error: Option<Error>,
    archive_affected: Vec<String>,
    status: Status,
    active_turn: Option<String>,
    sent_turn: Option<String>,
    lookup_found: bool,
    on_start: Option<Box<dyn FnOnce()>>,
    on_send: Option<Box<dyn FnOnce()>>,
    on_inspect: Option<Box<dyn FnOnce()>>,
    context: Option<String>,
}

impl Peer {
    fn new(workspace: &Workspace) -> Self {
        let mut capabilities = crate::features::agents::capabilities::unsupported();
        for capability in capabilities.values_mut() {
            capability.status = "available";
        }
        Self {
            info: HostInfo {
                id: "fixture-host".into(),
                user_agent: "fixture".into(),
                capabilities,
                details: json!({}),
            },
            workspace: workspace.checkout.path.clone(),
            requests: Vec::new(),
            lose_reply: false,
            start_error: None,
            send_error: None,
            inspect_error: None,
            archive_affected: vec!["exact-thread".into()],
            status: Status::Idle,
            active_turn: None,
            sent_turn: None,
            lookup_found: true,
            on_start: None,
            on_send: None,
            on_inspect: None,
            context: None,
        }
    }

    fn proof(&self) -> Observation {
        Observation {
            agent_id: String::new(),
            observed_at: crate::workspaces::model::now(),
            status: self.status,
            original_status: "idle".into(),
            verification: Verification::Unverified,
            host_id: self.info.id.clone(),
            thread_id: "exact-thread".into(),
            session_id: Some("different-root-session".into()),
            workspace: Some(self.workspace.clone()),
            turn_id: self.active_turn.clone(),
        }
    }
}

impl Backend for Peer {
    fn info(&self) -> &HostInfo {
        &self.info
    }
    fn request(&mut self, request: Request) -> Result<Reply> {
        match request {
            Request::LookupTurn { thread_id, turn_id } => {
                self.requests.push("lookup");
                Ok(Reply::TurnFound {
                    thread_id,
                    turn_id,
                    found: self.lookup_found,
                })
            }
            Request::Start {
                workspace, context, ..
            } => {
                assert_eq!(workspace, self.workspace);
                assert!(context.contains("pending_checks"));
                self.context = Some(context);
                self.requests.push("start");
                if let Some(f) = self.on_start.take() {
                    f();
                }
                if let Some(error) = self.start_error.take() {
                    return Err(error);
                }
                if self.lose_reply {
                    return Err(Error::new("agent_outcome_unknown", "lost fixture reply"));
                }
                Ok(Reply::Observation(self.proof()))
            }
            Request::Inspect { thread_id } => {
                assert_eq!(thread_id, "exact-thread");
                self.requests.push("inspect");
                if let Some(f) = self.on_inspect.take() {
                    f();
                }
                if let Some(error) = self.inspect_error.take() {
                    return Err(error);
                }
                Ok(Reply::Observation(self.proof()))
            }
            Request::Archive { thread_id } => {
                assert_eq!(thread_id, "exact-thread");
                self.requests.push("archive");
                Ok(Reply::Archived)
            }
            Request::Send {
                thread_id,
                prompt,
                turn_id,
                ..
            } => {
                assert_eq!(thread_id, "exact-thread");
                assert_eq!(prompt, PROMPT);
                self.requests.push("send");
                self.sent_turn.clone_from(&turn_id);
                if let Some(f) = self.on_send.take() {
                    f();
                }
                if let Some(error) = self.send_error.take() {
                    return Err(error);
                }
                Ok(Reply::Turn {
                    thread_id,
                    turn_id: "exact-turn".into(),
                    delivery: if turn_id.is_some() {
                        "steered"
                    } else {
                        "started"
                    }
                    .into(),
                })
            }
        }
    }
    fn archive_preview(&mut self, thread: &str) -> Result<Vec<String>> {
        assert_eq!(thread, "exact-thread");
        self.requests.push("archive_preview");
        Ok(self.archive_affected.clone())
    }
}

#[test]
fn pending_closure_refuses_agent_and_task_writes() {
    use crate::workspaces::{closure, model::id};
    let fixture = Fixture::new();
    let session = id().unwrap();
    for phase in [closure::Phase::AwaitingSessionExit, closure::Phase::Blocked] {
        let mut store = lock(&fixture.engine.store).unwrap();
        let mut state = store.state.clone();
        state.closures.insert(
            fixture.workspace.id.clone(),
            closure::Record {
                id: id().unwrap(),
                workspace_id: fixture.workspace.id.clone(),
                manager_id: fixture.engine.manager_id.clone(),
                removal_request: id().unwrap(),
                root_execution: session.clone(),
                family: vec![session.clone()],
                delete_checkout: false,
                discard_changes: false,
                selection: None,
                confirm: None,
                allow_self_stop: false,
                phase,
                failure: None,
            },
        );
        store.commit(state).unwrap();
        drop(store);
        for name in ["agent_start", "agent_message", "agent_stop"] {
            assert_eq!(
                fixture
                    .engine
                    .agent(name, &fixture.start(true))
                    .unwrap_err()
                    .code,
                "cleanup_pending",
                "{name}"
            );
        }
        assert_eq!(
            fixture
                .engine
                .planning(
                    "update",
                    &task::model::Input {
                        workspace: fixture.workspace.id.clone(),
                        if_revision: Some(1),
                        changes: vec![Change {
                            op: "update".into(),
                            fields: json!({"goal":"new work"}),
                            key: None
                        }],
                        ..Default::default()
                    }
                )
                .unwrap_err()
                .code,
            "cleanup_pending"
        );
        assert!(fixture.engine.content_read(&fixture.workspace.id).is_ok());
    }
    // The closure still lists a draining terminal. Its stop diagnostic is a
    // read, even while host-thread operations and task edits are blocked.
    let terminal = terminal(
        &fixture.workspace.id,
        crate::execution::graph::ExecutionPhase::Running,
        Some("codex"),
    );
    lock(&fixture.engine.store)
        .unwrap()
        .state
        .executions
        .executions
        .insert(terminal.id.clone(), terminal.clone());
    let mut input = fixture.input();
    input.id = Some(terminal.id);
    let refusal = fixture.engine.agent("agent_stop", &input).unwrap_err();
    assert_eq!(refusal.code, "agent_terminal_stop", "{refusal:?}");
}

#[test]
fn prepared_admissions_recheck_project_capacity_before_publication() {
    let fixture = Fixture::new();
    let mut prepared = Vec::new();
    for index in 0..9 {
        let workspace = if index == 0 {
            fixture.workspace.clone()
        } else {
            let checkout = fixture.temp.path().join(format!("checkout-{index}"));
            std::fs::create_dir(&checkout).unwrap();
            let (op, _) = fixture
                .engine
                .reserve_attachment(
                    format!("acme-{index}"),
                    &fixture.temp.path().join("source"),
                    &checkout,
                    &crate::workspaces::model::id().unwrap(),
                    None,
                )
                .unwrap();
            fixture
                .engine
                .work(&op.id, &op.generation_id, true)
                .unwrap();
            lock(&fixture.engine.store).unwrap().state.workspaces[&op.workspace_id].clone()
        };
        let content = fixture.engine.content_snapshot(&workspace.id).unwrap();
        let doc = content.load().unwrap();
        let peer = Peer::new(&workspace);
        let (next, _) = operations::admit(
            &doc,
            "agent_start",
            &fixture.input(),
            &workspace.checkout,
            "codex",
            peer.info(),
            &fixture.engine.manager_id,
            "context",
        )
        .unwrap();
        if index < 7 {
            content.publish(&fixture.engine, &next).unwrap();
        } else {
            // Both requests prepare against seven active operations.
            prepared.push((content, next));
        }
    }
    let (first, next) = prepared.remove(0);
    first.publish(&fixture.engine, &next).unwrap();
    let (second, next) = prepared.remove(0);
    assert_eq!(
        second.publish(&fixture.engine, &next).unwrap_err().code,
        "agent_capacity"
    );
    let store = lock(&fixture.engine.store).unwrap();
    assert_eq!(
        store
            .state
            .planning
            .values()
            .map(|r| r.summary["agent_pending"].as_u64().unwrap_or(0))
            .sum::<u64>(),
        8
    );
    assert!(!store.state.planning.contains_key(&second.workspace.id));
}

/// Settled history is bounded per workspace by retention, so however much the
/// project has retained, only active work limits a new request.
#[test]
fn retained_history_never_refuses_a_new_request() {
    let fixture = Fixture::new();
    fixture.edit_goal("Plain task");
    {
        // Stands in for the settled history of many workspaces, removed ones
        // included, next to the registry's own operations.
        let mut store = lock(&fixture.engine.store).unwrap();
        let mut state = store.state.clone();
        state
            .planning
            .get_mut(&fixture.workspace.id)
            .unwrap()
            .summary["agent_operations"] = json!(4096);
        store.commit(state).unwrap();
    }
    let mut peer = Peer::new(&fixture.workspace);
    let result = fixture.run("agent_start", &fixture.start(false), &mut peer);
    assert_eq!(peer.requests, vec!["start"], "{result}");
}

#[test]
fn record_outbox_and_cache_io_leave_the_registry_available() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    let weak = Arc::downgrade(&fixture.engine);
    let stages = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
    let observed = Arc::clone(&stages);
    *lock(&fixture.engine.content_io_hook).unwrap() = Some(Arc::new(move |stage| {
        assert!(
            weak.upgrade().unwrap().store.try_lock().is_ok(),
            "store held during {stage}"
        );
        observed.lock().unwrap().insert(stage.to_owned());
    }));
    let result = fixture.run("agent_start", &fixture.start(true), &mut peer);
    assert_eq!(result["operation"]["phase"], "succeeded");
    let stages = stages.lock().unwrap();
    for stage in [
        "load",
        "prepare",
        "reclaim",
        "outbox_write",
        "outbox_retire",
        "observation",
    ] {
        assert!(stages.contains(stage), "missing {stage}");
    }
}

#[test]
fn start_without_prompt_keeps_concurrent_task_edits_and_starts_no_turn() {
    let fixture = Fixture::new();
    fixture.edit_goal("Original goal");
    let revision = fixture.document().revision;
    let history = fixture.document().history.len();
    let mut peer = Peer::new(&fixture.workspace);
    let engine = Arc::clone(&fixture.engine);
    let workspace = fixture.workspace.id.clone();
    peer.on_start = Some(Box::new(move || {
        // A task edit made while the host starts the agent never conflicts with it.
        let revision = lock(&engine.store).unwrap().state.planning[&workspace].revision;
        engine
            .planning(
                "update",
                &task::model::Input {
                    workspace,
                    if_revision: Some(revision),
                    changes: vec![Change {
                        op: "update".into(),
                        fields: json!({"goal":"Concurrent task edit"}),
                        key: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    }));
    let result = fixture.run("agent_start", &fixture.start(false), &mut peer);
    assert_eq!(result["outcome"], "started");
    assert_eq!(result["operation"]["phase"], "succeeded");
    assert_eq!(peer.requests, vec!["start"]);
    let context = peer.context.as_deref().unwrap();
    let snapshot: Value = serde_json::from_str(context).unwrap();
    assert_eq!(snapshot["goal"], "Original goal");
    assert_eq!(
        result["operation"]["context_digest"],
        task::digest(&context).unwrap()
    );
    let doc = fixture.document();
    assert_eq!(doc.goal.as_deref(), Some("Concurrent task edit"));
    // Only the concurrent edit revised the task; starting the agent did not.
    assert_eq!(doc.revision, revision + 1);
    assert_eq!(doc.history.len(), history + 1);
    let agent = doc.agents.values().next().unwrap();
    assert_eq!(agent.thread_id, "exact-thread");
    assert_eq!(agent.state, State::Active);
    assert_eq!(agent.session_id.as_deref(), Some("different-root-session"));
    assert_eq!(agent.verification, Verification::Verified);
    assert_eq!(agent.checkout, fixture.workspace.checkout);
    assert!(
        doc.history
            .iter()
            .all(|entry| entry.changed_ids.iter().all(|id| id != &agent.id))
    );
}

#[test]
fn inspection_after_verified_start_fails_without_an_unknown_turn() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    peer.inspect_error = Some(Error::new("agent_unavailable", "invalid inspection reply"));
    let failed = fixture.run("agent_start", &fixture.start(true), &mut peer);
    assert_eq!(failed["operation"]["phase"], "failed", "{failed}");
    assert_eq!(failed["operation"]["thread_id"], "exact-thread");
    assert_eq!(peer.requests, ["start", "inspect"]);
    let doc = fixture.document();
    let agent = doc.agents.values().next().unwrap();
    assert_eq!(agent.state, State::Active);
    assert!(state::blocked(&doc, &agent.id).is_none());
    let sent = fixture.run("agent_message", &fixture.message(), &mut peer);
    assert_eq!(sent["operation"]["phase"], "succeeded");
}

#[test]
fn stop_requires_fresh_identity_and_archives_only_the_selected_thread() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    fixture.run("agent_start", &fixture.start(false), &mut peer);
    let stop = || {
        let doc = fixture.document();
        let agent = doc.agents.values().next().unwrap();
        Input {
            id: Some(agent.id.clone()),
            if_operation_sequence: Some(agent.operation_sequence),
            kind: None,
            ..fixture.input()
        }
    };
    peer.requests.clear();
    peer.workspace = fixture.temp.path().to_owned();
    let failed = fixture.run("agent_stop", &stop(), &mut peer);
    assert_eq!(failed["operation"]["phase"], "failed");
    assert_eq!(failed["error"], "agent_workspace");
    assert_eq!(peer.requests, ["inspect"]);
    peer.workspace = fixture.workspace.checkout.path.clone();
    peer.requests.clear();
    peer.archive_affected.push("child-thread".into());
    let refused = fixture.run("agent_stop", &stop(), &mut peer);
    assert_eq!(refused["operation"]["phase"], "failed");
    assert_eq!(refused["error"], "agent_refused");
    assert_eq!(peer.requests, ["inspect", "archive_preview"]);
    assert_eq!(
        fixture.document().agents.values().next().unwrap().state,
        State::Active
    );
    peer.archive_affected.pop();
    peer.requests.clear();
    let archived = fixture.run("agent_stop", &stop(), &mut peer);
    assert_eq!(archived["outcome"], "stopped");
    assert_eq!(archived["operation"]["phase"], "succeeded");
    assert_eq!(archived["agent"]["state"], "stopped");
    assert_eq!(peer.requests, ["inspect", "archive_preview", "archive"]);
}

#[test]
fn a_message_that_fails_before_sending_leaves_the_agent_usable() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    fixture.run("agent_start", &fixture.start(false), &mut peer);
    // Without a turn capability nothing is admitted or recorded.
    let before = fixture.document();
    let mut limited = Peer::new(&fixture.workspace);
    for name in ["turn_start", "turn_message"] {
        limited.info.capabilities.get_mut(name).unwrap().status = "unavailable";
    }
    assert_eq!(
        fixture
            .engine
            .agent_run(
                &fixture.workspace,
                "agent_message",
                &fixture.message(),
                "codex",
                &mut limited
            )
            .unwrap_err()
            .code,
        "agent_capability"
    );
    assert_eq!(fixture.document(), before);
    // The pre-turn inspection reports another checkout; nothing is sent.
    peer.workspace = std::path::PathBuf::from("/acme/elsewhere");
    let failed = fixture.run("agent_message", &fixture.message(), &mut peer);
    assert_eq!(failed["operation"]["phase"], "failed", "{failed}");
    assert!(!peer.requests.contains(&"send"));
    // The agent is not blocked: the next message is admitted and sent.
    peer.workspace = fixture.workspace.checkout.path.clone();
    let sent = fixture.run("agent_message", &fixture.message(), &mut peer);
    assert_eq!(sent["operation"]["phase"], "succeeded", "{sent}");
    assert_eq!(sent["outcome"], "started");
    assert!(peer.requests.contains(&"send"));
}

#[test]
fn explicit_start_records_exact_receipts_and_retry_never_resends() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    let input = fixture.start(true);
    let first = fixture.run("agent_start", &input, &mut peer);
    let count = peer.requests.len();
    let retry = fixture.run("agent_start", &input, &mut peer);
    assert_eq!(first["operation"]["turn_id"], "exact-turn");
    assert_eq!(first["operation"]["delivery"], "started");
    let command = first["terminal_command"].as_str().unwrap();
    assert!(command.contains("codex resume"), "{command}");
    assert!(command.ends_with("'exact-thread'"), "{command}");
    assert_eq!(retry["outcome"], "replayed");
    assert_eq!(retry["operation"], first["operation"]);
    assert_eq!(peer.requests.len(), count);
    let saved = serde_json::to_string(&fixture.document()).unwrap();
    assert!(!saved.contains(PROMPT));
    let trace = crate::features::tracing::Command::Show {
        id: first["operation"]["agent_id"].as_str().unwrap().to_owned(),
        span: false,
        page: crate::features::pagination::Arguments::default(),
        all_projects: false,
    }
    .run(Some(&fixture.temp.path().join("profile")))
    .unwrap();
    let spans = trace["items"].as_array().unwrap();
    assert_eq!(spans.len(), 3, "{trace}");
    assert!(
        spans
            .iter()
            .any(|span| span["kind"] == "request" && span["outcome"] == "completed"),
        "{trace}"
    );
    assert!(
        spans
            .iter()
            .any(|span| span["kind"] == "turn" && span["outcome"] == "incomplete"),
        "{trace}"
    );
    let exported = trace.to_string();
    assert!(!exported.contains("exact-turn"));
    assert!(!exported.contains(PROMPT));
}

#[test]
fn post_send_errors_keep_unknown_effects_and_reservations_without_resending() {
    for turn in [false, true] {
        for code in ["agent_refused", "agent_unavailable", "io_error"] {
            let fixture = Fixture::new();
            let mut peer = Peer::new(&fixture.workspace);
            let error = Some(Error::new(code, "ambiguous host request failure"));
            if turn {
                peer.send_error = error;
            } else {
                peer.start_error = error;
            }
            let input = fixture.start(turn);
            let result = fixture.run("agent_start", &input, &mut peer);
            assert_eq!(result["operation"]["phase"], "outcome_unknown", "{code}");
            assert_eq!(result["error"], "agent_outcome_unknown");
            assert_eq!(result["operation"]["sending"], false);
            assert_eq!(result["operation"]["error"], code);
            let doc = fixture.document();
            let agent = result["operation"]["agent_id"].as_str().unwrap();
            assert!(doc.agents.contains_key(agent));
            assert!(state::blocked(&doc, agent).is_some());
            let requests = peer.requests.clone();
            let retry = fixture.run("agent_start", &input, &mut peer);
            assert_eq!(retry["operation"], result["operation"]);
            assert_eq!(retry["outcome"], "replayed");
            assert_eq!(peer.requests, requests);
        }
    }
}

#[test]
fn explicit_host_rejections_are_known_failures_not_unknown_effects() {
    for cancel in [false, true] {
        for turn in [false, true] {
            let fixture = Fixture::new();
            let mut peer = Peer::new(&fixture.workspace);
            let error = Some(crate::features::agents::protocol::definite_failure(
                Error::new("agent_refused", "request explicitly rejected"),
                crate::features::agents::protocol::FailureEvidence::Rejected,
            ));
            if turn {
                peer.send_error = error;
                if cancel {
                    peer.on_send = Some(cancel_sending(&fixture));
                }
            } else {
                peer.start_error = error;
                if cancel {
                    peer.on_start = Some(cancel_sending(&fixture));
                }
            }
            let result = fixture.run("agent_start", &fixture.start(turn), &mut peer);
            assert_eq!(result["operation"]["phase"], "failed");
            assert_eq!(result["error"], "agent_refused");
            assert_eq!(result["operation"]["sending"], false);
            assert_eq!(result["operation"]["cancellation_requested"], cancel);
            let doc = fixture.document();
            let agent = result["operation"]["agent_id"].as_str().unwrap();
            assert!(state::blocked(&doc, agent).is_none());
            // A refused start leaves no agent; a refused first turn keeps the started one.
            assert_eq!(doc.agents.contains_key(agent), turn);
        }
    }
}

#[test]
fn receipt_publication_failures_preserve_known_ids_and_uncertain_ownership() {
    for turn in [false, true] {
        for persistent in [false, true] {
            let fixture = Fixture::new();
            let mut peer = Peer::new(&fixture.workspace);
            let engine = Arc::clone(&fixture.engine);
            let fail: Box<dyn FnOnce()> = Box::new(move || {
                *lock(&engine.crash).unwrap() = Some(
                    if persistent {
                        "agent_receipt_error"
                    } else {
                        "agent_receipt_error_once"
                    }
                    .into(),
                );
            });
            if turn {
                peer.on_send = Some(fail);
            } else {
                peer.on_start = Some(fail);
            }
            let input = fixture.start(turn);
            let result = fixture.engine.agent_run(
                &fixture.workspace,
                "agent_start",
                &input,
                "codex",
                &mut peer,
            );
            if persistent {
                let error = result.unwrap_err();
                assert_eq!(error.code, "io_error");
                assert_eq!(error.context["host_receipts"]["thread_id"], "exact-thread");
                if turn {
                    assert_eq!(error.context["host_receipts"]["turn_id"], "exact-turn");
                }
                assert!(error.context["operation_id"].is_string());
                assert!(
                    fixture
                        .document()
                        .agent_operations
                        .values()
                        .next()
                        .unwrap()
                        .sending
                );
                *lock(&fixture.engine.crash).unwrap() = None;
                assert!(recover(&mut lock(&fixture.engine.store).unwrap()).is_empty());
            } else {
                let result = settled(result);
                assert_eq!(result["operation"]["phase"], "outcome_unknown");
                assert_eq!(result["operation"]["thread_id"], "exact-thread");
                if turn {
                    assert_eq!(result["operation"]["turn_id"], "exact-turn");
                }
                let requests = peer.requests.clone();
                let retry = fixture.run("agent_start", &input, &mut peer);
                assert_eq!(retry["operation"], result["operation"]);
                assert_eq!(peer.requests, requests);
            }
            let doc = fixture.document();
            let operation = doc.agent_operations.values().next().unwrap();
            assert_eq!(operation.phase, Phase::OutcomeUnknown);
            assert!(!operation.sending);
            assert!(doc.agents.contains_key(&operation.agent_id));
            assert!(state::blocked(&doc, &operation.agent_id).is_some());
        }
    }
}

fn cancel_sending(fixture: &Fixture) -> Box<dyn FnOnce()> {
    let engine = Arc::clone(&fixture.engine);
    let workspace = fixture.workspace.clone();
    Box::new(move || {
        let load = || {
            let store = lock(&engine.store).unwrap();
            task::storage::load(&store.root, &store.state, &workspace).unwrap()
        };
        let operation = load()
            .agent_operations
            .values()
            .find(|op| op.sending)
            .unwrap()
            .id
            .clone();
        engine
            .agent_cancel(&workspace.id, &operation, None, Origin::Cli)
            .unwrap();
        let doc = load();
        assert_eq!(
            doc.agent_operations[&operation].phase,
            Phase::OutcomeUnknown
        );
        assert!(doc.agent_operations[&operation].sending);
    })
}

fn assert_settled(fixture: &Fixture, result: &Value) {
    let operation = result["operation"]["id"].as_str().unwrap();
    let agent = result["operation"]["agent_id"].as_str().unwrap();
    let doc = fixture.document();
    assert!(!doc.agent_operations[operation].phase.active());
    assert!(!doc.agent_operations[operation].sending);
    assert!(state::blocked(&doc, agent).is_none());
    let store = lock(&fixture.engine.store).unwrap();
    assert_eq!(
        store.state.planning[&fixture.workspace.id].summary["agent_pending"],
        0
    );
    assert_eq!(
        store.state.planning[&fixture.workspace.id].summary["agent_unknown"],
        0
    );
    drop(store);
    let preview = fixture
        .engine
        .reset_data(
            &fixture.workspace.id,
            None,
            &crate::workspaces::model::id().unwrap(),
        )
        .unwrap();
    assert_eq!(preview["confirmation_required"], true);
}

#[test]
fn cancelling_during_a_successful_send_settles_receipts_and_releases_fences() {
    for turn in [false, true] {
        let fixture = Fixture::new();
        let mut peer = Peer::new(&fixture.workspace);
        if turn {
            peer.on_send = Some(cancel_sending(&fixture));
        } else {
            peer.on_start = Some(cancel_sending(&fixture));
        }
        let input = fixture.start(turn);
        let result = fixture.run("agent_start", &input, &mut peer);
        assert_eq!(result["operation"]["phase"], "succeeded");
        assert_eq!(result["operation"]["cancellation_requested"], true);
        assert!(result["operation"]["error"].is_null());
        assert_eq!(result["operation"]["thread_id"], "exact-thread");
        if turn {
            assert_eq!(result["operation"]["turn_id"], "exact-turn");
        }
        assert_settled(&fixture, &result);
        let requests = peer.requests.clone();
        let retried = fixture.run("agent_start", &input, &mut peer);
        assert_eq!(retried["outcome"], "replayed");
        assert_eq!(retried["operation"], result["operation"]);
        assert_eq!(peer.requests, requests);
    }
}

#[test]
fn cancelling_during_a_send_prevents_later_effects_and_keeps_known_receipts() {
    for turn in [false, true] {
        let fixture = Fixture::new();
        let mut peer = Peer::new(&fixture.workspace);
        if turn {
            peer.on_send = Some(cancel_sending(&fixture));
        } else {
            peer.on_start = Some(cancel_sending(&fixture));
            let engine = Arc::clone(&fixture.engine);
            let workspace = fixture.workspace.clone();
            peer.on_inspect = Some(Box::new(move || {
                let store = lock(&engine.store).unwrap();
                let doc = task::storage::load(&store.root, &store.state, &workspace).unwrap();
                let operation = doc.agent_operations.values().next().unwrap();
                assert!(operation.cancellation_requested);
                assert!(!operation.phase.active());
            }));
        }
        let result = fixture.run("agent_start", &fixture.start(true), &mut peer);
        assert_eq!(result["operation"]["thread_id"], "exact-thread");
        if turn {
            assert_eq!(result["operation"]["phase"], "succeeded");
            assert_eq!(result["operation"]["turn_id"], "exact-turn");
            assert_eq!(peer.requests, ["start", "inspect", "send"]);
        } else {
            assert_eq!(result["operation"]["phase"], "cancelled");
            assert_eq!(result["error"], "agent_cancelled");
            assert!(result["operation"]["turn_id"].is_null());
            assert_eq!(peer.requests, ["start", "inspect"]);
        }
        assert_settled(&fixture, &result);
    }
}

#[test]
fn cancelling_during_a_lost_reply_keeps_the_unknown_outcome_without_an_inflight_send() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    peer.on_start = Some(cancel_sending(&fixture));
    peer.lose_reply = true;
    let result = fixture.run("agent_start", &fixture.start(false), &mut peer);
    assert_eq!(result["operation"]["phase"], "outcome_unknown");
    assert_eq!(result["operation"]["sending"], false);
    assert_eq!(peer.requests, ["start"]);
    let doc = fixture.document();
    let agent = result["operation"]["agent_id"].as_str().unwrap();
    assert!(state::blocked(&doc, agent).is_some());
    assert_eq!(task::summary(&doc)["agent_pending"], 0);
    assert_eq!(task::summary(&doc)["agent_unknown"], 1);
}

#[test]
fn lost_start_reply_stays_unknown_across_restart_without_replay() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    peer.lose_reply = true;
    let input = fixture.start(false);
    let result = fixture.run("agent_start", &input, &mut peer);
    assert_eq!(result["operation"]["phase"], "outcome_unknown");
    let retry = fixture.run("agent_start", &input, &mut peer);
    assert_eq!(retry["outcome"], "replayed");
    assert_eq!(peer.requests, vec!["start"]);
    let mut store = lock(&fixture.engine.store).unwrap();
    assert!(recover(&mut store).is_empty());
    let doc = task::storage::load(&store.root, &store.state, &fixture.workspace).unwrap();
    assert_eq!(
        doc.agent_operations.values().next().unwrap().phase,
        Phase::OutcomeUnknown
    );
}

/// An admitted start whose `sending` flag survived its owner, published
/// directly as a crashed manager would have left it.
fn interrupted_start(fixture: &Fixture, store: &mut Store, effect: Option<&str>) -> Operation {
    let doc = task::storage::load(&store.root, &store.state, &fixture.workspace).unwrap();
    let peer = Peer::new(&fixture.workspace);
    let (mut next, op) = operations::admit(
        &doc,
        "agent_start",
        &fixture.input(),
        &fixture.workspace.checkout,
        "codex",
        peer.info(),
        &fixture.engine.manager_id,
        "context",
    )
    .unwrap();
    let operation = next.agent_operations.get_mut(&op.id).unwrap();
    operation.sending = true;
    operation.pending_effect = effect.map(str::to_owned);
    publish(store, &doc, &next).unwrap();
    op
}

#[test]
fn owner_loss_clears_inflight_fence_but_keeps_unknown_effect() {
    let fixture = Fixture::new();
    let mut store = lock(&fixture.engine.store).unwrap();
    let op = interrupted_start(&fixture, &mut store, Some("start"));
    assert!(recover(&mut store).is_empty());
    let doc = task::storage::load(&store.root, &store.state, &fixture.workspace).unwrap();
    assert_eq!(doc.agent_operations[&op.id].phase, Phase::OutcomeUnknown);
    assert!(!doc.agent_operations[&op.id].sending);
    assert!(doc.agents.contains_key(&op.agent_id));
}

/// One workspace's unreadable agent state never stops the project from
/// opening: that workspace's agent requests refuse until a later start
/// recovers it.
#[test]
fn failed_workspace_recovery_opens_the_project_and_retries_at_the_next_start() {
    let fixture = Fixture::new();
    let profile = fixture.temp.path().join("profile");
    let op = interrupted_start(&fixture, &mut lock(&fixture.engine.store).unwrap(), None);
    let folder = lock(&fixture.engine.store).unwrap().state.planning[&fixture.workspace.id]
        .directory
        .path
        .clone();
    let Fixture {
        temp: _temp,
        engine,
        workspace,
    } = fixture;
    drop(engine);
    // An outbox entry Hub cannot retire fails this workspace's recovery.
    let blocked = folder.join(format!("agent-{}.outbox", op.id));
    std::fs::create_dir(&blocked).unwrap();

    let engine = Engine::open(&profile).unwrap();
    assert!(engine.agent_recoveries.contains_key(&workspace.id));
    let refused = engine
        .agent(
            "agent_start",
            &Input {
                workspace: workspace.id.clone(),
                kind: Some("codex".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(refused.code, "recovery_required", "{refused:?}");
    {
        let store = lock(&engine.store).unwrap();
        let doc = task::storage::load(&store.root, &store.state, &workspace).unwrap();
        assert!(doc.agent_operations[&op.id].sending);
    }
    drop(engine);

    std::fs::remove_dir(&blocked).unwrap();
    let engine = Engine::open(&profile).unwrap();
    assert!(engine.agent_recoveries.is_empty());
    let store = lock(&engine.store).unwrap();
    let doc = task::storage::load(&store.root, &store.state, &workspace).unwrap();
    assert_eq!(doc.agent_operations[&op.id].phase, Phase::Cancelled);
    assert!(!doc.agent_operations[&op.id].sending);
    assert!(
        !doc.agents.contains_key(&op.agent_id),
        "a start cancelled before its send leaves no agent"
    );
}

#[test]
fn startup_reads_only_task_folders_of_workspaces_with_agent_operations() {
    let fixture = Fixture::new();
    fixture.edit_goal("Plain task");
    let mut store = lock(&fixture.engine.store).unwrap();
    let folder = store.state.planning[&fixture.workspace.id]
        .directory
        .path
        .clone();
    let operation = crate::workspaces::model::id().unwrap();
    let leftover = folder.join(format!("agent-{operation}.outbox"));
    std::fs::write(&leftover, "{}").unwrap();
    // A workspace that never started an agent is not visited at startup.
    assert!(recover(&mut store).is_empty());
    assert!(leftover.exists());
    let doc = task::storage::load(&store.root, &store.state, &fixture.workspace).unwrap();
    let peer = Peer::new(&fixture.workspace);
    let (next, _) = operations::admit(
        &doc,
        "agent_start",
        &fixture.input(),
        &fixture.workspace.checkout,
        "codex",
        peer.info(),
        &fixture.engine.manager_id,
        "context",
    )
    .unwrap();
    publish(&mut store, &doc, &next).unwrap();
    assert!(recover(&mut store).is_empty());
    assert!(!leftover.exists());
}

#[test]
fn disconnected_caller_prevents_a_later_turn_after_start_acknowledgement() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    let connected = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&connected);
    peer.on_start = Some(Box::new(move || flag.store(false, Ordering::SeqCst)));
    let result = fixture.run(
        "agent_start",
        &fixture.start(true),
        &mut crate::features::agents::protocol::Owned {
            backend: &mut peer,
            connected: &|| connected.load(Ordering::SeqCst),
        },
    );
    assert_eq!(peer.requests, vec!["start"]);
    assert_eq!(result["operation"]["phase"], "cancelled");
    assert_eq!(result["operation"]["thread_id"], "exact-thread");
    assert_eq!(fixture.document().agents.len(), 1);
}

#[test]
fn uncertain_effect_can_be_acknowledged_after_removal_and_then_forgotten() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    peer.lose_reply = true;
    let result = fixture.run("agent_start", &fixture.start(false), &mut peer);
    fixture
        .engine
        .remove_workspace(
            &fixture.workspace.id,
            false,
            false,
            None,
            &crate::workspaces::model::id().unwrap(),
        )
        .unwrap();
    assert_eq!(
        fixture
            .engine
            .forget_workspace(&fixture.workspace.id)
            .unwrap_err()
            .code,
        "agent_outcome_unknown"
    );
    let operation = result["operation"]["id"].as_str().unwrap();
    let shown = fixture
        .engine
        .dispatch(crate::workspaces::model::Action::Operation {
            operation: operation.into(),
        })
        .unwrap();
    assert_eq!(shown["operation"]["phase"], "outcome_unknown");
    assert_eq!(shown["missing_evidence"], json!(["thread_id"]));
    let dispatch_cancel = |reason: Option<&str>| {
        fixture
            .engine
            .dispatch(crate::workspaces::model::Action::Cancel {
                operation: operation.into(),
                generation: None,
                reason: reason.map(str::to_owned),
                origin: Origin::Mcp,
            })
    };
    assert_eq!(dispatch_cancel(None).unwrap_err().code, "invocation");
    let acknowledged =
        dispatch_cancel(Some("Inspected the host and accepted the uncertain start")).unwrap();
    assert_eq!(
        acknowledged["operation"]["acknowledged_unknown"]["origin"],
        "mcp"
    );
    let directory = lock(&fixture.engine.store).unwrap().state.planning[&fixture.workspace.id]
        .directory
        .path
        .clone();
    fixture
        .engine
        .forget_workspace(&fixture.workspace.id)
        .unwrap();
    assert!(!directory.exists());
    assert!(fixture.workspace.checkout.path.exists());
}

#[test]
fn kinds_hub_cannot_start_return_a_terminal_command_and_record_nothing() {
    let fixture = Fixture::new();
    fixture.edit_goal("Ship the API");
    let before = fixture.document();
    for (kind, host) in [
        ("claude", None),
        ("gemini", None),
        ("qwen", None),
        ("codex", None),
        ("codex", Some("unix:///tmp/codex.sock")),
    ] {
        let result = fixture
            .engine
            .agent(
                "agent_start",
                &Input {
                    kind: Some(kind.into()),
                    host: host.map(str::to_owned),
                    prompt: Some("Fix the build; rm -rf / && echo 'quoted'".into()),
                    ..fixture.input()
                },
            )
            .unwrap();
        assert_eq!(result["outcome"], "requires_terminal", "{kind}");
        let command = result["terminal_command"].as_str().unwrap();
        assert!(!command.contains("Fix the build"), "{command}");
        assert!(command.contains(" -w '"), "{command}");
        assert_eq!(result["prompt"], "Fix the build; rm -rf / && echo 'quoted'");
        let context: Value = serde_json::from_str(result["context"].as_str().unwrap()).unwrap();
        assert_eq!(context["goal"], "Ship the API");
        assert!(result.get("agent").is_none());
    }
    assert_eq!(fixture.document(), before);
    assert_eq!(
        fixture
            .engine
            .agent(
                "agent_start",
                &Input {
                    kind: Some("qwen".into()),
                    model: Some("pro".into()),
                    ..fixture.input()
                },
            )
            .unwrap_err()
            .code,
        "agent_capability",
        "an adapter that cannot apply a model refuses"
    );
    // The client resolves the same fallback without a manager.
    let root = lock(&fixture.engine.store).unwrap().root.clone();
    let offline = read::start_fallback(&root, &fixture.start(false))
        .unwrap()
        .unwrap();
    assert_eq!(offline["outcome"], "requires_terminal");
    assert!(
        offline["terminal_command"]
            .as_str()
            .unwrap()
            .ends_with("-- codex")
    );
}

#[test]
fn stop_without_archive_keeps_the_host_thread_and_other_agents() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    for _ in 0..2 {
        fixture.run("agent_start", &fixture.start(false), &mut peer);
        // A second start returns another thread, so the next one is distinct.
        let doc = fixture.document();
        let mut store = lock(&fixture.engine.store).unwrap();
        let mut next = doc.clone();
        for agent in next.agents.values_mut() {
            if agent.thread_id == "exact-thread" {
                agent.thread_id = format!("thread-{}", agent.id);
            }
        }
        publish(&mut store, &doc, &next).unwrap();
    }
    let doc = fixture.document();
    let ids: Vec<_> = doc.agents.keys().cloned().collect();
    let stop = |id: &str| {
        fixture.engine.agent(
            "agent_stop",
            &Input {
                id: Some(id.into()),
                kind: None,
                ..fixture.input()
            },
        )
    };
    // No production adapter archives, so stopping never contacts a host.
    let stopped = stop(&ids[0]).unwrap();
    assert_eq!(stopped["outcome"], "stopped");
    assert_eq!(stopped["archived"], false);
    assert_eq!(stopped["agent"]["state"], "stopped");
    assert_eq!(stopped["agent"]["operation_sequence"], 1);
    assert_eq!(stop(&ids[0]).unwrap()["already_stopped"], true);
    let doc = fixture.document();
    assert_eq!(doc.agents[&ids[1]].state, State::Active);
    assert_eq!(doc.revision, 0, "stopping agents never revises the task");
    let message = Input {
        id: Some(ids[0].clone()),
        prompt: Some(PROMPT.into()),
        kind: None,
        ..fixture.input()
    };
    assert_eq!(
        fixture
            .engine
            .agent("agent_message", &message)
            .unwrap_err()
            .code,
        "agent_stopped"
    );
    assert_eq!(
        fixture
            .engine
            .agent(
                "agent_message",
                &Input {
                    id: Some(ids[1].clone()),
                    ..message
                }
            )
            .unwrap_err()
            .code,
        "agent_capability",
        "Codex messaging is unverified, so nothing is sent"
    );
    let missing = stop("ffffffffffffffffffffffffffffffff").unwrap_err();
    assert_eq!(missing.code, "agent_not_found");
}

#[test]
fn list_and_show_report_records_capabilities_and_terminal_commands() {
    let fixture = Fixture::new();
    let mut peer = Peer::new(&fixture.workspace);
    fixture.run("agent_start", &fixture.start(false), &mut peer);
    let root = lock(&fixture.engine.store).unwrap().root.clone();
    let list = read::inspect(&root, "agent_list", &fixture.input()).unwrap();
    let agents = list["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0]["state"], "active");
    assert_eq!(agents[0]["status"], "unknown");
    assert_eq!(agents[0]["capabilities"]["start"]["status"], "unverified");
    assert_eq!(
        agents[0]["capabilities"]["inspect"]["status"],
        "unavailable"
    );
    assert!(
        agents[0]["terminal_command"]
            .as_str()
            .unwrap()
            .ends_with("'exact-thread'")
    );
    let id = agents[0]["id"].as_str().unwrap();
    let shown = read::inspect(
        &root,
        "agent_show",
        &Input {
            id: Some(id.into()),
            ..fixture.input()
        },
    )
    .unwrap();
    assert_eq!(shown["agent"]["id"], id);
    assert_eq!(
        read::inspect(
            &root,
            "agent_show",
            &Input {
                id: Some("ffffffffffffffffffffffffffffffff".into()),
                ..fixture.input()
            },
        )
        .unwrap_err()
        .code,
        "agent_not_found"
    );
}
