//! Run installed Claude against one private SDK server.
use super::{
    FIRST, Selection, Value, configure, exchange, input, json, limits, request, respond, response,
    runtime, send,
};
use canonic_agent_kit::claude::mcp::Server;
use std::{
    net::TcpListener,
    path::{Path, PathBuf},
};
#[path = "../../run_output/endpoint.rs"]
mod endpoint;
#[cfg(feature = "t3-inbox")]
#[path = "../../t3_inbox/endpoint.rs"]
mod inbox;

pub(super) const MODEL: &str = "claude-sonnet-4-6";
pub(super) const MESSAGE: &str = "Private tool fixture";

pub(super) async fn run(
    root: &Path,
    program: &Path,
    port: u16,
    mut receive: impl FnMut(Value) -> Option<Value>,
    sequence: &[&str],
) {
    let server = Server::new("acme").expect("SDK server");
    let selection = Selection::explicit(MODEL, None).expect("fixture model");
    let mut command = configure(root, program, port, &selection, "", false);
    command
        .env("ENABLE_TOOL_SEARCH", "false")
        .arg("--mcp-config")
        .arg(json!({"mcpServers":server.servers()}).to_string());
    let mut child = exchange(command);
    send(
        &mut child,
        json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}),
    )
    .await;
    let mut index = 0;
    loop {
        let event = child.next_record().await.expect("native MCP reply");
        match event["type"].as_str() {
            Some("control_response") if event["response"]["request_id"] == "init" => {
                assert_eq!(event["response"]["subtype"], "success");
                send(&mut child, input(FIRST, MESSAGE)).await;
            }
            Some("control_request") if event["request"]["subtype"] == "mcp_message" => {
                let reply = server
                    .respond(&event, |message| {
                        if message["method"] == "tools/call" {
                            assert_eq!(
                                format!(
                                    "mcp__acme__{}",
                                    message["params"]["name"].as_str().expect("name")
                                ),
                                sequence[index]
                            );
                            index += 1;
                        }
                        Ok(receive(message))
                    })
                    .expect("correlated response");
                send(&mut child, reply).await;
            }
            Some("control_request") => {
                let tool = &event["request"];
                assert_eq!(tool["subtype"], "can_use_tool");
                assert_eq!(tool["tool_name"], sequence[index]);
                send(&mut child,json!({"type":"control_response","response":{"subtype":"success",
                    "request_id":event["request_id"],"response":{"behavior":"allow","updatedInput":tool["input"]}}})).await;
            }
            Some("result") => {
                assert_eq!(event["subtype"], "success");
                assert_eq!(event["result"], "fixture complete");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(index, sequence.len());
    let process = child
        .finish()
        .await
        .expect("end session")
        .expect("provider process");
    let (status, _) = process
        .capture(Vec::new(), limits())
        .await
        .expect("provider exit");
    assert!(status.success());
}

const TOOLS: [&str; 3] = [
    "mcp__acme__send_to_user",
    "mcp__acme__t3_submit_output",
    "mcp__acme__t3_submit_output",
];

fn turns(listener: &TcpListener, tools: &[&str], inputs: &[Value], expected: &[&str]) {
    assert_eq!(inputs.len(), tools.len());
    assert_eq!(inputs.len() + 1, expected.len());
    for (i, args) in inputs.iter().enumerate() {
        let (stream, body) = request(listener);
        let latest = body["messages"]
            .as_array()
            .and_then(|items| items.last())
            .expect("latest message");
        assert!(latest["content"].to_string().contains(expected[i]));
        let name = tools[i];
        assert!(
            body["tools"]
                .as_array()
                .expect("tool catalog")
                .iter()
                .any(|t| t["name"] == name)
        );
        let block =
            json!({"type":"tool_use","id":format!("toolu_turn_{i}"),"name":name,"input":{}});
        let delta = json!({"type":"input_json_delta","partial_json":args.to_string()});
        respond(
            stream,
            &response(&i.to_string(), MODEL, block, delta, "tool_use"),
        );
    }
    let (stream, body) = request(listener);
    let latest = body["messages"]
        .as_array()
        .and_then(|items| items.last())
        .expect("final result");
    assert!(
        latest["content"]
            .to_string()
            .contains(expected[inputs.len()])
    );
    respond(
        stream,
        &response(
            "done",
            MODEL,
            json!({"type":"text","text":""}),
            json!({"type":"text_delta","text":"fixture complete"}),
            "end_turn",
        ),
    );
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_retries_structured_output_after_showing_a_draft() {
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().canonicalize().unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut host = endpoint::Endpoint::new(&state);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            turns(
                &listener,
                &TOOLS,
                &[
                    json!({"message":"**Draft**\n\nReady."}),
                    json!({"json":"invalid"}),
                    json!({"json":"{\"color\":\"blue\"}"}),
                ],
                &[
                    MESSAGE,
                    "**Draft**",
                    "Expected valid JSON text",
                    "accepted-run",
                ],
            )
        });
        runtime().block_on(run(
            &root,
            &program,
            port,
            |frame| host.receive(frame),
            &TOOLS,
        ));
    });
    assert_eq!(host.shown, ["**Draft**\n\nReady."]);
    assert_eq!(host.accepted(), json!({"color":"blue"}));
}

#[cfg(feature = "t3-inbox")]
#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_edits_queue_and_answers_a_question() {
    use canonic_agent_kit::{dispatch::t3::inbox::Status, mcp::Wire};
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let profile = tempfile::tempdir().unwrap();
    let root = profile.path().canonicalize().unwrap();
    let mut host = inbox::Endpoint::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let names = [
        "mcp__acme__t3_queue",
        "mcp__acme__t3_queue",
        "mcp__acme__t3_pending_request",
        "mcp__acme__t3_pending_request",
    ];
    std::thread::scope(|scope| {
        scope.spawn(|| {
            turns(
                &listener,
                &names,
                &[
                    json!({"action":"edit","queuedRunId":"first","text":"revised"}),
                    json!({"action":"read","queuedRunId":"first"}),
                    json!({"action":"read","requestId":"ask"}),
                    json!({"action":"respond","requestId":"ask","answers":{"\"0\"":"green"}}),
                ],
                &[MESSAGE, "sequence", "revised", "Choose a color", "22"],
            )
        });
        runtime().block_on(run(
            &root,
            &program,
            port,
            |frame| host.exchange(frame).expect("inbox response"),
            &names,
        ));
    });
    assert_eq!(host.queue[0].text, "revised");
    assert_eq!(host.commands.len(), 1);
    assert_eq!(host.commands[0]["answers"], json!({"0":"green"}));
    assert!(host.requests[0].status == Status::Pending);
    assert!(host.requests[1].status == Status::Resolved);
}
