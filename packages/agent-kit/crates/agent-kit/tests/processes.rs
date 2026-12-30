//! Real private child processes and an opt-in native provider handshake.
#![cfg(all(unix, feature = "relay", feature = "sessions"))]
#[cfg(target_os = "macos")]
#[path = "processes/claude_context.rs"]
mod claude_context;
#[cfg(target_os = "macos")]
#[path = "processes/claude_steering.rs"]
mod claude_steering;
#[cfg(target_os = "macos")]
#[path = "processes/codex.rs"]
mod codex;
#[cfg(target_os = "macos")]
#[path = "processes/codex_restart.rs"]
mod codex_restart;
#[cfg(target_os = "macos")]
#[path = "processes/codex_usage.rs"]
mod codex_usage;
#[path = "processes/connection.rs"]
mod connection;
#[cfg(target_os = "macos")]
#[path = "processes/copilot.rs"]
mod copilot;
#[path = "processes/replay.rs"]
mod replay;
use canonic_agent_kit::{
    acp::{
        Content, Event, Open, Session,
        native::{Process, Provider},
    },
    codex::accounts::{self, Client, Event as AccountEvent, Login, Reply},
    plugin::Plugin,
    relay,
    sessions::{Limits, Wait},
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn limits() -> Limits {
    Limits {
        timeout: Some(Duration::from_secs(20)),
        ..Limits::default()
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn node(root: &Path) -> Command {
    let path = std::env::var_os("PATH").expect("test PATH");
    let exe = std::env::split_paths(&path)
        .map(|dir| dir.join("node"))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("Node is required for the executable plugin fixture");
    let mut cmd = Command::new(exe);
    cmd.current_dir(root).env_clear().env("HOME", root);
    cmd
}

async fn initialize(process: &mut Process) -> Value {
    let mut request = process
        .begin(limits(), |client| {
            client.initialize(
                &relay::Client {
                    name: "acme",
                    version: "1",
                },
                json!({}),
            )
        })
        .expect("handshake");
    let Event::Reply {
        result: Ok(value), ..
    } = request.next().await.expect("initialize response")
    else {
        panic!("initialization refused")
    };
    value
}

async fn account_reply(process: &mut accounts::Process) -> Reply {
    loop {
        match process.next().await.expect("account event") {
            AccountEvent::Reply { result, .. } => return result,
            AccountEvent::Other(frame) if frame.get("id").is_some() => panic!("unexpected request"),
            _ => {}
        }
    }
}

async fn signed_out_process(command: Command) -> accounts::Process {
    signed_out_with(command, None).await
}

async fn signed_out_with(command: Command, capabilities: Option<Value>) -> accounts::Process {
    let mut process = accounts::Process::spawn(command, limits()).expect("spawn");
    process
        .send(|client| {
            client.initialize(
                &relay::Client {
                    name: "acme",
                    version: "1",
                },
                None,
                capabilities,
            )
        })
        .await
        .expect("handshake");
    assert!(matches!(
        account_reply(&mut process).await,
        Reply::Server(_)
    ));
    process
        .send(Client::initialized)
        .await
        .expect("initialized");
    process
        .send(|client| client.read(false))
        .await
        .expect("read");
    let Reply::Account(account) = account_reply(&mut process).await else {
        panic!("missing status")
    };
    assert!(account.kind().is_none() && account.requires_openai_auth());
    process
}

#[test]
fn pi_clone_and_cancel_confirm_the_current_identity_on_one_child() {
    use canonic_agent_kit::{
        pi::{
            self, Progress,
            sessions::{Action, Identity, Outcome, Transition},
        },
        sessions::InputMode,
    };
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut command = node(root.path());
        command.arg(fixture("pi-sessions.mjs"));
        let (mut client, mut process) = pi::Client::spawn(command).unwrap();
        let mut current = Identity {
            session: "original".into(),
            file: None,
        };
        for action in [
            Action::Clone {
                leaf: "answer".into(),
            },
            Action::Fresh,
        ] {
            let (mut change, first) =
                Transition::begin(&mut client, current.clone(), action).unwrap();
            let mut exchange = process
                .exchange(pi::line(&first).unwrap(), InputMode::Interactive, limits())
                .unwrap();
            loop {
                match change
                    .receive(exchange.next_record().await.unwrap())
                    .unwrap()
                {
                    Progress::Ready => break,
                    Progress::Send(frame) => {
                        exchange.send(&pi::line(&frame).unwrap()).await.unwrap();
                    }
                    Progress::Other(_) => panic!("unexpected event"),
                }
            }
            process = exchange.finish().await.unwrap().unwrap();
            match change.finish().unwrap() {
                Outcome::Cancelled => assert_eq!(current.session, "copy"),
                Outcome::Changed { identity, draft } => {
                    assert_eq!(current.session, "original");
                    assert!(draft.is_none());
                    current = identity;
                }
            }
        }
        assert_eq!(current.session, "copy");
    });
}

#[test]
fn pi_history_on_a_private_child_follows_a_branch_switch_without_new_entries() {
    use canonic_agent_kit::{
        dispatch::history::Limits as HistoryLimits,
        pi::{self, Progress, history::Log},
        sessions::InputMode,
    };
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut command = node(root.path());
        command.arg(fixture("pi-models.mjs"));
        let (mut client, mut process) = pi::Client::spawn(command).unwrap();
        let mut log = Log::new(&client, "acme", HistoryLimits::default()).unwrap();
        for selected in ["active", "tail"] {
            let (mut refresh, first) = log.refresh(&mut client).unwrap();
            let mut exchange = process
                .exchange(pi::line(&first).unwrap(), InputMode::Interactive, limits())
                .unwrap();
            loop {
                let record = exchange.next_record().await.unwrap();
                match refresh.receive(record).unwrap() {
                    Progress::Ready => break,
                    Progress::Send(next) => exchange.send(&pi::line(&next).unwrap()).await.unwrap(),
                    Progress::Other(_) => panic!("unexpected event"),
                }
            }
            process = exchange.finish().await.unwrap().unwrap();
            let transcript = log.transcript().unwrap();
            assert_eq!(transcript.messages.len(), 2);
            assert_eq!(transcript.messages[1].text, selected);
        }
    });
}

#[test]
fn pi_model_and_thinking_changes_use_one_private_child_and_recheck_state() {
    use canonic_agent_kit::{
        pi::{
            self,
            models::{Controls, Progress},
        },
        sessions::InputMode,
    };
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut command = node(root.path());
        command.arg(fixture("pi-models.mjs"));
        let (mut client, process) = pi::Client::spawn(command).unwrap();
        let (mut controls, first) = Controls::open(&mut client, Some("acme")).unwrap();
        let mut exchange = process
            .exchange(pi::line(&first).unwrap(), InputMode::Interactive, limits())
            .unwrap();
        let mut steps = 0;
        loop {
            let frame = exchange.next_record().await.unwrap();
            let request = match controls.receive(frame).unwrap() {
                Progress::Send(request) => request,
                Progress::Other(_) => panic!("unexpected event"),
                Progress::Ready => {
                    let menu = controls.menu().unwrap();
                    steps += 1;
                    match steps {
                        1 => {
                            assert_eq!(menu.levels, ["off", "low"]);
                            controls.select("second", "acme").unwrap()
                        }
                        2 => {
                            assert_eq!(menu.levels, ["off", "high"]);
                            assert_eq!(menu.state.thinking, "off");
                            controls.think("high").unwrap()
                        }
                        _ => {
                            assert_eq!(menu.state.thinking, "high");
                            break;
                        }
                    }
                }
            };
            exchange.send(&pi::line(&request).unwrap()).await.unwrap();
        }
        assert!(client.idle());
        assert!(exchange.finish().await.unwrap().unwrap().is_running());
    });
}

#[test]
fn codex_thread_process_unarchives_once_and_only_rewinds_the_fork() {
    use canonic_agent_kit::codex::threads::{Action, Boundary, Failure, Plan, Success};
    use canonic_agent_kit::dispatch::{
        Binding,
        runs::{
            Phase, Run, Source,
            roster::{
                Roster,
                release::{Loaded, Mode, Owner, Use},
            },
        },
    };
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut command = node(&root);
        command.env("CODEX_HOME", &root).arg(fixture("codex-accounts.mjs")).arg("--threads");
        let mut process = signed_out_process(command).await;
        let mut reviewed = Vec::new();
        let mut notices = 0;
        let fork = Plan::fork("source", Boundary::OmitNewest(2), json!({"model":"chosen"})).unwrap();
        let result = process.run_thread(fork, |call| {
            reviewed.push(call.action());
            call.action() != Action::Revert || call.thread() == Some("child")
        }, |event| {
            assert!(matches!(event, AccountEvent::Other(frame) if frame["method"] == "thread/unarchived"));
            notices += 1;
        }).await.unwrap();
        assert_eq!(notices, 1);
        assert_eq!(reviewed, [Action::Fork, Action::Unarchive, Action::Fork,
            Action::Read, Action::Turns, Action::Turns, Action::Revert]);
        assert_eq!(result.created.as_deref(), Some("child"));
        assert_eq!(result.unarchived.as_deref(), Some("source"));
        assert!(matches!(result.result, Ok(Success::Native {action:Action::Revert,body})
            if body["turnsBackwardsCursor"] == "T1"));
        let refused = process.run_thread(Plan::resume("source",json!({})).unwrap(),
            |_| false, |_| {}).await.unwrap();
        assert!(matches!(refused.result, Err(Failure::Declined)));
        let binding = Binding {
            agent: "codex".into(), account:"temporary".into(),
            workspace:"fixture".into(), environment:"receiver".into(),
        };
        let roster = Roster::new(binding.clone(), 1).unwrap();
        let live = Loaded {
            binding:&binding, session:1, generation:8, native:result.created.as_deref().unwrap(),
        };
        let finished = Run { ordinal:1,session:1,source:Source::Task(2),phase:Phase::Terminal };
        let archive = || roster.release(
            live, live, &[finished], Owner::Linked { sender:"origin" }, Use::Idle, Mode::Idle,
        ).expect("idle linked child").codex().expect("valid native ID").expect("archive plan");
        let result = process.run_thread(archive(), |_| true, |_| {}).await.unwrap();
        assert!(matches!(result.result, Ok(Success::Native {action:Action::Archive,..})));
        let result = process.run_thread(archive(), |_| panic!("duplicate archive"), |_| {}).await.unwrap();
        assert!(matches!(result.result, Ok(Success::AlreadyArchived)));
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
#[cfg(feature = "codex-mcp")]
fn codex_mcp_login_rechecks_runtime_status_and_waits_for_the_native_attempt() {
    use canonic_agent_kit::codex::mcp::{Login, Progress, Target};
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut command = node(&root);
        command
            .env("CODEX_HOME", &root)
            .arg(fixture("codex-accounts.mjs"))
            .arg("--mcp");
        let mut process = signed_out_process(command).await;
        let target = Target {
            server: "calendar".into(),
            thread: Some("thread".into()),
            environment: Some("dev".into()),
        };
        let result = process
            .start_mcp_login(target.clone(), Login::default(), |_| panic!("unexpected event"))
            .await.unwrap();
        assert_eq!(result, Progress::Challenge);
        assert_eq!(process.mcp_challenge().unwrap().login_id(), Some("current"));
        assert_eq!(process.wait_for_mcp_login(Duration::ZERO, |_| {}).await.unwrap(), None);
        let mut unrelated = 0;
        let confirmed = process.wait_for_mcp_login(Duration::from_secs(3), |event| {
            assert!(matches!(event, AccountEvent::Other(frame) if frame["params"]["loginId"] == "foreign"));
            unrelated += 1;
        }).await.unwrap();
        assert_eq!(confirmed, Some(true));
        assert_eq!(unrelated, 1);
        assert!(process.mcp_challenge().is_none());
        let result = process.start_mcp_login(target, Login::default(), |_| {}).await.unwrap();
        assert_eq!(result, Progress::Connected);
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn codex_account_process_discovers_all_model_pages_and_observes_notifications() {
    use canonic_agent_kit::codex::models::Query;
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut command = node(&root);
        command
            .env("CODEX_HOME", &root)
            .arg(fixture("codex-accounts.mjs"))
            .arg("--models");
        let mut process = signed_out_process(command).await;
        let mut observed = Vec::new();
        let catalog = process
            .discover_models(
                Query {
                    provider: Some("work".into()),
                    limit: Some(1),
                    include_hidden: false,
                },
                |event| {
                    if let AccountEvent::Other(frame) = event {
                        observed.push(frame["method"].clone());
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(observed, [json!("fixture/update")]);
        assert_eq!(catalog.len(), 2);
        assert_eq!(catalog.preferred(&["long"]).unwrap().slug(), "long");
        assert_eq!(catalog.suggested().unwrap().slug(), "short");
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn codex_workspace_waits_once_for_plugin_skills_and_keeps_the_connection() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut command = node(&root);
        command
            .env("CODEX_HOME", &root)
            .arg(fixture("codex-accounts.mjs"))
            .arg("--workspace");
        let mut process = signed_out_process(command).await;
        assert!(
            !process
                .wait_for_skills(Duration::ZERO, |_| panic!("unexpected message"))
                .await
                .unwrap()
        );
        process.send(Client::installed_plugins).await.unwrap();
        assert!(
            process
                .wait_for_skills(Duration::ZERO, |_| {})
                .await
                .is_err()
        );
        let Reply::Plugins(plugins) = account_reply(&mut process).await else {
            panic!("no plugins")
        };
        assert!(plugins.remote_enabled());
        let mut events = Vec::new();
        let changed = process
            .wait_for_skills(Duration::from_secs(5), |event| {
                events.push(match event {
                    AccountEvent::Other(frame) => frame["method"].clone(),
                    AccountEvent::SkillsChanged => json!("skills/changed"),
                    _ => panic!("unexpected notification"),
                });
            })
            .await
            .unwrap();
        assert!(changed);
        assert_eq!(events, [json!("fixture/loading"), json!("skills/changed")]);
        assert!(
            process
                .wait_for_skills(Duration::ZERO, |_| panic!("duplicate"))
                .await
                .unwrap()
        );
        let cwd = root.to_str().unwrap();
        process
            .send(|client| client.skills(cwd, true))
            .await
            .unwrap();
        let Reply::Skills(skills) = account_reply(&mut process).await else {
            panic!("no skills")
        };
        assert_eq!(skills.cwd(), cwd);
        assert_eq!(skills.entries()[0].name(), "review");
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn codex_account_child_unanswered_start_retires_the_connection_without_replaying() {
    use canonic_agent_kit::codex::threads::{Action, Call, Plan};
    runtime().block_on(async {
        let temp = tempfile::tempdir().expect("profile");
        let root = temp.path().canonicalize().expect("profile path");
        let mut command = node(&root);
        command
            .env("CODEX_HOME", &root)
            .arg(fixture("codex-accounts.mjs"))
            .arg("--unanswered");
        let mut process = signed_out_process(command).await;
        let start = || {
            let call = Call::new(Action::Start, json!({"ephemeral":true})).expect("start");
            Plan::single(call)
        };
        let mut received = false;
        let result = process
            .run_thread(
                start(),
                |call| call.action() == Action::Start,
                |event| {
                    if matches!(event, AccountEvent::Other(frame) if frame["method"] == "fixture/received") {
                        // Pause only once the real child confirms delivery. The
                        // next read has no response, so Tokio advances to expiry.
                        received = true;
                        tokio::time::pause();
                    }
                },
            )
            .await;
        assert!(received);
        tokio::time::resume();
        assert!(matches!(result, Err(error) if error.message.contains("deadline")));
        assert!(process.run_thread(start(), |_| panic!("retired"), |_| {}).await.is_err());
        assert!(process.shutdown(limits()).await.is_err());
    });
}

#[test]
fn codex_account_child_cancels_and_keeps_the_connection_after_late_completion() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut command = node(&root);
        command
            .env("CODEX_HOME", &root)
            .arg(fixture("codex-accounts.mjs"));
        let mut process = signed_out_process(command).await;
        let (monitor, received) = relay::Monitor::channel(1);
        process.set_monitor(Some(monitor.clone()));
        process
            .send(|client| client.login(Login::Device))
            .await
            .unwrap();
        assert!(matches!(
            account_reply(&mut process).await,
            Reply::Challenge(_)
        ));
        assert!(matches!(
            process
                .wait_for_input(std::future::ready(()))
                .await
                .unwrap(),
            Wait::Input(())
        ));
        process.send(Client::cancel).await.unwrap();
        assert!(
            process
                .wait_for_input(std::future::ready(()))
                .await
                .is_err()
        );
        assert!(matches!(account_reply(&mut process).await, Reply::Canceled));
        assert!(matches!(
            process.next().await.unwrap(),
            AccountEvent::Unmatched
        ));
        assert_eq!(monitor.dropped(), 2);
        let challenge = received.try_recv().expect("raw challenge");
        assert!(challenge.frame["result"]["loginId"].is_string());
        process.set_monitor(None);
        process.send(|client| client.read(false)).await.unwrap();
        assert!(matches!(
            account_reply(&mut process).await,
            Reply::Account(_)
        ));
        assert!(received.try_recv().is_err());
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[cfg(target_os = "macos")]
fn codex_command(root: &Path) -> Command {
    codex_with_loopback(root, &[])
}

#[cfg(target_os = "macos")]
fn codex_with_loopback(root: &Path, ports: &[u16]) -> Command {
    use canonic_agent_kit::sandbox::{Outbound, Seatbelt, Writable};
    let program =
        PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("absolute codex binary"));
    assert!(program.is_absolute());
    let program = program.canonicalize().expect("absolute provider binary");
    let home = dirs::home_dir()
        .expect("user home")
        .canonicalize()
        .expect("canonical user home");
    let guard = Seatbelt {
        writable: vec![Writable::Tree(root)],
        outbound: Some(Outbound {
            loopback: ports,
            ..Outbound::default()
        }),
        deny_services: &[
            "com.apple.SecurityServer",
            "com.apple.securityd",
            "com.apple.securityd.xpc",
        ],
        ..Seatbelt::default()
    };
    let exceptions = program.starts_with(&home).then_some(program.as_path());
    let mut command = guard
        .command_hiding(&program, &[&home], exceptions.as_slice())
        .expect("isolate offline Codex profile");
    command
        .current_dir(root)
        .arg("app-server")
        .env("PATH", "/usr/bin:/bin");
    for key in [
        "HOME",
        "CODEX_HOME",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
    ] {
        command.env(key, root);
    }
    command
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "Requires an explicitly selected Codex app-server and host sandbox access"]
fn installed_codex_reports_an_empty_offline_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let command = codex_command(&root);
    runtime().block_on(async {
        let mut process = signed_out_process(command).await;
        process.send(Client::limits).await.expect("quota request");
        assert!(matches!(
            account_reply(&mut process).await,
            Reply::Failed { code: Some(_) }
        ));
        process
            .send(|c| c.read(false))
            .await
            .expect("read after refusal");
        assert!(matches!(
            account_reply(&mut process).await,
            Reply::Account(account) if account.kind().is_none() && account.requires_openai_auth()
        ));
        #[cfg(feature = "codex-mcp")]
        let process = {
            let mut connected = process;
            let catalog = connected
                .discover_mcp(canonic_agent_kit::codex::mcp::Query::default(), |_| {})
                .await
                .expect("native MCP discovery in the isolated profile");
            for server in catalog.servers() {
                assert!(server.raw()["tools"].is_object());
                assert!(server.raw()["authStatus"].is_string());
            }
            connected
        };
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn native_prompt_uses_the_selected_outbound_limit_without_retiring_an_unsent_turn() {
    runtime().block_on(async {
        let temp=tempfile::tempdir().unwrap();
        let mut cmd=node(temp.path());
        cmd.arg(fixture("acp-process.mjs"));
        let mut process=Provider::Antigravity.spawn(cmd).unwrap();
        initialize(&mut process).await;
        let large="a".repeat(relay::FRAME_BYTES);
        let blocks=[Content::Text(&large)];
        assert!(process.begin(limits(),|c| c.prompt("large",&blocks)).is_err());
        let mut op=process.begin(limits(),|c| {
            c.set_prompt_limit(Some(2*relay::FRAME_BYTES));
            c.prompt("large",&blocks)
        }).unwrap();
        assert!(matches!(op.next().await.unwrap(),Event::Reply{result:Ok(reply),..} if reply["size"]==large.len()));
        assert!(op.complete());
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn native_steer_fx_correlates_delivery_without_settling_an_open_permission() {
    use canonic_agent_kit::acp::SteerEnd;
    use canonic_agent_kit::acp::fx::{Receipt, receipt};
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let mut cmd = node(temp.path());
        cmd.arg(fixture("acp-process.mjs"));
        let mut process = Provider::Fx.spawn(cmd).unwrap();
        initialize(&mut process).await;
        let mut op = process
            .begin(limits(), |c| c.prompt_fx("one", &[Content::Text("work")]))
            .unwrap();
        let watch = op.steer_watch().unwrap();
        assert!(matches!(op.next().await.unwrap(), Event::Update(_)));
        let Event::Request { key, .. } = op.next().await.unwrap() else {
            panic!("expected permission")
        };
        let follow = op.steer_fx("fx follow").await.unwrap();
        let response = op.next().await.unwrap();
        assert_eq!(receipt(&response, "one", follow), Some(Receipt::Absorbed));
        assert_eq!(watch.end(), None);
        assert!(op.pending(key) && !op.complete());
        assert_eq!(
            op.permission(key).unwrap().call().identity(),
            ("one", "review")
        );
        op.decide_permission(key, None).await.unwrap();
        assert!(op.permission(key).is_err());
        assert!(matches!(
            op.next().await.unwrap(),
            Event::Reply { result: Ok(_), .. }
        ));
        assert!(op.complete());
        assert_eq!(watch.end(), Some(SteerEnd::Finished));
        assert!(op.steer_fx("unsent").await.is_err());
        let mut next = process
            .begin(limits(), |c| c.prompt_fx("one", &[Content::Text("unsent")]))
            .unwrap();
        assert!(matches!(next.next().await.unwrap(), Event::Update(update) if update.data["content"]["text"] == "unsent"));
        let Event::Request { key, .. } = next.next().await.unwrap() else {
            panic!("expected a separate permission")
        };
        next.decide_permission(key, None).await.unwrap();
        assert!(matches!(next.next().await.unwrap(), Event::Reply { result: Ok(_), .. }));
        assert!(next.complete());
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn native_steer_kiro_correlates_a_queued_message_before_answering_an_approval() {
    use canonic_agent_kit::acp::kiro::Queued;
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let mut cmd = node(temp.path());
        cmd.arg(fixture("acp-process.mjs"));
        let mut process = Provider::Kiro.spawn(cmd).unwrap();
        initialize(&mut process).await;
        let mut op = process
            .begin(limits(), |c| c.prompt_kiro("one", &[Content::Text("work")]))
            .unwrap();
        assert!(matches!(op.next().await.unwrap(), Event::Update(_)));
        let Event::Request { key, .. } = op.next().await.unwrap() else {
            panic!("expected permission")
        };
        let id = op.steer_kiro("follow").await.unwrap();
        let ack = op.next().await.unwrap();
        let queued = Queued::from_reply(&ack, id).unwrap();
        assert!(op.pending(key) && !op.complete());
        let Event::Update(d) = op.next().await.unwrap() else {
            panic!("expected delivery")
        };
        assert!(queued.injected(&d));
        op.answer(key, Ok(json!({"outcome":{"outcome":"cancelled"}})))
            .await
            .unwrap();
        assert!(matches!(
            op.next().await.unwrap(),
            Event::Reply { result: Ok(_), .. }
        ));
        assert!(op.complete());
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn native_steer_preserves_the_primary_prompt_and_permission_until_settlement() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let mut cmd = node(temp.path());
        cmd.arg(fixture("acp-process.mjs"));
        let mut process = Provider::Antigravity.spawn(cmd).unwrap();
        initialize(&mut process).await;
        let session = Session {
            cwd: temp.path(),
            servers: &[],
            additional_directories: None,
        };
        let setup = canonic_agent_kit::acp::antigravity::Setup::default();
        let mut open = process
            .begin(limits(), |c| {
                c.open_antigravity(Open::New, &session, &setup)
            })
            .unwrap();
        assert!(matches!(
            open.next().await.unwrap(),
            Event::Reply { result: Ok(_), .. }
        ));
        assert!(open.complete());
        let mut op = process
            .begin(limits(), |c| {
                c.prompt_antigravity("one", &[Content::Text("first")])
            })
            .unwrap();
        let steer = [Content::Text("live follow-up")];
        assert!(op.steer_antigravity(&steer).await.is_err());
        assert!(matches!(op.next().await.unwrap(), Event::Update(_)));
        let Event::Request { key, .. } = op.next().await.unwrap() else {
            panic!("expected permission")
        };
        let sent = op.steer_antigravity(&steer).await.unwrap();
        assert!(matches!(op.next().await.unwrap(),Event::Reply{id,result:Ok(_),..} if id==sent));
        assert!(op.pending(key) && !op.complete());
        op.answer(key, Ok(json!({"outcome":{"outcome":"cancelled"}})))
            .await
            .unwrap();
        assert!(matches!(op.next().await.unwrap(),Event::Reply{id,result:Ok(_),..} if id!=sent));
        assert!(op.complete());
        assert!(process.shutdown(limits()).await.unwrap().success());
    });
}

#[test]
fn every_provider_keeps_one_process_and_requires_explicit_permission_answers() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        for (provider, launch) in [
            (Provider::Antigravity, json!(["acp"])),
            (Provider::GrokBuild, json!(["agent", "stdio"])),
            (Provider::Kiro, json!(["acp", "--agent-engine", "v3"])),
            (Provider::Muse, json!(["acp"])),
            (Provider::Fx, json!(["acp"])),
            (Provider::OpenCode, json!(["acp"])),
        ] {
            let mut command = node(temp.path());
            command.arg(fixture("acp-process.mjs"));
            let mut child = provider.spawn(command).unwrap();
            assert_eq!(initialize(&mut child).await["argv"], launch);
            let workspace = Session {
                cwd: temp.path(),
                servers: &[],
                additional_directories: None,
            };
            let mut open = child
                .begin(limits(), |client| client.open(Open::New, &workspace))
                .unwrap();
            let Event::Reply {
                result: Ok(opened), ..
            } = open.next().await.unwrap()
            else {
                panic!("no session")
            };
            assert_eq!(opened["sessionId"], "one");
            for cancel in [false, true] {
                let mut prompt = child
                    .begin(limits(), |client| {
                        client.prompt("one", &[Content::Text("only this")])
                    })
                    .unwrap();
                let Event::Update(update) = prompt.next().await.unwrap() else {
                    panic!("no content")
                };
                assert_eq!(update.data["content"]["text"], "only this");
                let Event::Request { key, .. } = prompt.next().await.unwrap() else {
                    panic!("no approval")
                };
                let reply = json!({"outcome":{"outcome":"cancelled"}});
                if cancel {
                    prompt.cancel().await.unwrap();
                } else {
                    prompt.answer(key, Ok(reply.clone())).await.unwrap();
                }
                assert!(prompt.answer(key, Ok(reply)).await.is_err());
                let Event::Reply {
                    result: Ok(value), ..
                } = prompt.next().await.unwrap()
                else {
                    panic!("no settlement")
                };
                assert_eq!(
                    value["stopReason"],
                    if cancel { "cancelled" } else { "end_turn" }
                );
            }
            let mut close = child.begin(limits(), |client| client.close("one")).unwrap();
            assert!(matches!(
                close.next().await.unwrap(),
                Event::Reply { result: Ok(_), .. }
            ));
        }
    });
}

#[test]
fn withdrawal_while_waiting_prevents_late_answers_without_losing_the_reply() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let mut command = node(temp.path());
        command.arg(fixture("acp-process.mjs"));
        let mut child = Provider::OpenCode.spawn(command).unwrap();
        initialize(&mut child).await;
        let workspace = Session {
            cwd: temp.path(),
            servers: &[],
            additional_directories: None,
        };
        let mut open = child
            .begin(limits(), |client| client.open(Open::New, &workspace))
            .unwrap();
        open.next().await.unwrap();
        let mut op = child
            .begin(limits(), |client| {
                client.prompt("one", &[Content::Text("withdraw")])
            })
            .unwrap();
        assert!(matches!(op.next().await.unwrap(), Event::Update(_)));
        let Event::Request { key, .. } = op.next().await.unwrap() else {
            panic!("expected permission request")
        };
        assert!(op.pending(key));
        let result = tokio::time::timeout(
            Duration::from_secs(20),
            op.wait_for_input(key, std::future::pending::<()>()),
        )
        .await
        .unwrap()
        .unwrap();
        let Wait::Agent(Event::Notification { method, .. }) = result else {
            panic!("expected withdrawal")
        };
        assert_eq!(method, "$/cancel_request");
        assert!(!op.pending(key));
        assert!(
            op.wait_for_input(key, std::future::ready(()))
                .await
                .is_err()
        );
        assert!(op.answer(key, Ok(json!({}))).await.is_err());
        assert!(matches!(
            op.next().await.unwrap(),
            Event::Reply { result: Ok(_), .. }
        ));
    });
}

#[test]
fn executable_plugin_requires_final_input_approval_and_runs_cleanup() {
    runtime().block_on(async {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut plugin = Plugin::open(
            node(root),
            &fixture("hooks.mjs"),
            "acme",
            json!({"suffix":" world"}),
            json!({"directory":root}),
            limits(),
        )
        .await
        .unwrap();
        for description in ["first", "second"] {
            let original = json!({"id":"build","description":description});
            let draft = plugin
                .agents(std::slice::from_ref(&original), Some("build"))
                .await
                .unwrap();
            assert_eq!(original["id"], "build");
            assert_eq!(
                draft,
                json!({"agents":[{"id":"review","description":description}],"defaultID":"review"})
            );
        }
        let event = plugin
            .hook(
                "tool.execute.before",
                json!({"tool":"hello","input":{"name":"hi"}}),
            )
            .await
            .unwrap();
        assert!(
            plugin
                .execute("hello", json!({}), |_, _| panic!("invalid input"))
                .await
                .is_err()
        );
        assert!(
            plugin
                .execute("hello", event["input"].clone(), |_, _| false)
                .await
                .is_err()
        );
        let result = plugin
            .execute("hello", event["input"].clone(), |tool, input| {
                tool["name"] == "hello" && input["name"] == "HI WORLD"
            })
            .await
            .unwrap();
        assert_eq!(result["result"]["content"], "HI WORLD");
        assert_eq!(result["progress"][0]["count"], 1);
        plugin.close().await.unwrap();
        assert_eq!(std::fs::read_to_string(root.join("unloaded")).unwrap(), "1");
    });
}

#[cfg(target_os = "macos")]
fn offline_command(root: &Path, program: &Path) -> Command {
    offline_with_loopback(root, program, &[])
}

#[cfg(target_os = "macos")]
fn offline_with_loopback(root: &Path, program: &Path, ports: &[u16]) -> Command {
    use canonic_agent_kit::sandbox::{Outbound, Seatbelt, Writable};
    let guard = Seatbelt {
        writable: vec![Writable::Tree(root)],
        outbound: Some(Outbound {
            loopback: ports,
            ..Outbound::default()
        }),
        deny_services: &[
            "com.apple.SecurityServer",
            "com.apple.securityd",
            "com.apple.securityd.xpc",
        ],
        terminal: true,
        ..Seatbelt::default()
    };
    assert!(program.is_absolute());
    let program = program.canonicalize().unwrap();
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let exceptions: Vec<_> = program
        .starts_with(&home)
        .then_some(program.as_path())
        .into_iter()
        .collect();
    let mut command = guard
        .command_hiding(&program, &[&home], &exceptions)
        .expect("isolated offline provider command");
    command.current_dir(root);
    for key in [
        "HOME",
        "TMPDIR",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
    ] {
        command.env(key, root);
    }
    command
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "Requires an explicitly selected native provider executable and host sandbox access"]
fn installed_provider_negotiates_in_an_empty_offline_profile() {
    let program =
        PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("absolute agent path"));
    let provider = match program.file_name().and_then(|v| v.to_str()) {
        Some("agy") => Provider::Antigravity,
        Some("opencode") => Provider::OpenCode,
        Some("grok") => Provider::GrokBuild,
        Some("kiro-cli") => Provider::Kiro,
        Some("muse") => Provider::Muse,
        Some("fx") => Provider::Fx,
        _ => panic!("unsupported executable"),
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut command = offline_command(&root, &program);
    command
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
        .env("OPENCODE_DISABLE_AUTOUPDATE", "1");
    runtime().block_on(async {
        let mut agent = provider.spawn(command).unwrap();
        let result = initialize(&mut agent).await;
        assert_eq!(result["protocolVersion"], 1);
        assert!(agent.capabilities().unwrap().is_object());
        if provider==Provider::Antigravity{
            let client=agent.client();
            let caps=client.antigravity_capabilities().unwrap();
            let methods=client.auth_methods().and_then(Value::as_array).map_or(0,Vec::len);
            println!("Antigravity ACP v1 release {:?}, append {}, steer {}, eager MCP {}, auth choices {methods}",caps.release,caps.append,caps.steering,caps.eager_mcp);
        }
    });
}
