//! Kiro V3 extension calls are private, provider-specific choices.
use super::{Content, Event, Session, Value, connected, json, reply};
use canonic_agent_kit::acp::{
    Update, UpdateKind,
    kiro::{
        self, Activity, Boundary, Queued,
        review::{Review, Scope},
    },
};

fn info(session: &str, meta: Value) -> Update {
    let mut data = json!({"sessionUpdate":"session_info_update"});
    data["_meta"] = json!({});
    data["_meta"]["kiro"] = meta;
    Update {
        session: session.to_owned(),
        kind: UpdateKind::Session,
        data,
    }
}

#[test]
fn compact_checks_advertisement_success_and_request_id() {
    let mut unsupported = connected(json!({}));
    assert!(unsupported.compact_kiro("s").is_err());
    let mut c = connected(json!({"_meta":{"kiro":{"extensionMethods":["_kiro/session/compact"]}}}));
    for success in [false, true] {
        let frame = c.compact_kiro("s").unwrap();
        assert_eq!(frame["method"], "_kiro/session/compact");
        assert!(c.compact_kiro("s").is_err());
        assert!(c.prompt("s", &[Content::Text("racing")]).is_err());
        assert_eq!(frame["params"], json!({"sessionId":"s"}));
        let id = frame["id"].as_u64().unwrap();
        let event = reply(&mut c, &frame, json!({"success":success}));
        assert_eq!(kiro::compacted(&event, id), success);
        assert!(!kiro::compacted(&event, id + 1));
    }
    let turn = c.prompt("s", &[Content::Text("base")]).unwrap();
    assert!(c.compact_kiro("s").is_err());
    assert!(
        c.steer_kiro("s", turn["id"].as_u64().unwrap(), "text")
            .is_err()
    );
}

#[test]
fn historical_copy_never_falls_back_to_a_full_fork() {
    let update = info(
        "s",
        json!({"kind":"user_message_id_assigned","userMessageId":"m2"}),
    );
    let chosen = Boundary::assigned(&update).unwrap();
    let dir = std::env::current_dir().unwrap();
    let options = Session {
        cwd: &dir,
        servers: &[],
        additional_directories: None,
    };
    let mut full_only = connected(json!({"sessionCapabilities":{"fork":{}}}));
    assert!(full_only.fork_kiro(&chosen, &options).is_err());
    let mut c =
        connected(json!({"sessionCapabilities":{"fork":{"_meta":{"kiro":{"messageId":true}}}}}));
    let frame = c.fork_kiro(&chosen, &options).unwrap();
    assert_eq!(frame["method"], "session/fork");
    assert_eq!(frame["params"]["sessionId"], "s");
    assert_eq!(frame["params"]["_meta"], json!({"kiro":{"messageId":"m2"}}));
    assert!(matches!(
        reply(&mut c, &frame, json!({"sessionId":"copy"})),
        Event::Reply { result: Ok(_), .. }
    ));
    assert!(
        Boundary::assigned(&info(
            "s",
            json!({"kind":"steering_injected","messageId":"m2"})
        ))
        .is_none()
    );
}

#[test]
fn queued_and_injected_are_separate_and_cancellation_retires_steering() {
    let mut c = connected(json!({}));
    let first = c.prompt_kiro("s", &[Content::Text("work")]).unwrap();
    let id = first["id"].as_u64().unwrap();
    assert!(c.steer_kiro("foreign", id, "extra").is_err());
    assert!(c.steer_kiro("s", id, "  ").is_err());
    let frame = c.steer_kiro("s", id, " extra ").unwrap();
    assert_eq!(frame["method"], "_session/steer");
    assert_eq!(
        frame["params"],
        json!({"sessionId":"s","message":" extra "})
    );
    let key = frame["id"].as_u64().unwrap();
    let event = reply(&mut c, &frame, json!({"messageId":"m","queued":true}));
    assert!(Queued::from_reply(&event, id).is_err());
    let queued = Queued::from_reply(&event, key).unwrap();
    let injected = |session: &str, message: &str| {
        info(
            session,
            json!({"kind":"steering_injected","messageId":message}),
        )
    };
    assert!(!queued.injected(&injected("foreign", "m")));
    assert!(!queued.injected(&injected("s", "other")));
    assert!(queued.injected(&injected("s", "m")));
    let rejected = c.steer_kiro("s", id, "another").unwrap();
    let no = reply(&mut c, &rejected, json!({"messageId":"n","queued":false}));
    assert!(Queued::from_reply(&no, rejected["id"].as_u64().unwrap()).is_err());
    c.cancel("s").unwrap();
    assert!(c.steer_kiro("s", id, "late").is_err());
    reply(&mut c, &first, json!({"stopReason":"cancelled"}));
    assert!(c.steer_kiro("s", id, "after").is_err());
}

#[test]
fn a_stop_wins_over_a_late_reply_and_a_lost_prompt_has_no_finish_evidence() {
    use canonic_agent_kit::acp::SteerEnd;
    let mut c = connected(json!({}));
    let mut other = connected(json!({}));
    let input = &[Content::Text("work")];
    let first = c.prompt_kiro("s", input).unwrap();
    let id = first["id"].as_u64().unwrap();
    let watch = c.steer_watch("s", id).unwrap();
    let same = c.steer_watch("s", id).unwrap();
    assert_eq!(other.prompt_kiro("s", input).unwrap(), first);
    let independent = other.steer_watch("s", id).unwrap();
    c.cancel_prompt_request(id).unwrap();
    reply(&mut c, &first, json!({"stopReason":"end_turn"}));
    assert_eq!(watch.end(), Some(SteerEnd::Stopped));
    assert_eq!(same.end(), watch.end());
    assert_eq!(independent.end(), None);
    reply(&mut other, &first, json!({"stopReason":"cancelled"}));
    assert_eq!(independent.end(), Some(SteerEnd::Stopped));

    let second = c.prompt_kiro("s", input).unwrap();
    let id = second["id"].as_u64().unwrap();
    let failed = c.steer_watch("s", id).unwrap();
    c.receive(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"private"}}))
        .unwrap();
    assert_eq!(failed.end(), Some(SteerEnd::Other));

    let third = c.prompt_kiro("s", input).unwrap();
    let id = third["id"].as_u64().unwrap();
    let lost = c.steer_watch("s", id).unwrap();
    assert!(
        c.receive(json!({"jsonrpc":"2.0","id":id,"result":{}}))
            .is_err()
    );
    drop(c);
    assert_eq!(lost.end(), None);
}

#[test]
fn cloud_configuration_cannot_signal_a_running_prompt() {
    let mut watch = Activity::new("s");
    let mut tool = Update {
        session: "s".into(),
        kind: UpdateKind::Tool,
        data: json!({"toolCallId":"load","_meta":{"kiro":{"toolId":"fetch_cloud_config"}}}),
    };
    assert!(!watch.observe(&tool).unwrap());
    tool.kind = UpdateKind::ToolChange;
    tool.data = json!({"toolCallId":"load","status":"completed"});
    assert!(!watch.observe(&tool).unwrap());
    assert!(
        !watch
            .observe(&info("other", json!({"kind":"turn_start"})))
            .unwrap()
    );
    assert!(
        !watch
            .observe(&info("s", json!({"kind":"steering_injected"})))
            .unwrap()
    );
    assert!(
        watch
            .observe(&info("s", json!({"kind":"turn_start"})))
            .unwrap()
    );
    tool.data = json!({"toolCallId":"cmd","status":"in_progress"});
    assert!(watch.observe(&tool).unwrap());
}

#[test]
fn review_never_treats_a_workspace_grant_as_once() {
    let mut params = json!({"sessionId":"s","_meta":{"kiro":{"type":"turn_approval",
        "files":["/tmp/a",{"path":"file:///tmp/a"},"/tmp/b"],"consent":{"capability":"fs_write","resource":"file:///tmp/b"}}},
        "options":[{"optionId":"always","kind":"allow_always"},{"optionId":"deny","kind":"reject_once"}]});
    let view = Review::parse("s", &params).unwrap();
    assert!(view.turn);
    assert_eq!(view.files, ["/tmp/a", "/tmp/b"]);
    assert_eq!(view.resource, Some("file:///tmp/b"));
    assert_eq!(view.capability, Some("fs_write"));
    assert!(view.once().is_none());
    assert!(view.decide(Scope::Once, "always").is_err());
    assert_eq!(
        view.decide(Scope::Reject, "deny").unwrap()["outcome"]["optionId"],
        "deny"
    );
    assert!(Review::parse("wrong", &params).is_err());
    params["options"]
        .as_array_mut()
        .unwrap()
        .push(json!({"optionId":"once","kind":"allow_once"}));
    let view = Review::parse("s", &params).unwrap();
    assert_eq!(view.once().unwrap()["outcome"]["optionId"], "once");
    params["options"][2]["optionId"] = json!("always");
    assert!(Review::parse("s", &params).is_err());
}
