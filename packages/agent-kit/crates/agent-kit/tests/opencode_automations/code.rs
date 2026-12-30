use super::{Api, Delivery, Outcome, Plan, Schedule, Status, Store, Value, json, schema};
use canonic_agent_kit::opencode::api::{
    Error,
    automation::host::code::{Context, Destination, Report, bounded},
};

#[test]
fn event_scripts_get_the_approved_bindings_and_publish_after_a_confirmed_handoff() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let payload = json!({
        "sessionID":"ses_source","name":"react",
        "trigger":{"type":"event","server":"local","event":"delta"},
        "action":{"type":"code","code":"return {state: event.data}","args":{"format":"note"}},
        "timeout":"10 seconds"
    });
    let plan = Plan::new(
        &api,
        "aut_test",
        "v1",
        payload,
        Schedule::Event,
        None,
        |_, _, _| true,
    )
    .unwrap();
    let session = json!({"id":"ses_source","projectID":"work","location":{"directory":"/local"}});
    let mut context = Context {
        session: &session,
        project: "work",
        now: 21,
        runs: 3,
        event_timestamp: None,
    };
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(temp.path().canonicalize().unwrap()).unwrap();
    let event = Delivery::Event {
        server: "local",
        event: "delta",
        key: "first",
        data: json!({"size":2}),
    };
    let ready = plan
        .deliver(
            &store,
            event,
            json!({"before":1}),
            20,
            None,
            |_, _| panic!(),
        )
        .unwrap();
    let denied = |ctx: &Context<'_>| {
        plan.run_code(&store, &ready, ctx, |_| panic!(), |_| panic!())
            .is_err()
    };
    assert!(denied(&context));
    context.event_timestamp = Some("2025-01-01T00:00:00Z");
    context.project = "other";
    assert!(denied(&context));
    context.project = "work";
    let mut moved = session.clone();
    moved["location"]["workspaceID"] = "wrk_1".into();
    context.session = &moved;
    assert!(denied(&context));
    context.session = &session;
    let op = std::cell::OnceCell::new();
    let result = plan.run_code(&store,&ready,&context,|call|{
        assert_eq!(call.code,"return {state: event.data}");
        assert_eq!(call.timeout, Some("10 seconds"));
        assert_eq!(call.bindings["input"],json!({
            "event":{"id":"first","timestamp":context.event_timestamp,"data":{"size":2}},
            "state":{"before":1},"args":{"format":"note"},"runs":3,"now":21
        }));
        assert_eq!(call.bindings["event"],call.bindings["input"]["event"]);
        assert_eq!(call.bindings["sessionID"],"ses_source");
        op.set(call.operation.to_owned()).unwrap();
        Ok(Some(Report{value:json!({"done":true,"state":null,"send":{"prompt":"check",
            "to":{"subagent":"worker","model":"provider/name#large"}}}),logs:vec!["one".into(),"two".into()]}))
    },|target|{
        assert_eq!(target.operation,op.get().unwrap());
        assert_eq!(target.prompt,"check");
        assert!(matches!(target.destination,Destination::Child{parent:"ses_source",agent:"worker",model:Some("provider/name#large")}));
        Ok(true)
    }).unwrap();
    assert_eq!(result.status(), &Status::Completed);
    assert_eq!(
        result.outputs(),
        &[json!({"done":true,"state":null,"lastOutput":"one\ntwo"})]
    );
    assert!(denied(&context));
}

#[test]
fn refusal_discards_state_and_an_uncertain_send_cannot_repeat_after_restart() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let session = json!({"id":"ses_source","projectID":"work","location":{"directory":"/local"}});
    let payload = json!({"sessionID":"ses_source","name":"notify",
        "action":{"type":"code","code":"return {send:{prompt:'review'}}"},
        "trigger":{"type":"at","at":"in 5 minutes"}});
    let plan = Plan::new(
        &api,
        "aut_timer",
        "v1",
        payload,
        Schedule::Once { at: 300 },
        None,
        |_, _, _| true,
    )
    .unwrap();
    let context = Context {
        session: &session,
        project: "work",
        now: 22,
        runs: 0,
        event_timestamp: None,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store = Store::new(root.clone()).unwrap();
    for key in ["refused", "lost"] {
        let ready = plan
            .deliver(
                &store,
                Delivery::Manual(key),
                Value::Null,
                21,
                None,
                |_, _| panic!(),
            )
            .unwrap();
        let result = plan.run_code(
            &store,
            &ready,
            &context,
            |call| {
                assert_eq!(
                    call.bindings["input"],
                    json!({"now":22,"runs":0,"state":null,"args":null})
                );
                assert!(call.bindings.get("event").is_none());
                Ok(Some(Report {
                    value: json!({"send":{"prompt":"review"},"state":1,"done":true}),
                    logs: vec![],
                }))
            },
            |target| {
                assert!(matches!(
                    target.destination,
                    Destination::Creator("ses_source")
                ));
                if key == "lost" {
                    Err(Error::Transport)
                } else {
                    Ok(false)
                }
            },
        );
        let other = Store::new(root.clone()).unwrap();
        let saved = other.load("aut_timer", ready.key()).unwrap();
        assert_eq!(saved.outputs(), &[] as &[Value]);
        if key == "lost" {
            assert!(result.is_err());
            assert_eq!(saved.status(), &Status::Running);
        } else {
            assert_eq!(result.unwrap().status(), &Status::Failed);
            assert_eq!(saved.status(), &Status::Failed);
        }
        assert!(
            plan.run_code(&other, &ready, &context, |_| panic!(), |_| panic!())
                .is_err()
        );
    }
}

#[test]
fn code_results_reject_unapproved_routing_and_do_not_split_log_characters() {
    for value in [
        json!(false),
        json!({"state":1,"unknown":true}),
        json!({"send":{"prompt":" "}}),
        json!({"send":{"prompt":"x","to":{"session":"ses_other"}}}),
        json!({"send":{"prompt":"x","to":{"subagent":"bot","model":"unknown"}}}),
        json!({"send":{"prompt":"x","to":{"subagent":"bot","session":"ses_any"}}}),
        json!({"state":"é".repeat(16_384)}),
    ] {
        let report = Report {
            value,
            logs: vec![],
        };
        assert!(matches!(
            report.outcome("key", "ses_owner", |_| panic!()).unwrap(),
            Outcome::Failed
        ));
    }
    let small = bounded(&"é".repeat(16_384));
    assert_eq!(small.len(), 32_768);
    let clipped = bounded(&"é".repeat(16_385));
    assert!(clipped.ends_with('…') && clipped.len() == 32_767);
    for value in [Value::Null, json!({})] {
        let report = Report {
            value,
            logs: vec![],
        };
        let Outcome::Complete(output) = report.outcome("key", "ses_owner", |_| panic!()).unwrap()
        else {
            panic!()
        };
        assert_eq!(output, json!({}));
    }
}
