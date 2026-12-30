#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::{
    decision::{Layout, Part, Questions},
    definitions::Invalid,
    models::compatibility::MediaInput,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/opencode-decisions.json"))
        .expect("decision example")
}

#[test]
fn mixed_questions_preserve_typed_choices_score_labels_refusal_and_usage() -> Result<(), Invalid> {
    let f = fixture();
    let questions = Questions::compile(&f["questions"])?;
    assert_eq!(questions.fields(), &f["wire"]);
    let body = questions.body(
        "fixture-model",
        Layout::Standard(MediaInput::Assets),
        &[Part::Text("input")],
    )?;
    assert_eq!(
        body,
        json!({"model":"fixture-model","questions":f["wire"],"state":"input"})
    );
    let answer = questions.read(&f["response"])?;
    assert_eq!(Value::Array(answer.answers), f["answers"]);
    assert_eq!(answer.usage.as_ref(), Some(&f["usage"]));
    assert_eq!(answer.native, &f["response"]);
    let mut partial = f["response"].clone();
    partial["usage"] = json!({"output_tokens":0});
    assert_eq!(
        questions.read(&partial)?.usage,
        Some(json!({"outputTokens":0,"totalTokens":0}))
    );
    partial.as_object_mut().unwrap().remove("usage");
    assert!(questions.read(&partial)?.usage.is_none());
    Ok(())
}

#[test]
fn malformed_or_misdirected_decisions_have_no_partial_result() -> Result<(), Invalid> {
    let f = fixture();
    let questions = Questions::compile(&f["questions"])?;
    for (path, bad) in [
        ("/answers", json!({})),
        ("/answers/rate/type", json!("choice")),
        ("/answers/rate/probabilities", json!({"2":0.5})),
        ("/answers/select/choice", json!("not-offered")),
        ("/answers/select/probabilities", json!({"false":0.9})),
        ("/answers/select/confidence", json!(-0.1)),
        ("/answers/present/noul", json!(1.01)),
        ("/answers/optional/message", json!(true)),
        ("/usage", json!({"input_tokens":-1})),
    ] {
        let mut reply = f["response"].clone();
        *reply.pointer_mut(path).unwrap() = bad;
        assert!(questions.read(&reply).is_err(), "{path}");
    }
    let mut renamed = f["response"].clone();
    let answers = renamed["answers"].as_object_mut().unwrap();
    let moved = answers.remove("rate").unwrap();
    answers.insert("other".into(), moved);
    assert!(questions.read(&renamed).is_err());
    let mut input = f["questions"].clone();
    input[1]["choices"][1]["value"] = json!("true");
    assert!(Questions::compile(&input).is_err());
    assert!(Questions::compile(&json!([])).is_err());
    assert!(Questions::compile(&json!([f["questions"][0], f["questions"][0]])).is_err());
    Ok(())
}
