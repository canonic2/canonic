//! The same private SQLite store survives both sides of a launch wait.
#![cfg(feature = "workflow-sqlite")]

use canonic_agent_kit::{
    Error,
    dispatch::{
        Binding,
        t3::{
            notices::{Launch, Observation, Ticket, due, watch},
            remote::{Remote, Transport},
        },
        workflow::{Store, shared::Shared},
    },
};
use serde_json::{Value, json};

fn launch() -> Launch {
    Launch {
        binding: Binding {
            agent: "agent".into(),
            account: "user".into(),
            workspace: "repo".into(),
            environment: "local".into(),
        },
        caller: "parent".into(),
        environment: Some("linked".into()),
        project: "remote-project".into(),
        thread: "child".into(),
        run: "first".into(),
    }
}

fn open(dir: &tempfile::TempDir) -> Shared {
    Store::new(dir.path().canonicalize().expect("root"))
        .expect("private store")
        .shared()
        .expect("open")
}

fn pending(store: &mut Shared, now: u64) -> Vec<Ticket> {
    store.transaction(|db| due(db, now)).expect("read notices")
}

fn single(store: &mut Shared, now: u64) -> Ticket {
    let mut work = pending(store, now);
    assert_eq!(work.len(), 1);
    work.pop().expect("pending notice")
}

fn settled() -> Value {
    json!({"threadId":"child","runId":"first","status":"interrupted","timedOut":false,
        "resultRun":{"runId":"answer","status":"completed"},"output":{"private":"ignored"}})
}

struct Peer(bool);

impl Transport for Peer {
    fn request(&mut self, method: &str, params: Value) -> canonic_agent_kit::relay::Result<Value> {
        if method == "tools/list" {
            let mut fields = json!({"threadId":{},"runId":{},"environmentId":{},"timeoutMs":{}});
            if self.0 {
                fields["untilDelegatedWorkSettled"] = json!({});
            }
            return Ok(
                json!({"tools":[{"name":"t3_thread_wait","inputSchema":{"type":"object","properties":fields}}]}),
            );
        }
        assert!(self.0);
        assert_eq!(method, "tools/call");
        assert_eq!(params["name"], "t3_thread_wait");
        assert_eq!(params["arguments"]["environmentId"], "linked");
        assert_eq!(params["arguments"]["untilDelegatedWorkSettled"], true);
        Ok(json!({"content":[],"structuredContent":settled()}))
    }
}

#[test]
fn older_hosts_cannot_silently_return_before_the_final_answer() {
    let dir = tempfile::tempdir().expect("temporary store");
    let mut store = open(&dir);
    assert!(
        store
            .transaction(|db| watch(db, &launch(), 0))
            .expect("registered")
    );
    let ticket = single(&mut store, 1);
    let mut older = Remote::connect(Peer(false)).expect("older");
    assert!(older.wait_for_launch(&ticket).is_err());
    let mut host = Remote::connect(Peer(true)).expect("current");
    host.set_linked_access(false);
    assert!(host.wait_for_launch(&ticket).is_err());
    host.set_linked_access(true);
    let result = host.wait_for_launch(&ticket).expect("linked wait");
    store
        .transaction(|db| ticket.observe(db, 2, Observation::Wait(&result)))
        .expect("final result");
    let delivered = single(&mut store, 3);
    assert_eq!(delivered.completion().expect("settled").run, "answer");
    assert!(host.wait_for_launch(&delivered).is_err());
}

#[test]
fn restart_during_a_linked_wait_and_again_before_inbox_commit() {
    let dir = tempfile::tempdir().expect("temporary store");
    let target = launch();
    let mut store = open(&dir);
    store
        .transaction(|db| {
            assert!(watch(db, &target, 20)?);
            db.set("launch", &json!({"runId":"first"}))
        })
        .expect("durable launch and notice");
    drop(store);
    let mut restarted = open(&dir);
    let first = single(&mut restarted, 25);
    assert_eq!(first.launch().binding.account, "user");
    assert_eq!(
        first.wait().expect("linked wait"),
        json!({"threadId":"child","environmentId":"linked",
        "runId":"first","timeoutMs":45000,"untilDelegatedWorkSettled":true})
    );
    restarted
        .transaction(|db| first.observe(db, 30, Observation::Unavailable))
        .expect("transient outage");
    assert!(
        !restarted
            .transaction(|db| watch(db, &target, 40))
            .expect("duplicate")
    );
    assert!(pending(&mut restarted, 2_029).is_empty());
    let retry = single(&mut restarted, 2_030);
    restarted
        .transaction(|db| retry.observe(db, 2_031, Observation::Wait(&settled())))
        .expect("completed");
    drop(restarted);
    let mut inbox = open(&dir);
    let pending = single(&mut inbox, 3_000);
    assert!(pending.wait().is_none());
    let result = pending.completion().expect("delivery");
    assert_eq!(result.run, "answer");
    assert_eq!(result.status, "completed");
    assert!(
        inbox
            .transaction(|db| retry.observe(db, 3_001, Observation::Discard))
            .is_err()
    );
    let key = target.key();
    let aborted: Result<(), Error> = inbox.transaction(|db| {
        pending.observe(db, 3_002, Observation::Delivered)?;
        db.set(&key, &json!("uncommitted"))?;
        Err(Error::invalid("cancel"))
    });
    assert!(aborted.is_err());
    let ready = single(&mut inbox, 3_003);
    inbox
        .transaction(|db| {
            assert!(db.get::<Value>(&key)?.is_none());
            db.set(
                &key,
                &json!({"run":ready.completion().expect("replay").run}),
            )?;
            ready.observe(db, 3_004, Observation::Delivered)
        })
        .expect("atomic delivery");
    assert!(
        inbox
            .transaction(|db| pending.observe(db, 3_005, Observation::Delivered))
            .is_err()
    );
    drop(inbox);
    let mut recovered = open(&dir);
    assert!(due_is_empty(&mut recovered));
    assert_eq!(
        recovered
            .transaction(|db| db.get::<Value>(&key))
            .expect("read"),
        Some(json!({"run":"answer"}))
    );
}

fn due_is_empty(store: &mut Shared) -> bool {
    pending(store, u64::MAX).is_empty()
}

#[test]
fn duplicate_and_stale_watchers_cannot_replace_the_caller_or_claim_a_new_watch() {
    let dir = tempfile::tempdir().expect("temporary store");
    let mut a = open(&dir);
    let mut b = open(&dir);
    let target = launch();
    assert!(a.transaction(|db| watch(db, &target, 100)).expect("watch"));
    let stale = single(&mut a, 100);
    let mut wrong = target.clone();
    wrong.binding.account = "switched".into();
    assert!(b.transaction(|db| watch(db, &wrong, 100)).is_err());
    let other = single(&mut b, 100);
    assert!(
        b.transaction(|db| other.observe(db, 100, Observation::Delivered))
            .is_err()
    );
    for field in ["threadId", "runId"] {
        let mut reply = settled();
        reply[field] = json!("elsewhere");
        assert!(
            b.transaction(|db| other.observe(db, 100, Observation::Wait(&reply)))
                .is_err()
        );
    }
    b.transaction(|db| other.observe(db, 100, Observation::Discard))
        .expect("archived caller");
    assert!(
        b.transaction(|db| watch(db, &target, 100))
            .expect("fresh observation")
    );
    assert!(
        a.transaction(|db| stale.observe(db, 101, Observation::Wait(&settled())))
            .is_err()
    );
    assert!(single(&mut a, 101).completion().is_none());
}

#[test]
fn local_timeouts_wait_for_delegated_work_and_only_get_one_last_look_after_expiry() {
    let dir = tempfile::tempdir().expect("temporary store");
    let mut store = open(&dir);
    let mut target = launch();
    target.environment = None;
    assert!(
        store
            .transaction(|db| watch(db, &target, 0))
            .expect("watch local")
    );
    let initial = single(&mut store, 0);
    assert!(
        initial
            .wait()
            .expect("local")
            .get("environmentId")
            .is_none()
    );
    assert!(
        store
            .transaction(|db| initial.observe(db, 5, Observation::Unavailable))
            .is_err()
    );
    let timeout = json!({"threadId":"child","runId":"first","status":"completed","timedOut":true});
    store
        .transaction(|db| initial.observe(db, 5, Observation::Wait(&timeout)))
        .expect("delegated work");
    assert!(pending(&mut store, 1_004).is_empty());
    drop(store);
    let mut recovered = open(&dir);
    let last = single(&mut recovered, 90_000_000);
    recovered
        .transaction(|db| last.observe(db, 90_000_000, Observation::Wait(&timeout)))
        .expect("expired");
    assert!(due_is_empty(&mut recovered));
}

#[test]
fn remote_backoff_caps_at_five_minutes_and_a_late_result_survives() {
    let dir = tempfile::tempdir().expect("temporary store");
    let mut store = open(&dir);
    assert!(
        store
            .transaction(|db| watch(db, &launch(), 0))
            .expect("register")
    );
    let mut now = 0;
    for delay in [2, 4, 8, 16, 32, 64, 128, 256, 300, 300] {
        let ticket = single(&mut store, now);
        store
            .transaction(|db| ticket.observe(db, now, Observation::Unavailable))
            .expect("backoff");
        now += delay * 1000;
        assert!(pending(&mut store, now - 1).is_empty());
    }
    let last = single(&mut store, 90_000_000);
    store
        .transaction(|db| last.observe(db, 90_000_000, Observation::Wait(&settled())))
        .expect("terminal");
    assert!(single(&mut store, 90_000_001).completion().is_some());
}

#[test]
fn future_notice_formats_are_left_for_a_compatible_reader() {
    let dir = tempfile::tempdir().expect("temporary store");
    let mut store = open(&dir);
    let key = "agent-kit/t3/launch-notices";
    let future = json!({"version":2,"data":"private"});
    store
        .transaction(|db| db.set(key, &future))
        .expect("future state");
    assert!(store.transaction(|db| watch(db, &launch(), 0)).is_err());
    assert!(store.transaction(|db| due(db, 1)).is_err());
    assert_eq!(
        store.transaction(|db| db.get::<Value>(key)).expect("read"),
        Some(future)
    );
}
