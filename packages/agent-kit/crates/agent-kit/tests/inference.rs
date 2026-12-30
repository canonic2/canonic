//! Direct provider tool loops, exercised through the facade.
#![cfg(feature = "sessions")]
#[path = "inference/generation.rs"]
mod generation;

use canonic_agent_kit::sessions::inference::{Format, Request, Tool};
use serde_json::{Value, json};

#[test]
fn catalog_reserves_output_and_unknown_rates_do_not_become_free() {
    use canonic_agent_kit::sessions::inference::catalog::Model;
    let catalog = json!({"custom":{"models":{"small":{"limit":{"context":100,"input":80,"output":40},"tool_call":true,
       "modalities":{"input":["text"]},"cost":{"input":2,"cache_read":1}}}}});
    let model = Model::resolve(&catalog, "custom", "small").unwrap();
    assert_eq!(model.input_budget(30, true, &["text"]).unwrap(), 70);
    assert_eq!(model.input_budget(10, false, &[]).unwrap(), 80);
    assert!(model.input_budget(10, false, &["audio"]).is_err());
    assert!(model.estimate(&[("output", 1)]).is_err());
    assert!(
        (model
            .estimate(&[("input", 500_000), ("cache_read", 250_000)])
            .unwrap()
            - 1.25)
            .abs()
            < f64::EPSILON
    );
}

#[test]
fn a_denied_second_tool_prevents_execution_of_the_first() {
    use canonic_agent_kit::sessions::Error;
    let step = request(Format::GenerateContent, None)
        .receive(
            json!({"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[
                {"functionCall":{"name":"read","args":{"item":1}}},
                {"functionCall":{"name":"read","args":{"item":2}}}
            ]}}]})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    let result = step.dispatch(
        |call| {
            if call.arguments["item"] == 1 {
                Ok(())
            } else {
                Err(Error::Request)
            }
        },
        |(), _| panic!("denied batch"),
    );
    assert!(matches!(result, Err(Error::Request)));
}
use canonic_agent_kit::sessions::{
    inference::{History, Step},
    sse,
};

fn streamed(format: Format, frames: &[Value]) -> Step {
    let mut stream = request(format, Some("rules"))
        .with_history([History::User("prior"), History::Assistant("answer")])
        .expect("approved history")
        .stream();
    let body = stream.body();
    assert_eq!(
        body["stream"].as_bool(),
        (format != Format::GenerateContent).then_some(true)
    );
    let mut seen = Vec::new();
    for frame in frames {
        for byte in format!("data: {frame}\r\n\r\n").bytes() {
            stream
                .feed(&[byte], |value| seen.push(value.clone()))
                .expect("incremental delivery");
        }
    }
    if format == Format::ChatCompletions {
        stream
            .feed(b"data: [DONE]\n\n", |_| {})
            .expect("terminal marker");
    }
    assert_eq!(seen, frames);
    stream.finish().expect("complete generation")
}

#[test]
fn fragmented_parallel_calls_are_reassembled_in_index_order() {
    let delta = |d: Value| json!({"choices":[{"index":0,"delta":d}]});
    let result = streamed(
        Format::ChatCompletions,
        &[
            delta(json!({"role":"assistant","content":"é","tool_calls":[
                {"index":1,"type":"function","id":"b","function":{"name":"read","arguments":"{"}},
                {"index":0,"type":"function","id":"a","function":{"name":"read","arguments":"{\"n\":"}}
            ]})),
            delta(
                json!({"tool_calls":[{"index":0,"function":{"arguments":"2}"}},{"index":1,"function":{"arguments":"}"}}]}),
            ),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"total_tokens":88}}),
        ],
    );
    assert_eq!(result.text, "é");
    assert_eq!(result.calls()[0].arguments, json!({"n":2}));
    assert_eq!(result.usage, Some(json!({"total_tokens":88})));
    let next = result
        .respond([(1, "B".into()), (0, "A".into())])
        .expect("calls");
    assert_eq!(next.body()["messages"][2]["role"], "assistant");
    assert_eq!(next.body()["messages"][5]["tool_call_id"], "a");
    assert!(next.body().get("stream").is_none());
}

#[test]
fn a_missing_tool_start_input_preserves_raw_events_and_the_completed_call() {
    let start = json!({"type":"content_block_start","index":0,
        "content_block":{"type":"tool_use","id":"use","name":"read"}});
    for (parts, expected) in [
        (vec![], json!({})),
        (vec!["{\"id\":", "3}"], json!({"id":3})),
    ] {
        let mut frames = vec![
            json!({"type":"message_start","message":{"role":"assistant","content":[]}}),
            start.clone(),
        ];
        for part in parts {
            frames.push(json!({"type":"content_block_delta","index":0,
                "delta":{"type":"input_json_delta","partial_json":part}}));
        }
        frames.extend([
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            json!({"type":"message_stop"}),
        ]);
        let result = streamed(Format::Messages, &frames);
        assert_eq!(result.calls()[0].arguments, expected);
        let next = result.respond([(0, "done".into())]).unwrap();
        assert_eq!(next.body()["messages"][3]["content"][0]["input"], expected);
        assert_eq!(
            next.body()["messages"][4]["content"][0]["tool_use_id"],
            "use"
        );
    }
}

#[test]
fn malformed_starts_or_deltas_never_become_empty_tool_arguments() {
    for (initial, delta) in [
        (Some(Value::Null), "{}"),
        (Some(json!({"existing":true})), "{}"),
        (None, "{"),
        (None, "[]"),
    ] {
        let mut stream = request(Format::Messages, None).stream();
        let mut block = json!({"type":"tool_use","id":"use","name":"read"});
        if let Some(value) = initial {
            block["input"] = value;
        }
        let frames = [
            json!({"type":"message_start","message":{"role":"assistant","content":[]}}),
            json!({"type":"content_block_start","index":0,"content_block":block}),
            json!({"type":"content_block_delta","index":0,
                "delta":{"type":"input_json_delta","partial_json":delta}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            json!({"type":"message_stop"}),
        ];
        let result = frames
            .iter()
            .try_for_each(|frame| stream.feed(format!("data: {frame}\n\n").as_bytes(), |_| {}));
        assert!(result.and_then(|()| stream.finish()).is_err());
    }
}

#[test]
fn native_terminal_events_retain_signatures_usage_and_hosted_items() {
    let messages = streamed(
        Format::Messages,
        &[
            json!({"type":"message_start","message":{"role":"assistant","content":[],"usage":{"input_tokens":4}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"use","name":"read","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"}"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}),
            json!({"type":"message_stop"}),
        ],
    );
    assert_eq!(messages.calls()[0].arguments, json!({}));
    assert_eq!(
        messages.usage,
        Some(json!({"input_tokens":4,"output_tokens":5}))
    );
    let gemini=streamed(Format::GenerateContent,&[
        json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"internal"}]}}]}),
        json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"functionCall":{"name":"read","args":{}},"thoughtSignature":"sig"}]}}]})
    ]).respond([(0,"ok".into())]).expect("tool response");
    assert_eq!(gemini.body()["contents"][1]["role"], "model");
    assert_eq!(
        gemini.body()["contents"][3]["parts"][1]["thoughtSignature"],
        "sig"
    );
    let responses = streamed(
        Format::Responses,
        &[
            json!({"type":"response.output_text.delta","delta":"one"}),
            json!({"type":"response.completed","response":{"status":"completed","output":[
                {"type":"web_search_call","status":"completed"},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"one"}]}
            ]}}),
        ],
    );
    assert_eq!(responses.text, "one");
}

#[test]
fn partial_or_failed_generations_never_return_a_step() {
    let mut chat = request(Format::ChatCompletions, None).stream();
    chat.feed(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        |_| {},
    )
    .expect("await DONE");
    assert!(chat.finish().is_err());
    let mut stream = request(Format::Responses, None).stream();
    assert!(
        stream
            .feed(b"data: {\"type\":\"response.failed\"}\n\n", |_| {})
            .is_err()
    );
    assert!(stream.finish().is_err());
    let mut events = sse::Decoder::default();
    events.feed("\u{feff}: heartbeat\r\nid: a\nretry: 42\nevent: part\ndata: a\ndata: b\n\nid: b\ndata: x".as_bytes(),|event|{
        assert_eq!(event.kind,"part");
        assert_eq!(event.data,"a\nb");
        Ok(())
    }).expect("framed subscription");
    assert_eq!(events.last_event_id(), Some("a"));
    assert_eq!(
        events.retry_after(),
        Some(std::time::Duration::from_millis(42))
    );
    assert!(events.finish().is_err());
}

fn request(format: Format, system: Option<&str>) -> Request {
    Request::new(
        format,
        "acme",
        system,
        "ask",
        100,
        &[Tool {
            name: "read",
            description: "Read one item",
            schema: &json!({"type":"object"}),
        }],
    )
    .expect("prepare the selected provider request")
}

fn receive(format: Format, response: &Value) -> Value {
    let request = request(format, Some("rules"));
    let body = request.body().to_string();
    assert_eq!(body.matches("rules").count(), 1);
    assert_eq!(body.matches("ask").count(), 1);
    let step = request
        .receive(&serde_json::to_vec(response).expect("encode provider fixture"))
        .expect("read the model's function call");
    assert_eq!(step.calls()[0].name, "read");
    assert_eq!(step.calls()[0].arguments, json!({"id":1}));
    assert_eq!(step.text, "");
    step.respond([(0, "result".into())])
        .expect("prepare a matching function result")
        .body()
        .clone()
}

#[test]
fn native_tool_round_trips_preserve_ids_and_model_only_context() {
    let gemini = receive(
        Format::GenerateContent,
        &json!({
            "candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[
                {"thought":true,"text":"private"},
                {"functionCall":{"name":"read","args":{"id":1}},"thoughtSignature":"signature"}
            ]}}]
        }),
    );
    assert_eq!(
        gemini["contents"][1]["parts"][1]["thoughtSignature"],
        "signature"
    );
    assert_eq!(
        gemini["contents"][2]["parts"][0]["functionResponse"],
        json!({"name":"read","response":{"output":"result"}})
    );
    let messages = receive(
        Format::Messages,
        &json!({
            "role":"assistant","stop_reason":"tool_use","content":[
                {"type":"tool_use","name":"read","input":{"id":1},"id":"use"}
            ]
        }),
    );
    assert_eq!(messages["messages"][2]["content"][0]["tool_use_id"], "use");
    let chat = receive(
        Format::ChatCompletions,
        &json!({
            "choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[
                {"type":"function","id":"tool","function":{"name":"read","arguments":r#"{"id":1}"#}}
            ]}}]
        }),
    );
    assert_eq!(
        chat["messages"][3],
        json!({"role":"tool","tool_call_id":"tool","content":"result"})
    );
    let responses = receive(
        Format::Responses,
        &json!({
            "status":"completed","output":[{"type":"reasoning","id":"r"},
                {"type":"function_call","name":"read","arguments":r#"{"id":1}"#,"call_id":"call"}]
        }),
    );
    assert_eq!(responses["input"][1]["id"], "r");
    assert_eq!(
        responses["input"][3],
        json!({"type":"function_call_output","call_id":"call","output":"result"})
    );
}

#[test]
fn parallel_results_are_complete_and_ordered_without_an_injected_system_message() {
    let calls = json!({"status":"completed","output":[
        {"type":"function_call","name":"read","arguments":"{}","call_id":"a"},
        {"type":"function_call","name":"read","arguments":"{}","call_id":"b"}]});
    let step = || {
        request(Format::Responses, None)
            .receive(&serde_json::to_vec(&calls).unwrap())
            .unwrap()
    };
    assert!(step().respond([(1, "last".into())]).is_err());
    assert!(
        step()
            .respond([(0, "first".into()), (0, "again".into())])
            .is_err()
    );
    let next = step()
        .respond([(1, "last".into()), (0, "first".into())])
        .unwrap();
    assert!(next.body().get("instructions").is_none());
    assert_eq!(next.body()["input"][3]["output"], "first");
    assert_eq!(next.body()["input"][4]["output"], "last");
    let done = next.receive(br#"{"status":"completed","output":[{"role":"assistant","type":"message","content":[{"type":"output_text","text":"ok"}]}]}"#).unwrap();
    assert_eq!(done.text, "ok");
    assert!(done.calls().is_empty());
}

#[test]
fn bad_or_unfinished_calls_are_rejected_without_private_error_details() {
    for (name, status, second) in [
        ("unknown", "completed", "b"),
        ("read", "incomplete", "b"),
        ("read", "completed", "a"),
    ] {
        let bytes = serde_json::to_vec(&json!({"status":status,"output":[
            {"type":"function_call","name":name,"arguments":"{}","call_id":"a"},
            {"type":"function_call","name":"read","arguments":"{}","call_id":second}]}))
        .unwrap();
        let Err(error) = request(Format::Responses, Some("private")).receive(&bytes) else {
            panic!("accepted invalid tool call")
        };
        assert!(!error.to_string().contains("private"));
    }
}
