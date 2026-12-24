use super::*;
use crate::{
    execution::process::terminal::{DATA, MAX_FRAME, read_frame, write_frame},
    workspaces::client::agent_terminal::ProtocolSession,
};
use canonic_agent_kit::runtime::Transport;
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

fn continuation(provider: Provider, session: &str) -> relay::Resume {
    relay::Resume {
        kind: provider.id().into(),
        session: session.into(),
        preceding: None,
    }
}
fn run_protocol(
    provider: Provider,
    prompt: &str,
    options: LaunchOptions,
) -> (Run, UnixStream, UnixStream) {
    let launch = foreground_launch(provider, prompt, options).unwrap();
    let (stream, peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let (owner, parent) = UnixStream::pair().unwrap();
    let session = ProtocolSession::fixture(stream, owner);
    let (turn, reader, _) =
        launch.start(&CLIENT, session.execution.clone(), session.checkout.clone());
    let run = Run {
        io: Connection::new(
            Path::new("/workspace"),
            session,
            provider,
            reader,
            Arc::new(|| None),
        )
        .unwrap(),
        turn,
        root: "/workspace".into(),
        workspace: "workspace".into(),
        completed: None,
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
fn codex_thread(options: LaunchOptions) -> (Run, UnixStream, UnixStream) {
    let (mut run, peer, parent) = run_protocol(Provider::Codex, "Hello", options);
    run.frame(&json!({"id":1,"result":{}}), Instant::now())
        .unwrap();
    assert_eq!(read_wire_frame(&peer)["method"], "initialized");
    read_wire_frame(&peer);
    (run, peer, parent)
}
fn active(provider: Provider, measure: bool) -> (Run, UnixStream, UnixStream) {
    let start = LaunchOptions {
        measure,
        ..LaunchOptions::default()
    };
    if provider == Provider::Codex {
        let (mut run, peer, parent) = codex_thread(start);
        run.frame(
            &json!({"id":2,"result":{"thread":{"id":"session"}}}),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(read_wire_frame(&peer)["method"], "turn/start");
        run.frame(
            &json!({"id":3,"result":{"turn":{"id":"turn"}}}),
            Instant::now(),
        )
        .unwrap();
        return (run, peer, parent);
    }
    let (mut run, peer, parent) = run_protocol(provider, "Hello", start);
    if provider == Provider::Claude {
        run.frame(&json!({"type":"control_response","response":{"request_id":"initialize","subtype":"success"}}),Instant::now()).unwrap();
        assert_eq!(read_wire_frame(&peer)["type"], "user");
        run.frame(
            &json!({"type":"system","subtype":"init","session_id":"session"}),
            Instant::now(),
        )
        .unwrap();
    } else {
        run.frame(
            &json!({"id":1,"result":{"protocolVersion":1}}),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(read_wire_frame(&peer)["method"], "session/new");
        run.frame(
            &json!({"id":2,"result":{"sessionId":"session"}}),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(read_wire_frame(&peer)["method"], "session/prompt");
    }
    (run, peer, parent)
}
fn run(kind: TestKind) -> (Run, UnixStream, UnixStream) {
    active(
        match kind {
            TestKind::Claude => Provider::Claude,
            TestKind::Codex => Provider::Codex,
        },
        false,
    )
}
fn verifying() -> (Run, UnixStream, UnixStream) {
    let (mut run, peer, parent) = codex_thread(LaunchOptions {
        measure: true,
        resume: Some(relay::Resume {
            preceding: Some(relay::PrecedingTurn {
                id: "prior".into(),
                counters: Tokens::default(),
            }),
            ..continuation(Provider::Codex, "session")
        }),
        ..LaunchOptions::default()
    });
    for (id, result) in [
        (2, json!({"thread":{"id":"session"}})),
        (4, json!({"data":[{"id":"prior","status":"completed"}]})),
        (3, json!({"turn":{"id":"turn"}})),
    ] {
        run.frame(&json!({"id":id,"result":result}), Instant::now())
            .unwrap();
        if id != 3 {
            read_wire_frame(&peer);
        }
    }
    run.frame(&json!({"method":"item/completed","params":{"threadId":"session","turnId":"turn","item":{"type":"agentMessage","text":"completed result"}}}),Instant::now()).unwrap();
    run.frame(&json!({"method":"turn/completed","params":{"threadId":"session","turn":{"id":"turn","status":"completed"}}}),Instant::now()).unwrap();
    assert_eq!(read_wire_frame(&peer)["method"], "thread/turns/list");
    (run, peer, parent)
}
#[test]
fn cancellation_at_native_handshake_prevents_prompt_delivery() {
    let (mut run, peer, _) = codex_thread(LaunchOptions::default());
    run.io.set_stop(Stop::Cancelled);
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
        let (mut run, _, _) = verifying();
        run.io.set_stop(stop);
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
            .turn
            .first_question()
            .map(|(key, question)| {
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
            .turn
            .first_question()
            .map(|(key, question)| {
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
    let last = 3 * relay::RECENT_REQUESTS;
    for id in 0..last {
        ask(&mut run, id).unwrap();
        let (key, question) = run.turn.first_question().unwrap();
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
    let codex_done = json!({"method":"turn/completed","params":{"threadId":"session",
        "turn":{"id":"turn","status":"completed"}}});
    let claude_done = json!({"type":"result","subtype":"success","is_error":false,
        "session_id":"session","result":"done"});
    let acp_done = json!({"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}});
    for (provider, progress, done) in [
        (
            Provider::Codex,
            json!({"method":"turn/diff/updated","params":{"threadId":"session","diff":large}}),
            &codex_done,
        ),
        (
            Provider::Codex,
            // The fields that identify the message can follow the large ones.
            serde_json::from_str(&format!(
                r#"{{"params":{{"item":{{"changes":["{large}"],"type":"fileChange"}}}},"method":"item/completed"}}"#
            ))
            .unwrap(),
            &codex_done,
        ),
        (
            Provider::Claude,
            json!({"type":"user","message":{"content":large}}),
            &claude_done,
        ),
        (
            Provider::Agy,
            json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session",
                "update":{"sessionUpdate":"tool_call_update","content":large}}}),
            &acp_done,
        ),
    ] {
        let (mut run, mut peer, _) = active(provider,false);
        send_wire_line(&mut peer, &progress);
        send_wire_frame(&mut peer, done);
        let result = run.advance(Duration::from_mins(1)).unwrap().unwrap();
        assert_eq!(result["outcome"], "completed", "{result}");
    }

    let mut question = request_frame(TestKind::Codex, false);
    question["params"]["message"] = json!(large);
    for (provider, needed) in [
        (Provider::Codex, question),
        (
            Provider::Codex,
            json!({"method":"item/completed","params":{"item":{"type":"agentMessage","text":large}}}),
        ),
        (Provider::Claude, json!({"type":"result","result":large})),
        (Provider::Agy, acp_chunk("session", &large)),
    ] {
        let (mut run, mut peer, _) = active(provider, false);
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
fn dropping_a_parked_run_closes_its_child_and_foreground_owner_without_an_answer() {
    let (mut run, mut peer, parent) = run(TestKind::Claude);
    run.frame(&request_frame(TestKind::Claude, false), Instant::now())
        .unwrap();
    write_frame(&mut peer, DATA, b"{\"type\":\"control_response\"}\n").unwrap();
    assert!(
        run.io
            .frames()
            .receive(Duration::from_secs(1))
            .unwrap()
            .is_some()
    );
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
        let (mut run, peer, _) = codex_thread(LaunchOptions {
            resume: Some(continuation(Provider::Codex, "session")),
            ..LaunchOptions::default()
        });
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
        Provider::Gemini,
        Provider::Agy,
        Provider::CopilotCli,
        Provider::Opencode,
    ];
    for config in configs {
        let (mut run, mut peer, _) = run_protocol(
            config,
            "Say hello",
            LaunchOptions {
                model: Some("provider/model-1".into()),
                resume: Some(continuation(config, "ses_prev")),
                measure: true,
                ..LaunchOptions::default()
            },
        );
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
        let load_result = if config.id() == "copilot-cli" {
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
        assert!(resumed.belongs_to(Path::new("/workspace"), "workspace", config.id()));
        assert!(!resumed.belongs_to(Path::new("/other"), "workspace", config.id()));
        assert!(!resumed.belongs_to(Path::new("/workspace"), "other", config.id()));
        assert_eq!(resumed.native.session, "ses_prev");
        let (tokens, coverage, model) = run.turn.finish_usage(Outcome::Completed);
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
    let (run, mut peer, parent) = active(Provider::Claude, true);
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
    let (tokens, coverage, model) = turn.turn.finish_usage(Outcome::Interrupted);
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
    let (_, coverage, _) = unmeasured.turn.finish_usage(Outcome::Cancelled);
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
    let (tokens, coverage, _) = turn.turn.finish_usage(Outcome::Completed);
    assert_eq!((tokens.input, tokens.output), (Some(1), Some(2)));
    assert_eq!(coverage, Coverage::Complete);
}

#[test]
fn claude_relays_native_choices_once_and_keeps_plan_changes_attended() {
    let (mut agent, peer, _parent) = run(TestKind::Claude);
    let request = json!({"type":"control_request","request_id":"acme-1","session_id":"session",
    "request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[
        {"header":"Scope","question":"Which parts?","multiSelect":true,
         "options":[{"label":"CLI","description":"Shell"},{"label":"UI","description":"Window"}]}
    ]}}});
    agent.frame(&request, Instant::now()).unwrap();
    let (key, question) = agent.turn.first_question().unwrap();
    let key = key.to_owned();
    let response = question
        .answer(&json!({"action":"accept","content":{"q1":["UI","CLI"]}}))
        .unwrap();
    agent.settle(&key, &response).unwrap();
    let reply = read_wire_frame(&peer);
    assert_eq!(reply["response"]["request_id"], "acme-1");
    assert_eq!(
        reply["response"]["response"]["updatedInput"]["answers"]["Which parts?"],
        json!(["UI", "CLI"])
    );
    agent.settle(&key, &response).unwrap();
    let plan = json!({"type":"control_request","request_id":"acme-2","request":{
        "subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"Change Acme"}}});
    agent.frame(&plan, Instant::now()).unwrap();
    let reply = read_wire_frame(&peer);
    assert_eq!(reply["response"]["request_id"], "acme-2");
    assert_eq!(reply["response"]["subtype"], "error");
    assert!(agent.questions().is_none());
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

    let (mut acp_run, acp_peer, _) = active(Provider::Agy, false);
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
    let (mut run, mut peer, _) = run_protocol(
        Provider::Agy,
        "Stream",
        LaunchOptions {
            resume: Some(continuation(Provider::Agy, "ses_prev")),
            ..LaunchOptions::default()
        },
    );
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
    let result = run
        .advance(Duration::from_millis(200))
        .unwrap()
        .expect("turn completed");
    assert_eq!(result["outcome"], "completed");
    assert_eq!(result["text"], expected);
}

#[test]
fn antigravity_questions_are_choices_with_one_bound_reply() {
    let (mut run, peer, _parent) = active(Provider::Agy, false);
    let mut frame = json!({"jsonrpc":"2.0","id":"ask-1","method":"session/request_permission",
        "params":{"sessionId":"session","toolCall":{"toolCallId":"interaction_scope","title":"Which part?","rawInput":{}},
        "options":[{"kind":"allow_once","name":"CLI","optionId":"a"},{"kind":"allow_once","name":"Window","optionId":"b"}]}});
    run.frame(&frame, Instant::now()).unwrap();
    let input = run.turn.pending_input().unwrap();
    assert_eq!(input.kind, relay::InputKind::Question);
    let key = input.key.to_owned();
    let schema = &input.request.as_value()["params"]["requestedSchema"];
    assert_eq!(
        schema["properties"]["choice"]["oneOf"][1],
        json!({"const":"b","title":"Window"})
    );
    assert!(input.request.answer(&json!({"action":"accept"})).is_err());
    let response = input
        .request
        .answer(&json!({"action":"accept","content":{"choice":"b"}}))
        .unwrap();
    run.settle(&key, &response).unwrap();
    let sent = read_wire_frame(&peer);
    assert_eq!(sent["id"], "ask-1");
    assert_eq!(
        sent["result"]["outcome"],
        json!({"outcome":"selected","optionId":"b"})
    );
    run.settle(&key, &response).unwrap();

    frame["id"] = json!("ask-2");
    run.frame(&frame, Instant::now()).unwrap();
    let key = run.turn.pending_input().unwrap().key.to_owned();
    let mut withdrawal = json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":"ask-2","sessionId":"foreign"}});
    run.frame(&withdrawal, Instant::now()).unwrap();
    assert!(run.questions().is_some());
    withdrawal["params"]["sessionId"] = json!("session");
    run.frame(&withdrawal, Instant::now()).unwrap();
    assert!(run.questions().is_none());
    run.settle(&key, &response).unwrap();

    frame["id"] = json!("ask-3");
    run.frame(&frame, Instant::now()).unwrap();
    let (key, question) = run.turn.first_question().unwrap();
    let key = key.to_owned();
    let cancel = question.answer(&json!({"action":"decline"})).unwrap();
    run.settle(&key, &cancel).unwrap();
    let sent = read_wire_frame(&peer);
    assert_eq!(sent["id"], "ask-3");
    assert_eq!(sent["result"]["outcome"], json!({"outcome":"cancelled"}));

    frame["id"] = json!("ask-4");
    frame["params"]["options"][1]["optionId"] = json!("a");
    run.frame(&frame, Instant::now()).unwrap();
    assert!(run.questions().is_none());
    assert_eq!(read_wire_frame(&peer)["error"]["code"], -32000);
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
    // Inputs above the 64 KiB relay cap fail cleanly instead of silently truncating.
    let mut oversized = "a".repeat(65 * 1024);
    oversized.push_str(" HIDDEN_TAIL");
    let big_frame = permission(oversized);
    let (mut acp_run, _peer, _) = active(Provider::Agy, false);
    acp_run.frame(&big_frame, Instant::now()).unwrap();
    assert_eq!(acp_run.turn.declined_total(), 1);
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
        unreachable.turn.declined_requests()[0].request,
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
fn declined_requests_stay_bounded() {
    const LISTED_DECLINES: usize = 16;
    const NAME_BYTES: usize = 128;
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
}

#[test]
fn codex_verify_tail_ignores_late_server_requests() {
    let (mut run, _, _) = verifying();
    run.frame(&request_frame(TestKind::Codex, false), Instant::now())
        .unwrap();
    assert!(run.questions().is_none());
}

#[test]
fn acp_session_load_accepts_null_result_respects_load_capability_and_redacts_errors() {
    // 1. session/load may return result: null per ACP v1.
    let (mut run, peer, _) = run_protocol(
        Provider::CopilotCli,
        "Follow up",
        LaunchOptions {
            resume: Some(continuation(Provider::CopilotCli, "ses_null")),
            ..LaunchOptions::default()
        },
    );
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
    let (mut run, peer, _) = run_protocol(Provider::Opencode, "One shot", LaunchOptions::default());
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
