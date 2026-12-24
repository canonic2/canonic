#![cfg(feature = "relay")]
use canonic_agent_kit::claude::context::{Boundary, Change, Query, Tracker, Window};
use serde_json::{Value, json};

fn message(tool: Option<&str>, usage: &Value) -> Value {
    json!({"type":"assistant","session_id":"bound","parent_tool_use_id":tool,
        "message":{"usage":usage,"content":[{"text":"private"}]}})
}

#[test]
fn a_background_child_keeps_its_own_latest_window_and_uses_the_final_message_iteration() {
    let mut root = Tracker::new("bound", None).unwrap();
    let mut child = Tracker::new("bound", Some("tool-a")).unwrap();
    let window = Window::estimate(Some(1_000_000), Some(200_000), 33_000);
    let first = message(None, &json!({"input_tokens":10,"output_tokens":3}));
    let parent = root.observe(&first, window, None).unwrap();
    assert_eq!(
        child.observe(&first, window, None).unwrap(),
        Change::Ignored
    );
    let usage = json!({
        "input_tokens":400_000,"output_tokens":700,
        "cache_creation":{"ephemeral_1h_input_tokens":100,"ephemeral_5m_input_tokens":1},
        "iterations":[
            {"type":"message","input_tokens":19},
            {"type":"message","input_tokens":1000,"cache_creation_input_tokens":101,
                "cache_read_input_tokens":160_000,"output_tokens":899},
            {"type":"advisor","input_tokens":300_000}
        ]
    });
    let frame = message(Some("tool-a"), &usage);
    assert_eq!(root.observe(&frame, window, None).unwrap(), Change::Ignored);
    let observed = child.observe(&frame, window, Some(400)).unwrap();
    let Change::Message(count) = observed else {
        panic!("child context");
    };
    assert_eq!(count.used, 162_000);
    assert_eq!(count.input, 161_101);
    assert_eq!(count.cached, 160_000);
    assert_eq!(count.window.limit, Some(200_000));
    assert_eq!(count.window.compact_at, Some(167_000));
    assert_eq!(count.cache_expires_ms, Some(3_600_400));
    assert_eq!(
        child.observe(&frame, window, Some(400)).unwrap(),
        Change::Ignored
    );
    let sibling = message(Some("tool-b"), &usage);
    assert_eq!(
        child.observe(&sibling, window, None).unwrap(),
        Change::Ignored
    );
    assert_eq!(child.latest(), Some(observed));
    assert_eq!(root.latest(), Some(parent));
}

#[test]
fn settings_and_provider_flags_resolve_each_models_own_window() {
    use canonic_agent_kit::claude::context::Compaction;
    let user = json!({"autoCompactWindow":500_000,"autoCompactEnabled":false});
    let project = json!({"autoCompactEnabled":true,"autoCompactWindow":400_000,
        "modelSettings":{"small":{"autoCompactWindow":150_000},"large":{"autoCompactWindow":"auto"}}});
    let layers = [&project, &user];
    let resolve = |model| Compaction::resolve(model, None, |_| None, &layers);
    assert_eq!(resolve("parent"), Compaction::Window(400_000));
    assert_eq!(
        resolve("small[1M]")
            .estimate(Some(200_000), 33_000)
            .compact_at,
        Some(117_000)
    );
    assert_eq!(resolve("large"), Compaction::Automatic);
    assert_eq!(
        Compaction::resolve("parent", None, |_| None, &[&user]),
        Compaction::Disabled
    );
    let disabled = |key: &str| (key == "DISABLE_AUTO_COMPACT").then_some(" On ");
    assert_eq!(
        Compaction::resolve("small", Some(300_000), disabled, &layers),
        Compaction::Disabled
    );
    for (raw, limit) in [
        ("240k", 240_000),
        (" 0.5M ", 500_000),
        ("1000000", 1_000_000),
        ("99k", 150_000),
        ("1.0000001m", 150_000),
        ("99999999999999999999M", 150_000),
    ] {
        let env = |key: &str| (key == "CLAUDE_CODE_AUTO_COMPACT_WINDOW").then_some(raw);
        assert_eq!(
            Compaction::resolve("small", None, env, &layers),
            Compaction::Window(limit)
        );
        assert_eq!(
            Compaction::resolve("small", Some(300_000), env, &layers),
            Compaction::Window(300_000)
        );
    }
}

#[test]
fn replayed_assistant_blocks_do_not_restore_pre_compaction_context() {
    let mut host = Tracker::new("bound", None).unwrap();
    let window = Window::default();
    let mut frame = message(None, &json!({"input_tokens":1000,"output_tokens":75}));
    frame["message"]["id"] = json!("before");
    host.observe(&frame, window, None).unwrap();
    let compact = json!({"type":"system","subtype":"compact_boundary","uuid":"boundary","session_id":"bound",
        "compact_metadata":{"trigger":"auto","pre_tokens":1075,"post_tokens":400}});
    let saved = host.observe(&compact, window, None).unwrap();
    assert_eq!(host.observe(&frame, window, None).unwrap(), Change::Ignored);
    assert_eq!(host.latest(), Some(saved));
    let mut after = message(None, &json!({"input_tokens":450,"output_tokens":10}));
    after["message"]["id"] = json!("after");
    assert!(matches!(host.observe(&after,window,None).unwrap(),Change::Message(r) if r.used==460));
    after["message"]["usage"]["output_tokens"] = json!(15);
    assert!(matches!(host.observe(&after,window,None).unwrap(),Change::Message(r) if r.used==465));
    assert_eq!(host.observe(&frame, window, None).unwrap(), Change::Ignored);
}

#[test]
fn compaction_between_turns_invalidates_old_usage_and_replays_cannot_erase_a_new_reading() {
    let mut host = Tracker::new("bound", None).unwrap();
    let window = Window::default();
    let before = message(None, &json!({"input_tokens":500_000,"output_tokens":3000}));
    host.observe(&before, window, None).unwrap();
    let result = json!({"type":"result","session_id":"bound","subtype":"success"});
    assert_eq!(
        host.observe(&result, window, None).unwrap(),
        Change::Ignored
    );
    let mut compact = json!({"type":"system","subtype":"compact_boundary","session_id":"bound",
        "uuid":"compact-1","compact_metadata":{"trigger":"manual","pre_tokens":503_000,"post_tokens":1040}});
    let expected = Change::Compacted(Boundary {
        automatic: false,
        before: 503_000,
        after: Some(1040),
    });
    assert_eq!(host.observe(&compact, window, None).unwrap(), expected);
    assert_eq!(host.latest(), Some(expected));
    let later = message(None, &json!({"input_tokens":1050}));
    let next = host.observe(&later, window, None).unwrap();
    assert_eq!(
        host.observe(&compact, window, None).unwrap(),
        Change::Ignored
    );
    compact["compact_metadata"]["post_tokens"] = Value::Null;
    assert!(host.observe(&compact, window, None).is_err());
    assert_eq!(host.latest(), Some(next));
    compact["uuid"] = json!("compact-2");
    assert!(matches!(
        host.observe(&compact, window, None).unwrap(),
        Change::Compacted(Boundary { after: None, .. })
    ));
}

#[test]
fn invalid_or_foreign_observations_cannot_change_the_current_reading() {
    let mut host = Tracker::new("bound", None).unwrap();
    let window = Window::estimate(Some(200_000), Some(1_000_000), 33_000);
    assert_eq!(window.limit, Some(200_000));
    assert_eq!(window.compact_at, None);
    assert_eq!(Window::estimate(None, Some(200_000), 33_000).limit, None);
    let mut frame = message(
        None,
        &json!({"input_tokens":1,
        "cache_creation":{"ephemeral_5m_input_tokens":1}}),
    );
    let valid = host.observe(&frame, window, Some(1)).unwrap();
    assert!(matches!(valid,Change::Message(count) if count.cache_expires_ms==Some(300_001)));
    frame["session_id"] = json!("other");
    assert!(host.observe(&frame, window, None).is_err());
    frame["session_id"] = json!("bound");
    frame["parent_tool_use_id"] = json!(false);
    assert!(host.observe(&frame, window, None).is_err());
    for count in [json!(-1), json!(u64::MAX), json!("9")] {
        let malformed = message(
            None,
            &json!({"input_tokens":count,"cache_read_input_tokens":2}),
        );
        assert!(host.observe(&malformed, window, None).is_err());
    }
    assert_eq!(host.latest(), Some(valid));
}

#[test]
fn control_estimates_are_bound_to_a_request_and_allow_usage_over_the_window() {
    let reply = json!({"type":"control_response","response":{"request_id":"correct","subtype":"success",
        "response":{"totalTokens":201_000,"rawMaxTokens":200_000,"maxTokens":180_000,
            "isAutoCompactEnabled":false,"autoCompactThreshold":167_000,
            "memoryFiles":[{"path":"private"}]}}});
    assert!(Query::new("other").unwrap().finish(&reply).is_err());
    let query = Query::new("correct").unwrap();
    assert_eq!(query.frame()["request"]["detail"], "summary");
    let reading = query.finish(&reply).unwrap();
    assert_eq!(reading.used, 201_000);
    assert_eq!(reading.window.limit, Some(200_000));
    assert_eq!(reading.window.compact_at, None);
    assert!(!format!("{reading:?}").contains("private"));
}

#[cfg(unix)]
#[test]
fn sdk_fork_size_is_checked_without_loading_a_large_transcript() {
    use canonic_agent_kit::claude::context::fits_sdk_fork;
    let file = tempfile::tempfile().unwrap();
    file.set_len((1 << 31) - 1).unwrap();
    assert!(fits_sdk_fork(&file).unwrap());
    file.set_len(1 << 31).unwrap();
    assert!(!fits_sdk_fork(&file).unwrap());
}
