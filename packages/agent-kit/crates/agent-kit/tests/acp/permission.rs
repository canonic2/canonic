//! Antigravity choices use stable native IDs and explicit scopes.
use super::json;
use canonic_agent_kit::acp::antigravity::permission::{Purpose, Request};

#[test]
fn questions_preserve_exact_ids_and_never_select_a_permission_scope() {
    let mut params = json!({"sessionId":"s","toolCall":{"toolCallId":"interaction_3","rawInput":{}},
        "options":[{"kind":"allow_once","name":"Shared","optionId":"one"},
            {"kind":"allow_once","name":"Shared","optionId":"two"},
            {"kind":"allow_once","name":"Single","optionId":" keep "},
            {"kind":"allow_once","name":"one","optionId":"shadow"}]});
    assert!(Request::parse("another", &params).is_err());
    let request = Request::parse("s", &params).unwrap();
    assert_eq!(request.purpose(), Purpose::Question);
    assert_eq!(
        request.answer("Single").unwrap()["outcome"]["optionId"],
        " keep "
    );
    assert_eq!(request.answer("one").unwrap()["outcome"]["optionId"], "one");
    assert!(request.answer("Shared").is_err());
    assert!(request.decide("one", "allow_once").is_err());
    params["toolCall"]["rawInput"] = json!({"CommandLine":"echo acme"});
    assert!(Request::parse("s", &params).is_err());
    params["toolCall"]["rawInput"] = json!({});
    params["options"][0]["kind"] = json!("allow_always");
    assert!(Request::parse("s", &params).is_err());
    params["options"][0]["kind"] = json!("allow_once");
    params["options"][1]["optionId"] = json!("one");
    assert!(Request::parse("s", &params).is_err());
}

#[test]
fn permission_scope_and_warnings_survive_review_without_label_matching() {
    let params = json!({"sessionId":"s","toolCall":{"toolCallId":"call_2","kind":"execute"},
        "options":[{"kind":"allow_always","name":"Yes","optionId":"remember",
            "_meta":{"agy.security.warning":{"title":"Careful","message":"  May persist  "}}},
            {"kind":"allow_once","name":"Yes","optionId":"once"}]});
    let request = Request::parse("s", &params).unwrap();
    assert_eq!(request.purpose(), Purpose::Approval);
    assert_eq!(request.choices()[0].warning, Some("May persist"));
    assert!(request.answer("remember").is_err());
    assert!(request.decide("remember", "allow_once").is_err());
    assert!(request.decide("Yes", "allow_once").is_err());
    assert_eq!(
        request.decide("once", "allow_once").unwrap(),
        json!({"outcome":{"outcome":"selected","optionId":"once"}})
    );
}
