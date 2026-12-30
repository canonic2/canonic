//! Real Claude Code dispatch and local permissions, no account or hosted model.
#[path = "claude_steering/files.rs"]
mod files;
#[cfg(feature = "workflow-sqlite")]
#[path = "claude_steering/records.rs"]
mod records;
#[cfg(feature = "workflow-sqlite")]
#[path = "claude_steering/sdk.rs"]
mod sdk;
#[path = "claude_steering/stop.rs"]
mod stop;

use super::{Duration, Path, PathBuf, Value, json, limits, offline_with_loopback, runtime};
use canonic_agent_kit::{
    claude::{
        models::Selection,
        steering::{
            Action, Tracker,
            recovery::{reconcile, t3_uuid},
        },
    },
    dispatch::{Binding, Draft, Thread, queue::Schedule},
    sessions::{Exchange, InputMode, NativeProcess},
};
use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    time::Instant,
};

const FIRST: &str = "87ece453-1a78-48d1-9d27-43b224c27c62";
const SESSION: &str = "9c23be8e-3aa1-4e5e-8355-921576030cbe";

fn request(listener: &TcpListener) -> (TcpStream, Value) {
    let deadline = Instant::now() + Duration::from_secs(15);
    listener.set_nonblocking(true).unwrap();
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => panic!("missing loopback request"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut http = BufReader::new((&mut stream).take(2 * 1024 * 1024));
    let mut line = String::new();
    http.read_line(&mut line).unwrap();
    assert!(line.starts_with("POST /v1/messages?") || line.starts_with("POST /v1/messages "));
    let mut length = None;
    loop {
        line.clear();
        assert_ne!(http.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((key, n)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = Some(n.trim().parse::<usize>().unwrap());
        }
    }
    let mut data = vec![0; length.filter(|n| *n < 2 * 1024 * 1024).unwrap()];
    http.read_exact(&mut data).unwrap();
    (stream, serde_json::from_slice(&data).unwrap())
}

fn tool(root: &Path, name: &str) -> Value {
    json!({"file_path":root.join(name),"content":"local fixture"})
}

fn response(name: &str, model: &str, block: Value, delta: Value, reason: &str) -> String {
    let mut data = String::new();
    for event in [
        json!({"type":"message_start","message":{"type":"message","id":format!("msg_{name}"),
            "role":"assistant","model":model,"content":[],"stop_reason":null,
            "stop_sequence":null,"usage":{"input_tokens":100,"output_tokens":1}}}),
        json!({"type":"content_block_start","index":0,"content_block":block}),
        json!({"type":"content_block_delta","index":0,"delta":delta}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},
            "usage":{"output_tokens":23}}),
        json!({"type":"message_stop"}),
    ] {
        use std::fmt::Write as _;
        writeln!(
            data,
            "event: {}\ndata: {event}\n",
            event["type"].as_str().unwrap()
        )
        .unwrap();
    }
    data
}

fn respond(mut stream: TcpStream, data: &str) {
    write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{data}",data.len()).unwrap();
}

fn serve(listener: &TcpListener, root: &Path, model: &str, effort: &str) {
    for name in ["first", "second"] {
        let (stream, body) = request(listener);
        assert_eq!(body["stream"], true);
        assert_eq!(body["model"], model);
        assert_eq!(body["output_config"]["effort"], effort);
        println!("Claude requested {model} with {effort} effort for the {name} tool");
        let messages = body["messages"].to_string();
        assert!(messages.contains("start fixture"));
        let mut block = json!({"type":"tool_use","id":format!("toolu_{name}"),"name":"Write"});
        // The first gateway frame carries no input. Both consumers
        // must assemble exactly the path and contents in the next delta.
        if name != "first" {
            block["input"] = json!({});
        }
        let delta = json!({"type":"input_json_delta","partial_json":tool(root,name).to_string()});
        let data = response(name, model, block, delta, "tool_use");
        inspect_stream(&data, root, name, model);
        respond(stream, &data);
        if name == "second" {
            assert!(
                messages.contains("follow fixture"),
                "Claude did not consume the steer"
            );
        }
    }
}

fn inspect_stream(data: &str, root: &Path, name: &str, model: &str) {
    use canonic_agent_kit::sessions::inference::{Format, Request, Tool};
    let mut stream = Request::new(
        Format::Messages,
        model,
        None,
        "fixture",
        1000,
        &[Tool {
            name: "Write",
            description: "Write a private fixture",
            schema: &json!({"type":"object"}),
        }],
    )
    .expect("private Messages request")
    .stream();
    stream
        .feed(data.as_bytes(), |_| {})
        .expect("read gateway frames");
    let step = stream.finish().expect("complete Write arguments");
    assert_eq!(step.calls()[0].arguments, tool(root, name));
}

async fn send(child: &mut Exchange, frame: Value) {
    let mut bytes = serde_json::to_vec(&frame).unwrap();
    bytes.push(b'\n');
    child.send(&bytes).await.unwrap();
}

fn input(uuid: &str, text: &str) -> Value {
    json!({"type":"user","session_id":SESSION,"uuid":uuid,"parent_tool_use_id":null,
        "priority":"next","message":{"role":"user","content":text}})
}

fn binding() -> Binding {
    Binding {
        agent: "claude".into(),
        workspace: "temp".into(),
        environment: "host".into(),
        account: "local".into(),
    }
}

fn draft(text: &str) -> Draft {
    Draft {
        text: text.into(),
        attachments: Vec::new(),
    }
}

fn start(
    root: &Path,
    program: &Path,
    port: u16,
    selection: &Selection,
    tools: &str,
    persist: bool,
) -> Exchange {
    exchange(configure(root, program, port, selection, tools, persist))
}

fn configure(
    root: &Path,
    program: &Path,
    port: u16,
    selection: &Selection,
    tools: &str,
    persist: bool,
) -> std::process::Command {
    let mut command = offline_with_loopback(root, program, &[port]);
    if !persist {
        command.arg("--no-session-persistence");
    }
    command
        .env("PATH", "/usr/bin:/bin")
        .env("ANTHROPIC_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("CLAUDE_CONFIG_DIR", root)
        .env("CLAUDE_CODE_TMPDIR", root)
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .args([
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--session-id",
            SESSION,
            "--permission-prompt-tool",
            "stdio",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--tools",
            tools,
        ])
        .args(selection.arguments());
    command
}

fn exchange(command: std::process::Command) -> Exchange {
    NativeProcess::spawn(command.into())
        .unwrap()
        .exchange(Vec::new(), InputMode::Interactive, limits())
        .unwrap()
}

fn replay(root: &Path, snapshot: &[u8], expected: u64, next: u64) {
    use canonic_agent_kit::dispatch::history::{Context, Format, Limits, read};
    let (history, items) = serde_json::from_slice(snapshot).expect("pre-acknowledgement state");
    let (thread, interrupted) = Thread::<()>::recover(history).expect("recover turn");
    let mut queue = Schedule::recover(items, &thread).expect("recover queue");
    let turn = interrupted.expect("interrupted turn").id;
    let offer = queue
        .items()
        .next()
        .and_then(|item| item.offer())
        .expect("pending steer");
    let uuid = t3_uuid("provider-turn", "message-2").expect("recreate command");
    let paths: Vec<_> = fs::read_dir(root.join("projects"))
        .expect("temporary project cache")
        .map(|entry| {
            entry
                .expect("project")
                .path()
                .join(format!("{SESSION}.jsonl"))
        })
        .filter(|p| p.is_file())
        .collect();
    let [path] = paths.as_slice() else {
        panic!("expected one temporary transcript")
    };
    let mut file = fs::File::open(path).expect("private transcript");
    let imported = read(
        Format::ClaudeCode,
        BufReader::new(&mut file),
        Some(SESSION),
        Limits::default(),
    )
    .expect("import temporary transcript");
    assert_eq!(imported.context, Some(Context::Reply(123)));
    println!("Imported 100 input tokens and 23 output tokens from the final native reply.");
    let confirmed = reconcile(
        &mut queue,
        turn,
        SESSION,
        &[(&uuid, offer)],
        &mut file,
        1024 * 1024,
    )
    .expect("reconcile");
    assert_eq!(confirmed, [expected]);
    assert_eq!(
        queue.items().map(|item| item.id()).collect::<Vec<_>>(),
        [next]
    );
    println!(
        "Recovered the read follow-up from the native transcript without the live acknowledgement."
    );
}

async fn run(root: &Path, mut child: Exchange) {
    let mut thread = Thread::<()>::default();
    thread.queue().push_back(draft("start fixture"));
    let turn = thread.begin(binding(), false).unwrap().id;
    let mut tracker = Tracker::new(&thread, turn, SESSION, FIRST).unwrap();
    let mut queue = Schedule::default();
    send(
        &mut child,
        json!({"type":"control_request","request_id":"init",
        "request":{"subtype":"initialize"}}),
    )
    .await;
    let steer = queue.enqueue(1).unwrap();
    let next = queue.enqueue(1).unwrap();
    let mut asked = 0;
    let mut delivered = Vec::new();
    let mut saved = Vec::new();
    loop {
        let frame = child.next_record().await.expect("native reply");
        let update = tracker.observe(&thread, &mut queue, &frame).unwrap();
        delivered.extend(update.delivered);
        match frame["type"].as_str() {
            Some("control_response") if frame["response"]["request_id"] == "init" => {
                assert_eq!(frame["response"]["subtype"], "success");
                send(&mut child, input(FIRST, "start fixture")).await;
            }
            Some("control_request") => {
                let request = &frame["request"];
                assert_eq!(request["subtype"], "can_use_tool");
                assert_eq!(request["tool_name"], "Write");
                let name = match asked {
                    0 => "first",
                    1 => "second",
                    _ => panic!("extra permission request"),
                };
                assert_eq!(request["input"], tool(root, name));
                let answer = if asked == 0 {
                    let (offer, draft) = queue
                        .offer_steer(&thread, turn, steer, |_| {
                            Ok((binding(), draft("follow fixture")))
                        })
                        .unwrap();
                    let uuid = t3_uuid("provider-turn", "message-2").unwrap();
                    tracker.register(&thread, &queue, &uuid, offer).unwrap();
                    saved = serde_json::to_vec(&(thread.snapshot(), queue.snapshot())).unwrap();
                    send(&mut child, input(&uuid, &draft.text)).await;
                    json!({"behavior":"allow","updatedInput":request["input"]})
                } else {
                    json!({"behavior":"deny","message":"cancel","interrupt":true})
                };
                asked += 1;
                send(
                    &mut child,
                    json!({"type":"control_response","response":{"subtype":"success",
                    "request_id":frame["request_id"],"response":answer}}),
                )
                .await;
            }
            Some("result") => {
                assert_eq!(asked, 2);
                assert_eq!(frame["terminal_reason"], "aborted_tools");
                assert_eq!(update.action, Action::Finish);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(delivered, [steer]);
    thread.finish(turn, None, None).unwrap();
    assert_eq!(queue.items().len(), 1);
    assert_eq!(queue.items().next().unwrap().id(), next);
    assert_eq!(
        fs::read_to_string(root.join("first")).unwrap(),
        "local fixture"
    );
    assert!(!root.join("second").try_exists().unwrap());
    let process = child.finish().await.unwrap().unwrap();
    let (status, _) = process.capture(Vec::new(), limits()).await.unwrap();
    assert!(status.code().is_some(), "Claude exited by signal");
    replay(root, &saved, steer, next);
    println!(
        "Claude consumed the follow-up, wrote the first file and cancelled the second approval."
    );
}

fn approvals(model: &str, effort: &str) {
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::scope(|scope| {
        scope.spawn(|| serve(&listener, &root, model, effort));
        runtime().block_on(async {
            let selection = Selection::explicit(model, Some(effort)).unwrap();
            run(
                &root,
                start(&root, &program, port, &selection, "Write", true),
            )
            .await;
        });
    });
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_cancels_a_second_approval_after_a_steer() {
    approvals("claude-sonnet-4-6", "max");
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary with local loopback access"]
fn offline_claude_retains_opus_extra_high_through_a_steer() {
    approvals("claude-opus-4-7", "xhigh");
}
