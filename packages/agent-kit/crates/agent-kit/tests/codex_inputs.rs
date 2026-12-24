//! Drive the actual foreground reader and turn with synthetic app-server frames.
#![cfg(feature = "relay")]

use canonic_agent_kit::{
    relay::{
        Client, CodexInputs, Delivery, HistoryImport, InputKind, Launch, LaunchOptions, Reader,
        Turn,
    },
    terminal::Provider,
};
use serde_json::{Value, json};
use std::{sync::mpsc, time::Instant};

#[path = "codex_inputs/approvals.rs"]
mod approvals;
#[path = "codex_inputs/project.rs"]
mod project;

fn drive(turn: &mut Turn, frame: &Value) -> Vec<Value> {
    let mut sent = Vec::new();
    turn.advance(Some(frame), Instant::now(), |out| {
        sent.push(out.clone());
        Ok(())
    })
    .expect("provider frame");
    sent
}

fn launch(inputs: CodexInputs) -> (Turn, Reader) {
    configured(inputs, None)
}

fn configured(
    inputs: CodexInputs,
    scopes: Option<&[canonic_agent_kit::codex::approvals::Scope]>,
) -> (Turn, Reader) {
    configured_thread(inputs, scopes, "thread")
}

fn configured_thread(
    inputs: CodexInputs,
    scopes: Option<&[canonic_agent_kit::codex::approvals::Scope]>,
    thread: &str,
) -> (Turn, Reader) {
    let launch = Launch::new(Provider::Codex, "request", LaunchOptions::default())
        .expect("launch")
        .codex_inputs(inputs)
        .expect("codex");
    let launch = match scopes {
        Some(scopes) => launch.codex_approvals(scopes).expect("scopes"),
        None => launch,
    };
    let (mut turn, reader, init) = launch.start(
        &Client {
            name: "test",
            version: "1",
        },
        "job".into(),
        "/test".into(),
    );
    assert_eq!(
        init["params"]["capabilities"]["experimentalApi"].as_bool(),
        inputs.tool_questions.then_some(true)
    );
    for frame in [
        json!({"id":1,"result":{}}),
        json!({"id":2,"result":{"thread":{"id":thread}}}),
        json!({"id":3,"result":{"turn":{"id":"turn"}}}),
    ] {
        drive(&mut turn, &frame);
    }
    (turn, reader)
}

fn asynchronous(item: &str) -> Value {
    json!({"method":"item/completed","params":{"threadId":"thread","turnId":"turn",
      "item":{"type":"agentMessage","id":item,"delivery":"async","text":"Separate question",
        "questions":[{"title":"Branch?","options":["main","dev"]},{"title":"Notes?","options":null}]}}})
}

#[test]
fn async_questions_remain_actionable_after_completion_without_holding_the_turn() {
    let (mut turn, _) = launch(CodexInputs::default());
    let mut other = asynchronous("foreign");
    other["params"]["threadId"] = json!("different");
    drive(&mut turn, &other);
    drive(
        &mut turn,
        &json!({"method":"item/completed","params":{"threadId":"thread","turnId":"turn",
        "item":{"type":"agentMessage","text":"Final answer"}}}),
    );
    for id in ["one", "one", "two"] {
        assert_eq!(drive(&mut turn, &asynchronous(id)), [] as [Value; 0]);
    }
    assert!(turn.questions().is_none());
    assert!(turn.pending_input().is_none());
    assert_eq!(turn.async_questions().len(), 2);
    let offered = &turn.async_questions()[0];
    assert_eq!(offered.origin(), ("thread", "turn", "one"));
    assert_eq!(
        offered.questions()[0].options.as_ref().unwrap(),
        &["main", "dev"]
    );
    assert_eq!(offered.questions()[1].title, "Notes?");
    let key = offered.key().to_owned();
    drive(
        &mut turn,
        &json!({"method":"turn/completed","params":{"threadId":"thread","turn":{"id":"turn","status":"completed"}}}),
    );
    assert!(turn.resumable().is_some());
    assert_eq!(turn.text(), "Final answer");
    assert!(turn.steer_question(&key, "unchanged").unwrap().is_none());
    assert!(turn.dismiss_question(&key));
    assert!(!turn.dismiss_question(&key));
    assert_eq!(turn.async_questions()[0].delivery(), Delivery::Dismissed);
    assert_eq!(turn.async_questions()[1].delivery(), Delivery::Pending);
}

#[test]
fn async_question_steering_is_once_only_and_requires_a_matching_acknowledgement() {
    let (mut turn, _) = launch(CodexInputs::default());
    for (index, (reply, expected)) in [
        (json!({"result":{"turnId":"turn"}}), Delivery::Steered),
        (
            json!({"error":{"code":-32000,"message":"private"}}),
            Delivery::Rejected,
        ),
        (json!({"result":{"turnId":"wrong"}}), Delivery::Unconfirmed),
        (json!(null), Delivery::Unconfirmed),
    ]
    .into_iter()
    .enumerate()
    {
        drive(&mut turn, &asynchronous(&index.to_string()));
        let key = turn.async_questions()[index].key().to_owned();
        assert!(turn.steer_question(&key, " ").is_err());
        let frame = turn.steer_question(&key, "  dev  ").unwrap().unwrap();
        assert_eq!(frame["method"], "turn/steer");
        assert_eq!(
            frame["params"],
            json!({"threadId":"thread","expectedTurnId":"turn",
            "input":[{"type":"text","text":"  dev  ","text_elements":[]}]})
        );
        drive(
            &mut turn,
            &json!({"id":"foreign","result":{"turnId":"turn"}}),
        );
        assert_eq!(
            turn.async_questions()[index].delivery(),
            Delivery::Unconfirmed
        );
        if !reply.is_null() {
            let mut ack = reply;
            ack["id"] = frame["id"].clone();
            drive(&mut turn, &ack);
        }
        assert_eq!(turn.async_questions()[index].delivery(), expected);
        assert!(!turn.dismiss_question(&key));
        assert!(turn.steer_question(&key, "again").unwrap().is_none());
    }
}

#[test]
fn async_question_conflicts_and_oversized_sets_fail_without_revealing_content() {
    for replacement in [json!("private"), json!("private".repeat(10_000)), json!("")] {
        let (mut turn, _) = launch(CodexInputs::default());
        drive(&mut turn, &asynchronous("same"));
        let mut changed = asynchronous("same");
        changed["params"]["item"]["questions"][0]["title"] = replacement;
        let err = turn
            .advance(Some(&changed), Instant::now(), |_| panic!("no reply"))
            .unwrap_err();
        assert!(!err.to_string().contains("private"));
    }
}

#[test]
fn mcp_startup_follows_thread_binding_and_independent_registration_recovery() {
    let (mut turn, _, _) = Launch::new(Provider::Codex, "request", LaunchOptions::default())
        .expect("launch")
        .start(
            &Client {
                name: "test",
                version: "1",
            },
            "job".into(),
            "/test".into(),
        );
    let notice = |thread: &str, env: &str, state: &str| {
        json!({
            "method":"mcpServer/startupStatus/updated",
            "params":{"name":"work","environmentId":env,"threadId":thread,"status":state,
                "error":"The work MCP server is not logged in. Run `codex mcp login work`. private"}
        })
    };
    drive(&mut turn, &json!({"id":1,"result":{}}));
    for thread in ["other", "thread"] {
        drive(&mut turn, &notice(thread, "dev", "failed"));
    }
    assert_eq!(turn.mcp_startup_failures(), &[]);
    drive(
        &mut turn,
        &json!({"id":2,"result":{"thread":{"id":"thread"}}}),
    );
    assert_eq!(turn.mcp_startup_failures().len(), 1);
    assert!(turn.mcp_startup_failures()[0].needs_sign_in);
    drive(&mut turn, &json!({"id":3,"result":{"turn":{"id":"turn"}}}));
    let mut failed = notice("thread", "local", "failed");
    failed["params"]["error"] = json!("private transport error");
    drive(&mut turn, &failed);
    drive(&mut turn, &failed);
    drive(&mut turn, &notice("thread", "dev", "starting"));
    drive(&mut turn, &notice("other", "local", "ready"));
    let failures = turn.mcp_startup_failures();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].environment.as_deref(), Some("local"));
    assert!(!failures[0].needs_sign_in);
    assert!(!format!("{failures:?}").contains("private"));
    drive(&mut turn, &notice("thread", "local", "ready"));
    assert_eq!(turn.mcp_startup_failures(), &[]);
    assert_eq!(turn.text(), "");
}

#[test]
fn stopping_the_first_message_does_not_imply_a_history_transfer() {
    let (mut turn, _) = launch(CodexInputs::default());
    assert_eq!(turn.history_import(), None);
    assert!(turn.finish_on_stop().is_none());
    drive(&mut turn, &json!({"id":6,"result":{}}));
    drive(
        &mut turn,
        &json!({"method":"turn/completed","params":{
        "threadId":"thread","turn":{"id":"turn","status":"interrupted"}}}),
    );
    assert_eq!(turn.history_import(), None);
    assert!(turn.resumable().is_none());
}

#[test]
fn history_write_needs_a_positive_receipt_before_any_turn_start() {
    use canonic_agent_kit::codex::{history::Injection, workspace::Controls};
    for reply in [
        json!({"id":6,"result":{}}),
        json!({"id":6,"error":{"message":"private text"}}),
        json!({"id":6,"result":null}),
        json!({"id":6,"result":{},"error":{}}),
    ] {
        let item = json!({"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":"earlier"}]});
        let batch = Injection::native(vec![item.clone()], 512).unwrap();
        let controls = Controls::default().with_history(batch.clone()).unwrap();
        assert!(controls.clone().with_history(batch).is_err());
        let (mut turn, _, _) = Launch::new(Provider::Codex, "request", LaunchOptions::default())
            .unwrap()
            .codex_workspace(controls)
            .unwrap()
            .start(
                &Client {
                    name: "test",
                    version: "1",
                },
                "job".into(),
                "/test".into(),
            );
        drive(&mut turn, &json!({"id":1,"result":{}}));
        assert_eq!(turn.history_import(), None);
        let sent = drive(
            &mut turn,
            &json!({"id":2,"result":{"thread":{"id":"thread"}}}),
        );
        assert_eq!(
            sent,
            [json!({"id":6,"method":"thread/inject_items",
            "params":{"threadId":"thread","items":[item]}})]
        );
        assert_eq!(
            turn.history_import(),
            Some(HistoryImport::Unconfirmed { items: 1 })
        );
        assert_eq!(
            drive(&mut turn, &json!({"id":7,"result":{}})),
            Vec::<Value>::new()
        );
        let mut sent = Vec::new();
        let result = turn.advance(Some(&reply), Instant::now(), |value| {
            sent.push(value.clone());
            Ok(())
        });
        if reply == json!({"id":6,"result":{}}) {
            result.unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["method"], "turn/start");
            assert_eq!(sent[0]["params"]["input"][0]["text"], "request");
            assert_eq!(drive(&mut turn, &reply), Vec::<Value>::new());
            assert_eq!(
                turn.history_import(),
                Some(HistoryImport::Confirmed { items: 1 })
            );
        } else {
            assert!(!result.unwrap_err().to_string().contains("private text"));
            assert_eq!(sent, Vec::<Value>::new());
            assert_eq!(
                turn.history_import(),
                Some(HistoryImport::Unconfirmed { items: 1 })
            );
        }
    }
}

#[test]
fn a_failed_pipe_leaves_the_history_receipt_independent_of_the_prompt() {
    use canonic_agent_kit::codex::{history::Injection, workspace::Controls};
    for fail_prompt in [false, true] {
        let batch = Injection::native(
            vec![json!({"type":"message","role":"user",
            "content":[{"type":"input_text","text":"earlier"}]})],
            512,
        )
        .unwrap();
        let (mut turn, _, _) = Launch::new(Provider::Codex, "request", LaunchOptions::default())
            .unwrap()
            .codex_workspace(Controls::default().with_history(batch).unwrap())
            .unwrap()
            .start(
                &Client {
                    name: "test",
                    version: "1",
                },
                "job".into(),
                "/test".into(),
            );
        drive(&mut turn, &json!({"id":1,"result":{}}));
        let bound = json!({"id":2,"result":{"thread":{"id":"thread"}}});
        let receipt = json!({"id":6,"result":{}});
        let (event, method, expected) = if fail_prompt {
            drive(&mut turn, &bound);
            (
                &receipt,
                "turn/start",
                HistoryImport::Confirmed { items: 1 },
            )
        } else {
            (
                &bound,
                "thread/inject_items",
                HistoryImport::Unconfirmed { items: 1 },
            )
        };
        assert!(
            turn.advance(Some(event), Instant::now(), |frame| {
                assert_eq!(frame["method"], method);
                Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into())
            })
            .is_err()
        );
        assert!(turn.on_disconnect().is_none());
        assert_eq!(turn.history_import(), Some(expected));
    }
}

fn ask() -> Value {
    json!({"id":9,"method":"item/tool/requestUserInput","params":{
        "threadId":"thread","turnId":"turn","itemId":"call","autoResolutionMs":5000,
        "questions":[
            {"id":"choice","isSecret":false,"header":"Mode","question":"Which run?",
             "options":[{"label":"fast","description":"Skip optional tasks"},{"label":"full","description":"Run all"}]},
            {"id":"name","header":"Name","question":"Which name?","isSecret":false,"isOther":true,
             "options":[{"label":"example","description":"Suggested name"}]},
            {"id":"notes","header":"Instructions","question":"Anything else?","options":null}
        ]
    }})
}

fn change(method: &str) -> Value {
    json!({"method":method,"params":{"threadId":"thread","turnId":"turn","item":{
        "type":"fileChange","id":"edit","status":"inProgress","changes":[
            {"path":"guide.md","kind":{"type":"update","move_path":"help.md"},"diff":"-old\n+new"}
        ]
    }}})
}

fn approval() -> Value {
    json!({"id":"approve","method":"item/fileChange/requestApproval","params":{
        "threadId":"thread","turnId":"turn","itemId":"edit","reason":"Update help","grantRoot":"/test"
    }})
}

fn files() -> CodexInputs {
    CodexInputs {
        file_changes: true,
        tool_questions: false,
    }
}

fn tools() -> CodexInputs {
    CodexInputs {
        file_changes: false,
        tool_questions: true,
    }
}

#[test]
fn requests_require_opt_in_and_do_not_apply_to_other_protocols() {
    let (mut turn, _) = launch(CodexInputs::default());
    drive(&mut turn, &change("item/started"));
    for frame in [ask(), approval()] {
        assert!(drive(&mut turn, &frame)[0]["error"].is_object());
    }
    assert_eq!(turn.declined_total(), 2);
    assert!(turn.first_question().is_none());
    assert!(
        Launch::new(Provider::Claude, "request", LaunchOptions::default())
            .unwrap()
            .codex_inputs(files())
            .is_err()
    );
}

#[test]
fn tool_fields_validate_choices_preserve_custom_answers_and_only_settle_once() {
    let (mut turn, _) = launch(tools());
    drive(&mut turn, &ask());
    let pending = turn.pending_input().unwrap();
    assert_eq!(pending.kind, InputKind::Question);
    assert!(pending.message().contains("5000"));
    let key = pending.key.to_owned();
    let schema = &pending.request.as_value()["params"]["requestedSchema"];
    assert!(
        schema["properties"]["choice"]["description"]
            .as_str()
            .unwrap()
            .contains("Skip optional tasks")
    );
    let mut answer =
        json!({"action":"accept","content":{"choice":"invalid","name":"mine","notes":"ok"}});
    assert!(pending.request.answer(&answer).is_err());
    answer["content"]["choice"] = json!("fast");
    let validated = pending.request.answer(&answer).unwrap();
    let result = turn.settle(&key, &validated).unwrap();
    assert_eq!(
        result,
        json!({"id":9,"result":{"answers":{
            "choice":{"answers":["fast"]},"name":{"answers":["mine"]},"notes":{"answers":["ok"]}
        }}})
    );
    assert!(turn.settle(&key, &validated).is_none());
}

#[test]
fn malformed_secret_and_unbound_requests_never_reach_the_host() {
    for (pointer, invalid) in [
        ("/params/questions/0/isSecret", json!(true)),
        ("/params/questions/1/id", json!("choice")),
        ("/params/questions/0/options/0/label", json!("full")),
        ("/params/threadId", json!("other")),
        ("/params/turnId", json!(null)),
        ("/params/itemId", json!("")),
    ] {
        let (mut turn, _) = launch(tools());
        let mut request = ask();
        *request
            .pointer_mut(pointer)
            .unwrap_or_else(|| panic!("missing {pointer}")) = invalid;
        let sent = drive(&mut turn, &request);
        assert!(sent[0]["error"].is_object());
        assert!(!sent[0].to_string().contains("Which"));
        assert!(turn.first_question().is_none());
    }
}

#[test]
fn dismissals_and_native_withdrawal_do_not_invent_answers() {
    let (mut turn, _) = launch(tools());
    drive(&mut turn, &ask());
    let (key, request) = turn.first_question().unwrap();
    let key = key.to_owned();
    let answer = request.answer(&json!({"action":"cancel"})).unwrap();
    assert_eq!(
        turn.settle(&key, &answer).unwrap(),
        json!({"id":9,"result":{"answers":{}}})
    );
    let mut again = ask();
    again["id"] = json!(10);
    drive(&mut turn, &again);
    let key = turn.first_question().unwrap().0.to_owned();
    drive(
        &mut turn,
        &json!({"method":"serverRequest/resolved","params":{"threadId":"thread","requestId":10}}),
    );
    assert!(turn.settle(&key, &answer).is_none());
}

#[test]
fn file_decisions_require_a_matching_proposal_and_cannot_be_replayed() {
    for decision in ["accept", "decline", "cancel"] {
        let (mut turn, reader) = launch(files());
        let (tx, rx) = mpsc::sync_channel(3);
        let stream = format!("{}\n{}\n", change("item/started"), approval());
        reader.read(stream.as_bytes(), &tx);
        drop(tx);
        for received in rx {
            drive(&mut turn, &received.unwrap().frame);
        }
        let pending = turn.pending_input().unwrap();
        assert_eq!(pending.kind, InputKind::Approval);
        let message = pending.message();
        for detail in [
            "guide.md",
            "help.md",
            "-old",
            "+new",
            "Update help",
            "/test",
        ] {
            assert!(message.contains(detail));
        }
        let answer = pending.request.answer(&json!({"action":decision})).unwrap();
        let key = pending.key.to_owned();
        assert_eq!(
            turn.settle(&key, &answer).unwrap(),
            json!({"id":"approve","result":{"decision":decision}})
        );
        let mut replay = approval();
        replay["id"] = json!("another");
        assert!(drive(&mut turn, &replay)[0]["error"].is_object());
        assert!(turn.first_question().is_none());
    }
}

#[test]
fn mismatched_oversized_and_completed_edits_cannot_be_approved() {
    for (pointer, bad) in [
        ("/params/item/id", json!("other")),
        ("/params/turnId", json!("another")),
        ("/params/threadId", json!("another")),
        ("/params/item/changes/0/diff", json!("x".repeat(17_000))),
        ("/params/item/changes/0/kind/type", json!("unknown")),
    ] {
        let (mut turn, _) = launch(files());
        let mut event = change("item/started");
        *event.pointer_mut(pointer).unwrap() = bad;
        drive(&mut turn, &event);
        assert!(drive(&mut turn, &approval())[0]["error"].is_object());
        assert!(turn.first_question().is_none());
    }
    let (mut turn, _) = launch(files());
    drive(&mut turn, &change("item/started"));
    drive(&mut turn, &approval());
    let (key, request) = turn.first_question().unwrap();
    let answer = request.answer(&json!({"action":"accept"})).unwrap();
    let key = key.to_owned();
    drive(&mut turn, &change("item/completed"));
    assert!(turn.settle(&key, &answer).is_none());
}
