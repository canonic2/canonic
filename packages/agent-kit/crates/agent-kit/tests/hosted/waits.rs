//! Decisions and timeouts use the exact same receipt across restarts.
use super::{Definition, Kind, Run, Signal, Status, Step, Store, Trigger, Value, json, open};
use canonic_agent_kit::dispatch::workflow::{Choice, Decision, Link, Question};

fn question(timeout_ms: Option<u64>) -> Kind {
    Kind::Question(Question {
        title: "Which destination?".into(),
        choices: vec!["staging".into(), "production".into()],
        links: vec![Link {
            label: "Review".into(),
            url: "https://example.com/review".into(),
        }],
        kind: Some("deployment".into()),
        timeout_ms,
    })
}

fn definition(kind: Kind) -> Definition {
    Definition {
        name: "ship".into(),
        version: "1".into(),
        steps: vec![Step {
            name: "select".into(),
            kind,
            arguments: json!({"build":"Acme"}),
        }],
    }
}

fn start(store: &Store, kind: Kind) -> Run {
    store
        .start(
            definition(kind),
            "release",
            Trigger::Manual,
            Value::Null,
            10,
        )
        .expect("first step")
}

fn answer(choice: &str) -> Signal {
    Signal::Answer {
        by: "reviewer".into(),
        choice: choice.into(),
        reason: Some("private comment".into()),
    }
}

#[test]
fn reopened_question_accepts_only_a_listed_answer_before_the_timeout_check() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let run = start(&store, question(Some(50)));
    assert_eq!(run.wait_until_ms(), Some(60));
    assert!(store.expire(&run, "select", 59).is_err());
    assert!(store.expire(&run, "other", 60).is_err());
    assert!(store.signal(&run, "other", answer("staging"), 11).is_err());
    for wrong in [
        Signal::Approve,
        Signal::Reject,
        Signal::Deliver(json!({"choice":"staging"})),
        answer("Staging"),
    ] {
        assert!(store.signal(&run, "select", wrong, 12).is_err());
    }
    drop(store);
    let store = open(dir.path());
    let saved = store.load("ship", "release").unwrap();
    assert_eq!(saved.wait_until_ms(), Some(60));
    let retry = store
        .start(
            definition(question(Some(50))),
            "release",
            Trigger::Manual,
            Value::Null,
            u64::MAX,
        )
        .unwrap();
    assert_eq!(retry.wait_until_ms(), Some(60));
    assert_eq!(saved.current().unwrap().arguments["build"], "Acme");
    let done = store
        .signal(&saved, "select", answer("staging"), 66)
        .unwrap();
    assert_eq!(done.status(), &Status::Completed);
    assert_eq!(done.wait_until_ms(), None);
    let reopened = store.load("ship", "release").unwrap();
    assert!(
        matches!(reopened.decision("select"), Some(Decision::Answered { by, at_ms: 66 }) if by == "reviewer")
    );
    assert_eq!(
        done.outputs(),
        &[json!({"choice":"staging","reason":"private comment"})]
    );
    assert!(store.expire(&run, "select", 70).is_err());
    assert!(
        store
            .signal(&run, "select", answer("production"), 70)
            .is_err()
    );
}

#[test]
fn the_deadline_starts_on_entry_and_timeouts_differ_from_a_null_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut plan = definition(question(Some(5)));
    plan.steps.push(Step {
        name: "report".into(),
        kind: Kind::TimedSignal(20),
        arguments: Value::Null,
    });
    let run = store
        .start(plan.clone(), "one", Trigger::Manual, Value::Null, 10)
        .unwrap();
    assert!(store.expire(&run, "select", u64::MAX).is_err());
    let next = store.expire(&run, "select", 40).unwrap();
    assert!(next.decision("select").is_none());
    assert_eq!(next.wait_until_ms(), Some(60));
    assert!(store.signal(&run, "select", answer("staging"), 41).is_err());
    assert!(
        store
            .signal(&next, "report", answer("staging"), 41)
            .is_err()
    );
    let done = store
        .signal(&next, "report", Signal::Deliver(Value::Null), 70)
        .unwrap();
    assert_eq!(done.outputs(), &[Value::Null, json!({"value":null})]);

    let other = store
        .start(plan, "two", Trigger::Manual, Value::Null, 10)
        .unwrap();
    let reply = Signal::Answer {
        by: "other".into(),
        choice: "production".into(),
        reason: None,
    };
    let next = store.signal(&other, "select", reply, 13).unwrap();
    assert!(store.expire(&next, "report", 32).is_err());
    let done = store.expire(&next, "report", 33).unwrap();
    assert_eq!(
        done.outputs(),
        &[json!({"choice":"production"}), Value::Null]
    );
}

#[test]
fn a_reason_is_mandatory_only_for_its_choice_and_withdrawal_advances_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let Kind::Question(mut ask) = question(None) else {
        unreachable!()
    };
    ask.choices[1] = Choice::Detailed {
        value: "production".into(),
        description: Some("Customer traffic".into()),
        require_reason: true,
    };
    let mut plan = definition(Kind::Question(ask));
    plan.steps.push(Step {
        name: "report".into(),
        kind: Kind::Code,
        arguments: Value::Null,
    });
    let run = store
        .start(plan.clone(), "one", Trigger::Manual, Value::Null, 1)
        .unwrap();
    for (by, reason) in [
        ("reviewer", None),
        ("reviewer", Some("  ")),
        (" ", Some("yes")),
    ] {
        let reply = Signal::Answer {
            by: by.into(),
            choice: "production".into(),
            reason: reason.map(str::to_owned),
        };
        assert!(store.signal(&run, "select", reply, 2).is_err());
    }
    let withdraw = Signal::Withdraw {
        by: "author".into(),
        reason: Some("obsolete".into()),
    };
    let next = store.signal(&run, "select", withdraw, 3).unwrap();
    assert_eq!(next.status(), &Status::Ready);
    assert_eq!(next.outputs(), &[Value::Null]);
    assert!(
        store
            .signal(&run, "select", answer("production"), 4)
            .is_err()
    );
    let saved = store.load("ship", "one").unwrap();
    assert!(
        matches!(saved.decision("select"), Some(Decision::Withdrawn { by, reason: Some(text), at_ms: 3 }) if by == "author" && text == "obsolete")
    );
    let second = store
        .start(plan, "two", Trigger::Manual, Value::Null, 1)
        .unwrap();
    let next = store
        .signal(&second, "select", answer("production"), 4)
        .unwrap();
    assert_eq!(next.outputs()[0]["reason"], "private comment");
    let Kind::Question(ask) = &next.definition().steps[0].kind else {
        unreachable!()
    };
    assert_eq!(ask.links[0].url, "https://example.com/review");
}

#[test]
fn invalid_choices_overflow_and_cancelled_receipts_never_admit_a_decision() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let Kind::Question(mut ask) = question(None) else {
        unreachable!()
    };
    for invalid in [vec![], vec![" ".into()], vec!["same".into(), "same".into()]] {
        ask.choices = invalid;
        assert!(
            store
                .start(
                    definition(Kind::Question(ask.clone())),
                    "release",
                    Trigger::Manual,
                    Value::Null,
                    0
                )
                .is_err()
        );
    }
    assert!(
        store
            .start(
                definition(Kind::TimedSignal(1)),
                "release",
                Trigger::Manual,
                Value::Null,
                u64::MAX
            )
            .is_err()
    );
    let run = start(&store, question(None));
    assert!(store.expire(&run, "select", u64::MAX).is_err());
    let cancelled = store.control(&run, Status::Cancelled).unwrap();
    assert_eq!(cancelled.wait_until_ms(), None);
    assert!(
        store
            .signal(&run, "select", answer("production"), 55)
            .is_err()
    );
    let timed = store
        .start(
            definition(question(Some(1))),
            "other",
            Trigger::Manual,
            Value::Null,
            5,
        )
        .unwrap();
    let cancelled = store.control(&timed, Status::Cancelled).unwrap();
    assert_eq!(cancelled.wait_until_ms(), None);
    assert!(store.expire(&timed, "select", 6).is_err());
}

#[cfg(feature = "workflow-sqlite")]
#[test]
fn only_the_reviewed_reservation_can_beat_an_inbox_timeout() {
    use canonic_agent_kit::dispatch::workflow::shared::{Address, Delivery};

    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let mut inbox = store.shared().unwrap();
    let run = start(&store, Kind::TimedInbox(2));
    assert!(inbox.settle(&run, "select", None, 12).is_err());
    assert_eq!(inbox.listen(&run, Some("reports"), 10).unwrap(), None);
    assert!(inbox.settle(&run, "select", None, 11).is_err());
    assert!(
        inbox
            .settle(&run, "select", Some(&Value::Null), 11)
            .is_err()
    );
    let channel = Address::Channel {
        workflow: "ship",
        channel: "reports",
    };
    assert_eq!(
        inbox.post("id", channel, &Value::Null, 20, 13).unwrap(),
        Delivery::Assigned
    );
    drop(inbox);
    let mut inbox = store.shared().unwrap();
    assert!(
        store
            .signal(&run, "select", Signal::Deliver(Value::Null), 14)
            .is_err()
    );
    assert!(store.expire(&run, "select", 14).is_err());
    assert!(inbox.settle(&run, "select", None, 14).is_err());
    assert!(
        inbox
            .settle(&run, "select", Some(&json!("other")), 14)
            .is_err()
    );
    let value = inbox.listen(&run, Some("reports"), 14).unwrap();
    let done = inbox.settle(&run, "select", value.as_ref(), 14).unwrap();
    assert_eq!(done.outputs(), &[json!({"value":null})]);
    assert!(inbox.settle(&run, "select", value.as_ref(), 14).is_err());
    assert!(inbox.retire_listener(&done).unwrap());

    let other = store
        .start(
            definition(Kind::TimedInbox(1)),
            "two",
            Trigger::Manual,
            Value::Null,
            20,
        )
        .unwrap();
    assert_eq!(inbox.listen(&other, Some("reports"), 20).unwrap(), None);
    let done = inbox.settle(&other, "select", None, 21).unwrap();
    assert_eq!(done.outputs(), &[Value::Null]);
    assert_eq!(
        inbox.post("late", channel, &json!(42), 40, 22).unwrap(),
        Delivery::Buffered
    );
    assert!(!inbox.retire_listener(&done).unwrap());
}
