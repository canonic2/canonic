//! Foreground Claude interaction through the public stream-JSON adapter.
#![cfg(feature = "relay")]

use canonic_agent_kit::{
    relay::{
        ClaudeInputs, ClaudePlans, ClaudeQuestions, Client, InputKind, Launch, LaunchOptions, Turn,
    },
    terminal::Provider,
};
use serde_json::{Value, json};
use std::time::Instant;

fn drive(turn: &mut Turn, frame: &Value) -> Vec<Value> {
    let mut sent = Vec::new();
    turn.advance(Some(frame), Instant::now(), |out| {
        sent.push(out.clone());
        Ok(())
    })
    .expect("advance Claude relay");
    sent
}

fn start(inputs: ClaudeInputs) -> Turn {
    let launch = Launch::new(Provider::Claude, "Review Acme", LaunchOptions::default())
        .expect("prepare Claude launch")
        .claude_inputs(inputs)
        .expect("set Claude inputs");
    let (mut turn, _reader, _) = launch.start(
        &Client {
            name: "test",
            version: "1",
        },
        "job".into(),
        "/test".into(),
    );
    let prompt = drive(
        &mut turn,
        &json!({"type":"control_response","response":{
        "request_id":"initialize","subtype":"success"}}),
    );
    assert_eq!(prompt[0]["message"]["content"], "Review Acme");
    drive(
        &mut turn,
        &json!({"type":"system","subtype":"init","session_id":"acme"}),
    );
    turn
}

fn request(id: &str, tool: &str, input: &Value) -> Value {
    json!({"type":"control_request","request_id":id,"session_id":"acme",
        "request":{"subtype":"can_use_tool","tool_name":tool,"input":input,"tool_use_id":"tool"}})
}

fn ask(id: &str) -> Value {
    let options = json!([
        {"label":"One","description":"First","preview":"<b>example</b>"},
        {"label":"Two","description":"Second"}
    ]);
    request(
        id,
        "AskUserQuestion",
        &json!({"questions":[
            {"question":"First?","header":"Start","multiSelect":false,"options":options},
            {"question":"Which ones?","header":"All","multiSelect":true,"options":options}
        ]}),
    )
}

fn answer(turn: &mut Turn, value: &Value) -> Value {
    let (key, request) = turn.first_question().expect("pending Claude input");
    let key = key.to_owned();
    let response = request.answer(value).expect("valid input");
    let wire = turn.settle(&key, &response).expect("first reply");
    assert!(turn.settle(&key, &response).is_none());
    assert_eq!(wire["response"]["subtype"], "success");
    assert_eq!(wire["response"]["response"]["toolUseID"], "tool");
    wire["response"]["response"].clone()
}

fn choices() -> ClaudeInputs {
    ClaudeInputs {
        questions: ClaudeQuestions::Choices,
        plans: ClaudePlans::Off,
    }
}

#[test]
fn choices_are_typed_and_returned_under_the_exact_question_text() {
    let mut turn = start(choices());
    let frame = ask("first");
    assert_eq!(drive(&mut turn, &frame), [] as [Value; 0]);
    let input = turn.pending_input().unwrap();
    assert_eq!(input.kind, InputKind::Question);
    let schema = &input.request.as_value()["params"]["requestedSchema"];
    assert_eq!(schema["properties"]["q1"]["enum"], json!(["One", "Two"]));
    assert!(
        schema["properties"]["q2"]["description"]
            .as_str()
            .unwrap()
            .contains("First")
    );
    for content in [
        json!({"q1":"One"}),
        json!({"q1":"other","q2":["Two"]}),
        json!({"q1":"One","q2":[]}),
        json!({"q1":"One","q2":["One","One"]}),
        json!({"q1":"One","q2":"Two"}),
    ] {
        assert!(
            input
                .request
                .answer(&json!({"action":"accept","content":content}))
                .is_err()
        );
    }
    let reply = answer(
        &mut turn,
        &json!({"action":"accept","content":{"q1":"One","q2":["Two","One"]}}),
    );
    assert_eq!(reply["behavior"], "allow");
    assert_eq!(
        reply["updatedInput"]["questions"],
        frame["request"]["input"]["questions"]
    );
    assert_eq!(
        reply["updatedInput"]["answers"],
        json!({"First?":"One","Which ones?":["Two","One"]})
    );
}

#[test]
fn optional_text_and_withdrawal_preserve_the_owning_request() {
    let mut turn = start(ClaudeInputs {
        questions: ClaudeQuestions::Text,
        ..choices()
    });
    drive(&mut turn, &ask("cancel"));
    let (key, input) = turn.first_question().unwrap();
    let key = key.to_owned();
    let decline = input.answer(&json!({"action":"decline"})).unwrap();
    drive(&mut turn, &ask("stay"));
    drive(
        &mut turn,
        &json!({"type":"control_cancel_request","request_id":"cancel","session_id":"other"}),
    );
    assert_eq!(turn.first_question().unwrap().0, key);
    drive(
        &mut turn,
        &json!({"type":"control_cancel_request","request_id":"cancel"}),
    );
    assert!(turn.settle(&key, &decline).is_none());
    let result = answer(
        &mut turn,
        &json!({"action":"accept","content":{"q1":"Custom","q2":"One, Two"}}),
    );
    assert_eq!(result["updatedInput"]["answers"]["First?"], "Custom");
    assert_eq!(result["updatedInput"]["answers"]["Which ones?"], "One, Two");
    drive(&mut turn, &ask("last"));
    let result = answer(&mut turn, &json!({"action":"cancel"}));
    assert_eq!(result["behavior"], "deny");
    assert_eq!(result["interrupt"], true);
}

#[test]
fn capture_returns_feedback_without_allowing_a_plan_exit() {
    let input =
        json!({"plan":"Review Acme","allowedPrompts":[{"tool":"Bash","prompt":"run tests"}]});
    let mut turn = start(ClaudeInputs {
        plans: ClaudePlans::Capture,
        ..choices()
    });
    drive(&mut turn, &request("plan", "ExitPlanMode", &input));
    let prompt = turn.pending_input().unwrap();
    assert_eq!(prompt.kind, InputKind::Approval);
    assert!(prompt.message().contains("run tests"));
    let allow = json!({"action":"accept","content":{"decision":"exit"}});
    assert!(prompt.request.answer(&allow).is_err());
    let reply = answer(
        &mut turn,
        &json!({"action":"accept","content":{"feedback":"Wait for review"}}),
    );
    assert_eq!(reply["behavior"], "deny");
    assert_eq!(reply["message"], "Wait for review");
    assert!(reply.get("updatedInput").is_none());

    let mut turn = start(ClaudeInputs {
        plans: ClaudePlans::Review,
        ..choices()
    });
    drive(&mut turn, &request("stay", "ExitPlanMode", &input));
    let reply = answer(
        &mut turn,
        &json!({"action":"accept","content":{"decision":"stay"}}),
    );
    assert_eq!(reply["behavior"], "deny");
    drive(&mut turn, &request("yes", "ExitPlanMode", &input));
    let reply = answer(&mut turn, &allow);
    assert_eq!(reply["behavior"], "allow");
    assert_eq!(reply["updatedInput"], input);
    assert!(reply.get("updatedPermissions").is_none());
}

#[test]
fn disabled_invalid_or_foreign_questions_cannot_become_permissions() {
    assert!(
        Launch::new(Provider::Codex, "Acme", LaunchOptions::default())
            .unwrap()
            .claude_inputs(choices())
            .is_err()
    );
    let mut turn = start(ClaudeInputs::default());
    assert_eq!(
        drive(&mut turn, &ask("off"))[0]["response"]["subtype"],
        "error"
    );
    let mut turn = start(choices());
    let mut foreign = ask("foreign");
    foreign["request"]["session_id"] = json!("other");
    let mut duplicate = ask("duplicate");
    duplicate["request"]["input"]["questions"][1]["question"] = json!("First?");
    let mut secret = ask("secret");
    secret["request"]["input"]["questions"][0]["isSecret"] = json!(true);
    let mut repeated = ask("labels");
    repeated["request"]["input"]["questions"][0]["options"][1]["label"] = json!("One");
    let mut oversized = ask("long");
    oversized["request"]["input"]["questions"][0]["question"] = json!("x".repeat(66_000));
    for frame in [
        foreign,
        duplicate,
        secret,
        repeated,
        oversized,
        request("plan", "ExitPlanMode", &json!({"plan":"x"})),
    ] {
        let reply = drive(&mut turn, &frame);
        assert_eq!(reply[0]["response"]["subtype"], "error");
        assert!(turn.first_question().is_none());
    }
    assert_eq!(turn.declined_total(), 6);
}
