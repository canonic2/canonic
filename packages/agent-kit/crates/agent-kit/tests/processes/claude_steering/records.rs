//! The installed CLI discovers and calls an in-process MCP server. Only
//! the Messages endpoint is synthetic. No hosted model or account is used.
#[path = "../../mcp_exposure/endpoint.rs"]
mod endpoint;

use super::{
    Value, json, request, respond, response, runtime,
    sdk::{MESSAGE, MODEL, run},
};
use canonic_agent_kit::mcp::exposure::Mode;
use endpoint::{DELETE, Endpoint, LIST, SET};
use std::{net::TcpListener, path::PathBuf};
const NAMES: [&str; 3] = [
    "mcp__acme__record_set",
    "mcp__acme__record_list",
    "mcp__acme__record_delete",
];

fn content() -> Value {
    json!({"title":"Build signal"})
}

const PROXY: [&str; 4] = [
    "mcp__acme__tool_search",
    "mcp__acme__tool_call",
    "mcp__acme__tool_call",
    "mcp__acme__tool_call",
];

fn model(listener: &TcpListener, sequence: &[&str], proxy: bool) {
    for (i, &name) in sequence.iter().enumerate() {
        let (stream, body) = request(listener);
        let messages = body["messages"].to_string();
        assert!(messages.contains(MESSAGE));
        assert!(
            body["tools"]
                .as_array()
                .expect("advertised tools")
                .iter()
                .any(|tool| tool["name"] == name),
            "missing {name}"
        );
        let index = i.checked_sub(usize::from(proxy));
        let args = match index {
            None => json!({"query":"record"}),
            Some(n) => {
                if proxy {
                    assert!(messages.contains("inputSchema"));
                    assert!(
                        !body["tools"]
                            .as_array()
                            .expect("tool list")
                            .iter()
                            .any(|t| t["name"] == NAMES[n])
                    );
                }
                let args = record_input(n, &messages);
                if proxy {
                    let target = [SET, LIST, DELETE][n];
                    json!({"name":target,"arguments":args})
                } else {
                    args
                }
            }
        };
        let block =
            json!({"type":"tool_use","id":format!("toolu_record_{i}"),"name":name,"input":{}});
        let delta = json!({"type":"input_json_delta","partial_json":args.to_string()});
        respond(
            stream,
            &response(&i.to_string(), MODEL, block, delta, "tool_use"),
        );
    }
    let (stream, body) = request(listener);
    assert!(
        body["messages"]
            .to_string()
            .contains(&format!("toolu_record_{}", sequence.len() - 1))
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

fn record_input(index: usize, messages: &str) -> Value {
    match index {
        0 => content(),
        1 => {
            assert!(messages.contains("saved"));
            json!({})
        }
        _ => {
            assert!(messages.contains("current"));
            json!({})
        }
    }
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_calls_record_tools_on_a_private_mcp_session() {
    exercise(&NAMES, false);
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_calls_record_tools_through_deferred_proxy() {
    exercise(&PROXY, true);
}

fn exercise(sequence: &[&str], proxy: bool) {
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let profile = tempfile::tempdir().expect("profile");
    let root = profile.path().canonicalize().expect("root");
    let mut endpoint = Endpoint::open(if proxy { Mode::Proxy } else { Mode::Full });
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback");
    let port = listener.local_addr().expect("bound").port();
    std::thread::scope(|scope| {
        scope.spawn(|| model(&listener, sequence, proxy));
        runtime().block_on(run(
            &root,
            &program,
            port,
            |frame| endpoint.receive(frame),
            sequence,
        ));
    });
    assert_eq!(endpoint.calls, [SET, LIST, DELETE]);
    assert!(endpoint.record.is_none());
}
