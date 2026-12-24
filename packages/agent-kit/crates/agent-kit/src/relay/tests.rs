use super::*;
use super::{
    acp::{format_acp_response, parse_acp_request},
    adapter::MISMATCH,
    claude::{format_claude_response, parse_claude_request},
    codex::{format_codex_response, parse_codex_request},
};
use serde_json::json;
#[derive(Clone, Copy)]
enum TestKind {
    Codex,
    Claude,
}

fn form() -> Value {
    json!({"type":"object","properties":{
        "text":{"type":"string"},
        "one":{"type":"string","oneOf":[{"const":"a","title":"A"}]},
        "many":{"type":"array","items":{"type":"string","enum":["b","c"]}}
    },"required":["text","one","many"]})
}

fn request_frame(kind: TestKind, url: bool) -> Value {
    let params = if url {
        json!({"mode":"url","message":"Connect account","url":"https://example.com/connect","elicitationId":"source-id"})
    } else {
        json!({"mode":"form","message":"Choose settings","requestedSchema":form()})
    };
    match kind {
        TestKind::Codex => {
            let mut params = params;
            params["threadId"] = json!("session");
            params["turnId"] = json!("turn");
            params["serverName"] = json!("acme");
            json!({"method":"mcpServer/elicitation/request","id":7,"params":params})
        }
        TestKind::Claude => {
            let mut request = params;
            let schema = request.as_object_mut().unwrap().remove("requestedSchema");
            if let Some(schema) = schema {
                request["requested_schema"] = schema;
            }
            request["subtype"] = json!("elicitation");
            request["mcp_server_name"] = json!("acme");
            json!({"type":"control_request","request_id":"7","request":request})
        }
    }
}

fn outcome(kind: TestKind, frame: &Value) -> &Value {
    match kind {
        TestKind::Codex => &frame["result"],
        TestKind::Claude => &frame["response"]["response"],
    }
}

fn parse_for(
    kind: TestKind,
    frame: &Value,
    session: &str,
    turn: Option<&str>,
) -> std::result::Result<(Source, canonic_mcp_kit::elicitation::Request), &'static str> {
    match kind {
        TestKind::Codex => {
            let id = frame.get("id").unwrap().clone();
            let (q, reply) = parse_codex_request(frame, session, turn, "execution", "parent-url")?;
            Ok((Source { id, reply }, q))
        }
        TestKind::Claude => {
            let id = frame.get("request_id").unwrap().clone();
            let (q, reply) = parse_claude_request(
                frame,
                session,
                "execution",
                "parent-url",
                ClaudeInputs::default(),
            )?;
            Ok((Source { id, reply }, q))
        }
    }
}

fn format_for(kind: TestKind, source: Source, answer: &Response) -> Value {
    match kind {
        TestKind::Codex => format_codex_response(&source, answer),
        TestKind::Claude => format_claude_response(source, answer),
    }
}

#[test]
fn genuine_mcp_forms_and_urls_keep_typed_answers_on_both_hosts() {
    for kind in [TestKind::Codex, TestKind::Claude] {
        for url in [false, true] {
            let frame = request_frame(kind, url);
            let id = match kind {
                TestKind::Codex => frame.get("id").unwrap(),
                TestKind::Claude => frame.get("request_id").unwrap(),
            };
            for action in ["accept", "decline", "cancel"] {
                let (source, question) = parse_for(kind, &frame, "session", Some("turn")).unwrap();
                let mut answer = json!({"action":action});
                if action == "accept" && !url {
                    answer["content"] = json!({"text":"  exact  ","one":"a","many":["c","b"]});
                }
                let response = format_for(kind, source, &question.answer(&answer).unwrap());
                assert_eq!(outcome(kind, &response), &answer);
                assert_eq!(
                    match kind {
                        TestKind::Codex => &response["id"],
                        TestKind::Claude => &response["response"]["request_id"],
                    },
                    id
                );
                if !url {
                    assert!(
                        question
                            .answer(&json!({"action":"accept","content":{"text":"hello","one":"z","many":["b"]}}))
                            .is_err()
                    );
                }
            }
        }
    }
}

#[test]
fn codex_tool_confirmations_keep_the_mcp_wire_reply() {
    let mut frame = request_frame(TestKind::Codex, false);
    frame["params"]["requestedSchema"] = json!({"type":"object","properties":{}});
    let parse = |f: &Value| parse_for(TestKind::Codex, f, "session", Some("turn")).unwrap();
    assert_eq!(parse(&frame).0.reply.kind(), InputKind::Question);
    frame["params"]["_meta"] = json!({"tool_params":{"path":"acme.txt"}});
    let (source, question) = parse(&frame);
    assert_eq!(source.reply.kind(), InputKind::Approval);
    assert!(
        question.as_value()["params"]["message"]
            .as_str()
            .unwrap()
            .contains("acme.txt")
    );
    let answer = json!({"action":"decline"});
    let response = format_codex_response(&source, &question.answer(&answer).unwrap());
    assert_eq!(response["result"], answer);
    frame["params"]["requestedSchema"] = form();
    assert_eq!(parse(&frame).0.reply.kind(), InputKind::Question);
}

#[test]
fn native_approvals_apply_to_the_exact_operation_once() {
    let codex = json!({"id":8,"method":"item/commandExecution/requestApproval","params":{
        "threadId":"session","turnId":"turn","cwd":"/workspace","command":"printf Acme"}});
    let claude = json!({"type":"control_request","request_id":"8","request":{
        "subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"/workspace/example","content":"Acme"}}});
    for (kind, frame, text) in [
        (TestKind::Codex, codex, "printf Acme"),
        (TestKind::Claude, claude, "/workspace/example"),
    ] {
        for action in ["accept", "decline", "cancel"] {
            let (source, question) = parse_for(kind, &frame, "session", Some("turn")).unwrap();
            assert!(
                question.as_value()["params"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(text)
            );
            let reply = format_for(
                kind,
                source,
                &question.answer(&json!({"action":action})).unwrap(),
            );
            let reply = outcome(kind, &reply);
            match kind {
                TestKind::Codex => assert_eq!(reply, &json!({"decision":action})),
                TestKind::Claude if action == "accept" => assert_eq!(
                    reply,
                    &json!({"behavior":"allow","updatedInput":frame["request"]["input"]})
                ),
                TestKind::Claude => {
                    assert_eq!(reply["behavior"], "deny");
                    assert_eq!(reply["interrupt"], action == "cancel");
                    assert!(reply.get("updatedInput").is_none());
                }
            }
        }
    }
}

#[test]
fn acp_one_time_confirmations_require_unambiguous_ids_and_display_changed_files() {
    let mut frame = json!({"method":"session/request_permission","params":{
        "sessionId":"session","subject":{"type":"command","command":"acme"},
        "toolCall":{"title":"Review","locations":[{"path":"a"}],"content":[{"type":"diff","path":"b","newText":"change"}]},
        "options":[{"optionId":"once","kind":"allow_once"}]
    }});
    let parse = |frame: &Value| parse_acp_request("Acme", frame, "session", "exec", "url");
    let (request, _) = parse(&frame).unwrap();
    let view = request.as_value();
    let message = view["params"]["message"].as_str().unwrap();
    for detail in ["acme", r#""path":"a""#, r#""path":"b""#, "change"] {
        assert!(message.contains(detail));
    }
    for option in [
        json!({"optionId":"once","kind":"reject_once"}),
        json!({"optionId":"second","kind":"allow_once"}),
        json!({"optionId":"once","kind":"extension"}),
    ] {
        frame["params"]["options"] = json!([{"optionId":"once","kind":"allow_once"}, option]);
        assert!(parse(&frame).is_err());
    }
}

#[test]
fn acp_permissions_are_once_only_and_bind_session_identity() {
    let frame = json!({
        "jsonrpc": "2.0",
        "id": "perm-1",
        "method": "session/request_permission",
        "params": {
            "sessionId": "session",
            "toolCall": {
                "toolCallId": "call_1",
                "name": "run_command",
                "title": "echo Acme",
                "kind": "execute",
                "rawInput": {"CommandLine": "echo Acme"}
            },
            "options": [
                {"optionId": "always", "name": "Always", "kind": "allow_always"},
                {"optionId": "once", "name": "Allow", "kind": "allow_once"},
                {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
            ]
        }
    });
    assert!(matches!(
        parse_acp_request("Antigravity CLI", &frame, "other", "exec", "url"),
        Err(MISMATCH)
    ));
    for (action, expected) in [
        (
            "accept",
            json!({"outcome":{"outcome":"selected","optionId":"once"}}),
        ),
        (
            "decline",
            json!({"outcome":{"outcome":"selected","optionId":"deny"}}),
        ),
        ("cancel", json!({"outcome":{"outcome":"cancelled"}})),
    ] {
        let (question, reply) =
            parse_acp_request("Antigravity CLI", &frame, "session", "exec", "url").unwrap();
        assert!(
            question.as_value()["params"]["message"]
                .as_str()
                .unwrap()
                .contains("echo Acme")
        );
        let response = format_acp_response(
            Source {
                id: json!("perm-1"),
                reply,
            },
            &question.answer(&json!({"action":action})).unwrap(),
        );
        assert_eq!(response["id"], "perm-1");
        assert_eq!(response["result"], expected);
    }
    // Never fall back to allow_always when allow_once is absent.
    let mut always_only = frame.clone();
    always_only["params"]["options"] =
        json!([{"optionId": "always", "name": "Always", "kind": "allow_always"}]);
    assert!(parse_acp_request("Antigravity CLI", &always_only, "session", "exec", "url").is_err());

    // Form elicitation (Copilot CLI ask_user) preserves typed answers.
    let elicit = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "elicitation/create",
        "params": {
            "sessionId": "session",
            "mode": "form",
            "message": "Choose settings",
            "requestedSchema": form(),
        }
    });
    let (question, reply) =
        parse_acp_request("GitHub Copilot CLI", &elicit, "session", "exec", "url").unwrap();
    let answer = json!({"action":"accept","content":{"text":"ok","one":"a","many":["b"]}});
    let response = format_acp_response(
        Source {
            id: json!(9),
            reply,
        },
        &question.answer(&answer).unwrap(),
    );
    assert_eq!(response["id"], 9);
    assert_eq!(response["result"], answer);
}

#[test]
fn native_session_and_turn_mismatches_do_not_publish_a_prompt() {
    let codex = request_frame(TestKind::Codex, false);
    let mut claude = request_frame(TestKind::Claude, false);
    claude["session_id"] = json!("other");
    let mut conflicting = claude.clone();
    conflicting["session_id"] = json!("session");
    conflicting["request"]["session_id"] = json!("other");
    for (kind, frame, session, turn) in [
        (TestKind::Codex, &codex, "other", "turn"),
        (TestKind::Codex, &codex, "session", "other"),
        (TestKind::Claude, &claude, "session", "turn"),
        (TestKind::Claude, &conflicting, "session", "turn"),
    ] {
        assert!(matches!(
            parse_for(kind, frame, session, Some(turn)),
            Err(MISMATCH)
        ));
    }
}

#[test]
fn acp_oversized_permission_input_fails_instead_of_truncating() {
    let permission = |input: String| {
        json!({
            "jsonrpc": "2.0",
            "id": "perm-big",
            "method": "session/request_permission",
            "params": {
                "sessionId": "session",
                "toolCall": {
                    "toolCallId": "call_big",
                    "title": "run_command",
                    "kind": "execute",
                    "rawInput": {"command": input}
                },
                "options": [
                    {"optionId": "once", "name": "Allow", "kind": "allow_once"}
                ]
            }
        })
    };
    // Inputs above 2 KiB and within the 64 KiB cap must keep their full tail.
    let mut medium = "a".repeat(4 * 1024);
    medium.push_str(" VISIBLE_TAIL");
    let (question, _) = parse_acp_request(
        "Antigravity CLI",
        &permission(medium),
        "session",
        "exec",
        "url",
    )
    .unwrap();
    assert!(
        question.as_value()["params"]["message"]
            .as_str()
            .unwrap()
            .contains("VISIBLE_TAIL")
    );

    // Inputs above the 64 KiB relay cap fail cleanly instead of silently truncating.
    let mut oversized = "a".repeat(65 * 1024);
    oversized.push_str(" HIDDEN_TAIL");
    let big_frame = permission(oversized);
    assert!(parse_acp_request("Antigravity CLI", &big_frame, "session", "exec", "url").is_err());
}
#[test]
fn protocol_identity_and_launch_belong_to_the_selected_caller() {
    for provider in Provider::ALL {
        let (_, _, init) = Turn::start(
            provider,
            &Client {
                name: "acme",
                version: "2.1",
            },
            "action".into(),
            ProtocolStart {
                prompt: "hello".into(),
                model: None,
                resume: None,
                preceding: None,
                checkout: "/project".into(),
                measure: false,
            },
        );
        if provider == Provider::Claude {
            assert_eq!(init["request"]["subtype"], "initialize");
        } else {
            assert_eq!(
                init["params"]["clientInfo"],
                json!({"name":"acme","version":"2.1"})
            );
        }
        let args = launch_arguments(provider, None);
        match provider {
            Provider::Claude => assert!(args.contains(&"--permission-prompt-tool".to_owned())),
            Provider::Codex => assert_eq!(args, ["app-server", "--listen", "stdio://"]),
            Provider::Gemini | Provider::CopilotCli | Provider::Opencode | Provider::Agy => {
                let flag = match provider {
                    Provider::Gemini | Provider::CopilotCli => "--acp",
                    _ => "acp",
                };
                assert_eq!(args, [flag]);
                let expected = if provider == Provider::CopilotCli {
                    json!({"elicitation":{"form":{}}})
                } else {
                    json!({})
                };
                assert_eq!(init["params"]["clientCapabilities"], expected);
            }
        }
    }
}

#[test]
fn completion_retires_parked_questions_and_survives_connection_teardown() {
    let (mut turn, _, init) = Turn::start(
        Provider::Claude,
        &Client {
            name: "acme",
            version: "1",
        },
        "exec".into(),
        ProtocolStart {
            prompt: "hello".into(),
            model: None,
            resume: None,
            preceding: None,
            checkout: "/project".into(),
            measure: false,
        },
    );
    let mut form = request_frame(TestKind::Claude, false);
    form["request"]["requested_schema"] = json!({"type":"object", "properties":{}});
    for frame in [
        json!({"type":"control_response","response":{"request_id":init["request_id"],"subtype":"success"}}),
        json!({"type":"system","subtype":"init","session_id":"session"}),
        form,
    ] {
        turn.advance(Some(&frame), Instant::now(), |_| Ok(()))
            .expect("handshake");
    }
    let pending = turn.pending_input().unwrap();
    assert_eq!(pending.kind, InputKind::Question);
    assert!(pending.message().contains("Choose settings"));
    assert_eq!(turn.first_question().unwrap().0, pending.key);
    let result = json!({"type":"result","session_id":"session","is_error":false,"subtype":"success","result":"done"});
    assert_eq!(
        turn.advance(Some(&result), Instant::now(), |_| Ok(()))
            .expect("completion"),
        Some(Outcome::Completed)
    );
    assert!(turn.first_question().is_none());
    assert_eq!(turn.on_disconnect(), Some(Outcome::Completed));
    assert_eq!(turn.finish_on_stop(), Some(Outcome::Completed));
}

#[test]
fn declined_request_names_include_the_claude_tool() {
    assert_eq!(
        request_name(&json!({"request":{"subtype":"can_use_tool","tool_name":"Bash"}})),
        "can_use_tool Bash"
    );
}
