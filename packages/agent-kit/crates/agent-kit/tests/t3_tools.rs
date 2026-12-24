//! Live tool projection and legacy private cache replay.
#![cfg(feature = "relay")]
#[path = "t3_tools/messages.rs"]
mod messages;
use canonic_agent_kit::dispatch::t3::tools::DynamicTool;
use serde_json::{Value, json};

fn base() -> Value {
    json!({"id":"read","threadId":"thread","runId":"run","ordinal":2,"title":"Read draft"})
}

#[test]
fn a_tool_start_survives_disconnect_and_an_old_cache_accepts_a_later_result() {
    let native = json!({"type":"tool_use","id":"use","name":"Read","caller":{"type":"direct"}});
    let (live, key) = DynamicTool::claude_start(base(), &native).unwrap();
    assert_eq!(key, "use");
    assert_eq!(live.item()["input"], json!({}));
    assert_eq!(live.item()["status"], "running");
    assert!(native.get("input").is_none());
    let mut legacy = serde_json::to_value(&live).unwrap();
    legacy.as_object_mut().unwrap().remove("input");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turns.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&json!([
            {"turnItem":legacy},{"text":"after"}
        ]))
        .unwrap(),
    )
    .unwrap();

    let mut rows: Vec<Value> =
        serde_json::from_reader(std::fs::File::open(&path).unwrap()).unwrap();
    let mut cached: DynamicTool = serde_json::from_value(rows[0]["turnItem"].take()).unwrap();
    assert_eq!(cached.item(), live.item());
    assert_eq!(rows[1]["text"], "after");
    let mut complete = cached.item().clone();
    complete["status"] = json!("completed");
    complete["input"] = json!({"path":"draft"});
    complete["output"] = json!("contents");
    for field in ["id", "threadId", "runId", "toolName"] {
        let mut unrelated = complete.clone();
        unrelated[field] = json!("other");
        assert!(
            cached
                .update(DynamicTool::try_from(unrelated).unwrap())
                .is_err()
        );
        assert_eq!(cached.item(), live.item());
    }
    cached
        .update(DynamicTool::try_from(complete.clone()).unwrap())
        .unwrap();
    assert_eq!(serde_json::to_value(cached).unwrap(), complete);
}

#[test]
fn explicit_values_survive_projection_and_invalid_metadata_is_rejected() {
    for input in [Value::Null, json!("text"), json!({"path":"draft"})] {
        let native = json!({"type":"tool_use","id":"use","name":"Read","input":input});
        let (live, _) = DynamicTool::claude_start(base(), &native).unwrap();
        assert_eq!(live.item()["input"], input);
        let mut conflict = base();
        conflict["status"] = json!("completed");
        assert!(DynamicTool::claude_start(conflict, &native).is_err());
        let mut bad = live.item().clone();
        bad["type"] = json!("file_change");
        assert!(serde_json::from_value::<DynamicTool>(bad).is_err());
    }
    assert!(DynamicTool::claude_start(base(), &json!({"type":"tool_use","name":"Read"})).is_err());
}
