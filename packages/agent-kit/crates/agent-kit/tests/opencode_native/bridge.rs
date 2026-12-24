use super::oauth;
use canonic_agent_kit::opencode::claude::{
    stream::Turn,
    tools::{Batch, Calls, Options, PREFIX, Registry, short},
};
use serde_json::{Value, json};

fn events(wire: &str) -> Vec<Value> {
    let event = |data: Value| json!({"type":"stream_event","parent_tool_use_id":null,"event":data});
    let start = |id: &str, model: &str| {
        event(json!({"type":"message_start","message":{
        "id":id,"model":model,"usage":{"input_tokens":40,"cache_read_input_tokens":8}}}))
    };
    let stop = event(json!({"type":"message_stop"}));
    vec![
        start("placeholder", "<synthetic>"),
        event(
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"skip"}}),
        ),
        stop.clone(),
        json!({"type":"assistant","parent_tool_use_id":null,"message":{"model":"<synthetic>"}}),
        json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed","utilization":0.25}}),
        start("first", "claude"),
        event(
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"plan"}}),
        ),
        event(
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":" now"}}),
        ),
        event(json!({"type":"content_block_stop","index":0})),
        event(
            json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        ),
        event(
            json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"lookup"}}),
        ),
        json!({"type":"assistant","session_id":"session","uuid":"assistant","parent_tool_use_id":null,
            "message":{"id":"first","model":"claude","usage":{"input_tokens":39,"output_tokens":10},
                "content":[{"type":"text","text":"lookup"},{"type":"tool_use","name":wire,"id":"b","input":{"q":"test"}}]}}),
        event(json!({"type":"content_block_stop","index":1})),
        event(
            json!({"type":"message_delta","usage":{"output_tokens":12,"output_tokens_details":{"thinking_tokens":3}}}),
        ),
        stop,
        json!({"type":"assistant","parent_tool_use_id":"b","message":{"content":[{"type":"text","text":"child"}]}}),
        json!({"type":"assistant","session_id":"session","uuid":"late","parent_tool_use_id":null,
            "message":{"id":"other","model":"claude","usage":{"input_tokens":20,"output_tokens":6,"cache_creation_input_tokens":2},
                "content":[{"type":"text","text":"end"}]}}),
        json!({"type":"result","subtype":"success","is_error":false,"num_turns":2,"stop_reason":"max_tokens"}),
    ]
}

#[test]
#[ignore = "requires the installed OpenCode Claude Agent provider"]
fn isolated_claude_tool_calls_and_stream_parts_match() {
    let ids = [
        "support.search",
        "a new 🧰 tool",
        "short",
        "mcp__opencode__reserved",
        "very_long_name_called_by_a_tool_with_a_name_thats_longer_than_the_limit",
    ];
    let names = ids.map(|id| (id, short(id).unwrap()));
    let tools = ids.map(|id| json!({"name":id,"inputSchema":{"type":"object"}}));
    let registry = Registry::new(&tools).unwrap();
    let wire = format!("{PREFIX}{}", names[0].1);
    let frames = events(&wire);
    let mut turn = Turn::new(&registry);
    let expected = frames
        .iter()
        .map(|frame| turn.push(frame, 0).unwrap())
        .collect::<Vec<_>>();
    let marker = "Attached media from tool result:";
    let prompt = [
        json!({"role":"system","content":"skip"}),
        json!({"role":"tool","content":[
            {"type":"tool-result","toolCallId":"a","toolName":"short","output":{"type":"error-json","value":{"status":404}}},
            {"type":"tool-result","toolCallId":"b","toolName":ids[0],
             "providerOptions":{"claude-agent":{"toolAborted":true,"toolError":true}},
             "output":{"type":"content","value":[{"type":"text","text":"result"},
                {"type":"image-data","data":"YQ==","mediaType":"image/png"}]}}
        ]}),
        json!({"role":"user","content":[{"type":"text","text":marker},
            {"type":"file","mediaType":"application/pdf","filename":"guide.pdf","data":"Yg=="}]}),
        json!({"role":"user","content":[{"type":"text","text":"next"}]}),
    ];
    let mut collected = Batch::collect(
        &prompt,
        1,
        Options {
            media_marker: Some(marker),
            placeholder: Some("Attached document or image follows."),
            ..Options::default()
        },
    )
    .unwrap();
    let batch =
        json!({"results":collected.results,"end":collected.end,"aborted":collected.aborted});
    let mut calls = Calls::new(&registry);
    calls.expect("b", &wire).unwrap();
    calls
        .resolve("b", collected.results.remove("b").unwrap())
        .unwrap();
    calls.before("b", &wire).unwrap();
    let (_, delivery) = calls.begin(&names[0].1).unwrap();
    assert_eq!(delivery.unwrap().mcp, batch["results"]["b"]["mcp"]);
    let replacement = calls.after("b").unwrap();
    let input = json!({"tools":tools,"names":names,"frames":frames,"expected":expected,
        "batch":batch,"prompt":prompt,"replacement":replacement});
    oauth::exercise_input(
        "AGENT_KIT_LIVE_CLAUDE_BRIDGE",
        serde_json::to_vec(&input).unwrap(),
    );
}
