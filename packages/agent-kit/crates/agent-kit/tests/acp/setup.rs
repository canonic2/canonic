use super::{Client, Event, Open, Session, Value, connected, json};
use canonic_agent_kit::{
    acp::{Instructions, McpFailure, Setup},
    relay::{self, Launch, LaunchOptions, Turn},
    terminal::Provider,
};
use std::time::Instant;

fn options() -> Setup {
    let mut setup = Setup::default();
    setup
        .servers
        .push(json!({"name":"acme","command":"acme server","args":["a b"],"env":[]}));
    setup
        .servers
        .push(json!({"name":"web","type":"http","url":"https://example.com/mcp","headers":[]}));
    setup.additional_directories = Some(vec![std::env::current_dir().expect("cwd")]);
    setup.settings = vec![
        ("effort".into(), json!("high")),
        ("check".into(), json!(false)),
    ];
    setup.instructions(Some(Instructions::Override("custom rules")));
    setup
}

fn caps() -> Value {
    json!({"mcpCapabilities":{"http":true},"sessionCapabilities":{
        "additionalDirectories":{},"options":{},"systemPrompt":{"mode":{"override":{}}}
    }})
}

fn foreground(setup: Setup) -> Turn {
    let launch = Launch::new(Provider::Gemini, "only user text", LaunchOptions::default())
        .expect("launch")
        .acp_setup(setup)
        .expect("ACP");
    let (turn, _, init) = launch.start(
        &relay::Client {
            name: "Acme",
            version: "1",
        },
        "job".into(),
        std::env::current_dir().expect("cwd"),
    );
    assert_eq!(
        init["params"]["clientCapabilities"]["session"]["configOptions"]["boolean"],
        json!({})
    );
    turn
}

fn advance(turn: &mut Turn, message: &Value, sent: &mut Vec<Value>) -> relay::Result<()> {
    turn.advance(Some(message), Instant::now(), |frame| {
        sent.push(frame.clone());
        Ok(())
    })?;
    Ok(())
}

fn initialized(capabilities: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":capabilities}})
}

#[test]
fn foreground_and_raw_open_share_reviewed_servers_folders_and_system_options() {
    let mut raw = connected(caps());
    let setup = options();
    let root = std::env::current_dir().unwrap();
    let session = Session {
        cwd: &root,
        servers: &setup.servers,
        additional_directories: setup.additional_directories.as_deref(),
    };
    let frame = raw
        .open_with(
            Open::New,
            &session,
            Some(Instructions::Override("custom rules")),
            &[("effort", json!("high")), ("check", json!(false))],
        )
        .unwrap();
    let mut turn = foreground(setup);
    let mut sent = Vec::new();
    advance(&mut turn, &initialized(&caps()), &mut sent).unwrap();
    assert_eq!(sent, [frame]);
    assert_eq!(
        sent[0]["params"]["configOptions"],
        json!([
        {"configId":"effort","value":"high"},{"configId":"check","type":"boolean","value":false}])
    );
    assert_eq!(sent[0]["params"]["mcpServers"], json!(options().servers));
    assert_eq!(
        sent[0]["params"]["systemPrompt"],
        json!({"mode":"override","content":[{"type":"text","text":"custom rules"}]})
    );
    assert_eq!(sent[0]["params"]["additionalDirectories"], json!([root]));
    let opened = json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"session"}});
    advance(&mut turn, &opened, &mut sent).unwrap();
    assert_eq!(
        sent[1]["params"],
        json!({"sessionId":"session","prompt":[{"type":"text","text":"only user text"}]})
    );
}

#[test]
fn setup_errors_never_issue_a_partial_session_or_move_instructions_into_user_text() {
    for field in [
        "/mcpCapabilities/http",
        "/sessionCapabilities/additionalDirectories",
        "/sessionCapabilities/options",
        "/sessionCapabilities/systemPrompt/mode/override",
    ] {
        let mut capabilities = caps();
        *capabilities.pointer_mut(field).unwrap() = Value::Null;
        let mut turn = foreground(options());
        let mut sent = Vec::new();
        assert!(advance(&mut turn, &initialized(&capabilities), &mut sent).is_err());
        assert_eq!(sent, [] as [Value; 0]);
    }
    let mut duplicate = options();
    duplicate.servers[1]["name"] = json!("acme");
    let mut repeated = options();
    repeated.settings.push(("effort".into(), json!("low")));
    let mut oversized = options();
    oversized.instructions(Some(Instructions::Append(&"a".repeat(relay::FRAME_BYTES))));
    for setup in [duplicate, repeated, oversized] {
        let mut sent = Vec::new();
        assert!(advance(&mut foreground(setup), &initialized(&caps()), &mut sent).is_err());
        assert_eq!(sent, [] as [Value; 0]);
    }
    assert!(
        Launch::new(Provider::Codex, "test", LaunchOptions::default())
            .unwrap()
            .acp_setup(options())
            .is_err()
    );
}

fn failure(client: &mut Client, error: &Value) -> Event {
    let root = std::env::current_dir().expect("cwd");
    let frame = client
        .open(
            Open::New,
            &Session {
                cwd: &root,
                servers: &options().servers,
                additional_directories: None,
            },
        )
        .expect("session");
    client
        .receive(json!({"jsonrpc":"2.0","id":frame["id"],"error":error}))
        .expect("failure")
}

#[test]
fn correlated_mcp_refusals_and_startup_failures_have_distinct_safe_diagnostics() {
    let mut raw = connected(caps());
    for (error, expected) in [
        (
            json!({"code":-32602,"message":"Invalid params: session-level mcpServers declarations are not supported. private"}),
            McpFailure::SessionServersRefused,
        ),
        (
            json!({"code":-32603,"message":"Internal error","data":{"details":"Acme does not support per-session MCP servers. private"}}),
            McpFailure::SessionServersRefused,
        ),
        (
            json!({"code":-32603,"message":"Internal error","data":{"details":"MCP private initialize failed: private"}}),
            McpFailure::InitializationFailed,
        ),
    ] {
        let response = failure(&mut raw, &error);
        assert_eq!(response.mcp_failure(), Some(expected));
        assert_eq!(McpFailure::classify("session/prompt", &error), None);
        let mut turn = foreground(options());
        let mut sent = Vec::new();
        advance(&mut turn, &initialized(&caps()), &mut sent).unwrap();
        let failure = advance(
            &mut turn,
            &json!({"jsonrpc":"2.0","id":2,"error":error}),
            &mut sent,
        )
        .unwrap_err();
        assert_eq!(failure.message, expected.message());
        assert!(!failure.to_string().contains("private"));
        assert_eq!(sent.len(), 1);
        let Event::Reply {
            result: Err(original),
            ..
        } = response
        else {
            panic!("missing original failure")
        };
        assert_eq!(original, error);
    }
    for error in [
        json!({"code":-32602,"message":"cwd is not supported"}),
        json!({"code":-32602,"message":"MCP servers configured. This model is not supported"}),
        json!({"code":-32000,"message":"MCP servers are not supported"}),
    ] {
        assert_eq!(failure(&mut raw, &error).mcp_failure(), None);
    }
}
