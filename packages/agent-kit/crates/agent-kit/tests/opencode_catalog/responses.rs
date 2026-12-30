use canonic_agent_kit::opencode::responses::{Channel, Error, Mode, Outcome, Recovery, meta_audio};
use serde_json::{Value, json};

fn request(input: Value) -> Value {
    let mut frame =
        json!({"type":"response.create","model":"review","store":false,"max_output_tokens":128});
    frame["input"] = input;
    frame
}

fn complete(id: &str, output: Value) -> Value {
    let mut frame = json!({"type":"response.completed","response":{"id":id}});
    frame["response"]["output"] = output;
    frame
}

fn prior() -> Channel {
    let mut channel = Channel::default();
    let done = complete("saved", json!([]));
    let event = channel
        .prepare("scope", request(json!(["one"])), true)
        .expect("create")
        .observe(&done, false)
        .expect("complete");
    assert_eq!(event, Outcome::Completed);
    channel
}

#[test]
fn caller_owns_explicit_ids_and_missing_remote_history_is_terminal() {
    let mut selected = request(json!(["one", "two"]));
    selected["previous_response_id"] = json!("owner");
    let missing = json!({"type":"error","error":{"code":"previous_response_not_found"}});
    for mut socket in [Channel::default(), prior()] {
        let mut exchange = socket.prepare("scope", selected.clone(), true).unwrap();
        assert_eq!(exchange.mode(), Mode::Explicit);
        assert_eq!(exchange.frame(), &selected);
        assert_eq!(exchange.observe(&missing, true), Ok(Outcome::Failed(None)));
        assert_eq!(exchange.observe(&missing, true), Err(Error::Closed));
    }
    let mut socket = prior();
    let mut explicit = socket.prepare("scope", selected, false).unwrap();
    assert_eq!(
        explicit.observe(&complete("next", json!([])), false),
        Ok(Outcome::Completed)
    );
    let next = socket
        .prepare("scope", request(json!(["one", "two", "three"])), true)
        .unwrap();
    assert_eq!(next.mode(), Mode::Full);
}

#[test]
fn only_exact_history_on_the_same_binding_can_be_shortened() {
    for prior_id in [Value::Null, json!(""), json!("  ")] {
        let mut socket = prior();
        let mut full = request(json!(["one", "next"]));
        full["previous_response_id"] = prior_id;
        full["max_output_tokens"] = json!(64);
        let mut sent = socket.prepare("scope", full.clone(), true).unwrap();
        assert_eq!(sent.mode(), Mode::Append);
        full["previous_response_id"] = json!("saved");
        full["input"] = json!(["next"]);
        assert_eq!(sent.frame(), &full);
        let failed = json!({"type":"response.failed","response":{"error":{"code":"previous_response_not_found"}}});
        assert_eq!(
            sent.observe(&failed, false),
            Ok(Outcome::Failed(Some(Recovery::Full)))
        );
    }

    let mut no_budget = request(json!(["one", "two"]));
    no_budget
        .as_object_mut()
        .unwrap()
        .remove("max_output_tokens");
    for (scope, request, enabled) in [
        ("scope", no_budget, true),
        ("other", request(json!(["one", "two"])), true),
        ("scope", request(json!(["one", "two"])), false),
        ("scope", request(json!(["changed", "two"])), true),
        ("scope", request(json!(["one"])), true),
    ] {
        assert_eq!(
            prior().prepare(scope, request, enabled).unwrap().mode(),
            Mode::Full
        );
    }
}

#[test]
fn emitted_reasoning_tool_arguments_and_assistant_text_pair_across_turns() {
    let mut socket = Channel::default();
    let mut turn = socket
        .prepare(
            "scope",
            request(json!([{"role":"user","content":"task"}])),
            true,
        )
        .unwrap();
    let original = json!({"type":"reasoning","id":"r","summary":[],"encrypted_content":"early"});
    let emitted = json!({"type":"response.output_item.done","item":original});
    turn.observe(&emitted, false).unwrap();
    let output = json!([
        {"type":"reasoning","id":"r","summary":[],"encrypted_content":"late"},
        {"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"a","annotations":[1]}]},
        {"type":"function_call","name":"a","call_id":"t","arguments":"{ \"key\" : 1 }"},
        {"type":"custom_tool_call","name":"b","call_id":"u","input":"text"}
    ]);
    turn.observe(&complete("saved", output.clone()), false)
        .unwrap();
    let mut replay = output;
    replay[0] = original;
    replay[1]["content"][0]
        .as_object_mut()
        .unwrap()
        .remove("annotations");
    replay[2]["arguments"] = json!("{\"key\":1}");
    let mut input = replay.as_array().unwrap().clone();
    input.insert(0, json!({"role":"user","content":"task"}));
    input.push(json!({"type":"function_call_output","call_id":"t","output":"ok"}));
    let mut follow = socket
        .prepare("scope", request(json!(input)), true)
        .unwrap();
    assert_eq!(follow.mode(), Mode::Append);
    assert_eq!(follow.frame()["input"], json!([input.last()]));
    follow
        .observe(&complete("after", json!([])), false)
        .unwrap();
    input[1]["encrypted_content"] = json!("late");
    input.push(json!("next"));
    assert_eq!(
        socket
            .prepare("scope", request(json!(input)), true)
            .unwrap()
            .mode(),
        Mode::Full
    );
}

#[test]
fn cancellation_compaction_and_malformed_events_retire_history() {
    let mut socket = prior();
    let full = request(json!(["one", "two"]));
    drop(socket.prepare("scope", full.clone(), true).unwrap());
    let mut exchange = socket.prepare("scope", full, true).unwrap();
    assert_eq!(exchange.mode(), Mode::Full);
    exchange
        .observe(
            &json!({"type":"response.created","response":{"id":"different"}}),
            false,
        )
        .unwrap();
    assert_eq!(
        exchange.observe(&complete("new", json!([])), false),
        Err(Error::Event)
    );
    assert_eq!(
        exchange.observe(&complete("different", json!([])), false),
        Err(Error::Closed)
    );
    let mut socket = prior();
    let trigger = json!({"type":"compaction_trigger"});
    let mut turn = socket
        .prepare("scope", request(json!(["one", trigger])), true)
        .unwrap();
    assert_eq!(turn.mode(), Mode::Append);
    turn.observe(&complete("new", json!([])), false).unwrap();
    let mut next = socket
        .prepare("scope", request(json!(["one", trigger, "two"])), true)
        .unwrap();
    assert_eq!(next.mode(), Mode::Full);
    let error = json!({"type":"error","code":"websocket_connection_limit_reached"});
    assert_eq!(
        next.observe(&error, false),
        Ok(Outcome::Failed(Some(Recovery::Rotate)))
    );
}

#[test]
fn meta_lowering_preserves_audio_sources_and_leaves_files_alone() {
    let link = "https://media.invalid/recording.mp3";
    let data = "data:audio/wav;base64,AQID";
    let part = |url: &str| Some(json!({"type":"input_audio","audio_url":url}));
    assert_eq!(meta_audio("audio", Some(data), Some(link)), part(data));
    assert_eq!(meta_audio("audio", None, Some(link)), part(link));
    assert_eq!(meta_audio("document", None, Some(link)), None);
    assert_eq!(meta_audio("audio", None, None), None);
    #[cfg(feature = "opencode-ai")]
    {
        use canonic_agent_kit::opencode::{ai::sdk::MediaAsset, responses::meta_asset};
        assert_eq!(
            meta_asset(&MediaAsset::from_url(link).media_type("audio/mpeg")),
            part(link)
        );
        assert_eq!(
            meta_asset(&MediaAsset::from_bytes(vec![1, 2, 3], "audio/wav")),
            part(data)
        );
        assert_eq!(
            meta_asset(&MediaAsset::from_url(link).media_type("application/pdf")),
            None
        );
    }
}
