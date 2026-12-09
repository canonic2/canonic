use super::*;
use crate::{
    execution::process::terminal::{DATA, read_frame, write_frame},
    workspaces::client::agent_terminal::ProtocolSession,
};
use std::os::unix::net::UnixStream;

fn form() -> Value {
    json!({"type":"object","properties":{
        "text":{"type":"string"},
        "one":{"type":"string","oneOf":[{"const":"a","title":"A"}]},
        "many":{"type":"array","items":{"type":"string","enum":["b","c"]}}
    },"required":["text","one","many"]})
}

fn request_frame(kind: Kind, url: bool) -> Value {
    let params = if url {
        json!({"mode":"url","message":"Connect account","url":"https://example.com/connect","elicitationId":"source-id"})
    } else {
        json!({"mode":"form","message":"Choose settings","requestedSchema":form()})
    };
    match kind {
        Kind::Codex => {
            let mut params = params;
            params["threadId"] = json!("session");
            params["turnId"] = json!("turn");
            params["serverName"] = json!("acme");
            json!({"method":"mcpServer/elicitation/request","id":7,"params":params})
        }
        Kind::Claude => {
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

fn outcome(kind: Kind, frame: &Value) -> &Value {
    match kind {
        Kind::Codex => &frame["result"],
        Kind::Claude => &frame["response"]["response"],
    }
}

#[test]
fn genuine_mcp_forms_and_urls_keep_typed_answers_on_both_hosts() {
    for kind in [Kind::Codex, Kind::Claude] {
        for url in [false, true] {
            let frame = request_frame(kind, url);
            let id = kind.request_id(&frame).unwrap();
            for action in ["accept", "decline", "cancel"] {
                let (source, question) = native::request(
                    kind,
                    &frame,
                    id,
                    "session",
                    Some("turn"),
                    "execution",
                    "parent-url",
                )
                .unwrap();
                let mut answer = json!({"action":action});
                if action == "accept" && !url {
                    answer["content"] = json!({"text":"  exact  ","one":"a","many":["c","b"]});
                }
                let response = source.response(kind, &question.answer(&answer).unwrap());
                assert_eq!(outcome(kind, &response), &answer);
                assert_eq!(
                    match kind {
                        Kind::Codex => &response["id"],
                        Kind::Claude => &response["response"]["request_id"],
                    },
                    id
                );
                if !url {
                    assert!(question.answer(&json!({"action":"accept","content":{"text":"hello","one":"z","many":["b"]}})).is_err());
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
        (Kind::Codex, codex, "printf Acme"),
        (Kind::Claude, claude, "/workspace/example"),
    ] {
        for action in ["accept", "decline", "cancel"] {
            let (source, question) = native::request(
                kind,
                &frame,
                kind.request_id(&frame).unwrap(),
                "session",
                Some("turn"),
                "execution",
                "url",
            )
            .unwrap();
            assert!(
                question.as_value()["params"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(text)
            );
            let reply = source.response(kind, &question.answer(&json!({"action":action})).unwrap());
            let reply = outcome(kind, &reply);
            match kind {
                Kind::Codex => assert_eq!(reply, &json!({"decision":action})),
                Kind::Claude if action == "accept" => assert_eq!(
                    reply,
                    &json!({"behavior":"allow","updatedInput":frame["request"]["input"]})
                ),
                Kind::Claude => {
                    assert_eq!(reply["behavior"], "deny");
                    assert_eq!(reply["interrupt"], action == "cancel");
                    assert!(reply.get("updatedInput").is_none());
                }
            }
        }
    }
}

#[test]
fn native_session_and_turn_mismatches_do_not_publish_a_prompt() {
    let codex = request_frame(Kind::Codex, false);
    let mut claude = request_frame(Kind::Claude, false);
    claude["session_id"] = json!("other");
    let mut conflicting = claude.clone();
    conflicting["session_id"] = json!("session");
    conflicting["request"]["session_id"] = json!("other");
    for (kind, frame, session, turn) in [
        (Kind::Codex, &codex, "other", "turn"),
        (Kind::Codex, &codex, "session", "other"),
        (Kind::Claude, &claude, "session", "turn"),
        (Kind::Claude, &conflicting, "session", "turn"),
    ] {
        assert!(matches!(
            native::request(
                kind,
                frame,
                kind.request_id(frame).unwrap(),
                session,
                Some(turn),
                "execution",
                "url"
            ),
            Err(native::MISMATCH)
        ));
    }
}

fn run(kind: Kind) -> (Run, UnixStream, UnixStream) {
    run_with_stop(kind, Arc::new(|| None))
}

fn run_with_stop(kind: Kind, stop: StopCheck) -> (Run, UnixStream, UnixStream) {
    let (stream, peer) = UnixStream::pair().unwrap();
    let (owner, parent) = UnixStream::pair().unwrap();
    let run = Run {
        io: Connection::new(ProtocolSession::fixture(stream, owner), kind, false, stop).unwrap(),
        kind,
        root: "/workspace".into(),
        workspace: "workspace".into(),
        phase: Phase::Running,
        prompt: String::new(),
        model: None,
        resume: None,
        session: Some("session".into()),
        turn: Some("turn".into()),
        startup: Instant::now(),
        seen: Vec::new(),
        questions: Relay::default(),
        text: String::new(),
        measurement: None,
        report_id: None,
        usage: Usage::default(),
        preceding: None,
        permission_mode: None,
    };
    (run, peer, parent)
}

#[test]
fn cancellation_at_native_handshake_prevents_prompt_delivery() {
    let (mut run, peer, _) = run_with_stop(Kind::Codex, Arc::new(|| Some(Stop::Cancelled)));
    run.phase = Phase::Thread;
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
        let (mut run, _, _) = run_with_stop(Kind::Codex, Arc::new(move || Some(stop)));
        run.phase = Phase::VerifyTail(Instant::now() + HISTORY_LIMIT);
        run.text = "completed result".into();
        let result = run.advance(Duration::ZERO).unwrap().unwrap();
        assert_eq!(result["outcome"], "completed");
        assert_eq!(result["text"], "completed result");
    }
}

#[test]
fn two_questions_from_one_child_resolve_by_request_id_and_ignore_late_answers() {
    for kind in [Kind::Codex, Kind::Claude] {
        let (mut run, peer, _) = run(kind);
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let first = request_frame(kind, false);
        let mut second = request_frame(kind, true);
        let cancel = match kind {
            Kind::Codex => {
                second["id"] = json!(8);
                json!({"method":"serverRequest/resolved","params":{"threadId":"session","requestId":7}})
            }
            Kind::Claude => {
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
            Kind::Codex => assert_eq!(reply["id"], 8),
            Kind::Claude => assert_eq!(reply["response"]["request_id"], "8"),
        }
        assert_eq!(outcome(kind, &reply), &json!({"action":"accept"}));
        assert!(run.questions().is_none());
    }
}

#[test]
fn dropping_a_parked_run_closes_its_child_and_foreground_owner_without_an_answer() {
    let (mut run, mut peer, parent) = run(Kind::Claude);
    run.frame(&request_frame(Kind::Claude, false), Instant::now())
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
        let (mut run, peer, _) = run(Kind::Codex);
        run.phase = Phase::Thread;
        run.resume = Some("session".into());
        assert_eq!(
            run.frame(&reply, Instant::now()).unwrap_err().code,
            "agent_protocol"
        );
        assert!(run.resumable().is_none());
        drop(run);
        assert!(read_frame(peer).unwrap().is_none());
    }
}

#[test]
fn unsupported_native_inputs_fail_the_turn_and_claude_mismatched_results_refuse() {
    let (mut codex, peer, _) = run(Kind::Codex);
    let request = json!({"id":7,"method":"item/fileChange/requestApproval","params":{
        "threadId":"session","turnId":"turn"
    }});
    assert_eq!(
        codex.frame(&request, Instant::now()).unwrap_err().code,
        "agent_relay_input"
    );
    let (_, reply) = read_frame(peer).unwrap().unwrap();
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["id"], request["id"]);
    assert_eq!(reply["error"]["code"], -32000);
    assert!(codex.questions().is_none());
    codex.complete(Outcome::Interrupted, Instant::now());
    assert!(codex.resumable().is_none());

    let (mut claude, _, _) = run(Kind::Claude);
    let result = json!({"type":"result","subtype":"success","is_error":false,"session_id":"other"});
    assert_eq!(
        claude.frame(&result, Instant::now()).unwrap_err().code,
        "agent_protocol"
    );
}

#[test]
fn a_finished_turn_reports_the_permission_mode_hub_launched_claude_with() {
    use crate::features::agents::permission_mode::{Reason, Selection};
    let (mut claude, _, _) = run(Kind::Claude);
    let result = claude.result(Outcome::Completed);
    assert!(result.get("permission_mode").is_none(), "{result}");
    claude.permission_mode = Some(Selection::Auto);
    let result = claude.result(Outcome::Completed);
    assert_eq!(result["permission_mode"], "auto", "{result}");
    assert_eq!(result["outcome"], "completed", "{result}");
    claude.permission_mode = Some(Selection::HostDefault(Reason::NotWorking));
    let result = claude.result(Outcome::Failed);
    assert_eq!(result["permission_mode"], "host_default", "{result}");
    assert_eq!(
        result["permission_mode_reason"], "shield_not_working",
        "{result}"
    );
}
