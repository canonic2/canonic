#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::claude::{
    connection::Connection,
    instructions,
    sync::{Capture, Decision, Kind, Prompt, Record, Role},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn prompt(messages: &[Value]) -> Prompt<'_> {
    Prompt {
        messages,
        media_marker: None,
    }
}
fn text(role: &str, body: &str) -> Value {
    json!({"role":role,"content":[{"type":"text","text":body}]})
}

#[test]
fn a_shared_prefix_distinguishes_continue_replay_catch_up_and_fresh_history() {
    let mut messages = vec![text("user", "a"), text("user", "b")];
    let capture = Capture {
        user_id: Some("user"),
        ..Capture::default()
    };
    let saved = Record::capture("session", prompt(&messages), None, &capture).unwrap();
    let restored = Record::restore(&saved.snapshot()).unwrap();
    messages.swap(0, 1);
    assert_eq!(
        prompt(&messages).decide(Some(&restored)).unwrap().kind,
        Kind::Changed
    );
    messages.push(text("user", "c"));
    assert_eq!(
        prompt(&messages).decide(Some(&restored)).unwrap(),
        Decision {
            kind: Kind::Continue,
            start: 2
        }
    );
    messages[2] = text("assistant", "imported");
    messages.push(text("user", "continue"));
    let decision = prompt(&messages).decide(Some(&restored)).unwrap();
    assert_eq!(
        decision,
        Decision {
            kind: Kind::CatchUp,
            start: 2
        }
    );
    let request = prompt(&messages);
    let (history, tail) = request.split(decision.start).unwrap();
    assert_eq!(history, &messages[2..3]);
    assert_eq!(tail, &messages[3..]);
    messages[0] = text("user", "changed");
    assert_eq!(
        prompt(&messages).decide(Some(&restored)).unwrap().kind,
        Kind::Fresh
    );
    assert!(Record::capture("different", prompt(&messages), Some(&saved), &capture).is_err());
}

#[test]
fn checkpoints_preserve_native_boundaries_and_never_fork_inside_a_tool_call() {
    let call =
        json!({"type":"tool-call","toolName":"read","toolCallId":"a","input":{"one":1,"two":2}});
    let reply = [call.clone()];
    let mut messages = vec![text("user", "lookup")];
    let first = Record::capture(
        "src",
        prompt(&messages),
        None,
        &Capture {
            user_id: Some("u1"),
            reply: &reply,
            message_id: Some("a1"),
            ..Capture::default()
        },
    )
    .unwrap();
    messages.push(json!({"role":"assistant","content":[call]}));
    let edge = prompt(&messages).boundary(&first).unwrap().unwrap();
    assert_eq!(edge.message, "u1");
    assert_eq!(edge.role, Role::User);
    assert!(edge.remap("dst", &BTreeMap::new()).is_err());
    messages.push(json!({"role":"tool","content":[{"type":"tool-result","toolCallId":"a",
        "toolName":"read","output":{"type":"text","value":"done","providerOptions":{"extra":42}}}]}));
    let complete = Record::capture(
        "src",
        prompt(&messages),
        Some(&first),
        &Capture {
            tool_messages: BTreeMap::from([("a", "t1")]),
            ..Capture::default()
        },
    )
    .unwrap();
    messages[2]["content"][0]["output"]["providerOptions"] = json!({});
    messages.push(text("user", "next"));
    let edge = prompt(&messages).boundary(&complete).unwrap().unwrap();
    assert_eq!(edge.message, "t1");
    assert_eq!(edge.start, 3);
    let fork = edge
        .remap("dst", &BTreeMap::from([("t1".into(), "t2".into())]))
        .unwrap();
    assert_eq!(fork.record.session(), "dst");
    assert_eq!(fork.resume_at.as_deref(), Some("t2"));
    assert!(fork.record.history()[0].message.is_none());
    assert_eq!(fork.record.history()[2].message.as_deref(), Some("t2"));
    messages[1]["content"][0]["input"]["one"] = json!(3);
    assert_eq!(
        prompt(&messages).decide(Some(&complete)).unwrap().kind,
        Kind::Changed
    );
    assert_eq!(
        prompt(&messages)
            .boundary(&complete)
            .unwrap()
            .unwrap()
            .message,
        "u1"
    );
}

#[test]
fn interrupted_text_is_skipped_but_a_tool_request_must_be_accounted_for() {
    let mut messages = vec![text("user", "hello")];
    let saved = Record::capture(
        "session",
        prompt(&messages),
        None,
        &Capture {
            interrupted: true,
            user_id: Some("user"),
            ..Capture::default()
        },
    )
    .unwrap();
    messages[0]["content"] = json!([{"type":"text","text":"he"},{"type":"reasoning","text":"skip"},{"type":"text","text":"llo"}]);
    messages.push(text("assistant", "broken"));
    messages.push(text("user", "try again"));
    assert_eq!(
        prompt(&messages).decide(Some(&saved)).unwrap(),
        Decision {
            kind: Kind::Continue,
            start: 2
        }
    );
    messages[1]["content"] =
        json!([{"type":"tool-call","toolName":"search","toolCallId":"lookup","input":{}}]);
    assert_eq!(
        prompt(&messages).decide(Some(&saved)).unwrap(),
        Decision {
            kind: Kind::CatchUp,
            start: 1
        }
    );
    let mut corrupt = saved.snapshot();
    corrupt["history"][0]["hash"] = json!("wrong");
    assert!(Record::restore(&corrupt).is_err());
}

#[test]
fn instruction_extraction_keeps_app_blocks_in_order_and_adds_no_identity() {
    let source = [
        json!({"text":"skip first identity"}),
        json!({"text":"original","metadata":{"experimental":{"instructions":[
            {"key":"core/date","text":"clock"},{"key":"project","text":"yes"},
            {"key":"core/environment","text":"env"}]}}}),
        json!({"text":"fallback","metadata":{"experimental":{"instructions":[{"key":"malformed"}]}}}),
    ];
    let items = instructions::from_system(&source).unwrap();
    assert_eq!(items, ["yes", "fallback"]);
    assert_eq!(
        instructions::append(&items, " / ")["append"],
        "yes / fallback"
    );
    assert_eq!(instructions::append(&[], " ")["append"], "");
    assert_eq!(
        instructions::utility(&[
            json!({"role":"system","content":"utility"}),
            text("user", "other")
        ])
        .unwrap(),
        "utility"
    );
}

#[test]
fn environment_projection_requires_explicit_directories_and_rejects_ambiguous_headers() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("owner");
    let provider = json!({"settings":{"configDir":["~/.claude","a/../b"],"apiKey":"dummy",
        "headerTimeout":230,"chunkTimeout":150},"headers":{"x-tenant":"tenant"},"body":{"stream":true}});
    let mut conn = Connection::read(&provider, temp.path(), &home).unwrap();
    conn.select(0, &home, false).unwrap();
    assert!(!conn.environment.contains_key("CLAUDE_CONFIG_DIR"));
    conn.select(0, &home, true).unwrap();
    assert_eq!(
        std::path::Path::new(&conn.environment["CLAUDE_CONFIG_DIR"]),
        home.join(".claude")
    );
    conn.select(1, &home, false).unwrap();
    assert_eq!(
        std::path::Path::new(&conn.environment["CLAUDE_CONFIG_DIR"]),
        temp.path().join("b")
    );
    assert_eq!(
        conn.environment["ANTHROPIC_CUSTOM_HEADERS"],
        "x-tenant: tenant"
    );
    assert_eq!(conn.environment["API_TIMEOUT_MS"], "230");
    assert_eq!(conn.environment["CLAUDE_STREAM_IDLE_TIMEOUT_MS"], "150");
    #[cfg(feature = "sessions")]
    assert_eq!(conn.overrides().len(), conn.environment.len());
    for headers in [json!({"x":"a","X":"b"}), json!({"x":"one\ntwo"})] {
        assert!(Connection::read(&json!({"headers":headers}), temp.path(), &home).is_err());
    }
}
