use super::*;
use crate::{
    execution::process::terminal::{DATA, MAX_FRAME, read_frame, write_frame},
    features::agents::relay::{
        acp::{AcpConfig, AcpRelay, format_acp_response, parse_acp_request},
        adapter::{MISMATCH, ProtocolStart, RelayProtocol, Source},
        claude::{ClaudeRelay, format_claude_response, parse_claude_request},
        codex::{CodexRelay, format_codex_response, parse_codex_request},
        transport::Filter,
    },
    workspaces::client::agent_terminal::ProtocolSession,
};
use std::os::unix::net::UnixStream;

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
            let (q, reply) = parse_claude_request(frame, session, "execution", "parent-url")?;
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

fn run_protocol(
    protocol: Box<dyn RelayProtocol>,
    filter: Filter,
    stop: StopCheck,
) -> (Run, UnixStream, UnixStream) {
    run_with(protocol, filter, stop, false)
}

fn run_with(
    protocol: Box<dyn RelayProtocol>,
    filter: Filter,
    stop: StopCheck,
    measure: bool,
) -> (Run, UnixStream, UnixStream) {
    let (stream, peer) = UnixStream::pair().unwrap();
    let (owner, parent) = UnixStream::pair().unwrap();
    let run = Run {
        io: Connection::new(
            Path::new("/workspace"),
            ProtocolSession::fixture(stream, owner),
            filter,
            measure,
            stop,
        )
        .unwrap(),
        protocol,
        root: "/workspace".into(),
        workspace: "workspace".into(),
        completed: None,
        seen: std::collections::VecDeque::new(),
        questions: Relay::default(),
        declined: Vec::new(),
        declined_total: 0,
        text: String::new(),
        measurement: None,
        report_id: None,
        report_has_baseline: true,
        trace: None,
        trace_session: None,
        trace_fields: serde_json::Map::new(),
        permission_mode: None,
    };
    (run, peer, parent)
}

fn run(kind: TestKind) -> (Run, UnixStream, UnixStream) {
    let (protocol, filter): (Box<dyn RelayProtocol>, Filter) = match kind {
        TestKind::Codex => (Box::new(CodexRelay::fixture()), Filter::Codex),
        TestKind::Claude => (Box::new(ClaudeRelay::fixture()), Filter::Claude),
    };
    run_protocol(protocol, filter, Arc::new(|| None))
}

#[test]
fn cancellation_at_native_handshake_prevents_prompt_delivery() {
    let mut codex = CodexRelay::fixture();
    codex.set_thread_phase(None);
    let (mut run, peer, _) = run_protocol(
        Box::new(codex),
        Filter::Codex,
        Arc::new(|| Some(Stop::Cancelled)),
    );
    let reply = json!({"id":2,"result":{"thread":{"id":"session"}}});
    assert_eq!(
        run.frame(&reply, Instant::now()).unwrap_err().code,
        "request_cancelled"
    );
    drop(run);
    assert!(read_frame(&peer).unwrap().is_none());
}

#[test]
fn known_native_completion_wins_over_stop_while_verifying_usage() {
    for stop in [Stop::Cancelled, Stop::Interrupted] {
        let mut codex = CodexRelay::fixture();
        codex.set_verify_tail(Instant::now() + HISTORY_LIMIT);
        let (mut run, _, _) =
            run_protocol(Box::new(codex), Filter::Codex, Arc::new(move || Some(stop)));
        run.text = "completed result".into();
        let result = run.advance(Duration::ZERO).unwrap().unwrap();
        assert_eq!(result["outcome"], "completed");
        assert_eq!(result["text"], "completed result");
    }
}

#[test]
fn two_questions_from_one_child_resolve_by_request_id_and_ignore_late_answers() {
    for kind in [TestKind::Codex, TestKind::Claude] {
        let (mut run, peer, _) = run(kind);
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let first = request_frame(kind, false);
        let mut second = request_frame(kind, true);
        let cancel = match kind {
            TestKind::Codex => {
                second["id"] = json!(8);
                json!({"method":"serverRequest/resolved","params":{"threadId":"session","requestId":7}})
            }
            TestKind::Claude => {
                second["request_id"] = json!("8");
                json!({"type":"control_cancel_request","request_id":"7"})
            }
        };
        run.frame(&first, Instant::now()).unwrap();
        let (first, answer) = run
            .questions
            .first()
            .map(|(key, _, question)| {
                (
                    key.to_owned(),
                    question.answer(&json!({"action":"decline"})).unwrap(),
                )
            })
            .unwrap();
        run.frame(&second, Instant::now()).unwrap();
        assert_eq!(
            run.questions()
                .unwrap()
                .as_value()
                .as_object()
                .unwrap()
                .len(),
            2
        );
        run.frame(&cancel, Instant::now()).unwrap();
        run.settle(&first, &answer).unwrap();
        let (key, answer) = run
            .questions
            .first()
            .map(|(key, _, question)| {
                (
                    key.to_owned(),
                    question.answer(&json!({"action":"accept"})).unwrap(),
                )
            })
            .unwrap();
        run.settle(&key, &answer).unwrap();
        let (DATA, bytes) = read_frame(peer).unwrap().unwrap() else {
            panic!("protocol data");
        };
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        match kind {
            TestKind::Codex => assert_eq!(reply["id"], 8),
            TestKind::Claude => assert_eq!(reply["response"]["request_id"], "8"),
        }
        assert_eq!(outcome(kind, &reply), &json!({"action":"accept"}));
        assert!(run.questions().is_none());
    }
}

#[test]
fn a_turn_may_ask_any_number_of_questions_but_never_reuse_a_recent_id() {
    let (mut run, peer, _) = run(TestKind::Codex);
    let ask = |run: &mut Run, id: usize| {
        let mut question = request_frame(TestKind::Codex, true);
        question["id"] = json!(id);
        run.frame(&question, Instant::now())
    };
    let last = 3 * RECENT_REQUESTS;
    for id in 0..last {
        ask(&mut run, id).unwrap();
        let (key, _, question) = run.questions.first().unwrap();
        let (key, answer) = (
            key.to_owned(),
            question.answer(&json!({"action":"accept"})).unwrap(),
        );
        run.settle(&key, &answer).unwrap();
        assert_eq!(read_wire_frame(&peer)["id"], id);
    }
    assert_eq!(ask(&mut run, last - 1).unwrap_err().code, "agent_protocol");
}

/// Writes one protocol line longer than a pipe frame.
fn send_wire_line(peer: &mut UnixStream, frame: &Value) {
    let mut line = serde_json::to_vec(frame).unwrap();
    line.push(b'\n');
    for chunk in line.chunks(MAX_FRAME) {
        write_frame(&mut *peer, DATA, chunk).unwrap();
    }
}

#[test]
fn messages_over_the_limit_end_the_turn_only_when_it_needs_them() {
    let large = "x".repeat(1024 * 1024 + MAX_FRAME);
    let codex = || -> Box<dyn RelayProtocol> { Box::new(CodexRelay::fixture()) };
    let claude = || -> Box<dyn RelayProtocol> { Box::new(ClaudeRelay::fixture()) };
    let acp = || -> Box<dyn RelayProtocol> { Box::new(AcpRelay::fixture(AcpConfig::agy())) };
    let codex_done = json!({"method":"turn/completed","params":{"threadId":"session",
        "turn":{"id":"turn","status":"completed"}}});
    let claude_done = json!({"type":"result","subtype":"success","is_error":false,
        "session_id":"session","result":"done"});
    let acp_done = json!({"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}});
    for (protocol, filter, progress, done) in [
        (
            codex(),
            Filter::Codex,
            json!({"method":"turn/diff/updated","params":{"threadId":"session","diff":large}}),
            &codex_done,
        ),
        (
            codex(),
            Filter::Codex,
            // The fields that identify the message can follow the large ones.
            serde_json::from_str(&format!(
                r#"{{"params":{{"item":{{"changes":["{large}"],"type":"fileChange"}}}},"method":"item/completed"}}"#
            ))
            .unwrap(),
            &codex_done,
        ),
        (
            claude(),
            Filter::Claude,
            json!({"type":"user","message":{"content":large}}),
            &claude_done,
        ),
        (
            acp(),
            Filter::Acp,
            json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session",
                "update":{"sessionUpdate":"tool_call_update","content":large}}}),
            &acp_done,
        ),
    ] {
        let (mut run, mut peer, _) = run_protocol(protocol, filter, Arc::new(|| None));
        send_wire_line(&mut peer, &progress);
        send_wire_frame(&mut peer, done);
        let result = run.advance(Duration::from_mins(1)).unwrap().unwrap();
        assert_eq!(result["outcome"], "completed", "{result}");
    }

    let mut question = request_frame(TestKind::Codex, false);
    question["params"]["message"] = json!(large);
    for (protocol, filter, needed) in [
        (codex(), Filter::Codex, question),
        (
            codex(),
            Filter::Codex,
            json!({"method":"item/completed","params":{"item":{"type":"agentMessage","text":large}}}),
        ),
        (
            claude(),
            Filter::Claude,
            json!({"type":"result","result":large}),
        ),
        (acp(), Filter::Acp, acp_chunk("session", &large)),
    ] {
        let (mut run, mut peer, _) = run_protocol(protocol, filter, Arc::new(|| None));
        // The reader stops at this message, so the rest may find a closed pipe.
        let writer = std::thread::spawn(move || {
            let mut line = serde_json::to_vec(&needed).unwrap();
            line.push(b'\n');
            for chunk in line.chunks(MAX_FRAME) {
                if write_frame(&mut peer, DATA, chunk).is_err() {
                    break;
                }
            }
        });
        let error = run.advance(Duration::from_mins(1)).unwrap_err();
        assert_eq!(error.code, "agent_protocol");
        assert!(error.message.contains("1 MiB"), "{error:?}");
        drop(run);
        writer.join().unwrap();
    }
}

#[test]
fn a_slow_acp_start_says_what_can_hold_it_up_and_keeps_waiting() {
    let mut acp = AcpRelay::fixture(AcpConfig::agy());
    assert_eq!(acp.progress(), "Agent turn is running");
    acp.set_starting_since(Instant::now());
    assert_eq!(acp.progress(), "Starting the agent turn");
    acp.set_starting_since(Instant::now().checked_sub(Duration::from_mins(2)).unwrap());
    assert!(acp.progress().contains("folder trust"));
    let (mut run, _peer, _) = run_protocol(Box::new(acp), Filter::Acp, Arc::new(|| None));
    assert!(run.advance(Duration::ZERO).unwrap().is_none());
}

#[test]
fn dropping_a_parked_run_closes_its_child_and_foreground_owner_without_an_answer() {
    let (mut run, mut peer, parent) = run(TestKind::Claude);
    run.frame(&request_frame(TestKind::Claude, false), Instant::now())
        .unwrap();
    write_frame(&mut peer, DATA, b"{\"type\":\"control_response\"}\n").unwrap();
    assert!(run.io.receive(Duration::from_secs(1)).unwrap().is_some());
    drop(run);
    assert!(read_frame(peer).unwrap().is_none());
    assert!(read_frame(parent).unwrap().is_none());
}

#[test]
fn codex_resume_refuses_missing_or_mismatched_identity_before_sending_a_prompt() {
    for reply in [
        json!({"id":2,"error":{"code":-32600,"message":"unknown thread"}}),
        json!({"id":2,"result":{"thread":{"id":"different"}}}),
    ] {
        let mut codex = CodexRelay::fixture();
        codex.set_thread_phase(Some("session".into()));
        let (mut run, peer, _) = run_protocol(Box::new(codex), Filter::Codex, Arc::new(|| None));
        assert_eq!(
            run.frame(&reply, Instant::now()).unwrap_err().code,
            "agent_protocol"
        );
        assert!(run.resumable().is_none());
        drop(run);
        assert!(read_frame(peer).unwrap().is_none());
    }
}

fn send_wire_frame(peer: &mut UnixStream, frame: &Value) {
    let mut line = serde_json::to_vec(frame).unwrap();
    line.push(b'\n');
    write_frame(peer, DATA, &line).unwrap();
}

fn read_wire_frame(peer: &UnixStream) -> Value {
    let (DATA, bytes) = read_frame(peer).unwrap().unwrap() else {
        panic!("data frame")
    };
    serde_json::from_slice(&bytes).unwrap()
}

fn acp_chunk(session: &str, text: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{
        "sessionId": session,
        "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}
    }})
}

#[test]
fn acp_lifecycle_streams_chunks_ignores_load_replay_and_reports_usage() {
    let configs = [
        AcpConfig::gemini(),
        AcpConfig::agy(),
        AcpConfig::copilot_cli(),
        AcpConfig::opencode(),
    ];
    for config in configs {
        let protocol = AcpRelay::new(
            config,
            ProtocolStart {
                prompt: "Say hello".into(),
                model: Some("provider/model-1".into()),
                resume: Some("ses_prev".into()),
                preceding: None,
                checkout: PathBuf::from("/workspace"),
                measure: true,
            },
        );
        let (mut run, mut peer, _) =
            run_protocol(Box::new(protocol), Filter::Acp, Arc::new(|| None));
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();

        send_wire_frame(
            &mut peer,
            &json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}),
        );
        assert!(run.advance(Duration::from_millis(50)).unwrap().is_none());
        let load = read_wire_frame(&peer);
        assert_eq!(load["method"], "session/load");
        assert_eq!(load["params"]["sessionId"], "ses_prev");
        assert_eq!(load["params"]["cwd"], "/workspace");

        // Replayed chunks during session/load must NOT enter the new turn's text.
        send_wire_frame(&mut peer, &acp_chunk("ses_prev", "OLD HISTORY"));
        let load_result = if config.id == "copilot-cli" {
            json!({"models":{"currentModelId":"default-model"}})
        } else {
            json!({"sessionId":"ses_prev","models":{"currentModelId":"default-model"}})
        };
        send_wire_frame(
            &mut peer,
            &json!({"jsonrpc":"2.0","id":2,"result":load_result}),
        );
        assert!(run.advance(Duration::from_millis(50)).unwrap().is_none());
        let set_model = read_wire_frame(&peer);
        assert_eq!(set_model["method"], "session/set_model");
        assert_eq!(set_model["params"]["modelId"], "provider/model-1");

        send_wire_frame(&mut peer, &json!({"jsonrpc":"2.0","id":3,"result":{}}));
        assert!(run.advance(Duration::from_millis(50)).unwrap().is_none());
        let prompt = read_wire_frame(&peer);
        assert_eq!(prompt["method"], "session/prompt");
        assert_eq!(prompt["params"]["prompt"][0]["text"], "Say hello");

        send_wire_frame(&mut peer, &acp_chunk("other-session", "NOPE"));
        for chunk in ["Hel", "lo!"] {
            send_wire_frame(&mut peer, &acp_chunk("ses_prev", chunk));
        }
        send_wire_frame(
            &mut peer,
            &json!({"jsonrpc":"2.0","id":4,"result":{
                "stopReason":"end_turn",
                "usage":{"inputTokens":10,"outputTokens":5,"cachedReadTokens":2,"cachedWriteTokens":1,"thoughtTokens":3}
            }}),
        );
        let settled = run
            .advance(Duration::from_millis(200))
            .unwrap()
            .expect("completed");
        assert_eq!(settled["outcome"], "completed");
        assert_eq!(settled["text"], "Hello!");
        let resumed = run.resumable().unwrap();
        assert_eq!(resumed.kind, config.id);
        assert_eq!(resumed.session, "ses_prev");
        let (tokens, coverage, model) = run
            .protocol
            .finish_usage(Outcome::Completed, run.io.observation());
        assert_eq!(
            (
                tokens.input,
                tokens.output,
                tokens.cache_read_input,
                tokens.cache_write_input,
                tokens.reasoning_output,
                coverage,
                model.as_deref(),
            ),
            (
                Some(10),
                Some(5),
                Some(2),
                Some(1),
                Some(3),
                Coverage::Complete,
                Some("provider/model-1"),
            )
        );
    }
}

fn claude_assistant(id: &str, session: &str, output: u64) -> Value {
    json!({"type":"assistant","session_id":session,"parent_tool_use_id":null,"message":{
        "id":id,"model":"claude-observed","content":[],
        "usage":{"input_tokens":10,"output_tokens":output,"cache_read_input_tokens":100,"cache_creation_input_tokens":5}
    }})
}

/// A measured Claude run whose peer has sent `init` and then `frames`.
fn claude_turn(frames: &[Value]) -> (Run, UnixStream, UnixStream) {
    let (run, mut peer, parent) = run_with(
        Box::new(ClaudeRelay::fixture().measured()),
        Filter::Claude,
        Arc::new(|| None),
        true,
    );
    send_wire_frame(
        &mut peer,
        &json!({"type":"system","subtype":"init","session_id":"session"}),
    );
    for frame in frames {
        send_wire_frame(&mut peer, frame);
    }
    (run, peer, parent)
}

/// Advances until the driver settles the turn or has read every queued frame.
fn drain(run: &mut Run) -> Option<Value> {
    (0..3).find_map(|_| run.advance(Duration::from_millis(200)).unwrap())
}

#[test]
fn claude_turns_without_a_result_keep_partial_usage_from_each_api_message_once() {
    let (mut turn, mut peer, _parent) = claude_turn(&[
        claude_assistant("msg-1", "session", 1),
        // The same API message again, with its final usage.
        claude_assistant("msg-1", "session", 7),
        claude_assistant("msg-2", "session", 3),
        claude_assistant("msg-3", "other-session", 1_000),
        {
            let mut subagent = claude_assistant("msg-5", "session", 1_000);
            subagent["parent_tool_use_id"] = json!("toolu-1");
            subagent
        },
        json!({"type":"assistant","session_id":"session","message":{"id":"msg-4","content":[]}}),
    ]);
    send_wire_frame(
        &mut peer,
        &json!({"type":"control_cancel_request","request_id":"absent"}),
    );
    assert!(drain(&mut turn).is_none());
    let (tokens, coverage, model) = turn
        .protocol
        .finish_usage(Outcome::Interrupted, turn.io.observation());
    assert_eq!(
        tokens,
        Tokens {
            input: Some(20),
            output: Some(10),
            cache_read_input: Some(200),
            cache_write_input: Some(10),
            reasoning_output: None,
        }
    );
    assert_eq!(coverage, Coverage::Partial);
    assert_eq!(model.as_deref(), Some("claude-observed"));

    // Without measurement nothing is observed, and the turn stays unknown.
    let (mut unmeasured, mut peer, _parent) = run(TestKind::Claude);
    send_wire_frame(
        &mut peer,
        &json!({"type":"system","subtype":"init","session_id":"session"}),
    );
    send_wire_frame(&mut peer, &claude_assistant("msg-1", "session", 1));
    send_wire_frame(
        &mut peer,
        &json!({"type":"control_cancel_request","request_id":"absent"}),
    );
    assert!(drain(&mut unmeasured).is_none());
    let (_, coverage, _) = unmeasured
        .protocol
        .finish_usage(Outcome::Cancelled, unmeasured.io.observation());
    assert_eq!(coverage, Coverage::Unknown);
}

#[test]
fn a_claude_result_stays_authoritative_over_observed_messages() {
    let (mut turn, mut peer, _parent) = claude_turn(&[claude_assistant("msg-1", "session", 1)]);
    send_wire_frame(
        &mut peer,
        &json!({"type":"result","subtype":"success","is_error":false,"session_id":"session",
            "result":"done","usage":{"input_tokens":1,"output_tokens":2,
            "cache_read_input_tokens":3,"cache_creation_input_tokens":4}}),
    );
    let settled = drain(&mut turn).expect("completed");
    assert_eq!(settled["outcome"], "completed");
    let (tokens, coverage, _) = turn
        .protocol
        .finish_usage(Outcome::Completed, turn.io.observation());
    assert_eq!((tokens.input, tokens.output), (Some(1), Some(2)));
    assert_eq!(coverage, Coverage::Complete);
}

#[test]
fn unsupported_native_inputs_are_declined_and_claude_mismatched_results_refuse() {
    let (mut codex, peer, _) = run(TestKind::Codex);
    let request = json!({"id":7,"method":"item/fileChange/requestApproval","params":{
        "threadId":"session","turnId":"turn"
    }});
    codex.frame(&request, Instant::now()).unwrap();
    let (_, reply) = read_frame(peer).unwrap().unwrap();
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["id"], request["id"]);
    assert_eq!(reply["error"]["code"], -32000);
    assert!(codex.questions().is_none());
    // The turn goes on, and both its result and a later error name the request.
    assert!(codex.completed.is_none());
    let result = codex.result(Outcome::Completed);
    assert_eq!(result["declined_requests_total"], 1, "{result}");
    assert_eq!(
        result["declined_requests"][0]["request"], "item/fileChange/requestApproval",
        "{result}"
    );
    assert!(
        result["declined_requests"][0]["reason"].is_string(),
        "{result}"
    );
    let failed = codex.fail(error("agent_protocol", "broken"));
    assert_eq!(failed.context["declined_requests_total"], 1);
    codex.completed = Some(Outcome::Interrupted);
    assert!(codex.resumable().is_none());

    let (mut claude, _, _) = run(TestKind::Claude);
    let result = json!({"type":"result","subtype":"success","is_error":false,"session_id":"other"});
    assert_eq!(
        claude.frame(&result, Instant::now()).unwrap_err().code,
        "agent_protocol"
    );

    let (mut acp_run, acp_peer, _) = run_protocol(
        Box::new(AcpRelay::fixture(AcpConfig::agy())),
        Filter::Acp,
        Arc::new(|| None),
    );
    let bad_acp = json!({"jsonrpc":"2.0","id":11,"method":"fs/write_text_file","params":{"sessionId":"session"}});
    acp_run.frame(&bad_acp, Instant::now()).unwrap();
    let (_, reply) = read_frame(acp_peer).unwrap().unwrap();
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["id"], 11);
    assert_eq!(reply["error"]["code"], -32000);
}

#[test]
fn a_finished_turn_reports_the_permission_mode_hub_launched_claude_with() {
    use crate::features::agents::permission_mode::{Reason, Selection};
    let (mut claude, _, _) = run(TestKind::Claude);
    let result = claude.result(Outcome::Completed);
    assert!(result.get("permission_mode").is_none(), "{result}");
    claude.permission_mode = Some(Selection::Auto(&["--permission-mode", "auto"]));
    let result = claude.result(Outcome::Completed);
    assert_eq!(result["permission_mode"], "auto", "{result}");
    assert_eq!(result["outcome"], "completed", "{result}");
    claude.permission_mode = Some(Selection::HostDefault(Reason::NotAuthority));
    let result = claude.result(Outcome::Failed);
    assert_eq!(result["permission_mode"], "host_default", "{result}");
    assert_eq!(
        result["permission_mode_reason"], "shield_not_authority",
        "{result}"
    );
}

#[test]
fn acp_streaming_bursts_do_not_overflow_transport_channel() {
    let protocol = AcpRelay::new(
        AcpConfig::agy(),
        ProtocolStart {
            prompt: "Stream".into(),
            model: None,
            resume: Some("ses_prev".into()),
            preceding: None,
            checkout: PathBuf::from("/workspace"),
            measure: false,
        },
    );
    let (mut run, mut peer, _) = run_protocol(Box::new(protocol), Filter::Acp, Arc::new(|| None));
    peer.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let send = |peer: &mut UnixStream, frame: Value| {
        let mut line = serde_json::to_vec(&frame).unwrap();
        line.push(b'\n');
        write_frame(peer, DATA, &line).unwrap();
    };
    let read_sent = |peer: &UnixStream| -> Value {
        let (DATA, bytes) = read_frame(peer).unwrap().unwrap() else {
            panic!("data frame")
        };
        serde_json::from_slice(&bytes).unwrap()
    };

    // Burst 1: initialize reply followed by 32 replayed chunks + session/load reply.
    send(
        &mut peer,
        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}),
    );
    assert!(run.advance(Duration::from_millis(50)).unwrap().is_none());
    assert_eq!(read_sent(&peer)["method"], "session/load");

    for index in 0..32 {
        send(
            &mut peer,
            json!({"jsonrpc":"2.0","method":"session/update","params":{
                "sessionId":"ses_prev",
                "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":format!("OLD-{index} ")}}
            }}),
        );
    }
    send(
        &mut peer,
        json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"ses_prev"}}),
    );
    // Give the reader thread time to ingest the burst before advance() drains.
    std::thread::sleep(Duration::from_millis(50));
    assert!(run.advance(Duration::from_millis(50)).unwrap().is_none());
    assert_eq!(read_sent(&peer)["method"], "session/prompt");

    // Burst 2: 32 active chunks (plus wrong-session noise) + session/prompt reply.
    send(
        &mut peer,
        json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"wrong-session",
            "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"NOPE"}}
        }}),
    );
    let mut expected = String::new();
    for index in 0..32 {
        let piece = format!("chunk-{index};");
        expected.push_str(&piece);
        send(
            &mut peer,
            json!({"jsonrpc":"2.0","method":"session/update","params":{
                "sessionId":"ses_prev",
                "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":piece}}
            }}),
        );
    }
    send(
        &mut peer,
        json!({"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}),
    );
    std::thread::sleep(Duration::from_millis(50));
    let result = run
        .advance(Duration::from_millis(200))
        .unwrap()
        .expect("turn completed");
    assert_eq!(result["outcome"], "completed");
    assert_eq!(result["text"], expected);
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

    // Inputs above the 64 KiB relay cap are declined instead of silently truncated.
    let mut oversized = "a".repeat(65 * 1024);
    oversized.push_str(" HIDDEN_TAIL");
    let big_frame = permission(oversized);
    assert!(parse_acp_request("Antigravity CLI", &big_frame, "session", "exec", "url").is_err());
    let (mut acp_run, _peer, _) = run_protocol(
        Box::new(AcpRelay::fixture(AcpConfig::agy())),
        Filter::Acp,
        Arc::new(|| None),
    );
    acp_run.frame(&big_frame, Instant::now()).unwrap();
    assert_eq!(acp_run.declined_total, 1);
    assert!(acp_run.questions().is_none());
}

#[test]
fn a_request_that_ends_the_turn_is_named() {
    let request = json!({"id":7,"method":"item/fileChange/requestApproval","params":{
        "threadId":"session","turnId":"turn"
    }});
    let (mut unreachable, peer, _) = run(TestKind::Codex);
    drop(peer);
    unreachable.frame(&request, Instant::now()).unwrap_err();
    assert_eq!(
        unreachable.declined[0]["request"],
        "item/fileChange/requestApproval"
    );

    let (mut repeated, _peer, _) = run(TestKind::Codex);
    repeated.frame(&request, Instant::now()).unwrap();
    let error = repeated.frame(&request, Instant::now()).unwrap_err();
    assert_eq!(error.code, "agent_protocol");
    assert!(
        error.message.contains("item/fileChange/requestApproval"),
        "{error}"
    );
}

#[test]
fn declined_requests_stay_bounded_and_name_the_claude_tool() {
    let (mut codex, _peer, _) = run(TestKind::Codex);
    for id in 0..LISTED_DECLINES + 4 {
        let request = json!({"id":id,"method":"é".repeat(NAME_BYTES),"params":{
            "threadId":"session","turnId":"turn"
        }});
        codex.frame(&request, Instant::now()).unwrap();
    }
    let result = codex.result(Outcome::Completed);
    let listed = result["declined_requests"].as_array().unwrap();
    assert_eq!(listed.len(), LISTED_DECLINES);
    assert_eq!(result["declined_requests_total"], LISTED_DECLINES + 4);
    assert!(listed[0]["request"].as_str().unwrap().len() <= NAME_BYTES);

    assert_eq!(
        request_name(&json!({"request":{"subtype":"can_use_tool","tool_name":"Bash"}})),
        "can_use_tool Bash"
    );
}

#[test]
fn codex_verify_tail_ignores_late_server_requests() {
    let mut codex = CodexRelay::fixture();
    codex.set_verify_tail(Instant::now() + HISTORY_LIMIT);
    let (mut run, _, _) = run_protocol(Box::new(codex), Filter::Codex, Arc::new(|| None));
    run.frame(&request_frame(TestKind::Codex, false), Instant::now())
        .unwrap();
    assert!(run.questions().is_none());
}

#[test]
fn acp_session_load_accepts_null_result_respects_load_capability_and_redacts_errors() {
    // 1. session/load may return result: null per ACP v1.
    let loading = AcpRelay::new(
        AcpConfig::copilot_cli(),
        ProtocolStart {
            prompt: "Follow up".into(),
            model: None,
            resume: Some("ses_null".into()),
            preceding: None,
            checkout: PathBuf::from("/workspace"),
            measure: false,
        },
    );
    let (mut run, peer, _) = run_protocol(Box::new(loading), Filter::Acp, Arc::new(|| None));
    peer.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let read_sent = |peer: &UnixStream| -> Value {
        let (DATA, bytes) = read_frame(peer).unwrap().unwrap() else {
            panic!("data frame")
        };
        serde_json::from_slice(&bytes).unwrap()
    };
    run.frame(
        &json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(read_sent(&peer)["method"], "session/load");
    run.frame(
        &json!({"jsonrpc":"2.0","id":2,"result":null}),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(read_sent(&peer)["method"], "session/prompt");

    // 2. loadSession: false suppresses resume tokens on fresh turns.
    let fresh = AcpRelay::new(
        AcpConfig::opencode(),
        ProtocolStart {
            prompt: "One shot".into(),
            model: None,
            resume: None,
            preceding: None,
            checkout: PathBuf::from("/workspace"),
            measure: false,
        },
    );
    let (mut run, peer, _) = run_protocol(Box::new(fresh), Filter::Acp, Arc::new(|| None));
    peer.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    run.frame(
        &json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":false}}}),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(read_sent(&peer)["method"], "session/new");
    run.frame(
        &json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"ses_no_load"}}),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(read_sent(&peer)["method"], "session/prompt");
    assert!(run.resumable().is_none());

    // 3. Raw ACP JSON-RPC error messages are redacted from Hub errors.
    let err = run
        .frame(
            &json!({"jsonrpc":"2.0","id":4,"error":{"code":-32000,"message":"SECRET_HOST_TRACE\x1b[31m"}}),
            Instant::now(),
        )
        .unwrap_err();
    assert_eq!(err.code, "agent_protocol");
    assert!(
        !err.message.contains("SECRET_HOST_TRACE"),
        "{}",
        err.message
    );
}
