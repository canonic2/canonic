//! One trusted synthetic model and a fresh private database for each case.
use super::{Event, Path, Process, Value, fs, prompt::limits};
use canonic_agent_kit::{
    acp::{Content, UpdateKind},
    opencode::acp::interaction::{Decision, Permission, Question, Reply},
};
use serde_json::json;
use std::collections::BTreeSet;

fn write_reply(event: &Event, session: &str, path: &Path, action: Decision) -> (u128, Value) {
    let request = Permission::parse(event, session).expect("permission scope");
    assert!(request.child().is_none() && request.options().len() == 3);
    let content = request.tool()["content"]
        .as_array()
        .expect("permission preview");
    let mut diffs = content.iter().filter(|part| part["type"] == "diff");
    let diff = diffs.next().expect("expected one diff");
    assert!(diffs.next().is_none());
    let target = Path::new(diff["path"].as_str().expect("change target"));
    assert!(
        target == path || Some(target.as_os_str()) == path.file_name(),
        "unrecognized target"
    );
    assert!(
        diff["newText"] == "approved example\n"
            && diff["oldText"].as_str().is_none_or(str::is_empty)
    );
    request.answer(action).unwrap()
}

fn form_reply(event: &Event, session: &str, calls: &BTreeSet<String>) -> (u128, Value) {
    let question = Question::parse(event, session).unwrap_or_else(|error| {
        let Event::Request { params, .. } = event else {
            panic!("unexpected question event")
        };
        let schema = &params["requestedSchema"];
        let fields = schema["properties"].as_object().expect("form fields");
        let shape = |value: &Value| {
            value.as_object().map(|v| {
                v.keys()
                    .map(|key| match key.as_str() {
                        "type"
                        | "title"
                        | "description"
                        | "oneOf"
                        | "anyOf"
                        | "enum"
                        | "items"
                        | "properties"
                        | "required"
                        | "additionalProperties"
                        | "default"
                        | "minItems"
                        | "maxItems"
                        | "minLength"
                        | "maxLength"
                        | "uniqueItems"
                        | "const"
                        | "format"
                        | "enumNames"
                        | "$schema" => key.clone(),
                        _ => "other".into(),
                    })
                    .collect::<Vec<_>>()
            })
        };
        for field in fields.values() {
            eprintln!(
                "form shape {:?} {:?} {:?} {:?}",
                shape(field),
                shape(&field["items"]),
                shape(&field["oneOf"][0]),
                shape(&field["items"]["anyOf"][0])
            );
        }
        panic!("form {error:?}, root {:?}", shape(schema));
    });
    assert!(question.tool().is_some_and(|call| calls.contains(call)));
    let form = question.form();
    let fields = form["params"]["requestedSchema"]["properties"]
        .as_object()
        .unwrap();
    let single = fields
        .iter()
        .find(|(_, f)| f["oneOf"][0]["const"] == "north")
        .unwrap()
        .0;
    let multi = fields
        .iter()
        .find(|(_, f)| f["items"]["anyOf"][0]["const"] == "blue")
        .unwrap()
        .0;
    assert_eq!(fields.len(), 4);
    let content = json!({
        (single):"north",(format!("{single}_custom")):"custom-first",
        (multi):["blue"],(format!("{multi}_custom")):"custom-second"
    });
    question.answer(Reply::Submit(&content)).unwrap()
}

async fn run_turn(
    agent: &mut Process,
    session: &str,
    project: &Path,
    label: &str,
    choice: Option<Decision>,
) {
    let text = format!("acp-review-{label}");
    let path = project.join(format!("{label}.txt"));
    let mut calls = BTreeSet::new();
    let mut messages = String::new();
    let mut requests = 0;
    let mut turn = agent
        .begin(limits(), |client| {
            client.prompt(session, &[Content::Text(&text)])
        })
        .unwrap();
    loop {
        match turn.next().await.expect("review event") {
            Event::Update(update) => {
                assert!(update.session == session);
                match update.kind {
                    UpdateKind::Message => messages
                        .push_str(update.data["content"]["text"].as_str().unwrap_or_default()),
                    UpdateKind::Tool => {
                        calls.insert(update.data["toolCallId"].as_str().unwrap().to_owned());
                    }
                    _ => {}
                }
            }
            event @ Event::Request { .. } => {
                assert_eq!(requests, 0, "unexpected additional request");
                let (key, data) = if label == "form" {
                    form_reply(&event, session, &calls)
                } else {
                    assert!(!path.exists());
                    write_reply(&event, session, &path, choice.expect("saved grant"))
                };
                assert!(turn.pending(key));
                turn.answer(key, Ok(data)).await.unwrap();
                assert!(!turn.pending(key));
                requests += 1;
            }
            Event::Reply {
                result: Ok(body), ..
            } => {
                let stop = if label == "reject" {
                    "cancelled"
                } else {
                    "end_turn"
                };
                assert!(body["stopReason"] == stop, "unexpected stop at {label}");
                break;
            }
            Event::Reply { .. } => panic!("ACP review rejected at {label}"),
            Event::Notification { .. } => {}
        }
    }
    assert_eq!(requests, usize::from(label != "saved"));
    if label == "reject" {
        assert!(messages.is_empty() && !path.exists());
        return;
    }
    assert!(
        messages == "review complete",
        "unexpected final message at {label}"
    );
    if label == "form" {
        assert!(!path.exists());
    } else {
        assert!(fs::read(&path).is_ok_and(|v| v == b"approved example\n"));
    }
}

pub(super) async fn permissions(agent: &mut Process, project: &Path, session: &str) {
    for (label, decision) in [
        ("once", Some(Decision::AllowOnce)),
        ("reject", Some(Decision::Reject)),
        ("always", Some(Decision::AllowAlways)),
        ("saved", None),
    ] {
        eprintln!("approval step {label}");
        run_turn(agent, session, project, label, decision).await;
    }
}

pub(super) async fn questions(agent: &mut Process, project: &Path, session: &str) {
    run_turn(agent, session, project, "form", None).await;
}

pub(super) async fn concurrent(mut agent: Process, project: &Path, first: &str) {
    let (menu, _) = super::open(&mut agent, project).await;
    let other = menu.session();
    assert_ne!(first, other);
    let mut connection = agent.into_connection(limits()).unwrap();
    let stop = connection
        .request(|client| client.prompt(first, &[Content::Text("acp-review-reject")]))
        .await
        .unwrap();
    let keep = connection
        .request(|client| client.prompt(other, &[Content::Text("acp-review-once")]))
        .await
        .unwrap();
    let rejected = project.join("reject.txt");
    let approved = project.join("once.txt");
    let mut cancel = None;
    let mut grant = None;
    while cancel.is_none() || grant.is_none() {
        let event = connection
            .next()
            .await
            .expect("two live permission requests");
        match &event {
            Event::Request { params, .. } if params["sessionId"] == first => {
                let (key, _) = write_reply(&event, first, &rejected, Decision::Reject);
                assert!(cancel.replace(key).is_none());
            }
            Event::Request { .. } => {
                let answer = write_reply(&event, other, &approved, Decision::AllowOnce);
                assert!(grant.replace(answer).is_none());
            }
            Event::Notification { .. } | Event::Update(_) => {}
            Event::Reply { .. } => panic!("prompt ended before review"),
        }
    }
    let (live, answer) = grant.unwrap();
    assert!(!rejected.exists() && !approved.exists());
    connection.cancel_with_replies(first).await.unwrap();
    assert!(!connection.pending(cancel.unwrap()) && connection.pending(live));
    for (id, session, reason) in [(stop, first, "cancelled"), (keep, other, "end_turn")] {
        loop {
            match connection.next().await.expect("pending prompt") {
                Event::Reply {
                    id: got,
                    session: Some(owner),
                    method: "session/prompt",
                    result: Ok(body),
                } => {
                    assert_eq!(got, id);
                    assert!(owner == session && body["stopReason"] == reason);
                    break;
                }
                Event::Notification { .. } | Event::Update(_) => {}
                _ => panic!("unexpected event during cancellation"),
            }
        }
        if id == stop {
            assert!(connection.pending(live));
            assert!(!rejected.exists() && !approved.exists());
            connection.answer(live, Ok(answer.clone())).await.unwrap();
        }
    }
    assert!(connection.shutdown(limits()).await.unwrap().success());
    assert!(!rejected.exists());
    assert_eq!(fs::read(approved).unwrap(), b"approved example\n");
}
