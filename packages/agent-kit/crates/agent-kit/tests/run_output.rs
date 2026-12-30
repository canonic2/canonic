//! A question left open by a restart can still satisfy a named output wait.
#![cfg(feature = "workflow-sqlite")]

use canonic_agent_kit::{
    Error,
    dispatch::{
        Binding,
        queue::{
            Schedule,
            routing::{Context, Phase as Activity, Route, Steering},
        },
        runs::{
            Decision, Phase, Run, Runs, Source,
            output::{Answer, Request, Wait},
        },
        workflow::{Store, shared::Shared},
    },
};
use serde_json::{Value, json};

#[path = "run_output/context.rs"]
mod boundary;
#[path = "run_output/endpoint.rs"]
mod endpoint;
#[path = "run_output/tools.rs"]
mod tools;

fn binding() -> Binding {
    Binding {
        agent: "example".into(),
        account: "original".into(),
        workspace: "project".into(),
        environment: "machine".into(),
    }
}

fn first() -> Run {
    Run {
        ordinal: 2,
        session: 7,
        source: Source::Task(12),
        phase: Phase::Interrupted,
    }
}

fn resume(ordinal: u64, previous: u64, phase: Phase) -> Run {
    Run {
        ordinal,
        source: Source::Continuation(previous),
        phase,
        ..first()
    }
}

fn context() -> Context {
    Context {
        phase: Activity::Running,
        steering: Steering::Text,
        restart: true,
        prefer_queue: false,
        goal_active: false,
    }
}

fn open(root: &tempfile::TempDir) -> Shared {
    Store::new(root.path().canonicalize().expect("private directory"))
        .expect("workflow store")
        .shared()
        .expect("database")
}

fn contract() -> Value {
    json!({"type":"object","required":["color"],"properties":{"color":{"type":"string"}}})
}

fn interrupted(root: &tempfile::TempDir, questions: &[&str]) -> Request {
    let request = Request::new(&binding(), first()).expect("scope");
    open(root)
        .transaction(|db| {
            request.register(db, &contract())?;
            request.interrupt(db, first(), questions)
        })
        .expect("persist interrupted work");
    request
}

fn validate(schema: &Value, result: &Value) -> Result<(), Error> {
    assert_eq!(schema, &contract());
    if result["color"].is_string() {
        Ok(())
    } else {
        Err(Error::invalid("color required"))
    }
}

#[test]
fn named_wait_survives_restart_and_the_answer_owns_the_original_contract() {
    let root = tempfile::tempdir().expect("private root");
    interrupted(&root, &["color"]);
    let request = Request::new(&binding(), first()).expect("original handle");
    let mut reopened = open(&root);
    let schedule = Schedule::default();
    assert!(reopened.transaction(|db| request.retire(db, 2)).is_err());
    reopened
        .transaction(|db| {
            assert!(matches!(request.wait(db)?, Wait::Pending(2)));
            let answer = request.answer(db, "color", 4)?;
            assert_eq!(answer.route(&schedule, context(), Some(3)), Route::Queue);
            let Answer::Continue {
                previous: 2,
                run: 4,
                schema,
            } = answer
            else {
                panic!("expected a new turn")
            };
            assert_eq!(schema, contract());
            db.set("queued-answer", &json!({"run":4,"schema":schema}))
        })
        .expect("atomic queue");
    let unrelated = Run {
        ordinal: 3,
        source: Source::Task(13),
        phase: Phase::Active,
        ..first()
    };
    let queued = resume(4, 2, Phase::Queued);
    let runs = Runs::observe(&[queued, unrelated, first()], &[]).expect("queue view");
    assert_eq!(runs.decision(12), Some(Decision::Wait(4)));
    assert_eq!(runs.decision(13), Some(Decision::Wait(3)));
    for run in [2, 3] {
        assert!(
            reopened
                .transaction(|db| request.submit(db, run, json!({}), |_, _| panic!("wrong owner")))
                .is_err()
        );
    }
    assert!(
        reopened
            .transaction(|db| request.submit(db, 4, json!({"color":4}), validate))
            .is_err()
    );
    drop(reopened);
    open(&root)
        .transaction(|db| {
            assert!(matches!(request.wait(db)?, Wait::Pending(4)));
            let queued = db.get::<Value>("queued-answer")?.expect("saved delivery");
            assert_eq!(queued["schema"], contract());
            request.submit(db, 4, json!({"color":"teal"}), validate)
        })
        .expect("accepted output");
    let mut waiter = open(&root);
    let Wait::Submitted { run, value } = waiter
        .transaction(|db| request.wait(db))
        .expect("named wait")
    else {
        panic!("missing result")
    };
    assert_eq!(run, 4);
    assert_eq!(value, json!({"color":"teal"}));
    assert!(
        waiter
            .transaction(|db| request.submit(db, 4, json!({"color":"second"}), validate))
            .is_err()
    );
    assert!(waiter.transaction(|db| request.stop(db, 4)).is_err());
    let settled =
        Runs::observe(&[first(), resume(4, 2, Phase::Terminal)], &[]).expect("result run");
    assert_eq!(settled.decision(12), Some(Decision::Report(4)));
    assert!(waiter.transaction(|db| request.retire(db, 2)).is_err());
    waiter
        .transaction(|db| request.retire(db, 4))
        .expect("recorded outcome");
    assert!(waiter.transaction(|db| request.wait(db)).is_err());
}

#[test]
fn restart_and_answer_race_creates_only_one_owner_under_either_commit_order() {
    for restart_first in [true, false] {
        let root = tempfile::tempdir().expect("private root");
        let request = interrupted(&root, &["one", "two"]);
        let mut worker = open(&root);
        let mut input = open(&root);
        let run = resume(3, 2, Phase::Queued);
        let answer = if restart_first {
            worker
                .transaction(|db| request.resume(db, run))
                .expect("worker won")
        } else {
            input
                .transaction(|db| request.answer(db, "one", 3))
                .expect("answer won")
        };
        assert_eq!(
            answer.route(
                &Schedule::default(),
                Context {
                    phase: Activity::Idle,
                    ..context()
                },
                None
            ),
            Route::Start
        );
        assert!(matches!(
            answer,
            Answer::Continue {
                previous: 2,
                run: 3,
                ..
            }
        ));
        assert!(worker.transaction(|db| request.resume(db, run)).is_err());
        if restart_first {
            assert!(matches!(
                input.transaction(|db| request.answer(db, "one", 4)),
                Ok(Answer::Join { run: 3 })
            ));
        }
        let next = input
            .transaction(|db| request.answer(db, "two", 5))
            .expect("join");
        assert!(matches!(next, Answer::Join { run: 3 }));
        let schedule = Schedule::default();
        assert_eq!(next.route(&schedule, context(), Some(3)), Route::Steer);
        assert_eq!(next.route(&schedule, context(), Some(8)), Route::Queue);
        assert_eq!(
            next.route(
                &schedule,
                Context {
                    steering: Steering::Disabled,
                    ..context()
                },
                Some(3)
            ),
            Route::Queue
        );
        assert!(
            input
                .transaction(|db| request.answer(db, "two", 6))
                .is_err()
        );
    }
}

#[test]
fn later_interruption_keeps_open_questions_but_never_revives_consumed_ids() {
    let root = tempfile::tempdir().expect("private root");
    let request = interrupted(&root, &["first", "next"]);
    let mut store = open(&root);
    let aborted: Result<(), Error> = store.transaction(|db| {
        request.answer(db, "first", 3)?;
        Err(Error::invalid("failed to queue"))
    });
    assert!(aborted.is_err());
    store
        .transaction(|db| request.answer(db, "first", 4))
        .expect("still open");
    let cut = resume(4, 2, Phase::Interrupted);
    assert!(
        store
            .transaction(|db| request.interrupt(db, cut, &["first"]))
            .is_err()
    );
    store
        .transaction(|db| request.interrupt(db, cut, &["last"]))
        .expect("second interruption");
    let recovered = open(&root)
        .transaction(|db| request.answer(db, "next", 6))
        .expect("next answer");
    assert!(matches!(
        recovered,
        Answer::Continue {
            previous: 4,
            run: 6,
            ..
        }
    ));
    assert!(store.transaction(|db| request.stop(db, 4)).is_err());
    store.transaction(|db| request.stop(db, 6)).expect("stop");
    assert!(
        store
            .transaction(|db| request.answer(db, "last", 7))
            .is_err()
    );
    assert!(
        store
            .transaction(|db| request.submit(db, 6, json!({"color":"blue"}), validate))
            .is_err()
    );
    assert!(matches!(
        store.transaction(|db| request.wait(db)),
        Ok(Wait::Stopped(6))
    ));
}

#[test]
fn foreign_accounts_and_unrelated_continuations_cannot_claim_the_answer() {
    let root = tempfile::tempdir().expect("private root");
    let request = interrupted(&root, &[]);
    let mut store = open(&root);
    let other = Request::new(
        &Binding {
            account: "other".into(),
            ..binding()
        },
        first(),
    )
    .expect("other account");
    assert!(store.transaction(|db| other.wait(db)).is_err());
    assert!(
        store
            .transaction(|db| request.register(db, &contract()))
            .is_err()
    );
    assert!(
        store
            .transaction(|db| request.answer(db, "unknown", 3))
            .is_err()
    );
    for run in [
        resume(3, 1, Phase::Active),
        resume(2, 2, Phase::Active),
        resume(3, 2, Phase::RolledBack),
        Run {
            session: 8,
            ..resume(3, 2, Phase::Active)
        },
    ] {
        assert!(store.transaction(|db| request.resume(db, run)).is_err());
    }
    assert!(matches!(
        store.transaction(|db| request.wait(db)),
        Ok(Wait::Reconcile(2))
    ));
    store
        .transaction(|db| request.resume(db, resume(3, 2, Phase::Active)))
        .expect("actual restart");
    assert!(
        store
            .transaction(|db| request.interrupt(db, resume(3, 1, Phase::Interrupted), &["foreign"]))
            .is_err()
    );
}

#[test]
fn future_request_data_stays_untouched() {
    let root = tempfile::tempdir().expect("private root");
    let request = interrupted(&root, &["question"]);
    let mut store = open(&root);
    let key = store
        .transaction(|db| {
            let entries = db.entries::<Value>("agent-kit/output/", 1, 4096)?;
            let key = entries[0].0.clone();
            db.set(&key, &json!({"version":2}))?;
            Ok(key)
        })
        .expect("future version");
    assert!(
        store
            .transaction(|db| request.answer(db, "question", 4))
            .is_err()
    );
    assert_eq!(
        store.transaction(|db| db.get::<Value>(&key)).expect("read"),
        Some(json!({"version":2}))
    );
}
