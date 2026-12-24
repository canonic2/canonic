//! A signed-out app-server writes a real rollout against one local response.
#[path = "codex_usage/stream.rs"]
mod stream;

use super::{
    AccountEvent, Duration, Value, codex_with_loopback, json, limits, runtime, signed_out_process,
};
use canonic_agent_kit::{
    codex::threads::{Action, Call, Plan, Success},
    dispatch::history::{
        Format,
        scan::{Discovery, discover},
    },
    usage::{Agent, Normalized, codex::Ledger},
};
use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::TcpListener,
    path::Path,
    time::Instant,
};

pub(super) fn receive(listener: &TcpListener) -> (std::net::TcpStream, Value) {
    let deadline = Instant::now() + Duration::from_secs(20);
    listener.set_nonblocking(true).unwrap();
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => panic!("no local model request"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = BufReader::new((&stream).take(1024 * 1024));
    let mut line = String::new();
    request.read_line(&mut line).unwrap();
    assert!(line.starts_with("POST /v1/responses "));
    let mut length = None;
    loop {
        line.clear();
        assert_ne!(request.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let length = length.unwrap();
    assert!(length < 1024 * 1024);
    let mut body = vec![0; length];
    request.read_exact(&mut body).unwrap();
    (
        stream,
        serde_json::from_slice(&body).expect("local responses request"),
    )
}

fn answer(listener: &TcpListener) -> Value {
    let (mut stream, request) = receive(listener);
    let message = json!({"type":"message","id":"m_one","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":"local only","annotations":[]} ]});
    let events = [
        json!({"type":"response.created","response":{"id":"resp_local","status":"in_progress","output":[]}}),
        json!({"type":"response.output_item.added","output_index":0,
            "item":{"type":"message","id":"m_one","role":"assistant","status":"in_progress","content":[]}}),
        json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"item_id":"m_one","delta":"local only"}),
        json!({"type":"response.output_item.done","output_index":0,"item":message}),
        json!({"type":"response.completed","response":{"id":"resp_local","status":"completed","output":[message],
            "usage":{"input_tokens":110,"input_tokens_details":{"cached_tokens":23},
                "output_tokens":10,"output_tokens_details":{"reasoning_tokens":2},"total_tokens":120}}}),
    ];
    let mut body = String::new();
    for event in events {
        body.push_str("data: ");
        body.push_str(&event.to_string());
        body.push_str("\n\n");
    }
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
    request["service_tier"].clone()
}

pub(super) fn local_command(root: &Path, port: u16) -> std::process::Command {
    configured_command(root, port, "")
}

fn configured_command(root: &Path, port: u16, config: &str) -> std::process::Command {
    fs::write(root.join("config.toml"), format!(
        "{config}[model_providers.localqa]\nname = \"Local QA\"\nbase_url = \"http://127.0.0.1:{port}/v1\"\nwire_api = \"responses\"\n"
    )).unwrap();
    codex_with_loopback(root, &[port])
}

async fn run(root: &Path, port: u16) {
    let process = signed_out_process(local_command(root, port)).await;
    let params = json!({"cwd":root, "ephemeral":false, "approvalPolicy":"never",
        "modelProvider":"localqa", "model":"gpt-5", "sandbox":"read-only"});
    turn(process, params).await;
}

async fn start_turn(process: &mut super::accounts::Process, params: Value) -> Value {
    let report = process
        .run_thread(
            Plan::single(Call::new(Action::Start, params.clone()).unwrap()),
            |call| call.action() == Action::Start && call.params() == &params,
            |_| {},
        )
        .await
        .unwrap();
    let Success::Native {
        action: Action::Start,
        body,
    } = report.result.unwrap()
    else {
        panic!("local profile");
    };
    assert_eq!(body["modelProvider"], "localqa");
    let id = body["thread"]["id"].as_str().unwrap();
    process
        .send(|_| {
            Ok(json!({"id":"qa-usage","method":"turn/start",
        "params":{"threadId":id, "input":[{"type":"text","text":"offline usage"}]}}))
        })
        .await
        .unwrap();
    body
}

async fn turn(mut process: super::accounts::Process, params: Value) -> Value {
    let body = start_turn(&mut process, params).await;
    let id = body["thread"]["id"].as_str().unwrap();
    loop {
        if let AccountEvent::Other(frame) = process.next().await.unwrap() {
            assert!(frame["error"].is_null(), "local turn request failed");
            if frame["method"] == "turn/completed" && frame["params"]["threadId"] == id {
                assert_eq!(frame["params"]["turn"]["status"], "completed");
                break;
            }
        }
    }
    assert!(process.shutdown(limits()).await.unwrap().success());
    body["serviceTier"].clone()
}

#[test]
#[ignore = "Requires the selected Codex app-server with offline loopback permission on macOS"]
fn offline_codex_sends_standard_for_delegation_on_a_fast_profile() {
    use canonic_agent_kit::{
        codex::models::{Options, Query},
        dispatch::t3::tiers::{Caller, Request, Target},
    };
    for (caller, expected_thread, expected_wire) in [
        (Caller::Direct, "priority", json!("priority")),
        (Caller::Linked, "default", Value::Null),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let command = configured_command(
            &root,
            listener.local_addr().unwrap().port(),
            "service_tier = \"priority\"\n",
        );
        let runtime = runtime();
        let mut process = runtime.block_on(signed_out_process(command));
        let mut params = runtime.block_on(async {
            process
                .send(|client| client.config(None, false))
                .await
                .unwrap();
            let super::Reply::Config(settings) = super::account_reply(&mut process).await else {
                panic!("expected global settings")
            };
            let configured = settings.config()["service_tier"].as_str();
            assert_eq!(configured, Some("priority"));
            let catalog = process
                .discover_models(Query::default(), |_| {})
                .await
                .unwrap();
            let model = catalog
                .page(None, None)
                .unwrap()
                .items
                .iter()
                .find(|model| model.service_tiers().iter().any(|t| t.id == "priority"))
                .expect("an advertised Fast model");
            let target = Target {
                instance: "local",
                model,
                configured,
            };
            let tier = target.resolve(caller, &[], Request::Omitted).unwrap();
            catalog
                .select(
                    model.id(),
                    Options {
                        service_tier: tier.native(),
                        ..Options::default()
                    },
                )
                .unwrap()
                .thread_params()
        });
        params["modelProvider"] = json!("localqa");
        params["cwd"] = json!(root);
        params["ephemeral"] = json!(true);
        params["approvalPolicy"] = json!("never");
        params["sandbox"] = json!("read-only");
        let (thread, wire) = std::thread::scope(|scope| {
            let server = scope.spawn(|| answer(&listener));
            (
                runtime.block_on(turn(process, params)),
                server.join().unwrap(),
            )
        });
        println!("App-server tier {thread}, local Responses tier {wire}");
        assert_eq!(thread, expected_thread);
        assert_eq!(wire, expected_wire);
    }
}

#[test]
#[ignore = "Requires the selected Codex app-server with offline loopback permission on macOS"]
fn offline_codex_reconciles_usage_from_a_native_rollout() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::scope(|scope| {
        scope.spawn(|| answer(&listener));
        runtime().block_on(run(&root, port));
    });
    let files = discover(
        &root.join("sessions"),
        Format::Codex,
        "local",
        Discovery::default(),
    )
    .unwrap();
    assert_eq!(files.candidates.len(), 1);
    let file = &files.candidates[0];
    assert!(file.bytes() < 1024 * 1024);
    let mut ledger = Ledger::new(16);
    let mut measured = Vec::new();
    let mut requests = 0;
    let mut snapshots = 0;
    for (index, line) in fs::read_to_string(file.path()).unwrap().lines().enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        requests += usize::from(row["type"] == "token_usage_record");
        snapshots += usize::from(row["payload"]["type"] == "token_count");
        // The fixture has one turn and ordered lines without replays.
        measured.extend(
            ledger
                .observe(&row, i64::try_from(index).unwrap(), ())
                .unwrap(),
        );
    }
    println!("Native usage records {requests}, context snapshots {snapshots}");
    assert!(snapshots > 0);
    assert_eq!(ledger.pending(), 0);
    assert_eq!(ledger.omitted(), 0);
    assert_eq!(measured.len(), 1);
    let usage = Normalized::from_raw(Agent::CODEX, measured[0].tokens);
    assert_eq!(
        (usage.total, usage.cache_read_input, usage.reasoning_output),
        (120, 23, 2)
    );
}
