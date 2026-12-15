//! `hub mcp auth relay` as an agent without a headers helper runs it: one
//! stdio MCP session relayed to the passthrough, reusing a login that another
//! agent made through its own native login.

use super::{Harness, WAIT};
use crate::owned_child::OwnedChild;
use serde_json::{Value, json};
use std::{
    io::{BufRead as _, BufReader, ErrorKind, Write as _},
    net::TcpListener,
    process::{ChildStdin, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

/// A running relay, with the JSON-RPC messages it writes.
struct Relay {
    child: OwnedChild,
    stdin: Option<ChildStdin>,
    messages: mpsc::Receiver<Value>,
}

impl Relay {
    fn start(harness: &Harness, address: &str) -> Self {
        let mut command = Command::new(&harness.executable);
        command
            .args(["mcp", "auth", "relay", address])
            .current_dir(&harness.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        harness.configure(&mut command);
        let mut child = command.spawn().expect("start the relay");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("relay stdout");
        let (send, messages) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                let message = serde_json::from_str(&line)
                    .unwrap_or_else(|_| panic!("relay output must be JSON-RPC: {line}"));
                if send.send(message).is_err() {
                    return;
                }
            }
        });
        Self {
            child: OwnedChild(child),
            stdin,
            messages,
        }
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("relay stdin");
        writeln!(stdin, "{message}").expect("write to the relay");
    }

    /// The next message `wanted` accepts, skipping others.
    fn expect(&self, wanted: impl Fn(&Value) -> bool) -> Value {
        let until = Instant::now() + WAIT;
        loop {
            let remaining = until.saturating_duration_since(Instant::now());
            let message = self
                .messages
                .recv_timeout(remaining)
                .expect("the relay wrote the expected message");
            if wanted(&message) {
                return message;
            }
        }
    }

    fn reply(&self, id: u64) -> Value {
        self.expect(|message| message["id"] == id)
    }

    /// Close standard input, as an agent ending its session does.
    fn finish(mut self) -> ExitStatus {
        drop(self.stdin.take());
        let until = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.0.try_wait().expect("relay status") {
                return status;
            }
            assert!(Instant::now() < until, "the relay did not exit");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn initialize(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},
        "clientInfo":{"name":"acme-agent","version":"1.0"}}})
}

#[test]
fn an_agent_without_a_headers_helper_reuses_a_login_through_the_relay() {
    let harness = Harness::new();
    // No manager runs yet: the relay starts it, and has no login to use.
    let mut relay = Relay::start(&harness, &harness.address());
    relay.send(&initialize(1));
    let refused = relay.reply(1);
    let reason = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(reason.contains("Log in once from Claude Code"), "{refused}");

    // Another agent logs in natively; the relay's session then reuses it.
    harness.first_login();
    relay.send(&initialize(2));
    assert_eq!(relay.reply(2)["result"]["serverInfo"]["name"], "acme");
    relay.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    relay.expect(|message| message["params"]["data"] == "hello from acme");
    relay.send(&json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}));
    assert_eq!(relay.reply(3)["result"]["tools"][0]["name"], "echo");

    // Server messages arrive on the GET stream the relay holds open.
    let until = Instant::now() + WAIT;
    while harness.mcp.open_streams() == 0 {
        assert!(Instant::now() < until, "the GET stream did not open");
        thread::sleep(Duration::from_millis(20));
    }
    harness.mcp.notify("from the server");
    relay.expect(|message| message["params"]["data"] == "from the server");

    relay.send(&json!({"jsonrpc":"2.0","id":4,"method":"tools/call",
        "params":{"name":"echo","arguments":{"text":"relayed"}}}));
    assert_eq!(relay.reply(4)["result"]["content"][0]["text"], "relayed");
    assert!(relay.finish().success());
    assert_eq!(harness.mcp.deletes(), 1);
    let call = harness
        .mcp
        .seen()
        .into_iter()
        .rfind(|seen| seen.method.as_deref() == Some("tools/call"))
        .expect("the call reached the server");
    assert_eq!(call.protocol.as_deref(), Some("2025-06-18"));
    assert!(call.session.is_some());

    // An entry naming another port is refused before anything is relayed.
    let other = harness.address().replace(
        &format!(":{}/", harness.port),
        &format!(":{}/", harness.port + 1),
    );
    let output = harness.hub_command(&["mcp", "auth", "relay", &other]);
    assert!(!output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("targets port"), "{stderr}");
}

#[test]
fn the_relay_sends_nothing_when_another_program_holds_the_port() {
    let harness = Harness::new();
    let squatter = TcpListener::bind(("127.0.0.1", harness.port)).expect("bind");
    squatter.set_nonblocking(true).expect("nonblocking");
    let output = harness.hub_command(&["mcp", "auth", "relay", &harness.address()]);
    assert!(!output.status.success(), "the relay must not use the port");
    assert!(
        output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("another program holds the port"),
        "{stderr}"
    );
    assert_eq!(
        squatter.accept().map(drop).unwrap_err().kind(),
        ErrorKind::WouldBlock,
        "the relay connected to the other program"
    );
}
