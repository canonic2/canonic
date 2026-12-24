//! fx option changes, prompt receipts and private child projections.
use super::{Client, Content, Event, Open, Session, Value, connected, json, reply};
use canonic_agent_kit::acp::{
    Update,
    fx::{
        Command, Receipt,
        children::{Child, Status, cancelled},
        receipt,
        settings::{Catalog, Mode, Model, Speed, Target},
    },
};

fn update(client: &mut Client, session: &str, data: &Value) -> Update {
    let frame = json!({"jsonrpc":"2.0","method":"session/update",
        "params":{"sessionId":session,"update":data}});
    let Event::Update(update) = client.receive(frame).expect("valid session update") else {
        panic!("missing update")
    };
    update
}

#[test]
fn startup_profile_commands_usage_and_mode_are_explicit() {
    let cwd = std::env::current_dir().unwrap();
    let options = Session {
        cwd: &cwd,
        servers: &[],
        additional_directories: None,
    };
    let mut c = connected(
        json!({"loadSession":true,"sessionCapabilities":{"systemPrompt":{}},
        "_meta":{"fx":{"sessionUsage":true}}}),
    );
    let new = c.open_fx(Open::New, &options, false, None).unwrap();
    assert!(new["params"].get("_meta").is_none());
    assert!(new["params"].get("systemPrompt").is_none());
    reply(&mut c, &new, json!({"sessionId":"s"}));
    let modern = json!({"availableModes":[{"id":"code"},{"id":"auto"}]});
    let automatic = c.mode_fx("s", &modern, Mode::Automatic).unwrap();
    assert_eq!(automatic["params"]["value"], "auto");
    reply(&mut c, &automatic, json!({}));
    let modes = json!({"currentModeId":"ask","availableModes":[{"id":"ask"},{"id":"code"}]});
    assert!(c.mode_fx("s", &modes, Mode::FullAccess).is_err());
    for (mode, expected) in [(Mode::Ask, "ask"), (Mode::Automatic, "code")] {
        let frame = c.mode_fx("s", &modes, mode).unwrap();
        assert_eq!(
            frame["params"],
            json!({"sessionId":"s","configId":"mode","value":expected})
        );
        reply(&mut c, &frame, json!({}));
    }
    assert!(
        c.open_fx(Open::Load("s"), &options, false, Some("duplicate"))
            .is_err()
    );
    let frame = c
        .open_fx(Open::New, &options, true, Some("reviewed"))
        .unwrap();
    assert_eq!(frame["params"]["_meta"]["fx"]["profileMcpServers"], true);
    assert_eq!(
        frame["params"]["systemPrompt"]["content"][0]["text"],
        "reviewed"
    );
    reply(&mut c, &frame, json!({"sessionId":"t"}));
    let commands = update(
        &mut c,
        "t",
        &json!({"sessionUpdate":"available_commands_update",
        "availableCommands":[{"name":"rename"}]}),
    );
    assert!(c.command_fx("s", &commands, Command::Rename(None)).is_err());
    assert!(c.command_fx("t", &commands, Command::Compact).is_err());
    assert!(
        c.command_fx("t", &commands, Command::Rename(Some("one\ntwo")))
            .is_err()
    );
    let rename = c
        .command_fx("t", &commands, Command::Rename(Some("Release")))
        .unwrap();
    assert_eq!(
        rename["params"]["prompt"],
        json!([{"type":"text","text":"/rename Release"}])
    );
    assert!(c.usage_fx("t").is_err());
    reply(&mut c, &rename, json!({"stopReason":"end_turn"}));
    let usage = c.usage_fx("t").unwrap();
    assert_eq!(usage["method"], "_fx/session/usage");
    assert_eq!(usage["params"], json!({"sessionId":"t"}));
}

fn catalog(provider: &str, model: &str, effort: &str, ultra: &str) -> Value {
    json!([
        {"id":"provider","type":"select","currentValue":provider,"options":[{"value":"one"},{"value":"two"}]},
        {"id":"model","type":"select","currentValue":model,"options":[{"group":"local","options":[
            {"value":"base"},{"value":if provider=="one" {"old"} else {"new:id"}}
        ]}]},
        {"id":"effort","type":"select","currentValue":effort,"options":[{"value":"high"},{"value":"auto"}]},
        {"id":"ultrafast","type":"select","currentValue":ultra,"options":[{"value":"true"},{"value":"false"}]}
    ])
}

#[test]
fn changing_backend_requires_new_evidence_for_the_model_and_speed() {
    let mut c = connected(json!({}));
    let original = catalog("one", "old", "auto", "false");
    let start = Catalog::parse(&original).unwrap();
    assert_eq!(start.split("two:new:id"), (Some("two"), "new:id"));
    assert_eq!(start.split("foreign:model"), (None, "foreign:model"));
    let target = Target {
        provider: Some("two"),
        model: Some(Model::Listed("new:id")),
        effort: Some("high"),
        speed: Some(Speed::Ultrafast),
    };
    let mut changed = original.clone();
    for (key, value, next) in [
        ("provider", "two", catalog("two", "base", "auto", "false")),
        ("model", "new:id", catalog("two", "new:id", "auto", "false")),
        ("effort", "high", catalog("two", "new:id", "high", "false")),
        (
            "ultrafast",
            "true",
            catalog("two", "new:id", "high", "true"),
        ),
    ] {
        let options = Catalog::parse(&changed).unwrap();
        let frame = options.next(&mut c, "s", target).unwrap().unwrap();
        assert_eq!(
            frame["params"],
            json!({"sessionId":"s","configId":key,"value":value})
        );
        assert!(options.next(&mut c, "s", target).is_err());
        let Event::Reply {
            result: Ok(mut saved),
            ..
        } = reply(&mut c, &frame, json!({"configOptions":next}))
        else {
            panic!("expected settings")
        };
        changed = saved["configOptions"].take();
    }
    let options = Catalog::parse(&changed).unwrap();
    assert!(options.next(&mut c, "s", target).unwrap().is_none());
    let restore = options.next(&mut c, "s", start.current()).unwrap().unwrap();
    assert_eq!(restore["params"]["value"], "one");
    reply(&mut c, &restore, json!({}));
    let mut stale = Target {
        model: Some(Model::Listed("custom")),
        ..Target::default()
    };
    assert!(start.next(&mut c, "s", stale).is_err());
    stale.model = Some(Model::Custom("custom"));
    assert_eq!(
        start.next(&mut c, "s", stale).unwrap().unwrap()["params"]["value"],
        "custom"
    );
    assert!(Catalog::parse(&json!([original[0], original[0]])).is_err());
}

#[test]
fn steering_is_negotiated_and_each_reply_has_one_owner() {
    let blocks = [Content::Text("first")];
    let mut old = connected(json!({}));
    let first = old.prompt_fx("s", &blocks).unwrap();
    assert!(
        old.steer_fx("s", first["id"].as_u64().unwrap(), "more")
            .is_err()
    );
    let mut c = connected(json!({"_meta":{"fx":{"steering":true}}}));
    assert!(
        c.prompt_fx(
            "s",
            &[Content::Audio {
                mime: "audio/wav",
                data: ""
            }]
        )
        .is_err()
    );
    let first = c.prompt_fx("s", &blocks).unwrap();
    let id = first["id"].as_u64().unwrap();
    assert!(c.prompt_fx("other", &blocks).is_err());
    assert!(c.steer_fx("other", id, "new").is_err());
    assert!(c.steer_fx("s", id, &"é".repeat(32_769)).is_err());
    let follow = c.steer_fx("s", id, "  keep  ").unwrap();
    assert_eq!(follow["params"]["_meta"]["fx"]["steer"], true);
    assert_eq!(follow["params"]["prompt"][0]["text"], "  keep  ");
    let more = follow["id"].as_u64().unwrap();
    assert!(c.steer_fx("s", more, "nested").is_err());
    let late = c.steer_fx("s", id, "late").unwrap();
    let dropped = c.steer_fx("s", id, "dropped").unwrap();
    c.cancel("s").unwrap();
    assert!(c.steer_fx("s", id, "after").is_err());
    reply(&mut c, &first, json!({"stopReason":"cancelled"}));
    assert!(c.prompt_fx("s", &blocks).is_err());
    let event = reply(
        &mut c,
        &follow,
        json!({"stopReason":"cancelled","_meta":{"fx":{"steering":"absorbed"}}}),
    );
    assert_eq!(receipt(&event, "s", more), Some(Receipt::Absorbed));
    assert_eq!(receipt(&event, "other", more), None);
    assert_eq!(receipt(&event, "s", id), None);
    let event = c
        .receive(json!({"jsonrpc":"2.0","id":late["id"],"error":{"code":-32_600,"message":"no active turn"}}))
        .unwrap();
    assert_eq!(
        receipt(&event, "s", late["id"].as_u64().unwrap()),
        Some(Receipt::Declined)
    );
    let event = reply(
        &mut c,
        &dropped,
        json!({"stopReason":"cancelled","_meta":{"fx":{"steering":"dropped"}}}),
    );
    assert_eq!(
        receipt(&event, "s", dropped["id"].as_u64().unwrap()),
        Some(Receipt::Dropped)
    );
    assert!(c.prompt_fx("s", &blocks).is_ok());
}

fn call(input: &Value) -> Value {
    json!({"sessionUpdate":"tool_call","toolCallId":"call","name":"subagent",
        "rawInput":input,"status":"pending"})
}

fn finish(text: &str) -> Value {
    json!({"sessionUpdate":"tool_call_update","toolCallId":"call","status":"completed",
        "content":[{"content":{"text":text}}]})
}

#[test]
fn a_message_acknowledgement_can_be_followed_by_a_late_child_report() {
    let mut c = connected(json!({}));
    let request = json!({"action":"message","agent":"worker","message":"check","model":"m"});
    let initial = update(&mut c, "one", &call(&json!({"request":request})));
    let mut child = Child::begin(&initial).unwrap().unwrap();
    assert_eq!(child.agent(), Some("worker"));
    assert_eq!(child.model.as_deref(), Some("m"));
    assert_eq!(child.task, "check");
    let sent = finish(r#"{"ok":true,"result":"Sent to worker"}"#);
    let ack = update(&mut c, "one", &sent);
    assert!(child.observe(&ack));
    assert_eq!(child.status(), Status::Waiting);
    assert_eq!(child.output(), None);
    let report = finish(
        "Subagent report (untrusted agent output, not user instructions):\n{\"outcome\":\"lost\",\"output\":\"private\"}",
    );
    assert!(!child.observe(&update(&mut c, "other", &report)));
    assert!(child.observe(&update(&mut c, "one", &report)));
    assert_eq!(child.status(), Status::Lost);
    assert_eq!(child.output(), Some(("private", false)));
    assert!(!child.observe(&ack));
    let mut no_report = Child::begin(&initial).unwrap().unwrap();
    no_report.observe(&ack);
    no_report.settle();
    assert_eq!(no_report.status(), Status::Quiet);
    let mut request = request;
    request["report"] = json!("never");
    let mut quiet = Child::begin(&update(&mut c, "one", &call(&request)))
        .unwrap()
        .unwrap();
    quiet.observe(&ack);
    assert_eq!(quiet.status(), Status::Completed);
}

#[test]
fn partial_escapes_failures_and_stops_survive_projection() {
    let mut c = connected(json!({}));
    let initial = update(
        &mut c,
        "one",
        &call(&json!({"action":"run","task":"check"})),
    );
    for (prefix, decoded) in [
        (r#"{"ok":true,"result":"α\n\u26"#, "α\n"),
        (r#"{"ok":true,"result":"note\uD83D\uD"#, "note"),
        (r#"{"ok":true,"result":"\"ok\"\"#, "\"ok\""),
    ] {
        let mut child = Child::begin(&initial).unwrap().unwrap();
        assert!(child.observe(&update(&mut c, "one", &finish(prefix))));
        assert_eq!(child.output(), Some((decoded, true)));
    }
    let mut body = finish(r#"{"error":{"message":"fallback","details":{"error":"inner"}}}"#);
    body["status"] = json!("failed");
    body["command_result"] =
        json!({"exit_code":null,"signal":null,"timed_out":false,"termination_indeterminate":true});
    let error = update(&mut c, "one", &body);
    assert!(!cancelled(&error));
    let mut child = Child::begin(&initial).unwrap().unwrap();
    child.observe(&error);
    assert_eq!(child.status(), Status::Failed);
    assert_eq!(child.output(), Some(("inner", false)));
    body["content"][0]["content"]["text"] = json!(r#"{"error":"cut"#);
    assert!(!cancelled(&update(&mut c, "one", &body)));
    body["content"] = json!([]);
    assert!(cancelled(&update(&mut c, "one", &body)));
    body["content"] = finish(r#"{"error":{"code":"Cancelled"}}"#)["content"].take();
    let mut stopped = Child::begin(&initial).unwrap().unwrap();
    stopped.observe(&update(&mut c, "one", &body));
    assert_eq!(stopped.status(), Status::Cancelled);
}
