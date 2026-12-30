//! Private provider state and public protocol traffic stay separate.
#![cfg(feature = "sessions")]
use canonic_agent_kit::sessions::{
    Error,
    inference::{Format, Request},
    messages,
    proxy::{Output, Route, Stream},
};
use serde_json::{Value, json};

fn input() -> Value {
    json!({"model":"public","max_tokens":42,"system":[{"type":"text","text":"only this"}],
        "messages":[{"role":"user","content":"question"}],
        "tools":[{"name":"lookup","description":"client tool","input_schema":{"type":"object"}}]})
}

fn prepare(format: Format, source: &Value) -> Result<Request, Error> {
    Route {
        format,
        alias: "public",
        model: "private",
        max_output: 100,
    }
    .prepare(source.to_string().as_bytes())
}

#[test]
fn model_mapping_preserves_explicit_instructions_and_never_appends_a_prompt() {
    for format in [
        Format::Messages,
        Format::ChatCompletions,
        Format::Responses,
        Format::GenerateContent,
    ] {
        let mut body = input();
        let request = prepare(format, &body).unwrap();
        assert_eq!(request.model(), "private");
        assert_eq!(request.format(), format);
        let wire = request.body().to_string();
        assert_eq!(wire.matches("only this").count(), 1);
        assert_eq!(wire.matches("question").count(), 1);
        assert!(!wire.contains("public"));
        assert!(request.with_options(json!({"model":"another"})).is_err());
        body.as_object_mut().unwrap().remove("system");
        let request = prepare(format, &body).unwrap();
        for key in ["system", "instructions", "systemInstruction"] {
            assert!(request.body().get(key).is_none());
        }
        assert_eq!(
            request.body()["messages"][0]["role"]
                .as_str()
                .unwrap_or("user"),
            "user"
        );
        body["client_id"] = json!("sensitive");
        assert!(prepare(format, &body).is_err());
    }
}

#[test]
fn converts_prior_calls_results_images_and_explicit_controls() {
    let mut body = input();
    body["tool_choice"] = json!({"type":"tool","name":"lookup","disable_parallel_tool_use":true});
    body["messages"] = json!([
        {"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"YQ=="}}]},
        {"role":"assistant","content":[{"type":"tool_use","name":"lookup","id":"prev","input":{"key":"A"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"prev","content":"B"}]}
    ]);
    let chat = prepare(Format::ChatCompletions, &body).unwrap();
    assert_eq!(
        chat.body()["messages"][1]["content"][0]["image_url"]["url"],
        "data:image/png;base64,YQ=="
    );
    assert_eq!(
        chat.body()["messages"][2]["tool_calls"][0]["function"]["arguments"],
        r#"{"key":"A"}"#
    );
    assert_eq!(chat.body()["messages"][3]["tool_call_id"], "prev");
    assert_eq!(chat.body()["parallel_tool_calls"], false);
    let responses = prepare(Format::Responses, &body)
        .unwrap()
        .with_options(json!({"store":false}))
        .unwrap();
    assert_eq!(responses.body()["input"][1]["type"], "function_call");
    assert_eq!(responses.body()["input"][2]["output"], "B");
    assert_eq!(responses.body()["tool_choice"]["name"], "lookup");
    assert_eq!(responses.body()["store"], false);
    assert!(prepare(Format::GenerateContent, &body).is_err());
    body["tool_choice"] = json!({"type":"any"});
    let gemini = prepare(Format::GenerateContent, &body).unwrap();
    assert_eq!(
        gemini.body()["contents"][2]["parts"][0]["functionResponse"]["name"],
        "lookup"
    );
    assert_eq!(
        gemini.body()["contents"][0]["parts"][0]["inlineData"]["data"],
        "YQ=="
    );
    assert_eq!(
        gemini.body()["toolConfig"]["functionCallingConfig"]["mode"],
        "ANY"
    );
    let tuned = gemini
        .with_options(json!({"generationConfig":{"temperature":0.4}}))
        .unwrap();
    assert_eq!(tuned.body()["generationConfig"]["temperature"], 0.4);
    assert!(
        tuned
            .with_options(json!({"generationConfig":{"maxOutputTokens":4096}}))
            .is_err()
    );
    body["messages"][2]["content"][0]["tool_use_id"] = json!("unknown");
    assert!(prepare(Format::Responses, &body).is_err());
}

#[test]
fn caller_must_resolve_unsupported_or_out_of_policy_options() {
    for option in [
        json!({"max_tokens":101}),
        json!({"model":"other"}),
        json!({"cache_control":{"type":"ephemeral"}}),
        json!({"thinking":{"type":"adaptive"}}),
        json!({"stop_sequences":["end"]}),
        json!({"tool_choice":{"type":"tool","name":"unlisted"}}),
    ] {
        let mut request = input();
        request
            .as_object_mut()
            .unwrap()
            .extend(option.as_object().unwrap().clone());
        assert!(prepare(Format::Responses, &request).is_err());
    }
}

fn reply() -> Output {
    let step=prepare(Format::Responses,&input()).expect("valid request").receive(json!({
        "status":"completed","output":[
            {"type":"reasoning","id":"private-reasoning"},
            {"type":"function_call","call_id":"native_a","name":"lookup","arguments":"{}"},
            {"type":"function_call","call_id":"native_b","name":"lookup","arguments":"{}"}
        ],"usage":{"input_tokens":7,"input_tokens_details":{"cached_tokens":3},"output_tokens":2,"private":"omit"}
    }).to_string().as_bytes()).expect("valid tool batch");
    Output::json(step, "public").expect("map a completed provider reply")
}

#[test]
fn opaque_tool_results_resume_only_the_bound_generation_in_native_order() {
    let first = reply();
    let message: Value = serde_json::from_slice(&first.bytes).unwrap();
    assert!(!message.to_string().contains("native_"));
    assert!(!message.to_string().contains("private"));
    assert_eq!(message["model"], "public");
    assert_eq!(message["stop_reason"], "tool_use");
    assert_eq!(
        message["usage"],
        json!({"input_tokens":4,"cache_read_input_tokens":3,"output_tokens":2})
    );
    let id = |at: usize| message["content"][at]["id"].as_str().unwrap().to_owned();
    let answers = [(id(1), "second".into()), (id(0), "first".into())];
    assert!(
        reply()
            .continuation
            .unwrap()
            .resume(answers.clone())
            .is_err()
    );
    let next = first.continuation.unwrap().resume(answers).unwrap();
    assert_eq!(next.body()["input"][1]["id"], "private-reasoning");
    assert_eq!(next.body()["input"][4]["call_id"], "native_a");
    assert_eq!(next.body()["input"][4]["output"], "first");
    assert_eq!(next.body()["input"][5]["call_id"], "native_b");
}

#[test]
fn split_stream_forwards_only_visible_text_then_verified_tool_calls() {
    let mut stream = Stream::new(
        prepare(Format::GenerateContent, &input()).unwrap(),
        "public",
    )
    .unwrap();
    let mut wire = Vec::new();
    for frame in [
        json!({"candidates":[{"content":{"parts":[{"thought":true,"text":"hidden"},{"text":"hé"}]}}]}),
        json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":{"a":1}},"thoughtSignature":"private"}]},"finishReason":"STOP"}]}),
    ] {
        for byte in format!("data: {frame}\r\n\r\n").bytes() {
            wire.extend(stream.feed(&[byte]).unwrap());
        }
    }
    let partial = std::str::from_utf8(&wire).unwrap();
    assert!(partial.contains("hé"));
    assert!(
        !partial.contains("hidden") && !partial.contains("private") && !partial.contains("lookup")
    );
    let finish = stream.finish().unwrap();
    assert!(finish.continuation.is_some());
    wire.extend(finish.bytes);
    let mut decoder = messages::Decoder::default();
    let result = String::from_utf8(decoder.feed(&wire)).unwrap();
    assert!(decoder.complete && !decoder.failed);
    assert_eq!(result.matches("hé").count(), 1);
    assert_eq!(result.matches("lookup").count(), 1);
    assert!(!result.contains("private"));
}

#[test]
fn failed_or_divergent_stream_cannot_end_as_a_valid_reply() {
    let new = || Stream::new(prepare(Format::Responses, &input()).unwrap(), "public").unwrap();
    for tail in [
        "",
        r#"data: {"type":"response.completed","response":{"status":"completed","output":[]}}"#,
    ] {
        let mut stream = new();
        stream
            .feed(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"first\"}\n\n")
            .unwrap();
        stream.feed(format!("{tail}\n\n").as_bytes()).unwrap();
        assert!(stream.finish().is_err());
    }
    let mut stream = new();
    assert!(stream.feed(b"event: error\ndata: private\n\n").is_err());
    assert!(stream.finish().is_err());
}

#[test]
fn matching_message_stop_sequence_survives_translation() {
    let mut body = input();
    body["stop_sequences"] = json!(["END"]);
    for sequence in ["END", "private"] {
        let reply = json!({"role":"assistant","content":[{"type":"text","text":"result"}],
            "stop_reason":"stop_sequence","stop_sequence":sequence});
        let step = prepare(Format::Messages, &body)
            .unwrap()
            .receive(reply.to_string().as_bytes())
            .unwrap();
        let out = Output::json(step, "public");
        if sequence == "END" {
            let value: Value = serde_json::from_slice(&out.unwrap().bytes).unwrap();
            assert_eq!(value["stop_sequence"], sequence);
            assert_eq!(value["stop_reason"], "stop_sequence");
        } else {
            assert!(out.is_err());
        }
    }
}

#[test]
fn a_single_read_with_many_events_still_emits_bounded_utf8_records() {
    let mut stream = Stream::new(
        prepare(Format::ChatCompletions, &input()).unwrap(),
        "public",
    )
    .unwrap();
    let text = "漢".repeat(180_000);
    let chunk = json!({"choices":[{"index":0,"delta":{"content":text}}]});
    let stop = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
    let read = format!("data: {chunk}\n\ndata: {chunk}\n\ndata: {stop}\n\ndata: [DONE]\n\n");
    let mut wire = stream.feed(read.as_bytes()).unwrap();
    wire.extend(stream.finish().unwrap().bytes);
    let mut decoder = messages::Decoder::default();
    let value = String::from_utf8(decoder.feed(&wire)).unwrap();
    assert!(decoder.complete && !decoder.failed);
    assert_eq!(value.matches('漢').count(), 360_000);
}
