//! Drive model discovery and verified changes through the public Pi RPC client.
#![cfg(feature = "relay")]

use canonic_agent_kit::pi::{
    Answer, Client, Event, Input,
    models::{Controls, Progress},
};
use serde_json::{Value, json};

fn model(provider: &str) -> Value {
    json!({"provider":provider,"id":"shared","name":"Acme","api":"example",
        "input":["text","image"],"reasoning":true,"contextWindow":65536,"maxTokens":2048,
        "headers":{"private":"unreviewed"}})
}

fn state(provider: &str, thinking: &str) -> Value {
    json!({"model":model(provider),"sessionId":"native","thinkingLevel":thinking,
        "isStreaming":false,"isCompacting":false,"pendingMessageCount":0})
}

fn reply(request: &Value, data: &Value) -> Value {
    json!({"type":"response","id":request["id"],"command":request["type"],"success":true,"data":data})
}

fn next(control: &mut Controls<'_>, request: &Value, data: &Value, expected: &str) -> Value {
    let Progress::Send(command) = control
        .receive(reply(request, data))
        .expect("process receipt")
    else {
        panic!("missing request")
    };
    assert_eq!(command["type"], expected);
    assert!(control.menu().is_none());
    command
}

fn discover(client: &mut Client) -> Controls<'_> {
    let (mut control, first) = Controls::open(client, Some("native")).expect("open");
    assert_eq!(first["type"], "get_state");
    let current = state("a", "low");
    let list = next(&mut control, &first, &current, "get_available_models");
    let entries = json!({"models":[model("a"),{"type":"image"},model("b")]});
    let levels = next(
        &mut control,
        &list,
        &entries,
        "get_available_thinking_levels",
    );
    let verify = next(
        &mut control,
        &levels,
        &json!({"levels":["off","low"]}),
        "get_state",
    );
    assert!(matches!(
        control.receive(reply(&verify, &current)),
        Ok(Progress::Ready)
    ));
    control
}

#[test]
fn duplicate_model_ids_across_providers_and_advertised_levels_require_readback() {
    let mut client = Client::default();
    let mut control = discover(&mut client);
    let menu = control.menu().unwrap();
    assert_eq!(menu.models.len(), 2);
    assert_eq!(menu.models[0].context_window, 65536);
    assert_eq!(menu.models[1].input, ["text", "image"]);
    assert_eq!(menu.levels, ["off", "low"]);
    assert!(control.think("high").is_err());
    assert!(control.select("c", "shared").is_err());
    let before = control.select("b", "shared").unwrap();
    assert!(control.select("a", "shared").is_err());
    let switch = next(&mut control, &before, &state("a", "low"), "set_model");
    assert_eq!(switch["modelId"], "shared");
    assert_eq!(switch["provider"], "b");
    let verify = next(&mut control, &switch, &model("b"), "get_state");
    let active = state("b", "off");
    let levels = next(
        &mut control,
        &verify,
        &active,
        "get_available_thinking_levels",
    );
    let check = next(
        &mut control,
        &levels,
        &json!({"levels":["off","high"]}),
        "get_state",
    );
    assert!(matches!(
        control.receive(reply(&check, &active)),
        Ok(Progress::Ready)
    ));
    assert!(control.think("low").is_err());
    let before = control.think("high").unwrap();
    let write = next(&mut control, &before, &active, "set_thinking_level");
    assert_eq!(write["level"], "high");
    let after = next(&mut control, &write, &Value::Null, "get_state");
    assert!(matches!(
        control.receive(reply(&after, &state("b", "high"))),
        Ok(Progress::Ready)
    ));
    let menu = control.menu().unwrap();
    assert_eq!(menu.state.model.as_ref().unwrap().provider, "b");
    assert_eq!(menu.state.thinking, "high");
    assert!(client.idle());
}

#[test]
fn preflight_rejects_rebinding_active_work_and_stale_selection_before_writing() {
    let mut client = Client::default();
    for (field, value) in [
        ("isStreaming", json!(true)),
        ("isCompacting", json!(true)),
        ("pendingMessageCount", json!(1)),
        ("sessionId", json!("another")),
        ("thinkingLevel", json!("off")),
        ("model", model("b")),
    ] {
        let mut control = discover(&mut client);
        let before = control.select("b", "shared").unwrap();
        let mut switched = state("a", "low");
        switched[field] = value;
        assert!(control.receive(reply(&before, &switched)).is_err());
        assert!(control.menu().is_none());
        assert!(control.think("off").is_err());
    }
    client.input(Input::Prompt, "busy", &[]).unwrap();
    assert!(Controls::open(&mut client, None).is_err());
}

#[test]
fn clamps_refusals_and_inconsistent_setter_receipts_never_confirm_selection() {
    let mut client = Client::default();
    let mut control = discover(&mut client);
    let before = control.think("off").unwrap();
    let current = state("a", "low");
    let write = next(&mut control, &before, &current, "set_thinking_level");
    let verify = next(&mut control, &write, &Value::Null, "get_state");
    assert!(control.receive(reply(&verify, &current)).is_err());
    assert!(control.menu().is_none());
    let mut control = discover(&mut client);
    let before = control.select("b", "shared").unwrap();
    let write = next(&mut control, &before, &current, "set_model");
    assert!(control.receive(reply(&write, &model("a"))).is_err());
    let mut control = discover(&mut client);
    let before = control.select("b", "shared").unwrap();
    let write = next(&mut control, &before, &current, "set_model");
    let verify = next(&mut control, &write, &model("b"), "get_state");
    assert!(control.receive(reply(&verify, &current)).is_err());
    assert!(control.menu().is_none());
    let mut control = discover(&mut client);
    let before = control.select("b", "shared").unwrap();
    let write = next(&mut control, &before, &current, "set_model");
    let failure = json!({"type":"response","id":write["id"],"command":"set_model",
        "success":false,"error":"unreviewed"});
    let Err(error) = control.receive(failure) else {
        panic!("accepted refusal")
    };
    assert_eq!(error.code, "pi_refused");
    assert!(!error.to_string().contains("unreviewed"));
    assert!(client.idle());
}

#[test]
fn duplicate_choices_and_stale_receipts_cannot_publish_a_menu() {
    let mut client = Client::default();
    let (mut control, first) = Controls::open(&mut client, None).unwrap();
    let list = next(
        &mut control,
        &first,
        &state("a", "low"),
        "get_available_models",
    );
    let duplicates = json!({"models":[model("a"),model("a")]});
    assert!(control.receive(reply(&list, &duplicates)).is_err());
    let (mut control, first) = Controls::open(&mut client, None).unwrap();
    let list = next(
        &mut control,
        &first,
        &state("a", "low"),
        "get_available_models",
    );
    let levels = next(
        &mut control,
        &list,
        &json!({"models":[]}),
        "get_available_thinking_levels",
    );
    assert!(
        control
            .receive(reply(&levels, &json!({"levels":["low","low"]})))
            .is_err()
    );
    let (mut control, first) = Controls::open(&mut client, None).unwrap();
    let receipt = reply(&first, &state("a", "low"));
    assert!(matches!(
        control.receive(receipt.clone()),
        Ok(Progress::Send(_))
    ));
    assert!(control.receive(receipt).is_err());
    assert!(control.menu().is_none());
}

#[test]
fn an_extension_question_can_be_answered_without_consuming_discovery() {
    let mut client = Client::default();
    let (mut control, first) = Controls::open(&mut client, None).unwrap();
    let question = json!({"type":"extension_ui_request","method":"confirm","id":"one"});
    let Progress::Other(Event::Question { key, .. }) = control.receive(question).unwrap() else {
        panic!("missing question")
    };
    let answer = control.answer(key, Answer::Confirm(false)).unwrap();
    assert_eq!(answer["confirmed"], false);
    assert!(control.answer(key, Answer::Confirm(true)).is_err());
    let mut empty = state("a", "off");
    empty.as_object_mut().unwrap().remove("model");
    let list = next(&mut control, &first, &empty, "get_available_models");
    let levels = next(
        &mut control,
        &list,
        &json!({"models":[]}),
        "get_available_thinking_levels",
    );
    let check = next(
        &mut control,
        &levels,
        &json!({"levels":["off"]}),
        "get_state",
    );
    assert!(matches!(
        control.receive(reply(&check, &empty)),
        Ok(Progress::Ready)
    ));
    assert_eq!(control.menu().unwrap().models.len(), 0);
    assert!(control.think("off").is_err());
    assert!(control.receive(json!({"type":"agent_start"})).is_err());
    assert!(control.menu().is_none());
    assert!(!client.idle());
}
