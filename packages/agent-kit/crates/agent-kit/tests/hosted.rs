//! End-to-end restart, dispatch and signal contracts on private files.
#![cfg(feature = "relay")]
#[path = "hosted/control.rs"]
mod control;
#[path = "hosted/keyed.rs"]
mod keyed;
#[cfg(feature = "workflow-sqlite")]
#[path = "hosted/pools.rs"]
mod pools;
#[cfg(feature = "workflow-sqlite")]
#[path = "hosted/shared.rs"]
mod shared;
#[cfg(feature = "workflow-sqlite")]
#[path = "hosted/signals.rs"]
mod signals;
#[path = "hosted/source.rs"]
mod source;
#[path = "hosted/waits.rs"]
mod waits;

use canonic_agent_kit::{
    Error,
    dispatch::{
        t3::Workflow,
        workflow::{Definition, Kind, Outcome, Run, Signal, Status, Step, Store, Trigger},
    },
};
use serde_json::{Value, json};
use std::path::Path;

fn pipeline() -> Definition {
    Definition {
        name: "triage".into(),
        version: "1".into(),
        steps: [
            ("inspect", Kind::Agent),
            ("review", Kind::Approval),
            ("wait", Kind::Delay(100)),
            ("change", Kind::Plugin),
            ("published", Kind::Signal),
            ("verify", Kind::Code),
        ]
        .into_iter()
        .map(|(name, kind)| Step {
            name: name.into(),
            kind,
            arguments: json!({"selected":name}),
        })
        .collect(),
    }
}

fn open(root: &Path) -> Store {
    Store::new(root.canonicalize().expect("temporary root")).expect("private store")
}

fn deliver(store: &Store) -> Run {
    store
        .start(
            pipeline(),
            "delivery",
            Trigger::Webhook,
            json!({"subject":123}),
            10,
        )
        .expect("delivery")
}

#[test]
fn a_lost_agent_result_stays_claimed_until_an_independent_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let original = deliver(&store);
    let mut receipt = String::new();
    assert!(
        store
            .execute(&original, |run| {
                receipt = run.operation_id();
                assert_eq!(run.current().unwrap().name, "inspect");
                assert_eq!(run.input()["subject"], 123);
                Err(Error::invalid("connection lost"))
            })
            .is_err()
    );
    drop(store);
    let store = open(dir.path());
    let pending = deliver(&store);
    let mut recovered = vec![];
    store
        .pending(|run| {
            recovered.push(run.operation_id());
            Ok(())
        })
        .unwrap();
    assert_eq!(recovered.as_slice(), std::slice::from_ref(&receipt));
    assert_eq!(pending.status(), &Status::Running);
    assert_eq!(pending.operation_id(), receipt);
    assert!(store.claim(&pending).is_err());
    assert!(store.claim(&original).is_err());
    let waiting = store
        .finish(&pending, Outcome::Complete(json!("review me")), 20)
        .unwrap();
    assert!(store.finish(&pending, Outcome::Failed, 20).is_err());
    assert_eq!(waiting.status(), &Status::Waiting);
    assert!(
        store
            .signal(&waiting, "review", Signal::Deliver(json!(true)), 21)
            .is_err()
    );
    assert!(
        store
            .signal(&waiting, "other", Signal::Approve, 21)
            .is_err()
    );
    let asleep = store
        .signal(&waiting, "review", Signal::Approve, 21)
        .unwrap();
    assert!(
        store
            .signal(&waiting, "review", Signal::Approve, 21)
            .is_err()
    );
    assert!(store.wake(&asleep, 120).is_err());
    let plugin = store.wake(&deliver(&store), 121).unwrap();
    let signal = store
        .execute(&plugin, |run| {
            assert_eq!(
                run.outputs(),
                &[json!("review me"), json!(true), Value::Null]
            );
            Ok((Outcome::Complete(json!("changed")), 122))
        })
        .unwrap();
    let code = store
        .signal(&signal, "published", Signal::Deliver(json!(42)), 130)
        .unwrap();
    let done = store
        .execute(&code, |_| Ok((Outcome::Complete(json!("ok")), 132)))
        .unwrap();
    assert_eq!(deliver(&store).status(), &Status::Completed);
    assert!(store.claim(&done).is_err());
    assert_eq!(done.outputs()[4], 42);
    store
        .pending(|_| panic!("terminal run was scheduled"))
        .unwrap();
}

#[test]
fn a_retried_trigger_after_deployment_recovers_the_original_claim_only_by_choice() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let claim = store.claim(&deliver(&store)).unwrap();
    drop(store);
    let store = open(dir.path());
    let retry = |definition, trigger, input| {
        store.start_or_resume(definition, "delivery", trigger, input, 200)
    };
    let mut changed = pipeline();
    changed.steps[0].kind = Kind::Shell;
    let input = claim.input().clone();
    assert!(retry(changed.clone(), Trigger::Webhook, input.clone()).is_err());
    changed.version = "2".into();
    assert!(
        retry(
            changed.clone(),
            Trigger::Event {
                source: "inbox".into()
            },
            input.clone()
        )
        .is_err()
    );
    assert!(retry(changed.clone(), Trigger::Webhook, Value::Null).is_err());
    let saved = retry(changed, Trigger::Webhook, input).unwrap();
    assert_eq!(saved.operation_id(), claim.operation_id());
    assert_eq!(saved.definition().version, "1");
    assert_eq!(saved.current().unwrap().name, "inspect");
    assert!(matches!(saved.current().unwrap().kind, Kind::Agent));
    assert!(store.claim(&saved).is_err());
}

#[test]
fn tenant_version_deadline_and_pause_checks_precede_invocation() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let run = deliver(&store);
    let second = open(other.path());
    let foreign = deliver(&second);
    assert!(second.claim(&run).is_err());
    assert_ne!(foreign.operation_id(), run.operation_id());
    assert!(
        store
            .start(
                pipeline(),
                "schedule",
                Trigger::Scheduled { due_ms: 30 },
                json!({}),
                29
            )
            .is_err()
    );
    let mut changed = pipeline();
    changed.version = "2".into();
    assert!(
        store
            .start(
                changed,
                "delivery",
                Trigger::Webhook,
                run.input().clone(),
                100
            )
            .is_err()
    );
    assert_eq!(
        store
            .load("triage", "delivery")
            .unwrap()
            .definition()
            .version,
        "1"
    );
    let paused = store.control(&run, Status::Paused).unwrap();
    assert!(store.execute(&paused, |_| panic!("paused action")).is_err());
    let ready = store.control(&paused, Status::Ready).unwrap();
    let failed = store
        .execute(&ready, |_| Ok((Outcome::Failed, 30)))
        .unwrap();
    assert!(store.claim(&failed).is_err());
    let retry = store.control(&failed, Status::Ready).unwrap();
    let ask = store
        .execute(&retry, |_| Ok((Outcome::Complete(json!({})), 31)))
        .unwrap();
    let cancelled = store.signal(&ask, "review", Signal::Reject, 32).unwrap();
    assert_eq!(cancelled.status(), &Status::Cancelled);
    assert!(store.control(&cancelled, Status::Ready).is_err());
}

#[test]
fn refused_result_keeps_the_prior_claim_readable() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let receipt = store.claim(&deliver(&store)).unwrap();
    let deep = (0..130).fold(Value::Null, |value, _| Value::Array(vec![value]));
    assert!(store.finish(&receipt, Outcome::Complete(deep), 10).is_err());
    let prior = store.load("triage", receipt.key()).unwrap();
    assert_eq!(prior.operation_id(), receipt.operation_id());
    assert_eq!(prior.status(), &Status::Running);
}

#[test]
fn t3_names_and_json_are_one_argument_each() {
    let answer = json!({"choice":"space and \"quote\""});
    let call = Workflow::Signal {
        run: "a b",
        wait: "review",
        answer: &answer,
    }
    .prepare()
    .unwrap();
    assert_eq!(
        call.argv,
        [
            "workflow",
            "signal",
            &answer.to_string(),
            "--run",
            "a b",
            "--wait",
            "review"
        ]
    );
    assert!(
        Workflow::Start {
            name: "--other",
            input: &answer,
            key: "one"
        }
        .prepare()
        .is_err()
    );
    assert!(
        Workflow::Withdraw {
            run: "a",
            wait: "",
            reason: None
        }
        .prepare()
        .is_err()
    );
    let call = Workflow::Start {
        name: "triage",
        input: &answer,
        key: "one",
    }
    .prepare()
    .unwrap();
    assert_eq!(call.argv.last().unwrap(), "one");
}
