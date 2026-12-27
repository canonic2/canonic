//! Public job management independent of the RPC worker and connection.
use super::{Inbound, RequestContext, Session, TaskId, TaskRequest, catalog, frame, options};
use crate::fixture::WAIT;
use canonic_mcp_kit::{
    jobs::Store,
    task::{self, Question, State},
};
use serde_json::json;
use std::sync::{Arc, mpsc};

fn session() -> Session {
    let mut options = options();
    options.session.tasks.as_mut().expect("tasks").max_running = 1;
    Session::new(catalog(), options.session)
}

fn policy() -> task::TaskOptions {
    let mut policy = super::store::policy();
    policy.max_running = 1;
    policy
}

fn tool() -> Arc<RequestContext> {
    let mut session = session();
    let Inbound::Tool { id, .. } =
        session.receive_value(frame(1, "tools/call", json!({"name":"acme_report"})))
    else {
        panic!("expected tool")
    };
    session.request_context(&id).expect("tool context")
}

fn update(task: &TaskId, action: &str) -> (TaskRequest, Arc<RequestContext>) {
    let mut session = session();
    let Inbound::Task { id, request } = session.receive_value(frame(
        2,
        "tasks/update",
        json!({
            "taskId":task,"inputResponses":{"approve":{"action":action}}
        }),
    )) else {
        panic!("expected update")
    };
    (
        request,
        session.request_context(&id).expect("update context"),
    )
}

fn park(store: &Store) -> TaskId {
    let ctx = tool();
    let job = store
        .create_with_data("acme", &ctx, 60_000, json!({"report":42}))
        .expect("create");
    let id = job.id().clone();
    let question = Question::new(&ctx, "approve", "Generate report?").expect("question");
    let parked = job.finish(State::InputRequired(question)).expect("park");
    assert_eq!(parked.status(), "input_required");
    id
}

#[test]
fn independently_bounded_executor_checks_owner_and_holds_slot_until_exit() {
    let store = Store::memory(policy(), catalog()).expect("store");
    let job = store.create("acme", &tool(), 60_000).expect("reserve");
    let id = job.id().clone();
    let (ready, started) = mpsc::channel();
    let (release, proceed) = mpsc::channel();
    let handle = job
        .spawn(move |job| {
            ready.send(()).expect("started");
            proceed.recv_timeout(WAIT).expect("cancel");
            assert!(job.stop_requested());
            State::Cancelled
        })
        .expect("launch");
    started.recv_timeout(WAIT).expect("working");
    assert_eq!(
        store.get("other", &id).expect_err("owner"),
        task::not_found()
    );
    assert_eq!(
        store.cancel("other", &id).expect_err("owner"),
        task::not_found()
    );
    assert_eq!(store.get("acme", &id).expect("poll").status(), "working");
    store.cancel("acme", &id).expect("cancel");
    store.cancel("acme", &id).expect("repeat");
    assert!(store.create("acme", &tool(), 60_000).is_err());
    release.send(()).expect("release");
    let end = handle.join().expect("worker").expect("settled");
    assert_eq!(end.status(), "cancelled");
    store.cancel("acme", &id).expect("terminal");
    assert_eq!(store.get("acme", &id).expect("retained"), end);
    let next = store.create("acme", &tool(), 60_000).expect("released");
    let lost = next.id().clone();
    drop(next);
    assert_eq!(
        store.get("acme", &lost).expect("retained").status(),
        "failed"
    );
}

#[test]
fn answers_are_owner_scoped_atomic_and_not_consumed_on_capacity_refusal() {
    let store = Store::memory(policy(), catalog()).expect("store");
    let id = park(&store);
    let (invalid, context) = update(&id, "unexpected");
    assert!(store.accept("acme", &invalid, &context).is_err());
    let (request, context) = update(&id, "accept");
    assert!(store.accept("other", &request, &context).is_err());
    let busy = store
        .create("acme", &tool(), 60_000)
        .expect("park releases slot");
    assert!(store.accept("acme", &request, &context).is_err());
    assert_eq!(
        store.get("acme", &id).expect("pending").pending_key(),
        Some("approve")
    );
    drop(busy);
    let (job, answers) = store
        .accept("acme", &request, &context)
        .expect("accept")
        .expect("once");
    assert_eq!(answers.len(), 1);
    assert_eq!(job.data()["report"], 42);
    assert!(
        store
            .accept("acme", &request, &context)
            .expect("repeat")
            .is_none()
    );
    let repeated = Question::new(&tool(), "approve", "Different operation?").expect("question");
    assert_eq!(
        job.finish(State::InputRequired(repeated))
            .expect("settle")
            .status(),
        "failed"
    );
}

#[cfg(all(unix, feature = "durable-tasks"))]
#[test]
fn durable_reopen_preserves_questions_and_does_not_replay_interrupted_effects() {
    use canonic_mcp_kit::ToolResult;
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = super::Folder::new();
    fs::set_permissions(&root.0, fs::Permissions::from_mode(0o700)).expect("private directory");
    let open = || Store::open(&root.0, policy(), catalog());
    let first = open().expect("open");
    assert!(
        open().is_err(),
        "the lock excludes a second execution owner"
    );
    let id = park(&first);
    drop(first);
    let second = open().expect("reopen");
    assert_eq!(
        second.get("acme", &id).expect("restored").pending_key(),
        Some("approve")
    );
    let (request, ctx) = update(&id, "accept");
    let (job, _) = second
        .accept("acme", &request, &ctx)
        .expect("accept")
        .expect("pending");
    assert_eq!(job.data()["report"], 42);
    // Capture the actual post-consumption disk image before the worker settles.
    let path = root.0.join(format!("{}.job", id.as_str()));
    let committed = fs::read(&path).expect("committed");
    drop(job);
    drop(second);
    fs::write(&path, committed).expect("restore interrupted image");
    let recovered = open().expect("reconcile");
    assert_eq!(
        recovered.get("acme", &id).expect("failed").status(),
        "failed"
    );
    assert!(
        recovered
            .accept("acme", &request, &ctx)
            .expect("duplicate")
            .is_none()
    );
    assert_eq!(
        recovered.get("other", &id).expect_err("scoped"),
        task::not_found()
    );
    let done = recovered
        .create("acme", &tool(), 60_000)
        .expect("new job")
        .finish(State::Completed(ToolResult::success(vec![])))
        .expect("complete");
    drop(recovered);
    let reopened = open().expect("terminal reopen");
    assert_eq!(
        reopened.get("acme", done.metadata().id()).expect("result"),
        done
    );
    drop(reopened);
    fs::write(&path, b"{}").expect("corrupt fixture");
    assert!(open().is_err(), "corrupt records cannot silently disappear");
}

#[cfg(all(unix, feature = "durable-tasks"))]
#[test]
fn uncertain_writes_stop_active_jobs_and_require_reconciliation() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = super::Folder::new();
    fs::set_permissions(&root.0, fs::Permissions::from_mode(0o700)).expect("private directory");
    let store = Store::open(&root.0, policy(), catalog()).expect("open");
    let job = store.create("acme", &tool(), 60_000).expect("create");
    let path = root.0.join(format!("{}.staged", job.id().as_str()));
    fs::write(&path, b"occupied").expect("occupy staging name");
    assert!(store.cancel("acme", job.id()).is_err());
    assert!(job.stop_requested());
    assert!(store.get("acme", job.id()).is_err());
    assert!(job.finish(State::Cancelled).is_err());
}
