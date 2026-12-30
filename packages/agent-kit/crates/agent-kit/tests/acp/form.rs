use super::{Client, Event, Value, connected, json};
use canonic_agent_kit::acp::form::{Companions, questions};

fn form(client: &mut Client, properties: &Value, required: &Value) -> u128 {
    let Event::Request { key, .. } = client
        .receive(json!({
            "jsonrpc":"2.0","id":"request","method":"elicitation/create","params":{
                "sessionId":"s","message":"Introduction",
                "requestedSchema":{"type":"object","properties":properties,"required":required}
            }
        }))
        .expect("request event")
    else {
        panic!("missing form")
    };
    key
}

#[test]
fn separate_questions_show_the_introduction_once_and_retain_field_descriptions() {
    let mut client = connected(json!({}));
    let key = form(
        &mut client,
        &json!({
            "a":{"type":"integer","title":"Quantity","description":"How many?"},
            "b":{"type":"string","title":"First choice?","description":" "},
            "c":{"type":"string","title":"Another question?"},
            "d":{"type":"boolean"}
        }),
        &json!(["c"]),
    );
    let request = client.form(key, Some("s")).unwrap();
    let steps = questions(request, Companions::Separate).unwrap();
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[0].heading.as_deref(), Some("Quantity"));
    assert_eq!(steps[0].question, "How many?");
    assert_eq!(steps[0].context, None);
    assert_eq!(steps[1].heading, None);
    assert_eq!(steps[1].question, "First choice?");
    assert_eq!(steps[1].context.as_deref(), Some("Introduction"));
    assert_eq!(steps[2].question, "Another question?");
    assert!(steps[2].required);
    assert_eq!(steps[3].question, "d");
    assert_eq!(steps.iter().filter(|s| s.context.is_some()).count(), 1);
    assert_eq!(
        request.as_value()["params"]["requestedSchema"]["properties"]["b"]["title"],
        "First choice?"
    );
}

#[test]
fn grouping_only_an_optional_text_alternative_keeps_the_single_question_layout() {
    let mut client = connected(json!({}));
    let key = form(
        &mut client,
        &json!({
            "color":{"type":"string","title":"Color","enum":["green","blue"]},
            "color__other":{"type":"string","maxLength":6}
        }),
        &json!([]),
    );
    let request = client.form(key, Some("s")).unwrap();
    assert_eq!(questions(request, Companions::Separate).unwrap().len(), 2);
    let steps = questions(request, Companions::Group).unwrap();
    assert_eq!(steps.len(), 1);
    let step = &steps[0];
    assert_eq!(step.heading.as_deref(), Some("Color"));
    assert_eq!(step.question, "Introduction");
    let (other, schema) = step.other.as_ref().unwrap();
    assert_eq!(other, "color__other");
    assert_eq!(schema["maxLength"], 6);
    let answer = |name: &str| json!({"action":"accept","content":{(other):name}});
    assert!(
        client
            .answer_form(key, Some("s"), &answer("too long"))
            .is_err()
    );
    assert!(client.answer_form(key, None, &answer("plum")).is_err());
    let sent = client.answer_form(key, Some("s"), &answer("plum")).unwrap();
    assert_eq!(sent["result"]["content"], json!({"color__other":"plum"}));
    assert!(client.answer_form(key, Some("s"), &answer("plum")).is_err());
}

#[test]
fn required_or_multi_choice_companions_remain_separate_and_withdrawal_invalidates_answers() {
    let mut client = connected(json!({}));
    let key = form(
        &mut client,
        &json!({
            "a":{"type":"array","items":{"type":"string","enum":["a","b"]},"minItems":2},
            "a_other":{"type":"string"},
            "b":{"type":"string","enum":["green","blue"]},
            "b_other":{"type":"string"},
            "c":{"type":"string","enum":["one"]},
            "c_other":{"type":"string"}
        }),
        &json!(["a", "b_other", "c"]),
    );
    let steps = questions(client.form(key, Some("s")).unwrap(), Companions::Group).unwrap();
    assert_eq!(steps.len(), 6);
    assert!(steps.iter().all(|s| s.other.is_none()));
    assert!(
        client
            .answer_form(
                key,
                Some("s"),
                &json!({"action":"accept","content":{
                    "a":["a"],"b_other":"x","c":"one"
                }})
            )
            .is_err()
    );
    client
        .receive(json!({"jsonrpc":"2.0","method":"$/cancel_request",
        "params":{"requestId":"request","sessionId":"s"}}))
        .unwrap();
    assert!(client.form(key, Some("s")).is_none());
    assert!(
        client
            .answer_form(key, Some("s"), &json!({"action":"cancel"}))
            .is_err()
    );
}

#[test]
fn a_reviewed_attachment_only_answers_its_original_live_text_question() {
    use canonic_agent_kit::dispatch::{
        Binding,
        answers::{Answer, Form, Kind, Limits, Owner, Question, Upload, Verified},
        context::files::Bundle,
    };
    let mut client = connected(json!({}));
    let key = form(
        &mut client,
        &json!({"report":{"type":"string"}}),
        &json!(["report"]),
    );
    let session = Some("s");
    let owner = Owner {
        binding: Binding {
            agent: "acp".into(),
            workspace: "acme".into(),
            environment: "local".into(),
            account: "test".into(),
        },
        thread: "s".into(),
        request: key.to_string(),
    };
    let mut draft = Form::new(
        owner.clone(),
        vec![Question {
            id: "report".into(),
            options: Vec::new(),
            required: true,
            custom: true,
            multiple: false,
            minimum: None,
            maximum: None,
        }],
        Limits::t3(false),
    )
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let file = Bundle::prepare(&temp.path().canonicalize().unwrap(), 10, "facts", |_| {
        Ok(None)
    })
    .unwrap();
    let ticket = draft
        .begin(
            "report",
            Upload {
                name: "facts.txt".into(),
                bytes: 5,
                kind: Kind::File,
            },
        )
        .unwrap();
    draft.finish(&ticket, file).unwrap();
    let submission = draft
        .submit(
            || client.form(key, session).map(|_| owner.clone()),
            |_, _, bundle| {
                let path = &bundle.verify().ok()?.context;
                Some(Verified {
                    path: path.to_str()?.into(),
                    bytes: path.metadata().ok()?.len(),
                    kind: Kind::File,
                    extracted: None,
                })
            },
        )
        .unwrap();
    let provider = submission.t3().unwrap();
    let Answer::Text(body) = &provider["report"] else {
        panic!("expected text")
    };
    let reply = json!({"action":"accept","content":{"report":body}});
    assert!(client.answer_form(key, None, &reply).is_err());
    let sent = client.answer_form(key, session, &reply).unwrap();
    assert_eq!(sent["result"]["content"]["report"], *body);
    assert!(client.answer_form(key, session, &reply).is_err());
    let reference = &submission.files()[0].verified.path;
    assert!(body.contains(&serde_json::to_string(reference).unwrap()));
    assert_eq!(std::fs::read_to_string(reference).unwrap(), "facts");
}

#[test]
fn multi_choice_limits_are_visible_and_bad_answers_do_not_consume_the_request() {
    let mut client = connected(json!({}));
    let key = form(
        &mut client,
        &json!({
            "targets":{"type":"array","items":{"type":"string","enum":["a","b","c"]},
                "minItems":1,"maxItems":2},
            "labels":{"type":"array","items":{"anyOf":[
                {"const":"x","title":"X"},{"const":"y","title":"Y"}
            ]}},
            "text":{"type":"string"}
        }),
        &json!(["targets"]),
    );
    let session = Some("s");
    let steps = questions(client.form(key, session).unwrap(), Companions::Group).unwrap();
    let bounds = |id: &str| {
        steps
            .iter()
            .find(|q| q.id == id)
            .unwrap()
            .selection_bounds()
    };
    assert_eq!(bounds("targets"), Some(1..=2));
    assert_eq!(bounds("labels"), Some(0..=2));
    assert_eq!(bounds("text"), None);
    let answer = |targets: Value| json!({"action":"accept","content":{"targets":targets}});
    for invalid in [json!([]), json!(["a", "b", "c"]), json!(["b", "b"])] {
        assert!(client.answer_form(key, session, &answer(invalid)).is_err());
        assert!(client.form(key, session).is_some());
    }
    let valid = answer(json!(["b", "c"]));
    let sent = client.answer_form(key, session, &valid).unwrap();
    assert_eq!(sent["result"]["content"], valid["content"]);
    assert!(client.form(key, session).is_none());
}

#[test]
fn an_unsupported_schema_retains_raw_control_without_a_typed_answer() {
    let mut client = connected(json!({}));
    let key = form(&mut client, &json!({"a":{"type":"object"}}), &json!([]));
    assert!(client.form(key, Some("s")).is_none());
    assert!(
        client
            .answer_form(key, Some("s"), &json!({"action":"accept"}))
            .is_err()
    );
    assert_eq!(
        client.reply(key, Ok(json!({"action":"decline"}))).unwrap()["id"],
        "request"
    );
}
