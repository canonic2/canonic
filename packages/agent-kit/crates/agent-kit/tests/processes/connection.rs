use super::{
    Command, Duration, Event, Process, Value, fixture, json, limits, node, relay, runtime,
};
use canonic_agent_kit::{
    acp::{
        Content, Foreground, Probe,
        native::{Close, Connection, Shutdown},
    },
    sessions::Wait,
};

async fn reply(agent: &mut Connection, expected: u64) -> Value {
    loop {
        match agent.next().await.expect("read") {
            Event::Reply {
                id,
                result: Ok(value),
                ..
            } => {
                assert_eq!(id, expected);
                return value;
            }
            Event::Notification { .. } => {}
            _ => panic!("expected a successful reply"),
        }
    }
}

async fn connect(command: Command, version: u8) -> Connection {
    let mut agent = Process::spawn(command)
        .expect("child")
        .into_connection(limits())
        .expect("continuous exchange");
    let id = agent
        .request(|client| {
            client.initialize_v2(
                &relay::Client {
                    name: "acme",
                    version: "1",
                },
                json!({}),
            )
        })
        .await
        .expect("offer v2");
    let result = reply(&mut agent, id).await;
    assert_eq!(result["protocolVersion"], version);
    assert_eq!(agent.client().version(), Some(version));
    agent
}

#[test]
fn disconnecting_the_caller_preserves_one_close_and_the_hosts_state_write() {
    let project = tempfile::tempdir().unwrap();
    let mut command = node(project.path());
    command.arg(fixture("acp-continuous.mjs"));
    runtime().block_on(async {
        let mut agent = connect(command, 2).await;
        let mut unbounded = limits();
        unbounded.timeout = None;
        assert!(
            agent
                .retire(None, unbounded, |_| async { panic!("unbounded shutdown") })
                .is_err()
        );
        let pending = agent.request(|c| c.list(None, None)).await.unwrap();
        assert!(
            agent
                .retire(Some("dedicated"), limits(), |_| async {
                    panic!("pending request must keep the connection")
                })
                .is_err()
        );
        reply(&mut agent, pending).await;
        let state = project.path().join("session");
        std::fs::write(&state, "closing").unwrap();
        let path = state.clone();
        let (send, receive) = tokio::sync::oneshot::channel();
        let waiting = agent
            .retire(Some("dedicated"), limits(), move |report| async move {
                assert_closed(report);
                std::fs::write(path, "stopped").expect("store stopped state");
                send.send(()).expect("notify supervisor");
                Ok(())
            })
            .unwrap();
        drop(waiting);
        assert!(
            agent
                .retire(None, limits(), |_| async { panic!("already taken") })
                .is_err()
        );
        drop(agent);
        receive.await.unwrap();
        assert_eq!(std::fs::read_to_string(state).unwrap(), "stopped");
    });
}

fn assert_closed(report: Shutdown) {
    assert_eq!(report.close, Close::Confirmed);
    assert!(report.exit.is_some_and(|status| status.success()));
}

#[test]
fn a_missing_reply_a_refusal_and_a_failed_state_write_are_distinct() {
    runtime().block_on(async {
        for (id, expected) in [
            ("refused", Close::Refused),
            ("disconnected", Close::Unconfirmed),
            ("dedicated", Close::Confirmed),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let mut command = node(temp.path());
            command.arg(fixture("acp-continuous.mjs"));
            let mut agent = connect(command, 2).await;
            let result = agent
                .retire(Some(id), limits(), move |report| async move {
                    assert_eq!(report.close, expected);
                    if expected == Close::Confirmed {
                        return Err(relay::Error {
                            code: "changed".into(),
                            message: "new generation".into(),
                        });
                    }
                    Ok(())
                })
                .unwrap()
                .wait()
                .await;
            if expected == Close::Confirmed {
                assert_eq!(result.unwrap_err().code, "changed");
            } else {
                assert_eq!(result.unwrap().close, expected);
            }
        }
    });
}

#[test]
fn an_acp_form_stays_live_across_invalid_answers_then_delivers_typed_values_once() {
    use canonic_agent_kit::acp::form::{Companions, questions};
    let project = tempfile::tempdir().unwrap();
    let mut command = node(project.path());
    command.arg(fixture("acp-continuous.mjs"));
    runtime().block_on(async {
        let mut agent = connect(command, 2).await;
        let prompt = agent
            .request(|c| c.prompt("form", &[Content::Text("plan")]))
            .await
            .unwrap();
        let Event::Request { key, .. } = agent.next().await.unwrap() else {
            panic!("missing form")
        };
        let session = Some("form");
        let steps = questions(
            agent.client().form(key, session).unwrap(),
            Companions::Separate,
        )
        .unwrap();
        assert_eq!(steps[0].question, "Where?");
        assert_eq!(steps[0].context.as_deref(), Some("Plan the next run"));
        assert_eq!(steps[1].question, "At what hour?");
        assert_eq!(steps[1].context, None);
        let answer = |hour| json!({"action":"accept","content":{"region":"west","time":hour}});
        assert!(agent.answer_form(key, Some("a"), &answer(8)).await.is_err());
        assert!(agent.answer_form(key, session, &answer(25)).await.is_err());
        assert!(agent.pending(key));
        agent.answer_form(key, session, &answer(8)).await.unwrap();
        assert!(!agent.pending(key));
        assert_eq!(reply(&mut agent, prompt).await["messageId"], "confirmed");
        assert!(matches!(agent.next().await.unwrap(), Event::Update(_)));
        assert!(agent.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn continuous_receipts_foregrounds_and_approval_keys_are_independent() {
    use canonic_agent_kit::acp::permission::Scope;
    let project = tempfile::tempdir().unwrap();
    let mut command = node(project.path());
    command.arg(fixture("acp-continuous.mjs"));
    runtime().block_on(async {
        let mut agent = connect(command, 2).await;
        assert_eq!(agent.client().agent_info().unwrap()["version"], "2");
        assert_eq!(
            agent.client().auth_methods().unwrap()[0]["methodId"],
            "acme"
        );
        let blocks = [Content::Text("work")];
        let a = agent.request(|c| c.prompt("a", &blocks)).await.unwrap();
        let b = agent.request(|c| c.prompt("b", &blocks)).await.unwrap();
        assert_eq!(reply(&mut agent, b).await["messageId"], "second");
        assert_eq!(agent.client().foreground("b"), Some(Foreground::Accepted));
        assert!(matches!(agent.next().await.unwrap(), Event::Update(_)));
        assert_eq!(reply(&mut agent, a).await["messageId"], "first");
        assert_eq!(agent.client().foreground("a"), Some(Foreground::Running));
        assert!(matches!(agent.next().await.unwrap(), Event::Update(_)));
        let Event::Request { key, .. } = agent.next().await.unwrap() else {
            panic!("missing permission")
        };
        assert_eq!(
            agent.client().foreground("b"),
            Some(Foreground::RequiresAction)
        );
        let status = agent
            .request(|c| c.probe(Probe::Session("a")))
            .await
            .unwrap();
        assert_eq!(reply(&mut agent, status).await["status"], "saved");
        assert_eq!(agent.client().foreground("a"), Some(Foreground::Running));
        assert!(agent.request(|c| c.prompt("b", &blocks)).await.is_err());
        agent.cancel("a").await.unwrap();
        let wait = agent
            .wait_for_input(key, std::future::pending::<()>())
            .await
            .unwrap();
        assert!(matches!(wait, Wait::Agent(Event::Update(_))));
        assert_eq!(agent.client().foreground("a"), None);
        assert!(agent.pending(key));
        agent
            .answer(key, Ok(json!({"outcome":{"outcome":"cancelled"}})))
            .await
            .unwrap();
        assert!(agent.answer(key, Ok(Value::Null)).await.is_err());
        let Event::Request { key, .. } = agent.next().await.unwrap() else {
            panic!("missing edit")
        };
        let edit = agent.client().permission(key, "b").unwrap();
        assert_eq!(edit.call().identity(), ("b", "change"));
        assert_eq!(
            edit.preferred_allow(&[Scope::AllowOnce]),
            Some((Scope::AllowOnce, "once"))
        );
        assert!(agent.decide_permission(key, "a", None).await.is_err());
        assert!(
            agent
                .decide_permission(key, "b", Some((Scope::AllowOnce, "save")))
                .await
                .is_err()
        );
        agent
            .decide_permission(key, "b", Some((Scope::AllowOnce, "once")))
            .await
            .unwrap();
        assert!(!agent.pending(key));
        assert!(matches!(agent.next().await.unwrap(), Event::Update(_)));
        assert_eq!(agent.client().foreground("b"), None);
        assert!(agent.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn continuous_dead_air_preserves_the_pipe_and_an_unknown_reply_retires_it() {
    let project = tempfile::tempdir().unwrap();
    let mut command = node(project.path());
    command.arg(fixture("acp-continuous.mjs"));
    runtime().block_on(async {
        let mut agent = connect(command, 2).await;
        assert!(
            agent
                .next_within(Duration::from_millis(1))
                .await
                .unwrap()
                .is_none()
        );
        assert!(agent.request(|c| c.probe(Probe::Quota)).await.is_err());
        let auth = agent.request(|c| c.probe(Probe::Auth)).await.unwrap();
        let providers = agent.request(|c| c.probe(Probe::Providers)).await.unwrap();
        assert_eq!(reply(&mut agent, auth).await["state"], "unknown");
        assert_eq!(
            reply(&mut agent, providers).await["providers"][0]["providerId"],
            "acme"
        );
        let id = agent.request(|c| c.list(None, None)).await.unwrap();
        assert_eq!(reply(&mut agent, id).await["sessions"], json!([]));
        agent
            .request(|c| c.list(None, Some("broken")))
            .await
            .unwrap();
        assert!(agent.next().await.is_err());
        assert!(agent.request(|c| c.list(None, None)).await.is_err());
    });
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "Requires an explicit Claude ACP module and host sandbox access"]
fn installed_claude_acp_opens_with_an_offline_stdio_mcp_server() {
    let entry = std::path::PathBuf::from(std::env::var_os("AGENT_KIT_ACP_MODULE").expect("module"));
    assert!(entry.is_absolute() && entry.is_file());
    runtime().block_on(async {
        for (protocol, version) in [("v1", 1), ("auto", 2)] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let program = node(&root).get_program().to_owned();
            let mut command = super::offline_command(&root, std::path::Path::new(&program));
            command
                .arg(&entry)
                .env("PATH", "/usr/local/bin:/usr/bin:/bin")
                .env("CLAUDE_CONFIG_DIR", &root)
                .env("CLAUDE_AGENT_ACP_PROTOCOL", protocol);
            let mut agent = connect(command, version).await;
            let id = discover(&mut agent, &root, None).await;
            if version == 2 {
                discover(&mut agent, &root, Some(&id)).await;
            }
            let (send, receive) = tokio::sync::oneshot::channel();
            let waiter = agent
                .retire(Some(&id), limits(), move |report| async move {
                    send.send(report).expect("supervisor still running");
                    Ok(())
                })
                .unwrap();
            drop(waiter);
            drop(agent);
            assert_closed(receive.await.unwrap());
        }
    });
}

#[cfg(target_os = "macos")]
async fn discover(agent: &mut Connection, root: &std::path::Path, resume: Option<&str>) -> String {
    use canonic_agent_kit::acp::{Open, Session};

    let name = if resume.is_some() { "second" } else { "first" };
    let directory = root.join(name);
    std::fs::create_dir(&directory).unwrap();
    let server = directory.join("local server.mjs");
    std::fs::write(&server, include_bytes!("../fixtures/acp-discovery.mjs")).unwrap();
    let child = node(root);
    let mut declaration = json!({
        "name": name, "command": std::path::Path::new(child.get_program()), "args": [server], "env": []
    });
    if agent.client().version() == Some(2) {
        declaration["type"] = json!("stdio");
    }
    let session = Session {
        cwd: root,
        servers: &[declaration],
        additional_directories: None,
    };
    let open = agent
        .request(|client| client.open(resume.map_or(Open::New, Open::Resume), &session))
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let marker = directory.join("discovered");
    let mut opened = None;
    loop {
        assert!(
            std::time::Instant::now() < deadline,
            "waiting for {name} session and tools/list"
        );
        if marker.is_file()
            && let Some(id) = opened
        {
            assert_eq!(std::fs::read_to_string(marker).unwrap(), "listed");
            return id;
        }
        let Some(event) = agent.next_within(Duration::from_millis(100)).await.unwrap() else {
            continue;
        };
        let diagnosis = event.mcp_failure();
        match event {
            Event::Reply {
                id,
                result: Ok(data),
                ..
            } if id == open => {
                let session_id = resume
                    .or_else(|| data["sessionId"].as_str())
                    .expect("session id");
                assert!(!session_id.is_empty());
                opened = Some(session_id.to_owned());
            }
            Event::Reply {
                result: Err(error), ..
            } => {
                panic!(
                    "{name} session error code {:?}, MCP diagnosis {diagnosis:?}",
                    error["code"].as_i64()
                );
            }
            Event::Request { key, .. } => {
                agent
                    .answer(key, Err(json!({"code":-32601,"message":"Unavailable"})))
                    .await
                    .unwrap();
            }
            Event::Update(_) | Event::Notification { .. } => (),
            _ => panic!("unexpected ACP response"),
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "Requires an explicit Claude ACP module and host sandbox access"]
fn installed_claude_acp_negotiates_and_lists_empty_local_sessions() {
    let entry = std::path::PathBuf::from(std::env::var_os("AGENT_KIT_ACP_MODULE").expect("module"));
    assert!(entry.is_absolute() && entry.is_file());
    runtime().block_on(async {
        for (protocol, version) in [("auto", 2), ("v1", 1)] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let node = node(&root);
            let mut command =
                super::offline_command(&root, std::path::Path::new(node.get_program()));
            command
                .arg(&entry)
                .env("PATH", "/usr/bin:/bin")
                .env("CLAUDE_CONFIG_DIR", &root)
                .env("CLAUDE_AGENT_ACP_PROTOCOL", protocol);
            let mut agent = connect(command, version).await;
            let list = agent
                .request(|c| c.list(Some(&root), None))
                .await
                .expect("list");
            assert_eq!(reply(&mut agent, list).await["sessions"], json!([]));
            println!("ACP v{version} negotiated and session/list returned no records");
            let process = agent
                .retire(None, limits(), |_| async { Ok(()) })
                .unwrap()
                .wait()
                .await
                .unwrap();
            assert_eq!(process.close, Close::NotRequested);
            assert!(process.exit.unwrap().success());
        }
    });
}

#[cfg(feature = "runtime")]
async fn send_edit(agent: &mut Connection, root: &std::path::Path, original: u64, wait: u128) {
    use super::{Open, Session};
    let workspace = Session {
        cwd: root,
        servers: &[],
        additional_directories: None,
    };
    let open = agent
        .request(|c| c.open(Open::New, &workspace))
        .await
        .expect("open a second session while the command runs");
    let opened = reply(agent, open).await;
    let session = opened["sessionId"].as_str().expect("new session ID");
    let edited = agent
        .request(|c| c.prompt(session, &[Content::Text("changed")]))
        .await
        .expect("send the edited prompt");
    assert_eq!(
        agent.client().pending_prompts().collect::<Vec<_>>(),
        [(original, "a"), (edited, "edited")]
    );
    assert_eq!(reply(agent, edited).await["stopReason"], "end_turn");
    assert_eq!(
        agent.client().pending_prompts().collect::<Vec<_>>(),
        [(original, "a")]
    );
    assert!(agent.pending(wait));
    std::fs::write(root.join("finish"), []).expect("release the original command");
}

#[cfg(feature = "runtime")]
fn start_command(root: &std::path::Path) -> canonic_agent_kit::runtime::CommandTask {
    let mut command = node(root);
    command
        .env_clear()
        .env("MARK", "ok")
        .arg(fixture("acp-command.mjs"))
        .arg("job")
        .arg("one argument");
    canonic_agent_kit::runtime::CommandTask::spawn(command).expect("command")
}

#[cfg(feature = "runtime")]
#[test]
fn reacquiring_an_earlier_command_tracks_the_original_child_until_exit() {
    use canonic_agent_kit::dispatch::{
        Binding,
        runs::{
            Decision, Phase, Run, Runs, Source,
            roster::{
                Item, Kind, Roster,
                antigravity::{Commands, T3_SILENCE},
                release::Loaded,
            },
        },
    };
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    let mut child = start_command(&root);
    let started = std::time::Instant::now();
    let mut output = Vec::new();
    let mut collect = |bytes: &[u8]| output.extend_from_slice(bytes);
    while !root.join("ready").exists() {
        assert!(started.elapsed() < Duration::from_secs(15));
        assert!(child.poll(&mut collect).unwrap().is_none());
        std::thread::sleep(Duration::from_millis(10));
    }
    let binding = Binding {
        agent: "local".into(),
        account: "private".into(),
        environment: "qa".into(),
        workspace: "temporary".into(),
    };
    let live = Loaded {
        binding: &binding,
        session: 1,
        native: "native",
        generation: 2,
    };
    let mut roster = Roster::new(binding.clone(), 1).unwrap();
    let mut commands = Commands::new(live, T3_SILENCE).unwrap();
    let first = Run {
        ordinal: 1,
        session: 1,
        source: Source::Task(1),
        phase: Phase::Terminal,
    };
    let runs = [
        first,
        Run {
            ordinal: 2,
            session: 1,
            source: Source::Task(2),
            phase: Phase::Active,
        },
    ];
    let task = Item {
        id: "original".into(),
        kind: Kind::Command,
        label: "Check".into(),
        awaited: true,
    };
    let mut updates = commands.edit(live, &mut roster).unwrap();
    updates.register(3, first, task, started.elapsed()).unwrap();
    updates
        .wait("task-3", false, started.elapsed(), |_| true)
        .unwrap();
    assert!(child.poll(&mut collect).unwrap().is_none());
    updates
        .wait("native/task-3", true, started.elapsed(), |job| {
            job.item.id == "original"
        })
        .unwrap();
    let view = Runs::observe(&runs, &roster.work(&runs).unwrap()).unwrap();
    assert_eq!(view.decision(1), Some(Decision::Wait(1)));
    std::fs::write(root.join("finish"), []).unwrap();
    let exit = loop {
        if let Some(exit) = child.poll(&mut collect).unwrap() {
            break exit;
        }
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(exit.code(), Some(9));
    assert_eq!(output, "λok✓".as_bytes());
    assert!(
        commands
            .edit(live, &mut roster)
            .unwrap()
            .finished("original", started.elapsed())
            .unwrap()
    );
    let settled = Runs::observe(&runs, &roster.work(&runs).unwrap()).unwrap();
    assert_eq!(settled.decision(1), Some(Decision::Report(1)));
    assert_eq!(settled.decision(2), Some(Decision::Wait(2)));
}

#[cfg(feature = "runtime")]
#[test]
fn client_commands_receive_eof_and_preserve_output_exit_and_release_across_a_fresh_session() {
    use canonic_agent_kit::{acp::terminal::Host, runtime::CommandTask};
    let project = tempfile::tempdir().unwrap();
    let root = project.path().canonicalize().unwrap();
    let mut command = node(&root);
    command.arg(fixture("acp-command.mjs"));
    runtime().block_on(async {
        let mut agent = Process::spawn(command)
            .unwrap()
            .into_connection(limits())
            .unwrap();
        let id = agent
            .request(|c| {
                c.initialize(
                    &relay::Client {
                        name: "acme",
                        version: "1",
                    },
                    json!({"terminal":true}),
                )
            })
            .await
            .unwrap();
        reply(&mut agent, id).await;
        let mut host = Host::new(agent.client(), "a", 1, 1024).unwrap();
        let prompt = agent
            .request(|c| c.prompt("a", &[Content::Text("check")]))
            .await
            .unwrap();
        let mut launches = 0;
        let mut requests = 0;
        loop {
            match agent.next().await.unwrap() {
                Event::Request { key, .. } => {
                    requests += 1;
                    let answer = loop {
                        let result = host.handle(agent.client(), key, |spec| {
                            assert_eq!(spec.command, "test");
                            assert_eq!(spec.cwd.as_deref(), Some(root.as_path()));
                            assert_eq!(spec.args, ["one argument"]);
                            assert_eq!(spec.env.len(), 1);
                            assert_eq!((&*spec.env[0].name, &*spec.env[0].value), ("MARK", "ok"));
                            let mut task = node(&root);
                            task.env_clear()
                                .env("MARK", "ok")
                                .arg(fixture("acp-command.mjs"))
                                .arg("job")
                                .args(&spec.args);
                            launches += 1;
                            CommandTask::spawn(task).map(Some)
                        });
                        match result {
                            Ok(Some(result)) => break Ok(result),
                            Ok(None)
                                if root.join("ready").exists() && !root.join("finish").exists() =>
                            {
                                assert_eq!(requests, 2);
                                send_edit(&mut agent, &root, prompt, key).await;
                            }
                            Ok(None) => assert!(
                                agent
                                    .next_within(Duration::from_millis(10))
                                    .await
                                    .unwrap()
                                    .is_none()
                            ),
                            Err(_) if requests == 5 => {
                                break Err(json!({"code":-32602,"message":"Unknown terminal"}));
                            }
                            _ => panic!("unexpected terminal failure"),
                        }
                    };
                    agent.answer(key, answer).await.unwrap();
                }
                Event::Reply {
                    id,
                    result: Ok(value),
                    ..
                } => {
                    assert_eq!(id, prompt);
                    assert_eq!(value["stopReason"], "end_turn");
                    break;
                }
                _ => panic!("unexpected agent frame"),
            }
        }
        assert_eq!((launches, requests), (1, 5));
        assert!(agent.client().pending_prompts().next().is_none());
        assert!(agent.shutdown(limits()).await.unwrap().success());
    });
}
