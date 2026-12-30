use super::{Client, Event, Value, connected, json, relay, reply};
use canonic_agent_kit::acp::terminal::{Exit, Host, Job, Launch, Limits, Request};

fn enabled() -> Client {
    let mut client = Client::default();
    let init = client
        .initialize(
            &relay::Client {
                name: "host",
                version: "1",
            },
            json!({"terminal":true}),
        )
        .expect("init");
    reply(
        &mut client,
        &init,
        json!({"protocolVersion":1,"agentCapabilities":{}}),
    );
    client
}

fn call(client: &mut Client, id: u32, method: &str, params: Value) -> u128 {
    let mut frame = json!({"jsonrpc":"2.0","id":id,"method":format!("terminal/{method}")});
    frame["params"] = params;
    let Event::Request { key, .. } = client.receive(frame).expect("request") else {
        panic!("missing request");
    };
    key
}

struct Command {
    bytes: Vec<u8>,
    done: bool,
}

impl Job for Command {
    fn poll(&mut self, emit: &mut dyn FnMut(&[u8])) -> relay::Result<Option<Exit>> {
        emit(&self.bytes);
        self.bytes.clear();
        Ok(self.done.then_some(Exit {
            exit_code: None,
            signal: Some("SIGKILL".to_owned()),
        }))
    }
    fn kill(&mut self) -> relay::Result<()> {
        self.done = true;
        Ok(())
    }
}

fn unexpected(_: &Launch) -> relay::Result<Option<Command>> {
    panic!("unexpected launch")
}

fn open(host: &mut Host<Command>, client: &mut Client, bytes: Vec<u8>) -> Value {
    let key = call(
        client,
        1,
        "create",
        json!({"sessionId":"a","command":"check"}),
    );
    let answer = host
        .handle(client, key, |_| Ok(Some(Command { bytes, done: false })))
        .expect("accepted")
        .expect("id");
    assert!(host.handle(client, key, unexpected).is_err());
    client.reply(key, Ok(answer.clone())).expect("send");
    json!({"sessionId":"a","terminalId":answer["terminalId"]})
}

#[test]
fn only_reviewed_pending_requests_can_start_once_in_their_own_session() {
    let mut off = connected(json!({"terminal":true}));
    assert!(Host::<Command>::new(&off, "a", 1, 1024).is_err());
    let key = call(
        &mut off,
        1,
        "create",
        json!({"sessionId":"a","command":"check"}),
    );
    assert!(off.terminal_request(key).is_none());
    let mut client = enabled();
    let mut host = Host::new(&client, "a", 1, 1024).expect("enabled");
    let key = call(
        &mut client,
        1,
        "create",
        json!({"sessionId":"b","command":"check"}),
    );
    assert!(host.handle(&client, key, unexpected).is_err());
    let key = call(
        &mut client,
        2,
        "create",
        json!({"sessionId":"a","command":"check",
        "args":["a b"],"env":[{"name":"PRIVATE","value":"hidden"}],"outputByteLimit":50}),
    );
    let Some(("a", Request::Create(launch))) = client.terminal_request(key) else {
        panic!("review")
    };
    assert_eq!(launch.env[0].value, "hidden");
    let denied = host
        .handle(&client, key, |spec| {
            assert_eq!(spec.args, ["a b"]);
            Ok(None)
        })
        .expect_err("denied");
    assert_eq!(denied.code, "acp_denied");
    assert!(!denied.to_string().contains("hidden"));
    assert!(host.handle(&client, key, unexpected).is_err());
    let key = call(
        &mut client,
        3,
        "create",
        json!({"sessionId":"a","command":"check"}),
    );
    client
        .receive(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":3}}))
        .expect("withdraw");
    assert!(host.handle(&client, key, unexpected).is_err());
    let mut other = enabled();
    let key = call(
        &mut other,
        3,
        "create",
        json!({"sessionId":"a","command":"check"}),
    );
    assert!(host.handle(&other, key, unexpected).is_err());
}

#[test]
fn malformed_fields_cannot_be_silently_dropped_during_review() {
    let mut client = enabled();
    for mut params in [
        json!({"args":[true]}),
        json!({"cwd":"relative"}),
        json!({"outputByteLimit":-1}),
        json!({"env":[{"name":"A","value":"x"},{"name":"A","value":"y"}]}),
        json!({"env":[{"name":"A=B","value":"x"}]}),
        json!({"args":["arg\u{0}tail"]}),
    ] {
        params["command"] = json!("check");
        params["sessionId"] = json!("a");
        let key = call(&mut client, 1, "create", params);
        assert!(client.terminal_request(key).is_none());
        client
            .reply(key, Err(json!({"code":-32602,"message":"Invalid"})))
            .expect("reject");
    }
}

#[test]
fn pending_wait_allows_other_calls_kill_preserves_output_release_invalidates() {
    let mut client = enabled();
    let mut host = Host::new(&client, "a", 1, 4).expect("enabled");
    let target = open(&mut host, &mut client, "one🌍end".as_bytes().to_vec());
    let wait = call(&mut client, 2, "wait_for_exit", target.clone());
    assert!(
        host.handle(&client, wait, unexpected)
            .expect("pending")
            .is_none()
    );
    let create = call(
        &mut client,
        3,
        "create",
        json!({"sessionId":"a","command":"another"}),
    );
    assert!(host.handle(&client, create, unexpected).is_err());
    let key = call(&mut client, 4, "output", target.clone());
    assert_eq!(
        host.handle(&client, key, unexpected).expect("live"),
        Some(json!({"output":"end","truncated":true}))
    );
    let key = call(&mut client, 5, "kill", target.clone());
    assert_eq!(
        host.handle(&client, key, unexpected).expect("kill"),
        Some(json!({}))
    );
    let changes = host.poll();
    assert_eq!(changes.len(), 1);
    assert!(changes[0].1.is_ok());
    assert!(host.poll().is_empty());
    let exit = host
        .handle(&client, wait, unexpected)
        .expect("wait")
        .expect("done");
    assert_eq!(exit, json!({"exitCode":null,"signal":"SIGKILL"}));
    let id = target["terminalId"].as_str().unwrap();
    let (history, status) = host.observed(id).unwrap();
    assert_eq!(history.tail(), ("end".to_owned(), true));
    assert_eq!(status.unwrap().signal.as_deref(), Some("SIGKILL"));
    let key = call(&mut client, 6, "output", target.clone());
    assert_eq!(
        host.handle(&client, key, unexpected).expect("final"),
        Some(json!({"output":"end","truncated":true,"exitStatus":exit}))
    );
    let release = call(&mut client, 7, "release", target.clone());
    assert!(host.handle(&client, release, unexpected).is_ok());
    assert!(host.observed(id).is_none());
    let key = call(&mut client, 8, "output", target);
    assert!(host.handle(&client, key, unexpected).is_err());
    let _ = open(&mut host, &mut client, vec![]);
}

fn command_id(target: &Value) -> &str {
    target["terminalId"].as_str().expect("created terminal ID")
}

fn release<J: Job>(host: &mut Host<J>, client: &mut Client, target: &Value) {
    let key = call(client, 2, "release", target.clone());
    let response = host
        .handle(client, key, |_| panic!("release cannot launch"))
        .expect("release terminal")
        .expect("release response");
    client
        .reply(key, Ok(response))
        .expect("acknowledge release");
}

#[test]
fn a_late_tool_update_can_render_private_output_without_reviving_the_command() {
    let mut client = enabled();
    let mut host = Host::with_limits(
        &client,
        "a",
        Limits {
            total_bytes: 10,
            ..Limits::T3
        },
    )
    .unwrap();
    let live = open(&mut host, &mut client, b"live".to_vec());
    let prior = open(&mut host, &mut client, "🌍ok".as_bytes().to_vec());
    assert!(host.poll().is_empty());
    release(&mut host, &mut client, &prior);
    let _next = open(&mut host, &mut client, b"z".to_vec());
    assert!(host.poll().is_empty());
    let id = command_id(&prior);
    assert_eq!(
        host.observed(command_id(&live)).unwrap().0.tail(),
        ("live".into(), false)
    );
    assert!(host.observed(id).is_none());
    assert!(host.snapshot("b", id).is_none());
    for action in ["output", "wait_for_exit", "kill", "release"] {
        let key = call(&mut client, 3, action, prior.clone());
        assert!(host.handle(&client, key, unexpected).is_err());
        client
            .reply(key, Err(json!({"code":-32602,"message":"Released"})))
            .unwrap();
    }
    let Event::Update(mut update) = client
        .receive(json!({"jsonrpc":"2.0","method":"session/update",
        "params":{"sessionId":"a","update":{"sessionUpdate":"tool_call_update","toolCallId":"read",
        "content":[{"type":"terminal","terminalId":id},{"type":"terminal","terminalId":"unknown"},
                   {"type":"diff","path":"file"}]}}}))
        .unwrap()
    else {
        panic!("tool update")
    };
    let view = host
        .project(&client, &update, |key, snapshot| {
            if key == "unknown" {
                assert!(snapshot.is_none());
                return None;
            }
            let snapshot = snapshot.unwrap();
            assert!(snapshot.released);
            assert!(snapshot.status.is_none());
            let (tail, lost) = snapshot.history.tail();
            assert!(lost);
            Some(tail)
        })
        .unwrap();
    assert_eq!(
        view["content"][0],
        json!({"type":"content","content":{"type":"text","text":"ok"}})
    );
    assert_eq!(view["content"][1], update.data["content"][1]);
    assert_eq!(view["content"][2], update.data["content"][2]);
    assert_eq!(update.data["content"][0]["type"], "terminal");
    assert!(
        host.project(&enabled(), &update, |_, _| panic!("different client"))
            .is_err()
    );
    assert!(
        host.project(&client, &update, |_, _| Some(
            "x".repeat(relay::FRAME_BYTES)
        ))
        .is_err()
    );
    update.session = "other".into();
    assert!(
        host.project(&client, &update, |_, _| panic!("different session"))
            .is_err()
    );
}

#[test]
fn snapshot_count_and_byte_pressure_use_creation_order_even_after_out_of_order_release() {
    let mut client = enabled();
    let mut host = Host::with_limits(
        &client,
        "a",
        Limits {
            snapshots: 2,
            total_bytes: 9,
            ..Limits::T3
        },
    )
    .unwrap();
    let first = open(&mut host, &mut client, b"111".to_vec());
    let second = open(&mut host, &mut client, b"222".to_vec());
    let third = open(&mut host, &mut client, b"333".to_vec());
    assert!(host.poll().is_empty());
    release(&mut host, &mut client, &second);
    release(&mut host, &mut client, &first);
    let active = open(&mut host, &mut client, b"4444".to_vec());
    assert!(host.poll().is_empty());
    let tail = |host: &Host<Command>, target: &Value| {
        host.snapshot("a", command_id(target))
            .unwrap()
            .history
            .tail()
    };
    assert_eq!(tail(&host, &first), (String::new(), true));
    assert_eq!(tail(&host, &second), ("22".into(), true));
    assert_eq!(tail(&host, &third), ("333".into(), false));
    release(&mut host, &mut client, &third);
    assert!(host.snapshot("a", command_id(&first)).is_none());
    assert_eq!(tail(&host, &active), ("4444".into(), false));
    assert_eq!(tail(&host, &second), ("22".into(), true));
}

#[test]
fn exit_frees_running_capacity_but_only_release_frees_the_command_slot() {
    let mut client = enabled();
    let mut host = Host::with_limits(
        &client,
        "a",
        Limits {
            running: 1,
            unreleased: 2,
            default_bytes: 2,
            maximum_bytes: 3,
            total_bytes: 4,
            ..Limits::T3
        },
    )
    .unwrap();
    let first = open(&mut host, &mut client, b"left".to_vec());
    let denied = |host: &mut Host<Command>, client: &mut Client| {
        let key = call(
            client,
            4,
            "create",
            json!({"sessionId":"a","command":"check"}),
        );
        assert!(host.handle(client, key, unexpected).is_err());
        client
            .reply(key, Err(json!({"code":-32602,"message":"Full"})))
            .unwrap();
    };
    denied(&mut host, &mut client);
    let key = call(&mut client, 3, "kill", first.clone());
    host.handle(&client, key, unexpected).unwrap().unwrap();
    assert_eq!(host.poll().len(), 1);
    let key = call(
        &mut client,
        5,
        "create",
        json!({"sessionId":"a","command":"check","outputByteLimit":99}),
    );
    let second = host
        .handle(&client, key, |_| {
            Ok(Some(Command {
                bytes: b"right".to_vec(),
                done: true,
            }))
        })
        .unwrap()
        .unwrap();
    assert_eq!(host.poll().len(), 1);
    assert_eq!(
        host.observed(command_id(&first)).unwrap().0.tail(),
        ("t".into(), true)
    );
    assert_eq!(
        host.observed(command_id(&second)).unwrap().0.tail(),
        ("ght".into(), true)
    );
    denied(&mut host, &mut client);
    release(&mut host, &mut client, &first);
    let _third = open(&mut host, &mut client, Vec::new());
}

#[cfg(all(unix, feature = "runtime"))]
#[test]
fn three_local_commands_evict_four_bytes_from_the_released_snapshot_before_unread_output() {
    use canonic_agent_kit::runtime::CommandTask;
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    let root = tempfile::tempdir().unwrap();
    let mut client = enabled();
    let mut host = Host::with_limits(&client, "a", Limits::T3).unwrap();
    let size = 8 * 1024 * 1024;
    let run = |client: &mut Client, host: &mut Host<CommandTask>, bytes: &[u8]| {
        std::fs::write(root.path().join("output"), bytes).unwrap();
        let key = call(
            client,
            1,
            "create",
            json!({"sessionId":"a","command":"cat","args":["output"],
                                              "outputByteLimit":size}),
        );
        let answer = host
            .handle(client, key, |spec| {
                assert_eq!(spec.command, "cat");
                assert_eq!(spec.args, ["output"]);
                let mut job = Command::new("/bin/cat");
                job.env_clear().current_dir(root.path()).arg("output");
                CommandTask::spawn(job).map(Some)
            })
            .unwrap()
            .unwrap();
        client.reply(key, Ok(answer.clone())).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let updates = host.poll();
            if let Some((id, outcome)) = updates.first() {
                assert_eq!(id, command_id(&answer));
                assert!(outcome.is_ok());
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        json!({"sessionId":"a","terminalId":command_id(&answer)})
    };
    let first = run(&mut client, &mut host, b"aaaa");
    let second = run(&mut client, &mut host, &vec![b'b'; size]);
    release(&mut host, &mut client, &second);
    let third = run(&mut client, &mut host, &vec![b'c'; size]);
    let key = call(&mut client, 3, "output", first);
    let result = host
        .handle(&client, key, |_| panic!("unexpected launch"))
        .unwrap()
        .unwrap();
    assert_eq!(result["output"], "aaaa");
    assert_eq!(result["truncated"], false);
    assert_eq!(result["exitStatus"]["exitCode"], 0);
    let saved = host.snapshot("a", command_id(&second)).unwrap();
    assert!(saved.released);
    assert_eq!(saved.status.unwrap().exit_code, Some(0));
    assert_eq!(saved.history.retained_bytes(), size - 4);
    assert_eq!(
        host.observed(command_id(&third))
            .unwrap()
            .0
            .retained_bytes(),
        size
    );
}

#[test]
fn escaped_output_fits_the_complete_rpc_envelope_and_ends_on_a_character_boundary() {
    let mut client = enabled();
    let mut host = Host::new(&client, "a", 1, 300_000).expect("enabled");
    let mut bytes = vec![0; 290_000];
    bytes.extend_from_slice("✓".as_bytes());
    let target = open(&mut host, &mut client, bytes);
    let key = call(&mut client, 2, "output", target);
    let answer = host
        .handle(&client, key, unexpected)
        .expect("output")
        .expect("now");
    assert_eq!(answer["truncated"], true);
    assert!(answer["output"].as_str().expect("text").ends_with('✓'));
    let reply = client.reply(key, Ok(answer)).expect("bounded reply");
    assert!(reply.to_string().len() < relay::FRAME_BYTES);
}

#[cfg(all(unix, feature = "runtime"))]
#[test]
fn local_command_kill_reports_signal_once_and_spawn_errors_keep_paths_private() {
    use canonic_agent_kit::runtime::CommandTask;
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    let root = tempfile::tempdir().unwrap();
    let mut denied = Command::new(root.path().join("private-path"));
    denied.env_clear().current_dir(root.path());
    let Err(err) = CommandTask::spawn(denied) else {
        panic!("missing program")
    };
    assert!(!err.to_string().contains("private-path"));
    assert!(CommandTask::spawn(Command::new("sleep")).is_err());

    let mut command = Command::new("/bin/sleep");
    command.env_clear().current_dir(root.path()).arg("30");
    let mut task = CommandTask::spawn(command).unwrap();
    assert!(
        task.poll(|_| panic!("unexpected output"))
            .unwrap()
            .is_none()
    );
    task.kill().unwrap();
    let limit = Instant::now() + Duration::from_secs(10);
    let status = loop {
        assert!(Instant::now() < limit);
        if let Some(status) = Job::poll(&mut task, &mut |_| panic!("unexpected output")).unwrap() {
            break status;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(status.exit_code, None);
    assert_eq!(status.signal.as_deref(), Some("SIGKILL"));
    task.kill().unwrap();
    assert!(
        task.poll(|_| panic!("unexpected output"))
            .unwrap()
            .is_some()
    );
}
