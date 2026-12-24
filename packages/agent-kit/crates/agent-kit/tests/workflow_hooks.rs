//! Per-tenant webhook admission with no network listener or account.
#![cfg(feature = "relay")]
use canonic_agent_kit::dispatch::workflow::{
    Definition, Kind, Status, Step, Store, Trigger,
    hooks::{Admission, Delivery, Hook},
};
use serde_json::{Value, json};

fn workflow(version: &str) -> Definition {
    Definition {
        name: "process".into(),
        version: version.into(),
        steps: vec![Step {
            name: "review".into(),
            kind: Kind::Code,
            arguments: Value::Null,
        }],
    }
}

fn event<'a>(hook: &'a str, id: &'a str) -> Delivery<'a> {
    Delivery {
        hook,
        id,
        body: b"private request",
    }
}

fn open(dir: &tempfile::TempDir) -> Store {
    Store::new(dir.path().canonicalize().expect("absolute")).expect("private root")
}

fn selected(event: &Delivery<'_>) -> Option<Value> {
    (event.body == b"private request").then(|| json!({"selected": "one"}))
}

#[test]
fn retries_across_workers_do_not_spend_a_second_place_or_replace_a_claim() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    let gate = Hook {
        per_minute: 1,
        ..Hook::T3
    };
    let Admission::Accepted(one) = gate
        .receive(&store, workflow("1"), event("a", "1"), 2, selected)
        .unwrap()
    else {
        panic!("start")
    };
    assert!(matches!(one.trigger(), Trigger::Webhook));
    assert_eq!(one.input(), &json!({"selected":"one"}));
    let claim = store.claim(&one).unwrap();
    let mut seen = 0;
    store
        .pending(|run| {
            assert_eq!(run.operation_id(), claim.operation_id());
            seen += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(seen, 1);
    drop(store);

    let store = open(&dir);
    assert!(matches!(
        gate.receive(&store, workflow("2"), event("a", "1"), 3, |_| None)
            .unwrap(),
        Admission::Declined
    ));
    assert!(
        gate.receive(&store, workflow("2"), event("a", "1"), 3, |_| Some(json!(
            4
        )))
        .is_err()
    );
    let Admission::Accepted(prior) = gate
        .receive(&store, workflow("2"), event("a", "1"), 3, selected)
        .unwrap()
    else {
        panic!("recovery")
    };
    assert_eq!(prior.status(), &Status::Running);
    assert_eq!(prior.operation_id(), claim.operation_id());
    assert_eq!(prior.definition().version, "1");
    assert!(store.claim(&prior).is_err());
    assert!(matches!(
        gate.receive(&store, workflow("2"), event("a", "2"), 60_001, selected)
            .unwrap(),
        Admission::Limited {
            retry_at_ms: 60_002
        }
    ));
    assert!(matches!(
        gate.receive(&store, workflow("2"), event("a", "2"), 60_002, selected)
            .unwrap(),
        Admission::Accepted(_)
    ));
    assert!(matches!(
        gate.receive(&store, workflow("2"), event("a", "1"), 60_003, selected)
            .unwrap(),
        Admission::Accepted(_)
    ));
    assert!(matches!(
        gate.receive(&store, workflow("2"), event("a", "3"), 60_004, selected)
            .unwrap(),
        Admission::Limited {
            retry_at_ms: 120_002
        }
    ));
}

#[test]
fn refusal_and_size_checks_happen_before_persistence_and_limits_follow_the_route() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    let disabled = Hook {
        per_minute: 0,
        ..Hook::T3
    };
    assert!(matches!(
        disabled
            .receive(&store, workflow("1"), event("in", "a"), 1, |_| panic!(
                "disabled"
            ))
            .unwrap(),
        Admission::Declined
    ));
    let mut body = vec![0; 1024 * 1024 + 1];
    let delivery = Delivery {
        body: &body,
        ..event("in", "a")
    };
    assert!(matches!(
        Hook::T3
            .receive(&store, workflow("1"), delivery, 1, |_| panic!("oversized"))
            .unwrap(),
        Admission::TooLarge
    ));
    body.truncate(1024 * 1024);
    let delivery = Delivery {
        body: &body,
        ..event("in", "a")
    };
    assert!(matches!(
        Hook::T3
            .receive(&store, workflow("1"), delivery, 2, selected)
            .unwrap(),
        Admission::Declined
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let gate = Hook {
        per_minute: 1,
        ..Hook::T3
    };
    assert!(matches!(
        gate.receive(&store, workflow("1"), event("in", "a"), 10, selected)
            .unwrap(),
        Admission::Accepted(_)
    ));
    assert!(matches!(
        gate.receive(&store, workflow("1"), event("other", "a"), 11, selected)
            .unwrap(),
        Admission::Accepted(_)
    ));
    let separate = tempfile::tempdir().unwrap();
    assert!(matches!(
        gate.receive(
            &open(&separate),
            workflow("1"),
            event("in", "a"),
            11,
            selected
        )
        .unwrap(),
        Admission::Accepted(_)
    ));
    assert!(
        gate.receive(&store, workflow("1"), event("in", "b"), 9, selected)
            .is_err()
    );
    assert!(
        gate.receive(&store, workflow("1"), event("in", "b"), u64::MAX, selected)
            .is_err()
    );
    assert!(
        gate.receive(&store, workflow("1"), event("in", "\n"), 12, selected)
            .is_err()
    );
}

#[test]
fn interrupted_publication_reuses_only_the_original_place() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    let gate = Hook {
        per_minute: 1,
        ..Hook::T3
    };
    let deep = (0..130).fold(Value::Null, |value, _| Value::Array(vec![value]));
    let mut rejected = workflow("1");
    rejected.steps[0].arguments = deep;
    assert!(
        gate.receive(&store, rejected, event("in", "a"), 10, selected)
            .is_err()
    );
    store
        .pending(|_| panic!("failed publication became runnable"))
        .unwrap();
    assert!(matches!(
        gate.receive(&store, workflow("1"), event("in", "b"), 12, selected)
            .unwrap(),
        Admission::Limited {
            retry_at_ms: 60_010
        }
    ));
    assert!(matches!(
        gate.receive(&store, workflow("2"), event("in", "a"), 13, selected)
            .unwrap(),
        Admission::Accepted(_)
    ));
}

#[test]
fn a_reduced_rate_waits_for_enough_old_deliveries_to_expire() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    for n in 1..=3 {
        let next = n.to_string();
        assert!(matches!(
            Hook::T3
                .receive(&store, workflow("1"), event("in", &next), n, selected)
                .unwrap(),
            Admission::Accepted(_)
        ));
    }
    let gate = Hook {
        per_minute: 2,
        ..Hook::T3
    };
    assert!(matches!(
        gate.receive(&store, workflow("1"), event("in", "next"), 10, selected)
            .unwrap(),
        Admission::Limited {
            retry_at_ms: 60_002
        }
    ));
    assert!(matches!(
        gate.receive(&store, workflow("1"), event("in", "next"), 60_002, selected)
            .unwrap(),
        Admission::Accepted(_)
    ));
    let mut files = std::fs::read_dir(dir.path().join("hooks")).unwrap();
    let path = files.next().unwrap().unwrap().path();
    let state = std::fs::read_to_string(&path).unwrap();
    assert!(!state.contains("private request"));
    assert!(!state.contains("selected"));
    std::fs::write(path, "{}").unwrap();
    assert!(
        gate.receive(&store, workflow("1"), event("in", "new"), 60_005, selected)
            .is_err()
    );
    assert!(matches!(
        gate.receive(&store, workflow("1"), event("in", "next"), 60_005, selected)
            .unwrap(),
        Admission::Accepted(_)
    ));
}
