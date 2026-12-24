#![cfg(feature = "opencode")]
//! Session-local tool definitions, coalescing and approval boundaries.
use canonic_agent_kit::opencode::models::updates::{Frame, Timeline};
use serde_json::json;
#[path = "opencode_tool_updates/cases.rs"]
mod cases;
use cases::tool;

#[test]
fn markers_follow_every_result_and_retries_and_short_views_keep_the_right_history() {
    let cases = cases::transcript();
    let expected = |index: usize| &cases[index]["expected"];
    let markers = |index| {
        expected(index)["messages"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .filter_map(|(i, item)| item.get("tools").map(|t| (i, t.clone())))
            .collect::<Vec<_>>()
    };
    assert_eq!(expected(0)["replayed"], false);
    assert_eq!(
        markers(1),
        vec![(4, json!({"add":[tool("write",1)],"remove":[]}))]
    );
    assert_eq!(
        markers(2),
        vec![(
            4,
            json!({"add":[tool("read",2),tool("write",1)],"remove":[]})
        )]
    );
    assert_eq!(markers(3)[1], (6, json!({"add":[],"remove":["read"]})));
    assert_eq!(markers(4), Vec::new());
    assert_eq!(expected(5), expected(3));
    assert_eq!(expected(6), expected(2));
    assert_eq!(markers(7), Vec::new());
    assert_eq!(expected(8)["replayed"], false);
    assert_eq!(expected(9)["replayed"], false);
}

#[test]
fn stale_approval_unordered_input_and_size_errors_are_atomic() {
    let mut timeline = Timeline::new("scope", "session", 512).unwrap();
    let user = json!({"role":"user","content":"private text"});
    let history = [(Some(2), user.clone())];
    let tools = [tool("first", 1)];
    let frame = Frame {
        model: "a/b",
        messages: &history,
        tools: &tools,
    };
    timeline.apply(&frame, |_| true).unwrap();
    let record = timeline.save().unwrap();
    assert!(
        !std::str::from_utf8(&record)
            .unwrap()
            .contains("private text")
    );
    assert!(Timeline::restore("different", "session", 512, &record).is_err());
    assert!(Timeline::restore("scope", "other", 512, &record).is_err());
    assert!(timeline.fork("session", 10).is_err());
    let removed = Frame {
        tools: &[],
        ..frame
    };
    assert!(timeline.apply(&removed, |p| p.tools.is_empty()).is_err());
    let duplicate = [tool("first", 1), tool("first", 2)];
    assert!(
        timeline
            .apply(
                &Frame {
                    tools: &duplicate,
                    ..frame
                },
                |_| true
            )
            .is_err()
    );
    let unordered = [(Some(2), user.clone()), (Some(1), user)];
    assert!(
        timeline
            .apply(
                &Frame {
                    messages: &unordered,
                    ..frame
                },
                |_| true
            )
            .is_err()
    );
    let large = [tool(&"x".repeat(600), 1)];
    assert!(
        timeline
            .apply(
                &Frame {
                    tools: &large,
                    ..frame
                },
                |_| true
            )
            .is_err()
    );
    assert_eq!(record, timeline.save().unwrap());
    let empty = timeline
        .apply(
            &Frame {
                messages: &[],
                tools: &[],
                ..frame
            },
            |_| true,
        )
        .unwrap();
    assert!(!empty.replayed);
    assert_eq!(record, timeline.save().unwrap());
    let mut early = timeline.fork("branch", 1).unwrap();
    assert!(!early.apply(&frame, |_| true).unwrap().replayed);
    timeline.rewind(2);
    assert!(!timeline.apply(&frame, |_| true).unwrap().replayed);
}

#[test]
fn missing_anchor_or_model_change_starts_fresh_and_restore_checks_each_change() {
    let mut timeline = Timeline::new("scope", "session", 2048).unwrap();
    let messages = [1, 2, 3].map(|i| (Some(i), json!({"role":"user","content":"example"})));
    let tools = [tool("one", 1), tool("two", 2)];
    let frame = Frame {
        model: "a/b",
        messages: &messages[..2],
        tools: &tools,
    };
    timeline.apply(&frame, |_| true).unwrap();
    timeline.clear_if_model_changed("a/b");
    let reversed = [tools[1].clone(), tools[0].clone()];
    let same = timeline
        .apply(
            &Frame {
                tools: &reversed,
                ..frame
            },
            |_| true,
        )
        .unwrap();
    assert!(same.replayed);
    assert_eq!(same.messages.len(), 2);
    let changed = timeline
        .apply(
            &Frame {
                tools: &tools[1..],
                ..frame
            },
            |_| true,
        )
        .unwrap();
    assert_eq!(changed.messages[2]["tools"]["remove"], json!(["one"]));
    let data = timeline.save().unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&data).unwrap();
    for names in [json!(["one", "one"]), json!(["absent"]), json!([])] {
        record["history"]["changes"][0]["remove"] = names;
        assert!(
            Timeline::restore(
                "scope",
                "session",
                2048,
                &serde_json::to_vec(&record).unwrap()
            )
            .is_err()
        );
    }
    let skip = [messages[0].clone(), messages[2].clone()];
    let fresh = timeline
        .apply(
            &Frame {
                messages: &skip,
                ..frame
            },
            |_| true,
        )
        .unwrap();
    assert!(!fresh.replayed);
    timeline.clear_if_model_changed("a/c");
    assert!(!timeline.apply(&frame, |_| true).unwrap().replayed);
}
