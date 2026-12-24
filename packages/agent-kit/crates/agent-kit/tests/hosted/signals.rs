//! A message is reserved durably. The application decides whether to
//! advance its exact run, separately from delivery.
use super::{Definition, Kind, Run, Signal, Status, Step, Store, Trigger, Value, json, open};
use canonic_agent_kit::dispatch::workflow::shared::{Address, Delivery};

fn wait(store: &Store, workflow: &str, key: &str) -> Run {
    let definition = Definition {
        name: workflow.into(),
        version: "1".into(),
        steps: ["first", "second"]
            .into_iter()
            .map(|name| Step {
                name: name.into(),
                kind: Kind::Signal,
                arguments: Value::Null,
            })
            .collect(),
    };
    store
        .start(definition, key, Trigger::Manual, Value::Null, 0)
        .expect("named wait")
}

const CHANNEL: Address<'static> = Address::Channel {
    workflow: "ship",
    channel: "build",
};

#[test]
fn review_can_skip_a_hundred_incompatible_channel_posts_without_consuming_them() {
    use canonic_agent_kit::dispatch::workflow::shared::Mail;
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let run = wait(&store, "ship", "one");
    let other = wait(&store, "ship", "two");
    let mut writer = store.shared().unwrap();
    let mut reader = store.shared().unwrap();
    let skipped = json!({"merge":"no","sender":"acme","padding":"a".repeat(16*1024)});
    for i in 0..100 {
        writer
            .post(&format!("skip-{i}"), CHANNEL, &skipped, 90, 1)
            .unwrap();
    }
    let target = Address::Wait {
        workflow: "ship",
        key: "one",
        step: "first",
    };
    let expected = json!({"merge":true});
    writer.post("accept", target, &expected, 80, 2).unwrap();
    writer
        .post("later", CHANNEL, &json!("after"), 90, 3)
        .unwrap();
    {
        let mut scan = reader.mailbox(&run, Some("build")).unwrap();
        for i in 0..100 {
            let Mail::Review(candidate) = scan.poll(4).unwrap() else {
                panic!("missing candidate")
            };
            assert!(!candidate.direct());
            assert_eq!(candidate.id(), format!("skip-{i}"));
            assert_eq!(candidate.value(), &skipped);
            if i == 10 {
                // Removing an earlier row must not skip a later one.
                assert_eq!(
                    writer.listen(&other, Some("build"), 4).unwrap().as_ref(),
                    Some(&skipped)
                );
            }
        }
        let Mail::Review(mut candidate) = scan.poll(4).unwrap() else {
            panic!("missing direct message")
        };
        assert!(candidate.direct());
        assert_eq!(candidate.id(), "accept");
        assert_eq!(candidate.value(), &expected);
        assert!(candidate.reserve(5).unwrap());
        assert!(!candidate.reserve(5).unwrap());
    }
    drop(reader);
    let mut reopened = store.shared().unwrap();
    assert!(reopened.mailbox(&run, None).unwrap().poll(6).is_err());
    let mut recovered = reopened.mailbox(&run, Some("build")).unwrap();
    assert!(matches!(recovered.poll(81).unwrap(), Mail::Reserved(value) if value==expected));
    let next = store
        .signal(&run, "first", Signal::Deliver(expected), 81)
        .unwrap();
    assert!(recovered.poll(81).is_err());
    let mut again = writer.mailbox(&next, Some("build")).unwrap();
    let Mail::Review(skipped) = again.poll(81).unwrap() else {
        panic!("retained message")
    };
    assert_eq!(skipped.id(), "skip-1");
}

#[test]
fn expiry_or_a_competing_claim_during_review_leaves_the_next_message_available() {
    use canonic_agent_kit::dispatch::workflow::shared::Mail;
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let one = wait(&store, "ship", "one");
    let two = wait(&store, "ship", "two");
    let mut left = store.shared().unwrap();
    let mut right = store.shared().unwrap();
    let mut writer = store.shared().unwrap();
    let mut scan = left.mailbox(&one, Some("build")).unwrap();
    assert!(matches!(scan.poll(0).unwrap(), Mail::Empty));
    assert_eq!(writer.broadcast(None, "build", &json!(5)).unwrap(), 0);
    for (id, expires) in [("short", 5), ("raced", 20), ("last", 20)] {
        assert_eq!(
            writer.post(id, CHANNEL, &json!(id), expires, 1).unwrap(),
            Delivery::Buffered
        );
    }
    let Mail::Review(mut short) = scan.poll(4).unwrap() else {
        panic!("short")
    };
    assert_eq!(short.id(), "short");
    assert!(!short.reserve(5).unwrap());
    assert_eq!(writer.prune_posts(5, 1).unwrap(), 1);
    let Mail::Review(mut raced) = scan.poll(5).unwrap() else {
        panic!("first")
    };
    let mut second = right.mailbox(&two, Some("build")).unwrap();
    let Mail::Review(mut same) = second.poll(5).unwrap() else {
        panic!("second")
    };
    assert_eq!(raced.id(), same.id());
    assert!(same.reserve(6).unwrap());
    assert!(!raced.reserve(6).unwrap());
    let Mail::Review(mut last) = scan.poll(6).unwrap() else {
        panic!("last")
    };
    assert_eq!(last.id(), "last");
    assert!(last.reserve(6).unwrap());
    assert!(matches!(second.poll(6).unwrap(),Mail::Reserved(value) if value=="raced"));
    assert!(matches!(scan.poll(6).unwrap(),Mail::Reserved(value) if value=="last"));
}

#[test]
fn cancelling_a_wait_during_review_and_an_eager_listener_both_block_claims() {
    use canonic_agent_kit::dispatch::workflow::shared::Mail;
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let run = wait(&store, "ship", "one");
    let mut reader = store.shared().unwrap();
    let mut writer = store.shared().unwrap();
    let other = wait(&store, "ship", "two");
    writer.listen(&other, Some("other"), 0).unwrap();
    assert!(
        reader
            .mailbox(&other, Some("other"))
            .unwrap()
            .poll(0)
            .is_err()
    );
    writer.post("one", CHANNEL, &Value::Null, 20, 1).unwrap();
    let mut scan = reader.mailbox(&run, Some("build")).unwrap();
    let Mail::Review(mut candidate) = scan.poll(2).unwrap() else {
        panic!("first")
    };
    store.control(&run, Status::Cancelled).unwrap();
    assert!(candidate.reserve(2).is_err());
    let late = wait(&store, "ship", "late");
    assert_eq!(
        writer.listen(&late, Some("build"), 3).unwrap(),
        Some(Value::Null)
    );
}

#[test]
fn a_filtered_timeout_rechecks_new_arrivals_and_a_reserved_null_beats_expiry() {
    use canonic_agent_kit::dispatch::workflow::shared::Mail;
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let timed = |key: &str| {
        store
            .start(
                Definition {
                    name: "ship".into(),
                    version: "1".into(),
                    steps: vec![Step {
                        name: "gate".into(),
                        kind: Kind::TimedInbox(10),
                        arguments: Value::Null,
                    }],
                },
                key,
                Trigger::Manual,
                Value::Null,
                0,
            )
            .unwrap()
    };
    let mut reader = store.shared().unwrap();
    let mut writer = store.shared().unwrap();
    let run = timed("expires");
    let mut scan = reader.mailbox(&run, Some("build")).unwrap();
    assert!(scan.expire(9).is_err());
    writer.post("skip", CHANNEL, &json!(1), 30, 1).unwrap();
    assert!(scan.expire(10).is_err());
    assert!(matches!(scan.poll(10).unwrap(), Mail::Review(_)));
    let expired = scan.expire(10).unwrap();
    assert_eq!(expired.outputs(), &[Value::Null]);
    let run = timed("take");
    {
        let mut scan = reader.mailbox(&run, Some("build")).unwrap();
        assert!(matches!(scan.poll(10).unwrap(), Mail::Review(_)));
        writer
            .post("accept", CHANNEL, &Value::Null, 30, 11)
            .unwrap();
        let Mail::Review(mut post) = scan.poll(11).unwrap() else {
            panic!("second")
        };
        assert!(post.reserve(11).unwrap());
        assert!(scan.expire(11).is_err());
    }
    let done = reader.settle(&run, "gate", Some(&Value::Null), 11).unwrap();
    assert_eq!(done.outputs(), &[json!({"value":null})]);
}

#[test]
fn worker_exit_rolls_back_only_open_writes_and_keeps_the_delivery_and_permit() {
    use canonic_agent_kit::dispatch::workflow::shared::Pool;
    use std::{env, process};

    const WORKER: &str = "AGENT_KIT_TEST_WORKFLOW_WORKER";
    const POOLS: &[Pool<'_>] = &[Pool {
        name: "build",
        limit: 1,
    }];
    if env::var_os(WORKER).is_some() {
        let root = env::current_dir().unwrap();
        assert!(root.join("state/shared.db").is_file());
        let mut state = open(&root).shared().unwrap();
        assert_eq!(
            state.post("one", CHANNEL, &json!("value"), 50, 1).unwrap(),
            Delivery::Assigned
        );
        let job = state.enqueue("job", POOLS).unwrap();
        assert!(state.acquire(&job).unwrap().is_some());
        state
            .transaction(|db| db.set("counter", &json!(1)))
            .unwrap();
        // Exit without unwinding, while SQLite still holds the writer lock.
        let _: Result<(), super::Error> = state.transaction(|db| {
            db.set("counter", &json!(2))?;
            db.set("partial", &json!(true))?;
            process::exit(43)
        });
        panic!("worker returned without reaching the exit point");
    }

    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let ready = wait(&store, "ship", "release");
    let mut state = store.shared().unwrap();
    assert_eq!(state.listen(&ready, Some("build"), 0).unwrap(), None);
    let worker = process::Command::new(env::current_exe().unwrap())
        .current_dir(dir.path())
        .env(WORKER, "1")
        .args([
            "--exact",
            "signals::worker_exit_rolls_back_only_open_writes_and_keeps_the_delivery_and_permit",
        ])
        .output()
        .unwrap();
    assert_eq!(worker.status.code(), Some(43), "{worker:?}");

    state
        .transaction(|db| {
            assert_eq!(db.get::<u64>("counter")?, Some(1));
            assert_eq!(db.get::<bool>("partial")?, None);
            Ok(())
        })
        .unwrap();
    let held = state.ticket("job").unwrap().unwrap();
    let other = state.enqueue("other", POOLS).unwrap();
    assert!(state.acquire(&other).unwrap().is_none());
    state.release(&held).unwrap();
    assert!(state.acquire(&other).unwrap().is_some());

    assert_eq!(
        state.post("one", CHANNEL, &json!("value"), 50, 2).unwrap(),
        Delivery::Assigned
    );
    let value = state.listen(&ready, Some("build"), 2).unwrap().unwrap();
    assert_eq!(value, "value");
    let next = store
        .signal(&ready, "first", Signal::Deliver(value), 3)
        .unwrap();
    assert!(state.listen(&ready, Some("build"), 4).is_err());
    assert_eq!(state.listen(&next, Some("build"), 4).unwrap(), None);
}

#[test]
fn early_messages_and_ids_survive_restart_and_expiration_keeps_reserved_data() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut inbox = store.shared().unwrap();
    let ready = wait(&store, "ship", "release");
    assert!(inbox.listen(&ready, Some("build"), u64::MAX).is_err());
    assert!(
        inbox
            .post("old", CHANNEL, &Value::Null, u64::MAX, 0)
            .is_err()
    );
    assert!(inbox.prune_posts(u64::MAX, 1).is_err());
    let target = Address::Wait {
        workflow: "ship",
        key: "release",
        step: "first",
    };
    assert_eq!(
        inbox.post("old", CHANNEL, &json!("stale"), 5, 0).unwrap(),
        Delivery::Buffered
    );
    assert_eq!(
        inbox.post("one", target, &json!("review"), 20, 1).unwrap(),
        Delivery::Buffered
    );
    assert_eq!(
        inbox.post("two", CHANNEL, &json!(2), 50, 2).unwrap(),
        Delivery::Buffered
    );
    assert!(inbox.post("one", CHANNEL, &json!("review"), 20, 3).is_err());
    assert!(inbox.post("one", target, &json!("changed"), 20, 4).is_err());
    drop(inbox);
    let mut inbox = store.shared().unwrap();
    assert_eq!(
        inbox.listen(&ready, Some("build"), 5).unwrap(),
        Some(json!("review"))
    );
    assert_eq!(
        inbox.post("one", target, &json!("review"), 20, 6).unwrap(),
        Delivery::Assigned
    );
    assert!(inbox.listen(&ready, None, 6).is_err());
    assert!(!inbox.retire_listener(&ready).unwrap());
    assert_eq!(inbox.prune_posts(20, 1).unwrap(), 1);
    assert_eq!(inbox.prune_posts(20, 2).unwrap(), 1);
    drop(inbox);
    let mut inbox = store.shared().unwrap();
    let value = inbox.listen(&ready, Some("build"), 30).unwrap().unwrap();
    assert_eq!(value, "review");
    let next = store
        .signal(&ready, "first", Signal::Deliver(value), 31)
        .unwrap();
    assert!(inbox.listen(&ready, Some("build"), 32).is_err());
    assert_eq!(
        inbox.listen(&next, Some("build"), 32).unwrap(),
        Some(json!(2))
    );
    assert!(inbox.retire_listener(&ready).is_err());
    let done = store
        .signal(&next, "second", Signal::Deliver(json!(2)), 33)
        .unwrap();
    assert_eq!(done.status(), &Status::Completed);
    assert!(inbox.retire_listener(&done).unwrap());
    assert!(!inbox.retire_listener(&done).unwrap());
}

#[test]
fn unicast_respects_arrival_order_and_broadcast_reaches_only_current_empty_waits() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut inbox = store.shared().unwrap();
    let first = wait(&store, "ship", "one");
    let second = wait(&store, "ship", "two");
    let foreign = wait(&store, "test", "one");
    for run in [&first, &second, &foreign] {
        assert_eq!(inbox.listen(run, Some("build"), 0).unwrap(), None);
    }
    assert_eq!(
        inbox.post("only", CHANNEL, &json!(1), 30, 0).unwrap(),
        Delivery::Assigned
    );
    assert_eq!(
        inbox.broadcast(Some("ship"), "build", &json!(2)).unwrap(),
        1
    );
    assert_eq!(inbox.broadcast(None, "build", &Value::Null).unwrap(), 1);
    assert_eq!(inbox.broadcast(None, "build", &json!(4)).unwrap(), 0);
    let late = wait(&store, "ship", "late");
    assert!(inbox.listen(&late, Some("build"), 1).unwrap().is_none());
    for (run, expected) in [
        (&first, json!(1)),
        (&second, json!(2)),
        (&foreign, Value::Null),
    ] {
        assert_eq!(inbox.listen(run, Some("build"), 2).unwrap(), Some(expected));
        assert_eq!(
            store
                .load(&run.definition().name, run.key())
                .unwrap()
                .status(),
            &Status::Waiting
        );
    }
}

#[test]
fn delivered_input_cannot_approve_or_reopen_a_cancelled_or_foreign_step() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut inbox = store.shared().unwrap();
    let ready = wait(&store, "ship", "one");
    let foreign = wait(&open(other.path()), "ship", "one");
    assert!(inbox.listen(&foreign, Some("build"), 0).is_err());
    let mut approval = super::pipeline();
    approval.steps.remove(0);
    let ask = store
        .start(approval, "review", Trigger::Manual, Value::Null, 0)
        .unwrap();
    assert_eq!(ask.status(), &Status::Waiting);
    assert!(inbox.listen(&ask, Some("build"), 0).is_err());
    assert!(inbox.listen(&ready, Some("build"), 0).unwrap().is_none());
    assert!(inbox.post("late", CHANNEL, &json!(true), 3, 3).is_err());
    let cancelled = store.control(&ready, Status::Cancelled).unwrap();
    assert!(inbox.retire_listener(&cancelled).unwrap());
    assert_eq!(inbox.broadcast(None, "build", &json!(true)).unwrap(), 0);
    assert!(inbox.listen(&ready, Some("build"), 3).is_err());
    assert!(
        store
            .signal(&ready, "first", Signal::Deliver(json!(true)), 3)
            .is_err()
    );
}
