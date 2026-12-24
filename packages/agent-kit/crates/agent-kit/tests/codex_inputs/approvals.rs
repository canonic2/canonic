use super::{
    InputKind, Launch, LaunchOptions, Provider, Turn, Value, approval, change, configured, drive,
    files, json, launch,
};
use canonic_agent_kit::codex::approvals::{Kind, Offer, Scope};

const MCP: &str = "mcpServer/elicitation/request";
const PERMISSIONS: &str = "item/permissions/requestApproval";

fn app() -> Value {
    json!({"threadId":"thread","turnId":"turn","serverName":"office","message":"Use the editor?",
    "mode":"form","_meta":{"app_name":"Editor","persist":["session","always"]},
    "requestedSchema":{"type":"object","required":["approval"],"properties":{"approval":{
        "type":"string","oneOf":[{"const":"allow_once","title":"This call"},
        {"const":"allow_for_this_session","title":"This session"},
        {"const":"always","title":"Remember editor access"}]
    }}}})
}

fn answer(turn: &mut Turn, value: &Value) -> Value {
    let pending = turn.pending_input().expect("pending");
    assert_eq!(pending.kind, InputKind::Approval);
    let key = pending.key.to_owned();
    let response = pending.request.answer(value).expect("valid answer");
    let frame = turn.settle(&key, &response).expect("current");
    assert!(turn.settle(&key, &response).is_none());
    frame
}

#[test]
fn app_approval_carries_the_selected_wire_option_and_persistence() {
    let offer = Offer::parse(MCP, &app()).unwrap();
    assert_eq!(offer.kind(), Kind::Mcp);
    assert_eq!(offer.application(), Some("Editor"));
    assert_eq!(
        offer.choices().collect::<Vec<_>>(),
        [
            (Scope::Once, Some("This call")),
            (Scope::Session, Some("This session")),
            (Scope::Always, Some("Remember editor access"))
        ]
    );
    assert_eq!(
        offer.grant(Scope::Once).unwrap(),
        &json!({"action":"accept","content":{"approval":"allow_once"}})
    );
    assert_eq!(
        offer.grant(Scope::Always).unwrap(),
        &json!({"action":"accept","content":{"approval":"always"},"_meta":{"persist":"always"}})
    );
    assert!(offer.grant(Scope::Turn).is_none());
    assert!(offer.persistable_tool().is_none());
    let (mut turn, _) = configured(files(), Some(&[Scope::Once, Scope::Session]));
    let frame = json!({"id":"review","method":MCP,"params":app()});
    drive(&mut turn, &frame);
    let pending = turn.pending_input().unwrap();
    let message = pending.message();
    assert!(
        message.contains("Editor")
            && message.contains("office")
            && message.contains("Use the editor?")
    );
    assert!(
        pending
            .request
            .answer(&json!({"action":"accept","content":{"scope":"always"}}))
            .is_err()
    );
    assert!(pending.request.answer(&json!({"action":"accept"})).is_err());
    let reply = answer(
        &mut turn,
        &json!({"action":"accept","content":{"scope":"session"},"_meta":{"persist":"always"}}),
    );
    assert_eq!(
        reply,
        json!({"id":"review","result":{"action":"accept","content":{"approval":"allow_for_this_session"},"_meta":{"persist":"session"}}})
    );
}

#[test]
fn labels_defaults_ambiguous_tokens_and_negation_are_never_grants() {
    let mut params = app();
    for token in [
        "denyForSession",
        "don't_allow_for_session",
        "do_not_allow_session",
        "neverAllowForSession",
        "block_for_session",
        "disallowed_for_session",
        "allow_session_later",
        "cancel_for_session",
    ] {
        params["requestedSchema"]["properties"]["approval"] = json!({"type":"string","enum":["once",token],"default":token,"enumNames":["Allow once","Allow for session"]});
        let offer = Offer::parse(MCP, &params).unwrap();
        assert!(offer.grant(Scope::Session).is_none());
        assert_eq!(
            offer.grant(Scope::Once).unwrap()["content"]["approval"],
            "once"
        );
    }
    params["requestedSchema"]["properties"]["approval"] =
        json!({"type":"string","enum":["allow_for_session","session"]});
    assert!(Offer::parse(MCP, &params).is_none());
    params = app();
    params["_meta"]["persist"] = json!(["session"]);
    assert!(
        Offer::parse(MCP, &params)
            .unwrap()
            .grant(Scope::Always)
            .is_none()
    );
    params["requestedSchema"]["properties"]["email"] = json!({"type":"string","format":"email"});
    params["requestedSchema"]["required"] = json!(["email"]);
    assert!(Offer::parse(MCP, &params).is_none());
    params["mode"] = json!("url");
    params["url"] = json!("https://example.com/consent");
    assert!(Offer::parse(MCP, &params).is_none());
}

#[test]
fn persistent_tool_settings_need_explicit_tool_metadata_and_no_fields() {
    let mut params = app();
    params["_meta"] = json!({"codex_approval_kind":"mcp_tool_call","tool_name":"inspect-files","persist":["always"]});
    assert!(
        Offer::parse(MCP, &params)
            .unwrap()
            .persistable_tool()
            .is_none()
    );
    params["requestedSchema"] = json!({"type":"object","properties":{}});
    let offer = Offer::parse(MCP, &params).unwrap();
    assert_eq!(offer.persistable_tool(), Some("inspect-files"));
    assert_eq!(
        offer.grant(Scope::Always).unwrap()["_meta"]["persist"],
        "always"
    );
    assert!(offer.grant(Scope::Session).is_none());
    params["_meta"]["tool_name"] = json!("a.b");
    assert!(
        Offer::parse(MCP, &params)
            .unwrap()
            .persistable_tool()
            .is_none()
    );
    params["_meta"] = json!({});
    assert!(Offer::parse(MCP, &params).is_none());
    params["requestedSchema"] =
        json!({"type":"object","properties":{"persist":{"type":"boolean","default":true}}});
    let offer = Offer::parse(MCP, &params).unwrap();
    assert_eq!(
        offer.grant(Scope::Once).unwrap()["content"]["persist"],
        false
    );
    assert_eq!(
        offer.grant(Scope::Always).unwrap()["content"]["persist"],
        true
    );
}

#[test]
fn turn_permissions_only_echo_the_reviewed_profile_and_refusal_is_empty() {
    let params = json!({"threadId":"thread","turnId":"turn","itemId":"path","reason":"Read guide",
        "permissions":{"network":null,"fileSystem":{"read":["/test/guide.md"],"write":null}}});
    let frame = json!({"id":8,"method":PERMISSIONS,"params":params});
    let (mut ordinary, _) = launch(files());
    assert!(drive(&mut ordinary, &frame)[0]["error"].is_object());
    for action in ["decline", "cancel", "accept"] {
        let (mut turn, _) = configured(files(), Some(&[Scope::Once, Scope::Turn]));
        drive(&mut turn, &frame);
        let input = turn.pending_input().unwrap();
        assert!(input.message().contains("/test/guide.md"));
        for scope in ["once", "session", "always"] {
            assert!(
                input
                    .request
                    .answer(&json!({"action":"accept","content":{"scope":scope}}))
                    .is_err()
            );
        }
        let result = answer(
            &mut turn,
            &json!({"action":action,"content":{"scope":"turn"}}),
        );
        let expected = if action == "accept" {
            json!({"fileSystem":params["permissions"]["fileSystem"]})
        } else {
            json!({})
        };
        assert_eq!(
            result,
            json!({"id":8,"result":{"permissions":expected,"scope":"turn"}})
        );
    }
    for permissions in [
        json!({}),
        json!({"network":true}),
        json!({"future":{"all":true}}),
    ] {
        assert!(Offer::parse(PERMISSIONS, &json!({"permissions":permissions})).is_none());
    }
}

#[test]
fn session_choices_require_an_available_decision_and_a_live_proposal() {
    let mut frame = json!({"id":11,"method":"item/commandExecution/requestApproval","params":{
        "threadId":"thread","turnId":"turn","itemId":"cmd","command":"pwd","cwd":"/test",
        "availableDecisions":["accept","decline"]}});
    let (mut turn, _) = configured(files(), Some(&[Scope::Session]));
    assert!(drive(&mut turn, &frame)[0]["error"].is_object());
    frame["id"] = json!(12);
    frame["params"]["availableDecisions"] = json!(["acceptForSession", "cancel"]);
    drive(&mut turn, &frame);
    let accept = json!({"action":"accept","content":{"scope":"session"}});
    assert_eq!(
        answer(&mut turn, &accept),
        json!({"id":12,"result":{"decision":"acceptForSession"}})
    );
    drive(&mut turn, &change("item/started"));
    drive(&mut turn, &approval());
    let pending = turn.pending_input().unwrap();
    assert!(pending.message().contains("+new"));
    let key = pending.key.to_owned();
    let response = pending.request.answer(&accept).unwrap();
    drive(&mut turn, &change("item/completed"));
    assert!(turn.settle(&key, &response).is_none());
    assert!(
        Launch::new(Provider::Claude, "review", LaunchOptions::default())
            .unwrap()
            .codex_approvals(&[Scope::Session])
            .is_err()
    );
}

#[test]
fn conflicting_scopes_cannot_be_answered_as_ordinary_mcp_fields() {
    let (mut turn, _) = configured(files(), Some(&[Scope::Session]));
    let mut params = app();
    params["_meta"]["persist"] = json!(["session"]);
    params["requestedSchema"]["properties"]["approval"] =
        json!({"type":"string","enum":["always"]});
    let frame = json!({"id":6,"method":MCP,"params":params});
    assert!(drive(&mut turn, &frame)[0]["error"].is_object());
    assert!(turn.pending_input().is_none());
}

#[test]
fn app_requests_stay_bound_and_general_mcp_questions_keep_their_schema() {
    let (mut turn, _) = configured(files(), Some(&[Scope::Session]));
    let mut frame = json!({"id":1,"method":MCP,"params":app()});
    frame["params"]["turnId"] = json!("other");
    assert!(drive(&mut turn, &frame)[0]["error"].is_object());
    frame["id"] = json!(2);
    frame["params"]["turnId"] = json!("turn");
    frame["params"]["requestedSchema"] =
        json!({"type":"object","properties":{"note":{"type":"string"}}});
    drive(&mut turn, &frame);
    let pending = turn.pending_input().unwrap();
    assert_eq!(pending.kind, InputKind::Question);
    let value = json!({"action":"accept","content":{"note":"ok"}});
    let response = pending.request.answer(&value).unwrap();
    let key = pending.key.to_owned();
    assert_eq!(turn.settle(&key, &response).unwrap()["result"], value);
}
