#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::api::{
    Api, Error, Response,
    session::{
        Action, Decision, Delivery, Input, Journal, Outcome, Progress, ReadMarker, Relocation,
        Requests, Review, Session, Settlement,
    },
};
use serde_json::{Value, json};

#[path = "opencode_session/side.rs"]
mod side;

fn schema() -> Value {
    json!({"paths":{
        "/api/session":{"post":{"operationId":"session.create"}},
        "/api/experimental/session/import":{"post":{"operationId":"experimental.session.import"}},
        "/api/experimental/session/{sessionID}/export":{"get":{"operationId":"experimental.session.export"}},
        "/api/session/{sessionID}":{"get":{"operationId":"session.get"},"delete":{"operationId":"session.remove"},"patch":{"operationId":"session.update"}},
        "/api/session/{sessionID}/fork":{"post":{"operationId":"session.fork"}},
        "/api/experimental/session/{sessionID}/side":{"post":{"operationId":"experimental.session.side.create"},"get":{"operationId":"experimental.session.side.list"}},
        "/api/experimental/session/{sessionID}/side/metadata":{"get":{"operationId":"experimental.session.side.metadata"}},
        "/api/session/{sessionID}/model":{"post":{"operationId":"session.switchModel"}},
        "/api/session/{sessionID}/move":{"post":{"operationId":"session.move"}},
        "/api/session/{sessionID}/prompt":{"post":{"operationId":"session.prompt"}},
        "/api/session/{sessionID}/synthetic":{"post":{"operationId":"session.synthetic"}},
        "/api/session/{sessionID}/compact":{"post":{"operationId":"session.compact"}},
        "/api/experimental/session/{sessionID}/wait":{"post":{"operationId":"experimental.session.wait"}},
        "/api/session/{sessionID}/revert/stage":{"post":{"operationId":"session.revert.stage"}},
        "/api/session/{sessionID}/revert":{"delete":{"operationId":"session.revert.clear"}},
        "/api/session/{sessionID}/revert/commit":{"post":{"operationId":"session.revert.commit"}},
        "/api/session/{sessionID}/inbox":{"get":{"operationId":"session.inbox.list"}},
        "/api/session/{sessionID}/inbox/{inboxID}":{"delete":{"operationId":"session.inbox.cancel"},"patch":{"operationId":"session.inbox.update"}},
        "/api/experimental/session/{sessionID}/log":{"get":{"operationId":"experimental.session.log"}},
        "/api/session/{sessionID}/interrupt":{"post":{"operationId":"session.interrupt"}},
        "/api/session/{sessionID}/form":{"get":{"operationId":"session.form.list"},"post":{"operationId":"session.form.create"}},
        "/api/session/{sessionID}/permission":{"get":{"operationId":"session.permission.list"},"post":{"operationId":"session.permission.create"}},
        "/api/session/{sessionID}/form/{formID}":{"get":{"operationId":"session.form.get"}},
        "/api/session/{sessionID}/form/{formID}/reply":{"post":{"operationId":"session.form.reply"}},
        "/api/session/{sessionID}/environment":{"put":{"operationId":"session.environment"}},
        "/api/session/{sessionID}/permission/{requestID}":{"get":{"operationId":"session.permission.get"}},
        "/api/session/{sessionID}/permission/{requestID}/reply":{"post":{"operationId":"session.permission.reply"}}
    }})
}

fn ok(data: Value) -> Response {
    let mut body = json!({});
    body["data"] = data;
    Response {
        status: 200,
        body: Some(body),
    }
}

fn ack() -> Response {
    Response {
        status: 204,
        body: None,
    }
}

fn info() -> Value {
    json!({"id":"ses_one","projectID":"p","location":{"directory":"/work"}})
}

fn open<'a>(api: &'a Api<'a>) -> Session<'a> {
    api.open_session("ses_one", |_| Ok(ok(info())))
        .expect("session fixture")
}

#[test]
fn staged_revert_limits_a_full_fork_and_explicit_boundaries_win() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let mut parent = info();
    parent["revert"] = json!({"messageID":"msg_hidden","partID":"part_first"});
    let session = api.open_session("ses_one", |_| Ok(ok(parent))).unwrap();
    let mut child = info();
    child["id"] = "ses_two".into();
    child["fork"] =
        json!({"sessionID":"ses_one","boundary":{"type":"through","messageID":"msg_last"}});
    assert!(session.fork(None, |_| Ok(ok(child.clone()))).is_err());
    for before in [None, Some("msg_first")] {
        let cutoff = before.unwrap_or("msg_hidden");
        child["fork"]["boundary"] = json!({"type":"before","messageID":cutoff});
        let fork = session
            .fork(before, |req| {
                assert_eq!(req.body, Some(json!({"before":cutoff})));
                Ok(ok(child.clone()))
            })
            .unwrap();
        assert_eq!(fork.id(), "ses_two");
    }
    assert!(open(&api).fork(None, |_| Ok(ok(child))).is_err());
}

#[test]
fn automation_moves_are_atomic_and_preserve_remote_targets_and_times() {
    use canonic_agent_kit::opencode::api::session::Move;
    let mut event = json!({"type":"session.moved","data":{"sessionID":"ses_one",
        "location":{"directory":"/new","workspaceID":"wrk_new"},"projectID":"new"}});
    let destination = Move::from_event(&event).unwrap();
    assert_eq!(destination.session(), "ses_one");
    let mut rows: Vec<_> = [
        json!({"type":"code"}),
        json!({"type":"shell"}),
        json!({"type":"prompt","to":{"subagent":"review"}}),
        json!({"type":"prompt","to":{"session":"ses_one"}}),
        json!({"type":"prompt","to":{"session":"ses_else"}}),
        json!({"type":"shell"}),
    ]
    .into_iter()
    .map(|action| {
        json!({"sessionID":"ses_one","projectID":"old",
        "time":{"updated":13},"directory":"/old","action":action})
    })
    .collect();
    rows[5]["sessionID"] = "ses_else".into();
    let mut corrupt = rows.clone();
    corrupt[4]["action"]["to"] = json!({});
    let original = corrupt.clone();
    assert!(destination.retarget(&mut corrupt).is_err());
    assert_eq!(corrupt, original);
    let mut expected = rows.clone();
    for row in &mut expected[..4] {
        row["projectID"] = "new".into();
    }
    assert_eq!(destination.retarget(&mut rows).unwrap(), 4);
    assert_eq!(rows, expected);
    assert_eq!(destination.retarget(&mut rows).unwrap(), 0);
    event["data"].as_object_mut().unwrap().remove("projectID");
    assert_eq!(
        Move::from_event(&event)
            .unwrap()
            .retarget(&mut corrupt)
            .unwrap(),
        0
    );
}

#[test]
fn same_project_moves_keep_the_approved_folder_for_shells_and_watches() {
    use canonic_agent_kit::opencode::api::session::Move;
    let event = json!({"type":"session.moved","data":{"sessionID":"ses_one",
        "location":{"directory":"/moved"}}});
    let moved = Move::from_event(&event).unwrap();
    let mut rows: Vec<_> = [
        json!({"type":"code"}),
        json!({"type":"prompt","to":{"session":"ses_one"}}),
        json!({"type":"prompt","to":{"subagent":"review"}}),
        json!({"type":"prompt","to":{"session":"ses_else"}}),
        json!({"type":"shell"}),
        json!({"type":"code"}),
    ]
    .into_iter()
    .map(|action| {
        json!({"sessionID":"ses_one","directory":"/initial",
        "time":{"updated":3},"trigger":{"type":"every"},"action":action})
    })
    .collect();
    rows[5]["trigger"]["type"] = "event".into();
    let mut corrupt = rows.clone();
    corrupt[5]["trigger"] = Value::Null;
    let unchanged = corrupt.clone();
    assert!(moved.retarget(&mut corrupt).is_err());
    assert_eq!(corrupt, unchanged);
    let mut desired = rows.clone();
    for row in &mut desired[..3] {
        row["directory"] = "/moved".into();
    }
    assert_eq!(moved.retarget(&mut rows).unwrap(), 3);
    assert_eq!(rows, desired);
    assert_eq!(moved.retarget(&mut rows).unwrap(), 0);
}

#[test]
fn only_an_explicit_empty_history_can_leave_a_fork_uncreated() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = open(&api);
    let reply = |status, tag, kind| {
        Ok(Response {
            status,
            body: Some(json!({"_tag":tag,"kind":kind,"message":"no history"})),
        })
    };
    let empty = |_| reply(400, "InvalidRequestError", "empty_session");
    assert!(session.try_fork(None, empty).unwrap().is_none());
    assert!(session.fork(None, empty).is_err());
    assert!(session.try_fork(Some("msg_one"), empty).is_err());
    for (status, tag, kind) in [
        (409, "InvalidRequestError", "empty_session"),
        (400, "Other", "empty_session"),
        (400, "InvalidRequestError", "unknown"),
    ] {
        assert!(
            session
                .try_fork(None, |_| reply(status, tag, kind))
                .is_err()
        );
    }
}

#[test]
fn server_scope_is_checked_when_opening_changing_and_exporting_sessions() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let mut session = api
        .create_session(
            json!({"id":"ses_one","location":{"directory":"/work"}}),
            |r| {
                assert_eq!(r.path, "/api/session");
                assert_eq!(
                    r.body.unwrap(),
                    json!({"id":"ses_one","location":{"directory":"/work"}})
                );
                Ok(ok(info()))
            },
        )
        .unwrap();
    assert!(
        api.create_session(json!({"parentID":"ses_parent"}), |_| Ok(ok(info())))
            .is_err()
    );
    assert!(
        api.create_session(json!({"location":{"directory":"/elsewhere"}}), |_| Ok(ok(
            info()
        )))
        .is_err()
    );
    assert!(
        session
            .request("session.get", &[("sessionID", "ses_other")], vec![], None)
            .is_err()
    );
    let mut other = info();
    other["id"] = "ses_two".into();
    assert!(session.refresh(|_| Ok(ok(other.clone()))).is_err());
    assert_eq!(session.info(), &info());
    other["fork"] = json!({"sessionID":"ses_one","boundary":{"type":"before","messageID":"msg_b"}});
    assert!(
        session
            .fork(Some("msg_a"), |_| Ok(ok(other.clone())))
            .is_err()
    );
    let fork = session
        .fork(Some("msg_b"), |r| {
            assert_eq!(r.body.unwrap(), json!({"before":"msg_b"}));
            Ok(ok(other.clone()))
        })
        .unwrap();
    let transcript = fork
        .export(true, |r| {
            assert_eq!(r.query, [("sanitize".to_owned(), "true".to_owned())]);
            Ok(ok(json!({"info":other,"messages":[]})))
        })
        .unwrap();
    assert!(
        session
            .export(false, |_| Ok(ok(transcript.clone())))
            .is_err()
    );
    let imported = api
        .import_session(transcript, |r| {
            assert_eq!(r.body.unwrap()["info"]["id"], "ses_two");
            Ok(ok(info()))
        })
        .unwrap();
    imported
        .remove(|r| {
            assert_eq!(r.path, "/api/session/ses_one");
            assert_eq!(r.method, "DELETE");
            Ok(ack())
        })
        .unwrap();
}

#[test]
fn viewing_one_idle_event_leaves_a_later_turn_unread() {
    let mut state = info();
    state["time"] = json!({"busy":5});
    assert!(ReadMarker::unread(&state).unwrap().is_none());
    state["time"]["idle"] = 8.into();
    let marker = ReadMarker::unread(&state).unwrap().unwrap();
    assert!(!marker.confirmed(&state).unwrap());
    state["time"]["idle"] = 12.into();
    assert_eq!(
        marker.operation().unwrap(),
        ("session.view", json!({"sessionID":"ses_one","idle":8}))
    );
    state["time"]["viewed"] = 8.into();
    assert!(marker.confirmed(&state).unwrap());
    let next = ReadMarker::unread(&state).unwrap().unwrap();
    assert!(!next.confirmed(&state).unwrap());
    state["time"]["viewed"] = 12.into();
    assert!(next.confirmed(&state).unwrap());
    assert!(ReadMarker::unread(&state).unwrap().is_none());
    state["id"] = "ses_other".into();
    assert!(next.confirmed(&state).is_err());
    for value in [json!(null), json!(-1), json!(1.5), json!(1_u64 << 53)] {
        state["time"]["viewed"] = value;
        assert!(ReadMarker::unread(&state).is_err());
    }
}

#[test]
fn a_move_requires_the_approved_source_and_confirms_both_target_fields() {
    let source = info();
    let target = json!({"project":{"id":"q"},"directory":"/next"});
    assert!(Relocation::prepare(&source, &target, Delivery::Queue, |_, _| false).is_err());
    let plan = Relocation::prepare(&source, &target, Delivery::Queue, |from, to| {
        from == &source && to == &target
    })
    .unwrap();
    assert_eq!(
        plan.operation(&source).unwrap(),
        (
            "session.move",
            json!({"sessionID":"ses_one","directory":"/next","delivery":"queue"})
        )
    );
    assert!(!plan.confirmed(&source).unwrap());
    let mut fresh = info();
    fresh["location"]["directory"] = "/next".into();
    assert!(plan.confirmed(&fresh).is_err());
    fresh["projectID"] = "q".into();
    assert!(plan.confirmed(&fresh).unwrap());
    assert!(plan.operation(&fresh).is_err());
    fresh["id"] = "ses_other".into();
    assert!(plan.confirmed(&fresh).is_err());
    for path in ["/work", " /other", "/other\0", ""] {
        let invalid = json!({"project":{"id":"p"},"directory":path});
        assert!(
            Relocation::prepare(&source, &invalid, Delivery::Steer, |_, _| panic!(
                "invalid destination"
            ))
            .is_err()
        );
    }
}

#[test]
fn scoped_actions_keep_host_values_wait_and_interruption_distinct() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = open(&api);
    let mut variables = std::collections::BTreeMap::new();
    variables.insert("DEMO".to_owned(), "local".to_owned());
    for (action, verb, path, expected) in [
        (
            Action::Move("/elsewhere", Delivery::Queue),
            "POST",
            "/move",
            json!({"directory":"/elsewhere","delivery":"queue"}),
        ),
        (
            Action::ReplaceEnvironment(&variables),
            "PUT",
            "/environment",
            json!({"variables":{"DEMO":"local"}}),
        ),
        (
            Action::Update(json!({"archived":false})),
            "PATCH",
            "",
            json!({"archived":false}),
        ),
        (
            Action::SwitchModel(json!({"id":"m","providerID":"p"})),
            "POST",
            "/model",
            json!({"model":{"id":"m","providerID":"p"}}),
        ),
    ] {
        session
            .apply(action, |r| {
                assert_eq!(r.method, verb);
                assert_eq!(r.path, format!("/api/session/ses_one{path}"));
                assert_eq!(r.body.unwrap(), expected);
                Ok(ack())
            })
            .unwrap();
    }
    assert!(
        !session
            .interrupt(false, |r| {
                assert_eq!(r.query, [("resume".to_owned(), "false".to_owned())]);
                Ok(Response {
                    status: 200,
                    body: Some(json!({"interrupted":false})),
                })
            })
            .unwrap()
    );
    assert!(session.apply(Action::Wait, |_| Ok(ok(json!({})))).is_err());
    assert!(
        session
            .apply(Action::Command(json!({})), |_| panic!())
            .is_err()
    );
}

fn event(seq: u64, kind: &str, mut data: Value) -> Value {
    data["sessionID"] = "ses_one".into();
    json!({"id":format!("evt_{seq}"),"created":0,"type":format!("session.{kind}"),"data":data,
        "durable":{"aggregateID":"ses_one","seq":seq,"version":1}})
}

fn queued() -> Value {
    event(
        1,
        "inbox.enqueued",
        json!({"inboxID":"msg_x","item":{"type":"user","delivery":"queue","payload":{"text":"private"}}}),
    )
}

#[test]
fn manual_compaction_requires_delivery_and_a_matching_message_after_restart() {
    use canonic_agent_kit::opencode::api::session::Compaction;
    let (_, _, mut j) = Input::Compaction
        .admit("ses_one", json!({"id":"msg_x"}), |_| true)
        .unwrap();
    let mut item = queued();
    item["data"]["item"]["type"] = json!("compaction");
    item["data"]["item"]["payload"] = json!({});
    j.accept(&item, |_, _| true).unwrap();
    assert!(j.compaction_operation().is_err());
    j.accept(
        &event(2, "inbox.delivered", json!({"inboxID":"msg_x"})),
        |_, _| true,
    )
    .unwrap();
    let j: Journal = serde_json::from_value(serde_json::to_value(j).unwrap()).unwrap();
    assert_eq!(
        j.compaction_operation().unwrap(),
        (
            "session.message.get",
            json!({"sessionID":"ses_one","messageID":"msg_x"})
        )
    );
    let mut message =
        json!({"id":"msg_x","type":"compaction","status":"running","reason":"manual","summary":""});
    assert!(matches!(j.compaction(&message), Ok(Compaction::Running)));
    message["status"] = json!("completed");
    assert!(j.compaction(&message).is_err());
    message["native"] = json!({"messages":[]});
    assert!(matches!(
        j.compaction(&message),
        Ok(Compaction::Completed {
            native: Some(_),
            ..
        })
    ));
    let mut failed = json!({"id":"msg_x","type":"compaction","reason":"manual","status":"failed","error":{"type":"compaction.failed"}});
    assert!(matches!(j.compaction(&failed), Ok(Compaction::Failed(_))));
    failed["reason"] = json!("auto");
    assert!(j.compaction(&failed).is_err());
    message["id"] = json!("msg_other");
    assert!(j.compaction(&message).is_err());
}

fn checkpoint_header(
    route: canonic_agent_kit::opencode::api::session::CheckpointRoute<'_>,
    message: &Value,
) -> Value {
    let mut header = message.clone();
    header
        .as_object_mut()
        .expect("checkpoint header")
        .remove("native");
    assert!(route.candidate(route, &header));
    let mut foreign = header.clone();
    foreign["credentialID"] = json!("two");
    let found = [foreign, header.clone()]
        .into_iter()
        .position(|h| route.candidate(route, &h));
    assert_eq!(found, Some(1));
    header
}

#[test]
fn native_windows_require_the_original_account_model_and_current_approval() {
    use canonic_agent_kit::opencode::{
        api::session::{CheckpointRoute, NativeWindow},
        compaction::Binding,
    };
    let model = Binding {
        provider: "alias".into(),
        model: "m".into(),
        scope: "account".into(),
    };
    let route = CheckpointRoute {
        binding: &model,
        credential: Some("one"),
        canonical: "wire",
        api: "responses",
    };
    let checkpoint = json!({"type":"compaction","provider":"wire","encrypted":"private"});
    let message = json!({"id":"msg_cp","type":"compaction","status":"completed","reason":"auto","summary":"",
    "model":{"providerID":"alias","id":"m"},"credentialID":"one","native":{"messages":[
        {"role":"user","providerMetadata":{"id":"old"},"content":[
            {"type":"media","media":{"providerMetadata":{"field":"kept"}}}]},
        {"role":"assistant","content":[checkpoint],"native":{"id":"new"},"providerMetadata":{"id":"discard"}}
    ]}});
    let window = NativeWindow::recover(route, &message, None).unwrap();
    let header = checkpoint_header(route, &message);
    assert!(window.replay(route, |_| false).is_err());
    let account = Binding {
        scope: "other".into(),
        ..model.clone()
    };
    let switched = Binding {
        model: "new".into(),
        ..model.clone()
    };
    for changed in [
        CheckpointRoute {
            binding: &account,
            ..route
        },
        CheckpointRoute {
            binding: &switched,
            ..route
        },
        CheckpointRoute {
            api: "messages",
            ..route
        },
        CheckpointRoute {
            canonical: "another",
            ..route
        },
        CheckpointRoute {
            credential: None,
            ..route
        },
        CheckpointRoute {
            credential: Some("two"),
            ..route
        },
    ] {
        assert!(window.replay(changed, |_| panic!()).is_err());
        assert!(!changed.candidate(route, &header));
    }
    let parts = window.replay(route, |_| true).unwrap();
    assert_eq!(parts[0]["native"]["id"], "old");
    assert_eq!(parts[0]["content"][0]["media"]["native"]["field"], "kept");
    assert_eq!(parts[1]["native"]["id"], "new");
    assert!(parts[1].get("providerMetadata").is_none());
    assert_eq!(
        message["native"]["messages"][1]["providerMetadata"]["id"],
        "discard"
    );
    let mut modified = message.clone();
    for invalid in [
        json!({"type":"compaction","provider":"foreign","encrypted":"private"}),
        json!({"type":"compaction","provider":"wire","text":null}),
        json!({"type":"compaction","provider":"wire","id":false,"encrypted":"private"}),
        json!({"type":"compaction","provider":"wire","encrypted":"private","text":"both"}),
        json!({"type":"text","text":"no checkpoint"}),
    ] {
        modified["native"]["messages"][1]["content"][0] = invalid;
        assert!(NativeWindow::recover(route, &modified, None).is_err());
    }
    for (field, invalid) in [
        ("reason", json!("manual")),
        ("credentialID", json!("two")),
        ("credentialID", Value::Null),
        ("model", json!({"id":"m","providerID":"other"})),
    ] {
        let mut modified = message.clone();
        modified[field] = invalid;
        assert!(NativeWindow::recover(route, &modified, None).is_err());
    }
}

#[test]
fn automatic_checkpoint_is_distinct_from_a_manual_delivery() {
    use canonic_agent_kit::opencode::api::session::Compaction;
    let mut message =
        json!({"id":"msg_auto","reason":"auto","type":"compaction","status":"running"});
    assert!(matches!(
        Compaction::automatic(&message),
        Ok(Compaction::Running)
    ));
    message["status"] = "failed".into();
    message["error"] = json!({"type":"compaction.interrupted"});
    assert!(
        matches!(Compaction::automatic(&message),Ok(Compaction::Failed(e)) if e["type"]=="compaction.interrupted")
    );
    message.as_object_mut().unwrap().remove("error");
    message["status"] = "completed".into();
    assert!(Compaction::automatic(&message).is_err());
    message["summary"] = "result".into();
    assert!(matches!(
        Compaction::automatic(&message),
        Ok(Compaction::Completed {
            summary: "result",
            native: None
        })
    ));
    for (field, invalid) in [("id", "msg/other"), ("reason", "manual"), ("type", "user")] {
        let mut other = message.clone();
        other[field] = invalid.into();
        assert!(Compaction::automatic(&other).is_err());
    }
}

#[test]
fn sdk_session_actions_bind_keys_and_leave_the_prompt_and_environment_alone() {
    let op = Action::Command(json!({"name":"inspect","text":"  exact\n"}));
    let (name, input) = op.operation("ses_one").unwrap();
    assert_eq!(name, "session.command");
    assert_eq!(
        input,
        json!({"sessionID":"ses_one","name":"inspect","text":"  exact\n"})
    );
    let variables = std::collections::BTreeMap::from([("A".into(), "test".into())]);
    assert_eq!(
        Action::ReplaceEnvironment(&variables)
            .operation("ses_one")
            .unwrap(),
        (
            "session.environment",
            json!({"sessionID":"ses_one","variables":{"A":"test"}})
        )
    );
    assert_eq!(
        Action::ActivateSkill("notes", false)
            .operation("ses_one")
            .unwrap(),
        (
            "experimental.session.skill",
            json!({"sessionID":"ses_one","id":"notes","resume":false})
        )
    );
    assert_eq!(
        Action::PutInstruction("line", json!("exact"))
            .operation("ses_one")
            .unwrap(),
        (
            "experimental.session.instructions.entry.put",
            json!({"sessionID":"ses_one","key":"line","value":"exact"})
        )
    );
    assert!(
        Action::RemoveInstruction("a/b")
            .operation("ses_one")
            .is_err()
    );
    assert!(
        Action::Shell(json!({"sessionID":"ses_two"}))
            .operation("ses_one")
            .is_err()
    );
    assert!(Action::Wait.operation("ses_one/extra").is_err());
    assert!(Action::Update(Value::Null).operation("ses_one").is_err());
}

fn lost_reply(session: &Session<'_>) -> Journal {
    let body = json!({"id":"msg_x","text":"private","resume":false,"delivery":"queue","files":[{"uri":"file:///work/input"}]});
    let make = || {
        session
            .submission(Input::User, body.clone())
            .expect("deferred user message")
    };
    let mut saved = Value::Null;
    let result = make().submit(
        |journal| {
            saved = json!(journal);
            true
        },
        |r| {
            assert_eq!(r.body.expect("user body"), body);
            Err(Error::Transport)
        },
    );
    assert!(matches!(result, Err(Error::Transport)));
    assert!(!saved.to_string().contains("private"));
    assert!(make().submit(|_| false, |_| panic!("no replay")).is_err());
    serde_json::from_value(saved).expect("stored journal")
}

#[test]
fn sdk_admission_and_edits_require_a_claim_and_durable_pending_evidence() {
    let user = Input::User;
    let body = json!({"id":"msg_x","text":"private","delivery":"queue","resume":false});
    let mut conflict = body.clone();
    conflict["sessionID"] = "ses_other".into();
    assert!(user.admit("ses_one", conflict, |_| panic!()).is_err());
    assert!(user.admit("other", body.clone(), |_| panic!()).is_err());
    assert!(user.admit("ses_one", body.clone(), |_| false).is_err());
    let mut saved = Value::Null;
    let (method, input, mut journal) = user
        .admit("ses_one", body.clone(), |state| {
            saved = json!(state);
            true
        })
        .unwrap();
    assert_eq!(method, "session.prompt");
    let mut expected = body;
    expected["sessionID"] = "ses_one".into();
    assert_eq!(input, expected);
    assert!(!saved.to_string().contains("private"));
    let mut receipt =
        json!({"sessionID":"ses_other","type":"user","id":"msg_x","payload":{},"delivery":"queue"});
    assert!(journal.check_receipt(&receipt).is_err());
    receipt["sessionID"] = "ses_one".into();
    journal.check_receipt(&receipt).unwrap();
    assert!(journal.inbox_operation(None).is_err());
    assert_eq!(
        journal.log_operation(false).unwrap(),
        (
            "experimental.session.log",
            json!({"sessionID":"ses_one","follow":false})
        )
    );
    journal.accept(&queued(), |_, _| true).unwrap();
    assert_eq!(
        journal.inbox_operation(Some(Delivery::Steer)).unwrap(),
        (
            "session.inbox.update",
            json!({"sessionID":"ses_one","inboxID":"msg_x","delivery":"steer"})
        )
    );
    assert_eq!(
        journal.inbox_operation(None).unwrap(),
        (
            "session.inbox.cancel",
            json!({"sessionID":"ses_one","inboxID":"msg_x"})
        )
    );
    let recovered: Journal = serde_json::from_value(json!(journal)).unwrap();
    assert_eq!(
        recovered.log_operation(true).unwrap().1,
        json!({"sessionID":"ses_one","follow":true,"after":1})
    );
}

#[test]
fn lost_submission_reconciles_only_after_delivery_and_a_matching_execution() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = open(&api);
    let mut journal = lost_reply(&session);
    assert_eq!(journal.progress(), Progress::Unconfirmed);
    assert!(journal.accept(&queued(), |_, _| false).is_err());
    assert_eq!(journal.after(), None);
    let mut wrong = queued();
    wrong["durable"]["aggregateID"] = "ses_two".into();
    assert!(journal.accept(&wrong, |_, _| panic!()).is_err());
    journal
        .accept(&queued(), |old, new| {
            old.after().is_none() && new.after() == Some(1)
        })
        .unwrap();
    assert_eq!(journal.progress(), Progress::Pending(Delivery::Queue));
    assert!(journal.accept(&queued(), |_, _| panic!()).is_err());
    let delivered = event(4, "inbox.delivered", json!({"inboxID":"msg_x"}));
    assert!(journal.accept(&delivered, |_, _| panic!()).is_err());
    let request = journal.read(&session, true).unwrap();
    assert_eq!(
        request.query,
        [
            ("follow".to_owned(), "true".to_owned()),
            ("after".to_owned(), "1".to_owned())
        ]
    );
    journal
        .accept(&event(2, "execution.succeeded", json!({})), |_, _| true)
        .unwrap();
    journal
        .accept(
            &event(
                3,
                "inbox.delivery.changed",
                json!({"inboxID":"msg_x","delivery":"steer"}),
            ),
            |_, _| true,
        )
        .unwrap();
    assert_eq!(journal.progress(), Progress::Pending(Delivery::Steer));
    journal.accept(&delivered, |_, _| true).unwrap();
    assert_eq!(journal.progress(), Progress::Delivered);
    journal
        .accept(
            &event(5, "execution.interrupted", json!({"reason":"shutdown"})),
            |_, _| true,
        )
        .unwrap();
    journal
        .accept(&event(6, "execution.succeeded", json!({})), |_, _| true)
        .unwrap();
    assert_eq!(journal.progress(), Progress::Finished(Outcome::Interrupted));
    assert!(
        journal
            .accept(
                &json!({"type":"log.synced","aggregateID":"ses_one","seq":6}),
                |_, _| panic!()
            )
            .unwrap()
    );
}

#[test]
fn pending_items_and_receipts_check_identity_before_becoming_actionable() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = open(&api);
    assert!(
        session
            .submission(Input::User, json!({"text":"no stable ID"}))
            .is_err()
    );
    let mut item = json!({"id":"msg_x","sessionID":"ses_one","type":"synthetic","payload":{"text":"test"},"delivery":"queue"});
    let make = || {
        session
            .submission(Input::Synthetic, json!({"id":"msg_x","text":"test"}))
            .unwrap()
    };
    assert_eq!(make().request().path, "/api/session/ses_one/synthetic");
    let (_, receipt) = make().submit(|_| true, |_| Ok(ok(item.clone()))).unwrap();
    assert_eq!(receipt, item);
    assert!(session.inbox(|_| Ok(ok(json!([item, item])))).is_err());
    let list = session.inbox(|_| Ok(ok(json!([item])))).unwrap();
    assert_eq!(list[0], item);
    for delivery in [Some(Delivery::Steer), None] {
        session
            .edit_inbox("msg_x", delivery, |r| {
                assert_eq!(r.path, "/api/session/ses_one/inbox/msg_x");
                assert_eq!(r.body, delivery.map(|_| json!({"delivery":"steer"})));
                Ok(ack())
            })
            .unwrap();
    }
    for (field, bad) in [
        ("type", "user"),
        ("id", "msg_y"),
        ("sessionID", "ses_two"),
        ("delivery", "now"),
    ] {
        let previous = item[field].take();
        item[field] = bad.into();
        assert!(make().submit(|_| true, |_| Ok(ok(item.clone()))).is_err());
        item[field] = previous;
    }
}

#[test]
fn form_and_permission_creation_preserve_session_scope_and_effects() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = open(&api);
    let form = json!({"id":"frm_a","title":"choose","fields":[{"key":"region","type":"string"}]});
    let item = Requests::Forms
        .create(&session, form.clone(), |r| {
            assert_eq!(r.body.unwrap(), form);
            let mut entry = form.clone();
            entry["sessionID"] = "ses_one".into();
            Ok(ok(entry))
        })
        .unwrap();
    let pending = Requests::Forms
        .list(&session, |_| Ok(ok(json!([item]))))
        .unwrap();
    assert_eq!(pending[0], item);
    let request = json!({"id":"per_x","action":"read","resources":["first"]});
    let ask = Requests::Permissions
        .create(&session, request.clone(), |_| {
            Ok(ok(json!({"id":"per_x","effect":"ask"})))
        })
        .unwrap();
    assert_eq!(ask["effect"], "ask");
    assert!(
        Requests::Permissions
            .create(&session, request.clone(), |_| Ok(ok(
                json!({"id":"per_y","effect":"allow"})
            )))
            .is_err()
    );
    let mut entry = request;
    entry["sessionID"] = "ses_other".into();
    assert!(
        Requests::Permissions
            .list(&session, |_| Ok(ok(json!([entry]))))
            .is_err()
    );
    entry["sessionID"] = "ses_one".into();
    assert!(
        Requests::Permissions
            .list(&session, |_| Ok(ok(json!([entry, entry]))))
            .is_err()
    );
}

#[test]
fn sdk_review_requires_the_original_session_and_all_reviewed_fields() {
    let review = Review::Permission("per_a");
    let record = json!({"sessionID":"ses_one","id":"per_a","action":"read","resources":["doc"],"save":["doc"]});
    assert!(review.snapshot("ses_two", record.clone()).is_err());
    assert!(Review::Permission("per_a/b").operation("ses_one").is_err());
    let (name, input) = review.operation("ses_one").unwrap();
    assert_eq!(name, "session.permission.get");
    assert_eq!(input, json!({"sessionID":"ses_one","requestID":"per_a"}));
    let inspect = || review.snapshot("ses_one", record.clone()).unwrap();
    let mut changed = record.clone();
    changed["save"] = json!(["*"]);
    assert!(inspect().reply(&changed, Decision::Always).is_err());
    assert!(inspect().reply(&record, Decision::Cancel(None)).is_err());
    let (name, input) = inspect()
        .reply(&record, Decision::Reject(Some("revise")))
        .unwrap();
    assert_eq!(name, "session.permission.reply");
    assert_eq!(
        input,
        json!({"sessionID":"ses_one","requestID":"per_a","decision":"reject","message":"revise"})
    );
    let form = json!({"sessionID":"ses_one","id":"frm_a","title":"Choose","fields":[{"key":"color"}],"state":{"status":"pending"}});
    let pending = Review::Form("frm_a")
        .snapshot("ses_one", form.clone())
        .unwrap();
    let (name, input) = pending
        .reply(&form, Decision::Cancel(Some("later")))
        .unwrap();
    assert_eq!(name, "session.form.cancel");
    assert_eq!(
        input,
        json!({"sessionID":"ses_one","formID":"frm_a","message":"later"})
    );
}

#[test]
fn permission_and_form_answers_require_the_same_pending_content() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let session = open(&api);
    let permission =
        || ok(json!({"sessionID":"ses_one","id":"per_a","action":"read","resources":["first"]}));
    let pending = || {
        session
            .pending(Review::Permission("per_a"), |_| Ok(permission()))
            .unwrap()
    };
    assert!(
        pending()
            .reply(Decision::Answer(&json!({})), |_| panic!())
            .is_err()
    );
    assert!(pending().reply(Decision::Always,|r|{
        assert_eq!(r.method,"GET");
        Ok(ok(json!({"sessionID":"ses_one","id":"per_a","action":"read","resources":["other"]})))
    }).is_err());
    pending()
        .reply(Decision::Reject(Some("denied")), |r| {
            if r.method == "GET" {
                return Ok(permission());
            }
            assert_eq!(r.path, "/api/session/ses_one/permission/per_a/reply");
            assert_eq!(
                r.body.unwrap(),
                json!({"decision":"reject","message":"denied"})
            );
            Ok(ack())
        })
        .unwrap();
    let form = |state: &str| {
        ok(
            json!({"sessionID":"ses_one","id":"frm_x","title":"choose","fields":[{"key":"a"}],"state":{"status":state}}),
        )
    };
    let review = Review::Form("frm_x");
    assert!(session.pending(review, |_| Ok(form("answered"))).is_err());
    let pending = session.pending(review, |_| Ok(form("pending"))).unwrap();
    assert_eq!(pending.detail()["title"], "choose");
    pending
        .reply(Decision::Answer(&json!({"a":true})), |r| {
            if r.method == "GET" {
                return Ok(form("pending"));
            }
            assert_eq!(r.path, "/api/session/ses_one/form/frm_x/reply");
            assert_eq!(r.body.unwrap(), json!({"answer":{"a":true}}));
            Ok(ack())
        })
        .unwrap();
}

#[test]
fn sdk_revert_refuses_changed_files_and_another_session_at_the_same_message() {
    use canonic_agent_kit::opencode::api::session::RevertSnapshot;
    let (name, args) = RevertSnapshot::stage("ses_one", "msg_one", false).unwrap();
    assert_eq!(name, "session.revert.stage");
    assert_eq!(
        args,
        json!({"sessionID":"ses_one","messageID":"msg_one","files":false})
    );
    assert!(RevertSnapshot::stage("ses_one", "msg_x/y", true).is_err());
    assert!(RevertSnapshot::stage("other", "msg_x", false).is_err());
    assert!(RevertSnapshot::from_info(&info()).unwrap().is_none());
    let mut current = info();
    current["revert"] =
        json!({"messageID":"msg_one","snapshot":"before","files":[{"file":"notes"}]});
    let reviewed = || RevertSnapshot::from_info(&current).unwrap().unwrap();
    let mut stale = current.clone();
    stale["revert"]["files"] = json!([{"patch":"no name"}]);
    assert!(RevertSnapshot::from_info(&stale).is_err());
    stale["revert"]["files"][0]["file"] = "different".into();
    assert!(reviewed().settle(Settlement::Commit, &stale).is_err());
    let mut other = current.clone();
    other["id"] = "ses_two".into();
    assert!(reviewed().settle(Settlement::Clear, &other).is_err());
    assert!(reviewed().settle(Settlement::Commit, &info()).is_err());
    assert_eq!(
        reviewed().settle(Settlement::Commit, &current).unwrap(),
        ("session.revert.commit", json!({"sessionID":"ses_one"}))
    );
}

#[test]
fn revert_is_settled_only_at_the_reviewed_boundary() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let mut session = open(&api);
    let staged = session
        .stage("msg_x", false, |r| {
            assert_eq!(r.body.unwrap(), json!({"messageID":"msg_x","files":false}));
            Ok(ok(json!({"messageID":"msg_x"})))
        })
        .unwrap();
    let current = |id: &str| {
        let mut now = info();
        now["revert"] = json!({"messageID":id});
        ok(now)
    };
    assert!(
        staged
            .settle(Settlement::Commit, |r| {
                assert_eq!(r.method, "GET");
                Ok(current("msg_y"))
            })
            .is_err()
    );
    session.refresh(|_| Ok(current("msg_y"))).unwrap();
    let recovered = session.staged().unwrap().unwrap();
    assert_eq!(recovered.detail()["messageID"], "msg_y");
    recovered
        .settle(Settlement::Clear, |r| {
            if r.method == "GET" {
                return Ok(current("msg_y"));
            }
            assert_eq!(r.method, "DELETE");
            assert_eq!(r.path, "/api/session/ses_one/revert");
            Ok(ack())
        })
        .unwrap();
}

#[cfg(feature = "sessions")]
#[test]
fn partial_log_frames_never_advance_a_durable_checkpoint() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let mut journal = lost_reply(&open(&api));
    let mut stream = journal.stream();
    let wire = format!("data: {}\r\n\r\ndata: {{", queued());
    for chunk in wire.as_bytes().chunks(3) {
        stream
            .feed(chunk, |event, _, next| {
                event["type"] == "session.inbox.enqueued" && next.after() == Some(1)
            })
            .unwrap();
    }
    assert!(stream.finish().is_err());
    assert_eq!(journal.after(), Some(1));
    let mut stream = journal.stream();
    let cancelled = event(2, "inbox.cancelled", json!({"inboxID":"msg_x"}));
    let marker = json!({"type":"log.synced","seq":2,"aggregateID":"ses_one"});
    stream
        .feed(
            format!("data: {cancelled}\n\ndata: {marker}\n\n").as_bytes(),
            |_, _, _| true,
        )
        .unwrap();
    assert!(stream.synced());
    stream.finish().unwrap();
    assert_eq!(journal.progress(), Progress::Cancelled);
}
