#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::claude::{
    stream::{Error, Turn},
    tools::{Batch, Calls, Options, PREFIX, Registry, Reply, short},
};
use serde_json::{Value, json};

fn registry() -> Registry {
    Registry::new(&[
        json!({"name":"search","inputSchema":{"type":"object"}}),
        json!({"name":"mcp__opencode__one","inputSchema":{"type":"object"}}),
    ])
    .expect("registry")
}

fn reply() -> Reply {
    Reply::convert(
        &json!({"type":"text","value":"result"}),
        &[],
        false,
        Options::default(),
    )
    .expect("text")
}

#[test]
fn names_round_trip_refuse_collisions_and_do_not_expose_unregistered_aliases() {
    let name = "custom.🧰.lookup";
    let alias = short(name).unwrap();
    assert!(alias.starts_with("custom____lookup_"));
    assert!(short(&"x".repeat(90)).unwrap().len() + PREFIX.len() <= 64);
    let entry = |name: &str| json!({"name":name,"inputSchema":{"type":"object"}});
    assert!(Registry::new(&[entry(name), entry(&alias)]).is_err());
    let tools = registry();
    assert_eq!(tools.original("mcp__opencode__search"), Some("search"));
    assert_eq!(tools.original("search"), None);
    assert_eq!(tools.aliases().len(), 1);
    assert!(tools.definitions()[0].get("_meta").is_none());
    assert_eq!(
        tools.opencode_definitions()[0]["_meta"]["anthropic/alwaysLoad"],
        true
    );
}

#[test]
fn interleaved_replies_cannot_cross_hook_ids_or_repeat() {
    let tools = registry();
    let mut calls = Calls::new(&tools);
    let wire = "mcp__opencode__search";
    assert!(calls.begin("search").is_err());
    assert!(calls.resolve("unknown", reply()).is_err());
    calls.before("a", wire).unwrap();
    assert!(calls.before("b", wire).is_err());
    assert!(calls.begin("search").unwrap().1.is_none());
    assert_eq!(calls.expect("a", wire).unwrap(), "search");
    calls.expect("b", wire).unwrap();
    assert!(calls.resolve("b", reply()).unwrap().is_none());
    assert!(calls.resolve("b", reply()).is_err());
    calls.before("b", wire).unwrap();
    assert_eq!(calls.begin("search").unwrap().1.unwrap().id, "b");
    assert!(calls.after("a").is_err());
    assert_eq!(calls.after("b").unwrap(), json!({}));
    assert!(calls.after("b").is_err());
    assert!(calls.resolve("b", reply()).is_err());
    assert_eq!(calls.resolve("a", reply()).unwrap().unwrap().id, "a");
    calls.before("c", wire).unwrap();
    calls.begin("search").unwrap();
    assert_eq!(calls.cancel(), ["c"]);
}

#[test]
fn marked_files_attach_once_and_ordinary_user_content_remains_pending() {
    let tool = json!({"role":"tool","content":[
        {"type":"tool-result","toolCallId":"a","output":{"type":"execution-denied"}},
        {"type":"tool-result","toolCallId":"b","output":{"type":"text","value":"read"}}
    ]});
    let media = json!({"role":"user","content":[{"type":"text","text":"files"},
        {"type":"file","mediaType":"application/pdf","data":"YQ==","filename":"guide.pdf"}]});
    let plain = Batch::collect(&[tool.clone(), media.clone()], 0, Options::default()).unwrap();
    assert_eq!(plain.end, 1);
    assert_eq!(plain.results["a"].mcp, json!({"isError":true,"content":[]}));
    assert!(plain.results["b"].replacement.is_none());
    let batch = Batch::collect(
        &[tool.clone(), media],
        0,
        Options {
            media_marker: Some("files"),
            placeholder: Some("file"),
            denied: Some("cancelled"),
        },
    )
    .unwrap();
    assert_eq!(batch.end, 2);
    assert!(batch.results["a"].replacement.is_none());
    assert_eq!(batch.results["a"].mcp["content"][0]["text"], "cancelled");
    assert_eq!(
        batch.results["b"].replacement.as_ref().unwrap()[1]["title"],
        "guide.pdf"
    );
    assert!(Batch::collect(&[tool.clone(), tool], 0, Options::default()).is_err());
    let bad = json!({"type":"content","value":[{"type":"image-url","url":"file:///private"}]});
    assert!(Reply::convert(&bad, &[], false, Options::default()).is_err());
}

fn event(value: &Value) -> Value {
    json!({"type":"stream_event","parent_tool_use_id":null,"event":value})
}

#[test]
fn synthetic_frames_and_child_text_stay_out_of_the_real_stream() {
    let tools = registry();
    let mut turn = Turn::new(&tools);
    for data in [
        json!({"type":"message_start","message":{"model":"<synthetic>"}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"excluded"}}),
        json!({"type":"message_stop"}),
    ] {
        assert_eq!(turn.push(&event(&data), 0).unwrap(), Vec::<Value>::new());
    }
    let mut record = json!({"type":"assistant","uuid":"uuid","session_id":"session","parent_tool_use_id":"child",
        "message":{"id":"id","model":"model","content":[{"type":"text","text":"once"},
        {"type":"tool_use","name":"mcp__opencode__search","input":{},"id":"request"}]}});
    assert_eq!(turn.push(&record, 0).unwrap(), Vec::<Value>::new());
    record["parent_tool_use_id"] = Value::Null;
    let head = event(
        &json!({"type":"message_start","message":{"id":"id","model":"model",
        "usage":{"input_tokens":32,"cache_read_input_tokens":8,"output_tokens":2}}}),
    );
    assert_eq!(turn.push(&head, 0).unwrap()[0]["modelId"], "model");
    let output = turn.push(&record, 0).unwrap();
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["toolName"], "search");
    let finish = turn
        .push(&event(&json!({"type":"message_stop"})), 0)
        .unwrap();
    assert_eq!(finish[0]["finishReason"]["unified"], "tool-calls");
    assert_eq!(finish[0]["usage"]["inputTokens"]["total"], 40);
    let result = json!({"type":"result","subtype":"success","num_turns":1,"usage":{
        "input_tokens":30,"output_tokens":12,"output_tokens_details":{"thinking_tokens":5}}});
    let done = turn.push(&result, 0).unwrap();
    assert_eq!(done[0]["usage"]["inputTokens"]["total"], 40);
    assert_eq!(
        done[0]["usage"]["outputTokens"],
        json!({"total":12,"reasoning":5,"text":7})
    );
    assert_eq!(turn.push(&result, 0), Err(Error::Protocol));
}

#[test]
fn errors_redact_provider_bodies_and_retry_only_on_quota_evidence() {
    let tools = registry();
    let mut turn = Turn::new(&tools);
    let result =
        json!({"type":"result","subtype":"success","api_error_status":429,"result":"private"});
    assert_eq!(
        turn.push(&result, 100),
        Err(Error::Failed { status: Some(429) })
    );
    let mut turn = Turn::new(&tools);
    turn.push(
        &json!({"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":3}}),
        100,
    )
    .unwrap();
    assert_eq!(
        turn.push(&result, 100),
        Err(Error::Limited {
            retry_after_ms: Some(2900)
        })
    );
}
