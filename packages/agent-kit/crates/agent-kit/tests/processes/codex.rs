//! Offline lifecycle checks against a selected standalone macOS app-server.
use super::{Client, Reply, account_reply, codex_command, limits, runtime, signed_out_process};
use canonic_agent_kit::codex::models::Query;
use std::fs;

#[test]
#[ignore = "Requires the selected Codex app-server in the offline macOS sandbox"]
fn offline_codex_stopped_compaction_keeps_waiting_input_paused() {
    use super::{AccountEvent, json};
    use canonic_agent_kit::{
        codex::threads::{Action, Call, Plan, Success},
        dispatch::{
            Record, Thread,
            queue::{
                Schedule,
                compact::{Outcome, Trigger},
            },
        },
    };
    let temp = tempfile::tempdir().expect("profile");
    let root = temp.path().canonicalize().expect("profile path");
    runtime().block_on(async {
        let mut process = signed_out_process(codex_command(&root)).await;
        let params = json!({
            "cwd":root,"ephemeral":true,"approvalPolicy":"never","sandbox":"read-only"
        });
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
            panic!("ephemeral thread");
        };
        let native = body["thread"]["id"].as_str().expect("native thread");
        let thread = Thread::<()>::import(vec![Record {
            id: 1,
            messages: Vec::new(),
            checkpoint: None,
        }])
        .unwrap();
        let mut queue = Schedule::default();
        let operation = queue.request_compaction(&thread, Trigger::Manual).unwrap();
        let draft = queue.enqueue(1).unwrap();
        process.send(|client| client.compact(native)).await.unwrap();
        let mut stopped = None;
        let receipt = loop {
            match process.next().await.unwrap() {
                AccountEvent::Other(frame)
                    if frame["method"] == "turn/started"
                        && frame["params"]["threadId"] == native =>
                {
                    let turn = frame["params"]["turn"]["id"].as_str().unwrap();
                    assert!(stopped.replace(turn.to_owned()).is_none());
                    queue.pause();
                    process
                        .send(|_| {
                            Ok(json!({
                                "method":"turn/interrupt","id":"stop-compact",
                                "params":{"threadId":native,"turnId":turn}
                            }))
                        })
                        .await
                        .unwrap();
                }
                AccountEvent::Reply {
                    result: Reply::Failed { .. },
                    ..
                } => panic!("native compaction refused"),
                _ => {}
            }
            if let Some(receipt) = process.take_compaction() {
                break receipt;
            }
        };
        assert_eq!(receipt.thread, native);
        assert_eq!(stopped.as_deref(), Some(receipt.turn.as_str()));
        let outcome = Outcome::codex(&receipt);
        assert_eq!(outcome, Outcome::Cancelled);
        let mut recovered = Schedule::recover(queue.snapshot(), &thread).unwrap();
        recovered
            .settle_compaction(&thread, operation.id(), outcome)
            .unwrap();
        let item = recovered.items().next().unwrap();
        assert_eq!(item.id(), draft);
        assert!(item.held());
        println!(
            "Codex accepted native compaction, reported interruption and left the draft paused."
        );
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

// Separate from the promptless installed_codex_ probes. No remote model,
// tools or account. Seatbelt allows only the test listener, hiding home.
fn local_attempt() -> (canonic_agent_kit::dispatch::Thread<()>, u64) {
    use canonic_agent_kit::dispatch::{Binding, Draft, Thread};
    let mut local = Thread::default();
    local.queue().push_back(Draft {
        text: "QA stop".into(),
        attachments: Vec::new(),
    });
    let binding = Binding {
        agent: "codex".into(),
        account: "offline".into(),
        environment: "host".into(),
        workspace: "temporary".into(),
    };
    let attempt = local.begin(binding, true).expect("local attempt");
    (local, attempt.id)
}

#[test]
#[ignore = "Requires the selected Codex app-server with offline loopback permission on macOS"]
fn offline_codex_interrupts_an_ephemeral_turn_after_the_local_stop() {
    use super::{AccountEvent, json};
    use canonic_agent_kit::{
        codex::threads::{
            Action, Call, Plan, Success,
            interrupt::{Pending, completed, started},
        },
        dispatch::{
            interrupt::{Policy, Reason, Status},
            queue::Schedule,
        },
    };
    use std::time::Instant;
    let temp = tempfile::tempdir().expect("profile");
    let root = temp.path().canonicalize().expect("profile path");
    runtime().block_on(async {
        let (listener, command) = stop_server(&root);
        let mut process = signed_out_process(command).await;
        let params = json!({
            "cwd":root, "ephemeral":true, "approvalPolicy":"never",
            "modelProvider":"localqa", "model":"gpt-5", "sandbox":"read-only"
        });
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
            panic!("ephemeral thread");
        };
        let thread = body["thread"]["id"].as_str().expect("native thread");
        let (mut local, attempt) = local_attempt();
        let sent = json!({"method":"turn/start","id":"acme-start","params":{
            "threadId":thread,"input":[{"type":"text","text":"QA stop"}]
        }});
        process.send(|_| Ok(sent.clone())).await.unwrap();
        local.begin_stop(attempt).unwrap();
        let mut queue = Schedule::default();
        let answer = queue.enqueue(1).unwrap();
        let mut earlier = Vec::new();
        let mut watch = loop {
            let AccountEvent::Other(frame) = process.next().await.unwrap() else {
                continue;
            };
            if frame["id"] == "acme-start" {
                break started(attempt, &sent, &frame, Policy::default()).unwrap();
            }
            if frame["method"] == "turn/completed" {
                earlier.push(frame);
            }
        };
        for frame in earlier {
            completed(&mut watch, &frame).unwrap();
        }
        let request = watch
            .claim(Instant::now(), |target| {
                assert_eq!(target.thread, thread);
                Ok(Some(Reason::Stop { restart: false }))
            })
            .unwrap()
            .expect("active turn after local stop");
        let interrupt = Pending::new(&request, "acme-stop").unwrap();
        let pending = hold_prompt(&listener, false);
        process.send(|_| Ok(interrupt.frame())).await.unwrap();
        assert!(
            queue
                .offer_steer(&local, attempt, answer, |_| panic!("answer during stop"))
                .is_err()
        );
        let mut acknowledged = false;
        let mut interrupted = false;
        while !acknowledged || !interrupted {
            let AccountEvent::Other(frame) = process.next().await.unwrap() else {
                continue;
            };
            if completed(&mut watch, &frame).unwrap() {
                assert_eq!(frame["params"]["turn"]["status"], "interrupted");
                interrupted = true;
            } else if frame["id"] == "acme-stop" {
                assert!(frame["result"].is_object());
                let ack = interrupt.receive(&mut watch, &frame, Instant::now(), |_| false);
                if interrupted {
                    assert!(ack.is_err());
                } else {
                    assert!(ack.unwrap());
                    assert_eq!(watch.status(), Status::Acknowledged);
                }
                acknowledged = true;
            }
        }
        assert_eq!(watch.status(), Status::Completed);
        drop(pending);
        local.finish(attempt, None, None).unwrap();
        assert_eq!(queue.items().next().unwrap().id(), answer);
        println!("Codex confirmed interruption. The answer stayed queued until settlement.");
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

fn stop_launch(history: bool) -> canonic_agent_kit::relay::Launch {
    use super::json;
    use canonic_agent_kit::{
        codex::{
            history::Injection,
            models::{Options, Selection},
            workspace::{Access, Approval, Controls, Sandbox},
        },
        relay::{Launch, LaunchOptions},
        terminal::Provider,
    };
    let mut workspace = Controls::new(Access {
        sandbox: Some(Sandbox::ReadOnly),
        approval_policy: Some(Approval::Never),
        approvals_reviewer: None,
    });
    if history {
        let batch = Injection::native(
            vec![json!({"type":"message","role":"user",
                "content":[{"type":"input_text","text":"Prior local question"}]})],
            1024,
        )
        .unwrap();
        workspace = workspace.with_history(batch).unwrap();
    }
    Launch::new(Provider::Codex, "QA stop", LaunchOptions::default())
        .unwrap()
        .codex_model(
            Selection::new("gpt-5".into(), Some("localqa".into()), Options::default()).unwrap(),
        )
        .unwrap()
        .codex_workspace(workspace)
        .unwrap()
}

fn stop_request(start: &super::Value, reply: &super::Value) -> super::Value {
    use canonic_agent_kit::{
        codex::threads::interrupt::{Pending, started},
        dispatch::interrupt::{Policy, Reason},
    };
    let mut watch = started(1, start, reply, Policy::default()).unwrap();
    let request = watch
        .claim(std::time::Instant::now(), |_| {
            Ok(Some(Reason::Stop { restart: false }))
        })
        .unwrap()
        .unwrap();
    Pending::new(&request, "acme-interrupt").unwrap().frame()
}

fn stop_server(root: &std::path::Path) -> (std::net::TcpListener, std::process::Command) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let command = super::codex_usage::local_command(root, listener.local_addr().unwrap().port());
    (listener, command)
}

// Wait for actual submission before interrupting. Keep the socket open
// so a fast provider failure cannot win the race with Stop.
fn hold_prompt(listener: &std::net::TcpListener, history: bool) -> std::net::TcpStream {
    let (stream, body) = super::codex_usage::receive(listener);
    let input = body["input"].as_array().expect("provider input");
    let messages = input
        .iter()
        .filter(|item| item["role"] == "user")
        .flat_map(|item| item["content"].as_array().unwrap())
        .filter_map(|content| content["text"].as_str())
        .filter(|text| matches!(*text, "Prior local question" | "QA stop"))
        .collect::<Vec<_>>();
    if history {
        assert_eq!(messages, ["Prior local question", "QA stop"]);
    } else {
        assert_eq!(messages, ["QA stop"]);
    }
    stream
}

#[test]
#[ignore = "Requires the selected Codex app-server with offline loopback permission on macOS"]
fn offline_codex_relay_distinguishes_first_stop_from_an_import_before_stop() {
    use super::Value;
    use canonic_agent_kit::{
        relay::HistoryImport,
        sessions::{InputMode, NativeProcess},
        usage::Outcome,
    };
    use std::time::Instant;

    fn line(frame: &Value) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(frame).expect("outgoing frame");
        bytes.push(b'\n');
        bytes
    }

    for history in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (mut turn, _, init) = stop_launch(history).start(
            &canonic_agent_kit::relay::Client {
                name: "acme",
                version: "1",
            },
            "stop".into(),
            root.clone(),
        );
        let expected = history.then_some(HistoryImport::Confirmed { items: 1 });
        runtime().block_on(async {
            let (listener, command) = stop_server(&root);
            let mut child = NativeProcess::spawn(command.into())
                .unwrap()
                .exchange(line(&init), InputMode::Interactive, limits())
                .unwrap();
            let mut start = None;
            let mut pending = None;
            let mut batches = 0;
            let mut interrupted = false;
            let mut acknowledged = false;
            while !interrupted || !acknowledged {
                let frame = child.next_record().await.unwrap();
                let mut outgoing = Vec::new();
                let outcome = turn
                    .advance(Some(&frame), Instant::now(), |request| {
                        outgoing.push(request.clone());
                        Ok(())
                    })
                    .expect("native relay event");
                for request in outgoing {
                    match request["method"].as_str() {
                        Some("thread/inject_items") => {
                            batches += 1;
                            assert_eq!(
                                turn.history_import(),
                                Some(HistoryImport::Unconfirmed { items: 1 })
                            );
                        }
                        Some("turn/start") => {
                            assert_eq!(turn.history_import(), expected);
                            assert!(start.replace(request.clone()).is_none());
                        }
                        Some("thread/start" | "initialized") => {}
                        _ => panic!("unexpected operation"),
                    }
                    child.send(&line(&request)).await.unwrap();
                }
                if let Some(request) = &start
                    && frame["id"] == request["id"]
                    && frame.get("method").is_none()
                {
                    assert!(pending.replace(hold_prompt(&listener, history)).is_none());
                    child
                        .send(&line(&stop_request(request, &frame)))
                        .await
                        .unwrap();
                }
                if frame["id"] == "acme-interrupt" {
                    assert!(
                        frame["result"].is_object(),
                        "interrupt failed with code {:?}",
                        frame["error"]["code"].as_i64()
                    );
                    acknowledged = true;
                }
                if let Some(outcome) = outcome {
                    assert_eq!(outcome, Outcome::Interrupted);
                    interrupted = true;
                }
            }
            assert_eq!(batches, usize::from(history));
            drop(pending.unwrap());
            assert_eq!(turn.history_import(), expected);
            assert!(turn.resumable().is_none());
            println!("Codex confirmed Stop with {batches} history writes and receipt {expected:?}");
            let process = child.finish().await.unwrap().unwrap();
            let (status, _) = process.capture(Vec::new(), limits()).await.unwrap();
            assert!(status.success());
        });
    }
}

async fn reload_skills(process: &mut super::accounts::Process, root: &std::path::Path) {
    use canonic_agent_kit::dispatch::{
        Binding,
        workspace::catalog::{Catalog, Policy, Reply as Snapshot},
    };
    use std::time::{Duration, Instant};

    let binding = Binding {
        agent: "local".into(),
        account: "signed-out".into(),
        workspace: "acme".into(),
        environment: "offline".into(),
    };
    let cwd = root.to_str().expect("workspace path");
    let mut catalog = Catalog::new(binding, cwd.into(), Policy::T3).expect("catalog scope");
    let mut scan = catalog.refresh(Instant::now());
    for reloaded in [false, true] {
        process
            .send(|client| client.skills(scan.cwd(), scan.fresh()))
            .await
            .expect("skill scan");
        let Reply::Skills(skills) = account_reply(process).await else {
            panic!("expected skill discovery");
        };
        assert_eq!(skills.cwd(), scan.cwd());
        assert!(catalog.finish(&scan, Snapshot::Complete(skills), Instant::now()));
        let entries = catalog
            .current(Instant::now())
            .expect("current skills")
            .entries();
        assert!(entries.iter().any(|s| s.name() == "acme-offline"));
        assert_eq!(entries.iter().any(|s| s.name() == "acme-new"), reloaded);
        if !reloaded {
            let added = root.join("skills/acme-new");
            fs::create_dir(&added).expect("second skill directory");
            fs::write(
                added.join("SKILL.md"),
                "---\nname: acme-new\ndescription: Another local guide\n---\n\nRead the new guide.\n",
            ).expect("second skill");
            process
                .wait_for_skills(Duration::from_secs(1), |_| {})
                .await
                .expect("skills notification window");
            // The host supplies the acknowledgement. Only discovery goes to Codex.
            scan = catalog
                .after_send(" /Reload-Plugins ", Instant::now())
                .expect("accepted reload");
            assert!(scan.fresh());
            assert!(catalog.current(Instant::now()).is_none());
        }
    }
}

#[test]
#[ignore = "Requires a selected standalone Codex app-server and host sandbox access"]
fn installed_codex_model_pages_and_workspace_skill_reload() {
    let temp = tempfile::tempdir().expect("profile");
    let root = temp.path().canonicalize().expect("profile path");
    let cwd = root.to_str().expect("utf8");
    let skill = root.join("skills/acme-offline");
    fs::create_dir_all(&skill).expect("temporary skill directory");
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: acme-offline\ndescription: Read a local guide\n---\n\nRead the Acme guide.\n",
    )
    .expect("temporary skill");
    runtime().block_on(async {
        let mut process = signed_out_process(codex_command(&root)).await;
        process
            .send(|client| client.config(Some(cwd), true))
            .await
            .expect("config");
        let Reply::Config(settings) = account_reply(&mut process).await else {
            panic!("expected effective workspace config");
        };
        assert_eq!(settings.cwd(), Some(cwd));
        assert!(settings.raw()["layers"].is_array());
        process
            .send(Client::requirements)
            .await
            .expect("requirements");
        assert!(matches!(
            account_reply(&mut process).await,
            Reply::Requirements(_)
        ));
        reload_skills(&mut process, &root).await;
        let catalog = process
            .discover_models(
                Query {
                    limit: Some(1),
                    ..Query::default()
                },
                |_| {},
            )
            .await
            .expect("native pages");
        assert!(catalog.len() > 1, "expected multiple native pages");
        let page = catalog.page(None, Some(1)).expect("first model");
        let first = &page.items[0];
        assert_eq!(catalog.get(first.id()).expect("by id").slug(), first.slug());
        assert!(!first.hidden());
        let next = page.next.as_ref().expect("second page");
        let second = catalog.page(Some(next), Some(1)).expect("second model");
        assert_ne!(first.id(), second.items[0].id());
        println!(
            "Codex model count from single-entry pages: {}",
            catalog.len()
        );
        assert!(process.shutdown(limits()).await.expect("stop").success());
    });
}

#[test]
#[ignore = "Requires a selected standalone Codex app-server and host sandbox access"]
fn installed_codex_effort_reaches_a_promptless_native_thread() {
    use super::json;
    use canonic_agent_kit::codex::{
        models::Options,
        threads::{Action, Call, Plan, Success},
    };
    let temp = tempfile::tempdir().expect("profile");
    let root = temp.path().canonicalize().expect("profile path");
    fs::write(
        root.join("config.toml"),
        "model_reasoning_effort = \"high\"\n",
    )
    .expect("global setting");
    runtime().block_on(async {
        let mut process = signed_out_process(codex_command(&root)).await;
        process
            .send(|client| client.config(None, false))
            .await
            .expect("read settings");
        let Reply::Config(settings) = account_reply(&mut process).await else {
            panic!("expected global configuration");
        };
        assert_eq!(settings.config()["model_reasoning_effort"], "high");
        let catalog = process
            .discover_models(Query::default(), |_| {})
            .await
            .expect("catalog");
        let id = catalog
            .page(None, None)
            .expect("native choices")
            .items
            .iter()
            .find(|model| {
                model.default_effort() != Some("high")
                    && model.efforts().iter().any(|effort| effort.id == "high")
            })
            .expect("native model with a different default")
            .id()
            .to_owned();
        let selected = process
            .select_with_effort(&id, Options::default())
            .expect("select");
        assert_eq!(selected.turn_params()["effort"], "high");
        let mut params = selected.thread_params();
        assert_eq!(params["config"], json!({"model_reasoning_effort":"high"}));
        params["cwd"] = json!(root);
        params["approvalPolicy"] = json!("never");
        params["sandbox"] = json!("read-only");
        params["ephemeral"] = json!(true);
        let call = Call::new(Action::Start, params.clone()).expect("create");
        let report = process
            .run_thread(
                Plan::single(call),
                |request| request.action() == Action::Start && request.params() == &params,
                |_| {},
            )
            .await
            .expect("response");
        let Success::Native {
            action: Action::Start,
            body,
        } = report.result.expect("started")
        else {
            panic!("expected new thread")
        };
        assert_eq!(body["model"], selected.model());
        assert_eq!(body["reasoningEffort"], "high");
        assert_eq!(body["thread"]["turns"], json!([]));
        assert!(process.shutdown(limits()).await.expect("stop").success());
    });
}

#[cfg(feature = "codex-mcp")]
#[test]
#[ignore = "Requires a selected standalone Codex app-server, Node and host sandbox access"]
fn installed_codex_starts_a_promptless_thread_and_routes_local_mcp() {
    use super::json;
    use canonic_agent_kit::codex::{
        mcp::{self, Resource, Response, Target},
        threads::{Action, Call, Plan, Success},
    };
    let temp = tempfile::tempdir().expect("profile");
    let root = temp.path().canonicalize().expect("profile path");
    let fixture = root.join("acme.mjs");
    fs::write(&fixture, include_str!("../fixtures/codex-mcp.mjs")).expect("local server");
    let node = super::node(&root);
    let program = node.get_program().to_str().expect("node path");
    let config = format!(
        "[mcp_servers.acme]\ncommand = {}\nargs = [{}]\nrequired = true\n",
        json!(program),
        json!(fixture)
    );
    fs::write(root.join("config.toml"), config).expect("register local MCP");
    runtime().block_on(async {
        let mut process =
            super::signed_out_with(codex_command(&root), Some(json!({"experimentalApi":true})))
                .await;
        let params = json!({
            "cwd":root, "ephemeral":true, "approvalPolicy":"never", "sandbox":"read-only"
        });
        let start = Call::new(Action::Start, params.clone()).expect("create");
        let (monitor, frames) = super::relay::Monitor::channel(64);
        process.set_monitor(Some(monitor));
        let report = process
            .run_thread(
                Plan::single(start),
                |call| call.action() == Action::Start && call.params() == &params,
                |_| {},
            )
            .await
            .expect("start reply");
        process.set_monitor(None);
        let Success::Native {
            action: Action::Start,
            body,
        } = report.result.expect("creation")
        else {
            panic!("expected a created thread");
        };
        let id = report.created.expect("confirmed thread");
        assert!(
            frames
                .try_iter()
                .any(|v| v.frame["result"]["thread"]["id"] == id)
        );
        assert_eq!(body["thread"]["id"], id);
        assert_eq!(body["thread"]["turns"], json!([]));
        let target = Target {
            server: "acme".into(),
            thread: Some(id),
            environment: None,
        };
        let catalog = process
            .discover_mcp(
                mcp::Query {
                    server: Some(target.server.clone()),
                    thread: target.thread.clone(),
                    ..mcp::Query::default()
                },
                |_| {},
            )
            .await
            .expect("thread inventory");
        let server = catalog.find(&target).expect("local registration");
        assert!(
            server.raw()["tools"]
                .as_object()
                .expect("tool inventory")
                .values()
                .any(|tool| tool["name"] == "echo")
        );
        assert!(
            server.raw()["resources"]
                .as_array()
                .expect("resources")
                .iter()
                .any(|r| r["uri"] == "acme://guide")
        );
        process
            .send(|c| c.mcp_resource(&target, "acme://guide", Resource::default()))
            .await
            .expect("read");
        assert!(matches!(account_reply(&mut process).await,
            Reply::Mcp(Response::Resource(data)) if data["contents"][0]["text"]=="Acme guide"));
        process
            .send(|c| c.mcp_tool(&target, "echo", Some(json!({"label":"selected"})), None))
            .await
            .expect("call");
        assert!(matches!(account_reply(&mut process).await,
            Reply::Mcp(Response::Tool(data)) if data["content"][0]["text"]=="selected"));
        process.send(Client::reload_mcp).await.expect("reload");
        assert!(matches!(
            account_reply(&mut process).await,
            Reply::Mcp(Response::Reloaded)
        ));
        assert!(process.shutdown(limits()).await.expect("stop").success());
    });
}
