use canonic_workflow_kit_runner::schedule::{Cron, Minute};

#[cfg(feature = "credentials")]
#[test]
fn process_inputs_require_the_right_recipient_before_provider_access() {
    use canonic_connection_kit::{
        credentials::{Broker, Credential, Error, Use},
        providers::Host,
    };
    use canonic_workflow_kit_engine::{Event, Map, Workflow};
    use canonic_workflow_kit_runner::connections::inject;
    use serde_json::json;
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    struct NoKeychain;
    impl Host for NoKeychain {}
    let mut broker = Broker::new(Arc::new(NoKeychain));
    let source =
        serde_json::from_value(json!({"kind":"keychain","entry":"fixture"})).expect("source");
    broker
        .bind(
            "api",
            Credential::Value { source },
            Use::Inject {
                recipient: "worker".into(),
                input: "TOKEN".into(),
            },
        )
        .expect("binding");
    let deadline = Instant::now() + Duration::from_secs(5);
    let grant = broker.delegate("api", "qa", deadline).expect("grant");
    let plan = Workflow::parse(
        "version: 1\nsecrets: [api]\nsteps: [{id: run,run: [worker],secret_env: {TOKEN: api}}]",
    )
    .expect("plan");
    let mut engine = plan.start(Map::new(), plan.required()).expect("start");
    let Event::Dispatch(request) = engine.poll(0).expect("step") else {
        panic!()
    };
    assert!(matches!(
        inject(&request, "TOKEN", &grant, "qa", "other", deadline, |_| ()),
        Err(Error::Denied)
    ));
    assert!(matches!(
        inject(&request, "TOKEN", &grant, "qa", "worker", deadline, |_| ()),
        Err(Error::Provider(_))
    ));
}

#[test]
fn schedule_coalesces_ticks_and_respects_weekday_ranges() {
    let cron: Cron = "*/15 9-17 * * 1-5".parse().expect("schedule");
    let minute = Minute {
        due_ms: 100,
        minute: 15,
        hour: 10,
        day: 2,
        month: 3,
        weekday: 2,
    };
    let minutes = [
        minute,
        Minute {
            due_ms: 200,
            minute: 30,
            ..minute
        },
        Minute {
            due_ms: 300,
            weekday: 6,
            ..minute
        },
    ];
    assert_eq!(cron.latest(minutes, 0, 300), Some(200));
    assert_eq!(cron.latest(minutes, 200, 300), None);
    assert!("*/0 0 * * *".parse::<Cron>().is_err());
    assert!("60 0 * * *".parse::<Cron>().is_err());
}

#[cfg(feature = "durable")]
#[test]
fn restart_recovers_wait_and_approval_and_never_repeats_a_claim() {
    use canonic_workflow_kit_engine::{Completion, Workflow};
    use canonic_workflow_kit_runner::durable::{
        self, Admission, Next, Source,
        ledger::{Signal, Status, Store},
    };
    use serde_json::{Value, json};
    let dir = tempfile::tempdir().expect("private root");
    let root = dir.path().canonicalize().expect("absolute").join("runs");
    let open = || Store::new(root.clone()).expect("store");

    let plan=Workflow::parse("version: 1\nsteps: [{id: a, run: [send]}, {id: b, wait_ms: 10},{id: ok, approve: publish}]\noutputs: ${{ steps.a.result }}").expect("plan");
    let admission = Admission {
        name: "test",
        revision: "v1",
        plan: &plan,
        grants: plan.required(),
    };
    let delivery = admission
        .deliver(&open(), Source::Manual("key"), json!({}), 0)
        .expect("delivery");
    let resume = |now| {
        let store = open();
        let result = admission
            .resume(&store, &delivery)
            .expect("resume")
            .advance(now, Value::clone);
        result.expect("transition")
    };
    let Next::Effect { claim, .. } = resume(0) else {
        panic!("work")
    };
    let Next::Reconcile(pending) = resume(1) else {
        panic!("must reconcile")
    };
    assert_eq!(pending.operation_id(), claim.operation_id());
    durable::settle(&open(), &claim, Completion::Success(json!(23)), 2).expect("settle");
    assert!(matches!(resume(3), Next::Sleep { until_ms: 13 }));
    assert!(matches!(resume(6), Next::Sleep { until_ms: 13 }));
    let Next::Approval { pending, .. } = resume(15) else {
        panic!("approval")
    };
    open()
        .signal(&pending, "effect", Signal::Approve, 16)
        .expect("approve");
    for now in [17, 18] {
        let Next::End(run) = resume(now) else {
            panic!("complete")
        };
        assert_eq!(run.status(), &Status::Completed);
        assert_eq!(run.outputs(), &[json!(23)]);
    }
}

#[cfg(feature = "durable")]
#[test]
fn admission_checks_schedule_and_arguments_and_reuses_pending_delivery() {
    use canonic_workflow_kit_engine::{Completion, FailureKind, Workflow};
    use canonic_workflow_kit_runner::durable::{self, Admission, Next, Source, ledger::Store};
    use serde_json::{Value, json};
    let dir = tempfile::tempdir().expect("fixture");
    let store = Store::new(dir.path().canonicalize().expect("root").join("runs")).expect("store");
    let plan=Workflow::parse("version: 1\ntriggers: [{schedule: '15 9 * * *'}]\ninputs: {n: {type: integer}}\nsteps: [{id: job,run: [send],retry: {attempts: 2}}]").expect("plan");
    let admission = Admission {
        name: "test",
        revision: "v1",
        plan: &plan,
        grants: plan.required(),
    };
    let tick = |minute| Source::Schedule {
        spec: "15 9 * * *",
        minute: Minute {
            due_ms: 100,
            minute,
            hour: 9,
            day: 2,
            month: 3,
            weekday: 2,
        },
    };
    assert!(admission.deliver(&store, tick(15), json!({}), 100).is_err());
    assert!(
        admission
            .deliver(&store, tick(16), json!({"n":1}), 100)
            .is_err()
    );
    store
        .pending(|_| panic!("no invalid delivery"))
        .expect("empty");
    let delivery = admission
        .deliver(&store, tick(15), json!({"n":1}), 100)
        .expect("tick");
    let duplicate = admission
        .deliver(&store, tick(15), json!({"n":1}), 101)
        .expect("retry");
    assert_eq!(delivery.id(), duplicate.id());
    let mut session = admission.resume(&store, &delivery).expect("session");
    let Next::Effect { claim, .. } = session.advance(101, Value::clone).expect("first") else {
        panic!()
    };
    durable::settle(
        &store,
        &claim,
        Completion::Failure(FailureKind::Transient, "offline".into()),
        102,
    )
    .expect("safe retry");
    let Next::Effect { claim, request, .. } = session.advance(103, Value::clone).expect("second")
    else {
        panic!()
    };
    assert_eq!(request.attempt, 2);
    durable::settle(&store, &claim, Completion::Success(json!(1)), 104).expect("save");
    assert!(matches!(
        session.advance(105, Value::clone),
        Ok(Next::End(_))
    ));
}

#[cfg(feature = "durable")]
#[test]
fn live_session_refuses_more_work_after_parent_ends() {
    use canonic_workflow_kit_engine::{Completion, Workflow};
    use canonic_workflow_kit_runner::durable::{
        self, Admission, Next, Source,
        ledger::{Outcome, Status, Store},
    };
    use serde_json::{Value, json};
    let dir = tempfile::tempdir().expect("fixture");
    let store = Store::new(dir.path().canonicalize().expect("root").join("runs")).expect("store");
    let plan = Workflow::parse("version: 1\nsteps: [{id: a, run: [one]}, {id: b, run: [two]}]")
        .expect("plan");
    let admission = Admission {
        name: "test",
        revision: "v1",
        plan: &plan,
        grants: plan.required(),
    };
    let delivery = admission
        .deliver(&store, Source::Manual("id"), json!({}), 0)
        .expect("start");
    let mut session = admission.resume(&store, &delivery).expect("resume");
    let Next::Effect { claim, .. } = session.advance(1, Value::clone).expect("effect") else {
        panic!()
    };
    let mut parents = Vec::new();
    admission
        .pending(&store, |parent| parents.push(parent))
        .expect("listing");
    assert_eq!(parents.len(), 1);
    durable::settle(&store, &claim, Completion::Success(Value::Null), 2).expect("save");
    store
        .finish(&parents[0], Outcome::Failed, 3)
        .expect("end parent");
    assert!(
        matches!(session.advance(4,Value::clone),Ok(Next::End(run)) if run.status()==&Status::Failed)
    );
}

#[cfg(feature = "agents")]
#[tokio::test]
async fn provider_narrows_permissions_and_returns_tool_results() {
    use canonic_agent_kit_sessions::messages::Prepared;
    use canonic_workflow_kit_engine::{Agent, Completion, FailureKind};
    use canonic_workflow_kit_runner::agents::provider::{Grant, Harness, Turn};
    use serde_json::{Value, json};
    use std::future::ready;
    use tokio::{sync::watch, time::Instant};
    struct Fake(bool);
    impl Harness for Fake {
        fn ask(&mut self, request: Prepared) -> impl Future<Output = Result<Turn, FailureKind>> {
            let body: Value = serde_json::from_slice(&request.json).expect("request");
            assert!(
                body["system"]
                    .as_str()
                    .expect("instructions")
                    .contains("Review carefully")
            );
            if self.0 {
                assert_eq!(body["messages"][2]["content"][0]["content"], "123");
                assert_eq!(body["tool_choice"]["type"], "none");
                assert_eq!(body["tools"][0]["name"], "read");
                return ready(Ok(Turn::Text("done".into())));
            }
            assert_eq!(body["tools"].as_array().expect("tools").len(), 1);
            ready(Ok(Turn::Tool {
                id: "id1".into(),
                name: "read".into(),
                input: json!({}),
            }))
        }
        fn call(
            &mut self,
            name: &str,
            _: Value,
        ) -> impl Future<Output = Result<Value, FailureKind>> {
            assert_eq!(name, "read");
            self.0 = true;
            ready(Ok(json!(123)))
        }
    }
    let grant = Grant {
        harness: "messages".into(),
        model: "test".into(),
        max_tokens: 200,
        max_tools: 1,
        skills: [("review".into(), "Review carefully".into())].into(),
        tools: [
            ("read".into(), json!({"type":"object"})),
            ("unused".into(), json!({"type":"object"})),
        ]
        .into(),
    };
    let mut agent = Agent {
        skills: vec!["review".into()],
        tools: vec!["read".into()],
        ..Agent::default()
    };
    let (_tx, rx) = watch::channel(false);
    let reply = grant
        .bind(&agent)
        .expect("allowed")
        .answer(
            &mut Fake(false),
            "check",
            &json!({}),
            None,
            Instant::now() + std::time::Duration::from_secs(5),
            rx,
        )
        .await;
    assert!(matches!(reply,Completion::Success(v) if v=="done"));
    agent.tools.push("write".into());
    assert!(grant.bind(&agent).is_err());
}

#[cfg(feature = "desktop")]
#[test]
fn desktop_cannot_choose_a_different_target() {
    use canonic_workflow_kit_runner::desktop::Command;
    use serde_json::json;
    let selector = json!({"role":"button","name":"Save"});
    assert!(Command::decode("press", json!({"element":selector})).is_ok());
    assert!(Command::decode("press", json!({"element":selector,"pid":1})).is_err());
    assert!(Command::decode("set_value", json!({"element":selector})).is_err());
    assert!(Command::decode("open", json!({})).is_err());
}
