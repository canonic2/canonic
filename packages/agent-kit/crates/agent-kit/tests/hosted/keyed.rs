use super::{Definition, Kind, Outcome, Status, Store, Trigger, Value, json, open, pipeline};
use canonic_agent_kit::dispatch::workflow::{Invocation, Parent};

fn echo() -> Definition {
    let mut definition = pipeline();
    definition.steps.truncate(1);
    definition.steps[0].kind = Kind::Code;
    definition
}

fn child(run: &str, wait: &str, subject: Value) -> Invocation {
    Invocation {
        parent: Parent::Wait {
            run_id: run.into(),
            wait: wait.into(),
        },
        subject,
    }
}

#[test]
fn retry_after_disconnect_dispatches_the_first_input_and_subject_only() {
    let dir = tempfile::tempdir().unwrap();
    let first = open(dir.path())
        .start_keyed(
            echo(),
            "request",
            Trigger::Manual,
            json!("first"),
            child("original", "result", json!({"threadId":"first"})),
            1,
        )
        .unwrap();
    assert!(first.created);
    let id = first.run.id();
    drop(first);
    let store = open(dir.path());
    let recovered = store
        .start_keyed(
            echo(),
            "request",
            Trigger::Manual,
            json!("second"),
            child("original", "result", json!({"threadId":"other"})),
            2,
        )
        .unwrap();
    assert!(!recovered.created);
    assert_eq!(recovered.run.input(), "first");
    assert_eq!(recovered.run.id(), id);
    let retry = |invocation| {
        let mut newer = echo();
        newer.version = "next".into();
        newer.steps[0].kind = Kind::Agent;
        store.start_keyed(
            newer,
            "request",
            Trigger::Manual,
            json!("second"),
            invocation,
            2,
        )
    };
    for foreign in [
        child("other", "result", json!("other")),
        child("original", "different", json!("other")),
        Invocation::default(),
    ] {
        assert!(retry(foreign).is_err());
    }
    let saved = retry(child("original", "result", json!("other"))).unwrap();
    assert!(!saved.created);
    assert_eq!(saved.run.id(), id);
    let done = store
        .execute(&saved.run, |claim| {
            assert_eq!(claim.id(), id);
            assert_eq!(claim.definition().version, "1");
            assert!(matches!(claim.current().unwrap().kind, Kind::Code));
            assert_eq!(
                claim.invocation().unwrap().subject,
                json!({"threadId":"first"})
            );
            assert_eq!(claim.input(), "first");
            let again = retry(child("original", "result", Value::Null)).unwrap();
            assert_eq!(again.run.operation_id(), claim.operation_id());
            assert!(store.claim(&again.run).is_err());
            Ok((Outcome::Complete(claim.input().clone()), 3))
        })
        .unwrap();
    assert_eq!(done.outputs(), [json!("first")]);
    let finished = retry(child("original", "result", json!("late"))).unwrap();
    assert!(!finished.created);
    assert_eq!(finished.run.status(), &Status::Completed);
    assert_eq!(finished.run.outputs(), done.outputs());
    assert!(store.claim(&finished.run).is_err());
    assert!(retry(child("other", "result", Value::Null)).is_err());
}

#[test]
fn competing_senders_cannot_combine_payloads_or_both_claim_the_same_key() {
    use std::{sync::Barrier, thread};
    let dir = tempfile::tempdir().unwrap();
    let barrier = Barrier::new(2);
    let send = |store: &Store, value: u64| {
        store.start_keyed(
            echo(),
            "key",
            Trigger::Manual,
            json!(value),
            Invocation {
                parent: Parent::Standalone,
                subject: json!({"issue":value}),
            },
            1,
        )
    };
    let attempt = |value| {
        let store = open(dir.path());
        barrier.wait();
        send(&store, value)
    };
    let results = thread::scope(|threads| {
        let left = threads.spawn(|| attempt(1));
        let right = attempt(2);
        [left.join().unwrap(), right]
    });
    let store = open(dir.path());
    let mut winner = None;
    let mut receipts = Vec::new();
    for (result, value) in results.into_iter().zip([1, 2]) {
        // A nonblocking lock can reject the overlapping attempt. Retry
        // only after both calls have returned and released their locks.
        let entry = match result {
            Ok(admitted) => {
                if admitted.created {
                    assert!(winner.replace(value).is_none());
                }
                admitted
            }
            Err(canonic_agent_kit::Error::Conflict(_)) => {
                let retry = send(&store, value).unwrap();
                assert!(!retry.created);
                retry
            }
            Err(error) => panic!("unexpected storage error: {error}"),
        };
        receipts.push(entry.run);
    }
    let original = winner.unwrap();
    for run in &receipts {
        assert_eq!(run.invocation().unwrap().subject["issue"], original);
        assert_eq!(run.input(), original);
    }
    let claim = store.claim(&receipts[1]).unwrap();
    assert!(store.claim(&receipts[0]).is_err());
    assert_eq!(claim.input(), original);
}

#[test]
fn strict_delivery_and_parent_ownership_survive_cross_mode_retries() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let keyed = |key, trigger, invocation| {
        store.start_keyed(echo(), key, trigger, Value::Null, invocation, 1)
    };
    assert!(keyed("child", Trigger::Manual, child("", "wait", Value::Null)).is_err());
    assert!(keyed("child", Trigger::Manual, child("run", "", Value::Null)).is_err());
    let initial = keyed("child", Trigger::Manual, Invocation::default()).unwrap();
    assert!(
        keyed(
            "child",
            Trigger::Event {
                source: "feed".into()
            },
            Invocation::default()
        )
        .is_err()
    );
    assert!(keyed("child", Trigger::Manual, child("p", "wait", Value::Null)).is_err());
    assert!(
        store
            .start_or_resume(echo(), "child", Trigger::Manual, Value::Null, 1)
            .is_err()
    );
    let mut changed = echo();
    changed.steps[0].kind = Kind::Shell;
    assert!(
        store
            .start_keyed(
                changed,
                "child",
                Trigger::Manual,
                Value::Null,
                Invocation::default(),
                1
            )
            .is_err()
    );
    let late = keyed(
        "child",
        Trigger::Manual,
        Invocation {
            parent: Parent::Standalone,
            subject: json!("late"),
        },
    )
    .unwrap();
    assert_eq!(late.run.invocation().unwrap().subject, Value::Null);
    assert_eq!(late.run.id(), initial.run.id());
    let strict = store
        .start(echo(), "strict", Trigger::Manual, Value::Null, 1)
        .unwrap();
    assert!(keyed("strict", Trigger::Manual, Invocation::default()).is_err());
    assert!(strict.invocation().is_none());
}

#[test]
fn invalid_parent_or_missing_start_metadata_cannot_reopen_as_a_standalone_run() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let first = store
        .start_keyed(
            echo(),
            "key",
            Trigger::Manual,
            json!("stored"),
            child("parent", "result", Value::Null),
            1,
        )
        .unwrap();
    let path = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.expect("workflow entry").path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let original = serde_json::to_value(&first.run).unwrap();
    for parent in [
        json!({"wait":{"run_id":first.run.id(),"wait":"result"}}),
        json!({"wait":{"run_id":"parent","wait":""}}),
        Value::Null,
    ] {
        let mut corrupt = original.clone();
        corrupt["invocation"]["parent"] = parent;
        fs::write(&path, corrupt.to_string()).unwrap();
        assert!(store.load("triage", "key").is_err());
    }
    let mut missing = original;
    assert!(
        missing
            .as_object_mut()
            .unwrap()
            .remove("invocation")
            .is_some()
    );
    fs::write(&path, missing.to_string()).unwrap();
    assert!(
        store
            .start_keyed(
                echo(),
                "key",
                Trigger::Manual,
                Value::Null,
                Invocation::default(),
                2
            )
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), missing.to_string());
}
