use super::*;
use canonic_agent_kit::opencode::api::session::side::{
    Action as Side, Index, Metadata, blocked, handoff_message, question, text_finished, title,
    window,
};

fn fork(id: &str) -> Value {
    let mut value = info();
    value["id"] = id.into();
    value["fork"] =
        json!({"sessionID":"ses_one","boundary":{"type":"through","messageID":"msg_last"}});
    value
}

#[test]
fn late_and_duplicate_lookups_cannot_reclassify_forks_or_restore_a_deletion() {
    let thread = fork("ses_child");
    let mut index = Index::new(std::num::NonZeroUsize::MIN);
    assert!(index.begin(&info()).unwrap().is_none());
    let pending = index.begin(&thread).unwrap().unwrap();
    assert_eq!(
        pending.operation().unwrap(),
        Side::Metadata.operation("ses_child").unwrap()
    );
    assert!(index.begin(&thread).unwrap().is_none());
    let event = json!({"type":"session.forked","metadata":{"sideThread":true},
        "data":{"sessionID":"ses_child","parentID":"ses_one"}});
    assert!(index.observe(&event).unwrap());
    assert!(!index.finish(pending, &Value::Null).unwrap());
    assert_eq!(index.parent("ses_child"), Some("ses_one"));
    assert!(!index.listed(&thread, None));
    assert!(index.listed(&thread, Some("ses_child")));
    let removed = |id: &str| json!({"type":"session.deleted","data":{"sessionID":id}});
    assert!(index.observe(&removed("ses_child")).unwrap());
    assert_eq!(index.parent("ses_child"), Some("ses_one"));
    assert!(index.observe(&removed("ses_next")).unwrap());
    assert_eq!(index.parent("ses_child"), None);
    let pending = index.begin(&thread).unwrap().unwrap();
    index.observe(&removed("ses_child")).unwrap();
    let fresh = index.begin(&thread).unwrap().unwrap();
    assert!(
        !index
            .finish(pending, &json!({"mainSessionID":"ses_one"}))
            .unwrap()
    );
    assert!(index.finish(fresh, &Value::Null).unwrap());
    assert!(index.listed(&thread, None));
    assert!(index.observe(&event).is_err());
}

#[test]
fn missing_route_and_missing_session_have_distinct_retry_rules() {
    let thread = fork("ses_child");
    let mut index = Index::new(std::num::NonZeroUsize::MIN);
    drop(index.begin(&thread).unwrap().unwrap());
    let missing = index.begin(&thread).unwrap().unwrap();
    assert!(
        index
            .response(
                missing,
                Response {
                    status: 404,
                    body: Some(json!({"_tag":"SessionNotFoundError"}))
                }
            )
            .is_err()
    );
    let wrong = index.begin(&thread).unwrap().unwrap();
    assert!(
        index
            .finish(wrong, &json!({"mainSessionID":"ses_other"}))
            .is_err()
    );
    let legacy = index.begin(&thread).unwrap().unwrap();
    assert!(
        index
            .response(
                legacy,
                Response {
                    status: 404,
                    body: None
                }
            )
            .unwrap()
    );
    assert!(index.begin(&thread).unwrap().is_none());
    assert!(index.listed(&thread, None));
    index.forget("ses_child");
    let known = Metadata::confirm(&thread, &json!({"mainSessionID":"ses_one"}))
        .unwrap()
        .unwrap();
    index.remember(&known).unwrap();
    assert!(!index.listed(&thread, None));
}

#[test]
fn visible_history_stops_paging_and_revert_keeps_the_original_offsets() {
    let rows = [
        json!({"type":"user","id":"msg_1","text":"private"}),
        json!({"type":"synthetic","id":"msg_2","metadata":{"notice":"side-thread"}}),
        json!({"type":"user","id":"msg_3"}),
        json!({"type":"assistant","id":"msg_5","sessionID":"ses_child"}),
    ];
    let visible = window("ses_child", &rows, Some("msg_4"), true).unwrap();
    assert_eq!(visible.messages, &rows[2..3]);
    assert_eq!(visible.offset, 2);
    assert!(!visible.older);
    assert!(window("ses_child", &rows[2..], None, true).unwrap().older);
    assert!(window("ses_other", &rows, None, true).is_err());
    let mut reply = rows[3].clone();
    let mut event = json!({"type":"session.step.streamed","data":{"sessionID":"ses_other","assistantMessageID":"msg_5"}});
    assert!(!text_finished(&reply, None) && !text_finished(&reply, Some(&event)));
    event["data"]["sessionID"] = "ses_child".into();
    assert!(text_finished(&reply, Some(&event)));
    reply["time"] = json!({"streamed":10});
    assert!(text_finished(&reply, None) && reply["time"]["completed"].is_null());
}

#[test]
fn handoff_suggestions_preserve_line_breaks_and_prioritize_permission_metadata() {
    let mut request = json!({"action":"handoff"});
    let raw = json!({"message":"raw"});
    let tool = json!({"message":"tool"});
    assert_eq!(handoff_message(&request, &Value::Null, &raw), Some("raw"));
    assert_eq!(handoff_message(&request, &tool, &raw), Some("tool"));
    request["metadata"] = json!({"message":"first\nsecond"});
    assert_eq!(
        handoff_message(&request, &tool, &raw),
        Some("first\nsecond")
    );
    request["action"] = "other".into();
    assert!(handoff_message(&request, &tool, &raw).is_none());
}

#[test]
fn both_shortcuts_leave_text_and_shell_policy_with_the_caller() {
    for command in ["/btw", "/side"] {
        let input = format!("{command}\tWhy?\n Next line ");
        let question = question(&input).unwrap();
        assert_eq!(title(question), "Why? Next line");
        let (method, body) = Side::Create(question).operation("ses_one").unwrap();
        assert_eq!(method, "experimental.session.side.create");
        assert_eq!(
            body,
            json!({"sessionID":"ses_one","question":"Why?\n Next line"})
        );
    }
    assert!(question("/sideways a").is_none() && question("/btw ").is_none());
    assert!(Side::Create("").operation("ses_one").is_err());
    assert_eq!(title(&"a".repeat(81)), format!("{}…", "a".repeat(79)));
    assert!(blocked("edit", &[]));
    assert!(blocked("subagent", &["explore", "general"]));
    assert!(!blocked("subagent", &["explore"]) && !blocked("shell", &["echo"]));
}

#[test]
fn server_forks_keep_their_order_and_check_identity_before_exposing_selection() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let main = open(&api);
    let child = main
        .create_side("What changed?", |r| {
            assert_eq!(r.path, "/api/experimental/session/ses_one/side");
            assert_eq!(r.method, "POST");
            assert_eq!(r.body, Some(json!({"question":"What changed?"})));
            Ok(ok(fork("ses_thread")))
        })
        .unwrap();
    let listing = main
        .side_threads(|r| {
            assert_eq!(r.method, "GET");
            assert_eq!(r.path, "/api/experimental/session/ses_one/side");
            assert!(r.body.is_none());
            Ok(ok(json!([fork("ses_new"), child.info()])))
        })
        .unwrap();
    assert_eq!(
        listing.iter().map(Session::id).collect::<Vec<_>>(),
        ["ses_new", "ses_thread"]
    );
    assert!(
        main.side_metadata(|_| Ok(ok(Value::Null)))
            .unwrap()
            .is_none()
    );
    let meta=child.side_metadata(|r|{
        assert_eq!(r.path,"/api/experimental/session/ses_thread/side/metadata");
        Ok(ok(json!({"mainSessionID":"ses_one","agent":"plan","model":{"providerID":"local","id":"example"}})))
    }).unwrap().unwrap();
    assert_eq!(meta.thread(), "ses_thread");
    assert_eq!(meta.main(), "ses_one");
    assert_eq!(meta.agent(), Some("plan"));
    assert_eq!(meta.model().unwrap()["id"], "example");

    let duplicate = json!([child.info(), child.info()]);
    assert!(main.side_threads(|_| Ok(ok(duplicate))).is_err());
    let mut other = fork("ses_else");
    other["fork"]["sessionID"] = "ses_wrong".into();
    assert!(main.create_side("test", |_| Ok(ok(other))).is_err());
    assert!(
        main.create_side("test", |_| Ok(ok(fork("ses_one"))))
            .is_err()
    );
    assert!(
        child
            .side_metadata(|_| Ok(ok(json!({"mainSessionID":"ses_other"}))))
            .is_err()
    );
}

#[test]
fn handoff_reviews_only_the_selected_threads_questions_and_claims_once() {
    let thread = fork("ses_side");
    let meta = Metadata::confirm(&thread, &json!({"mainSessionID":"ses_one"}))
        .unwrap()
        .unwrap();
    let rows = [
        json!({"type":"user","text":"inherited"}),
        json!({"type":"synthetic","metadata":{"notice":"side-thread"}}),
        json!({"type":"user","text":"one"}),
        json!({"type":"assistant","text":"response"}),
        json!({"type":"user","text":"two"}),
    ];
    assert_eq!(meta.questions("ses_side", &rows).unwrap(), ["one", "two"]);
    assert!(meta.questions("ses_one", &rows).is_err());
    assert!(meta.questions("ses_side", &rows[2..]).is_err());
    assert!(
        meta.handoff(
            "msg_1",
            "suggestion",
            "recap",
            |_, _| false,
            |_| panic!("denied")
        )
        .is_err()
    );
    let (method, body, _) = meta
        .handoff(
            "msg_1",
            "app-formatted text",
            "recap",
            |binding, proposed| {
                binding.main() == "ses_one" && proposed["text"] == "app-formatted text"
            },
            |_| true,
        )
        .unwrap();
    assert_eq!(method, "session.synthetic");
    assert_eq!(
        body,
        json!({"sessionID":"ses_one","id":"msg_1","text":"app-formatted text",
        "description":"recap","metadata":{"source":"btw","sideID":"ses_side"},"delivery":"queue"})
    );
    assert!(
        meta.handoff(
            "msg_1",
            "app-formatted text",
            "recap",
            |_, _| true,
            |_| false
        )
        .is_err()
    );
}
