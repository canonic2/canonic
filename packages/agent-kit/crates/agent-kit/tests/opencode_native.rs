#![cfg(all(
    feature = "opencode",
    feature = "relay",
    feature = "sessions",
    target_os = "macos"
))]
//! Optional check of a selected standalone binary with a private offline
//! home. Only the explicit prompt cases use a model on private loopback.
use canonic_agent_kit::{
    acp::{
        Client, Event, Open, Session,
        native::{Process, Provider},
    },
    opencode::acp::{Login, options::Menu},
    relay,
    sandbox::{Outbound, Seatbelt, Writable},
    sessions::{Limits, NativeProcess},
};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[path = "opencode_native/automations.rs"]
mod automations;
#[path = "opencode_native/bridge.rs"]
mod bridge;
#[path = "opencode_native/cancel.rs"]
mod cancel;
#[path = "opencode_native/claude.rs"]
mod claude;
#[path = "opencode_native/claude_sync.rs"]
mod claude_sync;
#[path = "opencode_native/cli.rs"]
mod cli;
#[path = "opencode_native/codemode.rs"]
mod codemode;
#[path = "opencode_native/config.rs"]
mod config;
#[path = "opencode_native/content.rs"]
mod content;
#[path = "opencode_native/diagnostics.rs"]
mod diagnostics;
#[path = "opencode_native/edit.rs"]
mod edit;
#[path = "opencode_native/events.rs"]
mod events;
#[path = "opencode_native/lifecycle.rs"]
mod lifecycle;
#[path = "opencode_native/oauth.rs"]
mod oauth;
#[path = "opencode_native/prompt.rs"]
mod prompt;
#[path = "opencode_native/recovery.rs"]
mod recovery;
#[path = "opencode_native/redirect.rs"]
mod redirect;
#[path = "opencode_native/server.rs"]
mod server;
#[path = "opencode_native/skills.rs"]
mod skills;
#[path = "opencode_native/watch.rs"]
mod watch;

enum Network {
    Offline,
    PrivateDaemon,
    AcpLoopback,
    CliLoopback,
    ClientLoopback,
}

fn confined(
    root: &Path,
    project: &Path,
    program: &Path,
    home: &Path,
    network: Network,
) -> std::process::Command {
    let sockets = [root.join("s")];
    let guard = Seatbelt {
        writable: vec![Writable::Tree(root)],
        outbound: Some(Outbound {
            socket_trees: if matches!(network, Network::PrivateDaemon) {
                &sockets
            } else {
                &[]
            },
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
    let exceptions = if program.starts_with(home) {
        vec![program]
    } else {
        vec![]
    };
    let mut command = match network {
        Network::Offline | Network::PrivateDaemon => guard
            .command_hiding(program, &[home], &exceptions)
            .expect("offline launcher"),
        Network::AcpLoopback | Network::CliLoopback | Network::ClientLoopback => {
            // Each standalone binary selects a private ephemeral port.
            let flag = match network {
                Network::CliLoopback => "AGENT_KIT_LIVE_CLI_LOOPBACK",
                Network::ClientLoopback => "AGENT_KIT_LIVE_CLIENT_LOOPBACK",
                _ => "AGENT_KIT_LIVE_ACP_LOOPBACK",
            };
            assert_eq!(std::env::var(flag).as_deref(), Ok("1"));
            let mut profile = guard.profile_hiding(&[home], &exceptions).unwrap();
            profile.push_str("(allow network-outbound (remote tcp \"localhost:*\"))\n");
            let mut command = std::process::Command::new("/usr/bin/sandbox-exec");
            command
                .arg("-p")
                .arg(profile)
                .arg("--")
                .arg(program)
                .env_clear();
            command
        }
    };
    command
        .current_dir(project)
        .env("PATH", "/usr/bin:/bin")
        .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
        .env("OPENCODE_DISABLE_AUTOUPDATE", "1");
    for var in [
        "HOME",
        "TMPDIR",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        let folder = root.join(var);
        fs::create_dir_all(&folder).expect("private directory");
        command.env(var, folder);
    }
    command
}

struct Diagnostics(fs::File);

impl Drop for Diagnostics {
    fn drop(&mut self) {
        use std::os::unix::fs::FileExt;
        if !std::thread::panicking() {
            return;
        }
        // Never report child output. Read only a bounded tail and classify
        // known native errors without printing paths, messages or arguments.
        let mut bytes = vec![0; 65_536];
        let len = self.0.metadata().map_or(0, |meta| meta.len());
        let Ok(n) = self.0.read_at(&mut bytes, len.saturating_sub(65_536)) else {
            return;
        };
        let data = String::from_utf8_lossy(&bytes[..n]).to_ascii_lowercase();
        for marker in [
            "eperm",
            "eacces",
            "econnrefused",
            "enametoolong",
            "modelnotfound",
        ] {
            if data.contains(marker) {
                eprintln!("ACP diagnostics matched {marker}");
            }
        }
    }
}

fn launch(root: &Path, project: &Path, program: &Path, home: &Path) -> (Diagnostics, Process) {
    launch_with_provider(
        root,
        project,
        program,
        home,
        include_str!("fixtures/opencode-offline.json"),
        "offline",
    )
}

fn launch_with_provider(
    root: &Path,
    project: &Path,
    program: &Path,
    home: &Path,
    config: &str,
    token: &str,
) -> (Diagnostics, Process) {
    let diagnostics = Diagnostics(tempfile::tempfile().expect("anonymous diagnostics"));
    let mut command = confined(root, project, program, home, Network::AcpLoopback);
    command
        .env("OPENCODE_CONFIG_CONTENT", config)
        .env("FIXTURE_PROVIDER_TOKEN", token)
        .arg("--print-logs")
        .args(Provider::OpenCode.config().launch_args);
    let file = diagnostics.0.try_clone().expect("diagnostics handle");
    let child = NativeProcess::spawn_with_stderr(command.into(), file).expect("standalone binary");
    (diagnostics, Process::from_native(child))
}

async fn call(
    agent: &mut Process,
    request: impl FnOnce(&mut Client) -> relay::Result<Value>,
) -> Event {
    let mut op = agent
        .begin(
            Limits {
                timeout: Some(Duration::from_secs(45)),
                ..Limits::default()
            },
            request,
        )
        .expect("prepare request");
    loop {
        match op.next().await.expect("protocol record") {
            event @ Event::Reply { result: Ok(_), .. } => return event,
            Event::Reply {
                method,
                result: Err(error),
                ..
            } => {
                let code = error["code"].as_i64();
                let description = error.to_string().to_ascii_lowercase();
                let category = [
                    "model",
                    "directory",
                    "permission",
                    "server",
                    "config",
                    "auth",
                ]
                .into_iter()
                .find(|name| description.contains(name));
                panic!("offline {method} rejected ({code:?}, {category:?})")
            }
            Event::Request { .. } => panic!("unexpected request, no access granted"),
            Event::Update(_) | Event::Notification { .. } => {}
        }
    }
}

async fn initialize(agent: &mut Process) {
    let reply = call(agent, |client| {
        client.initialize(
            &relay::Client {
                name: "example",
                version: "1",
            },
            Login::Agent.capabilities(true, true),
        )
    })
    .await;
    let Event::Reply {
        result: Ok(body), ..
    } = reply
    else {
        panic!("handshake")
    };
    Login::Agent
        .negotiate(&body)
        .expect("OpenCode login metadata");
    let caps = agent.capabilities().expect("capabilities");
    assert_eq!(caps["loadSession"], true);
    assert!(caps["sessionCapabilities"]["additionalDirectories"].is_object());
    assert_eq!(caps["mcpCapabilities"]["http"], true);
    assert_ne!(caps["mcpCapabilities"]["sse"], true);
}

async fn check_roots(
    agent: &mut Process,
    project: &Path,
    stage: &str,
    expected: &[(&str, &[PathBuf])],
) {
    let event = call(agent, |client| client.list(Some(project), None)).await;
    let Event::Reply {
        result: Ok(body), ..
    } = event
    else {
        panic!("session list")
    };
    let entries = body["sessions"].as_array().expect("sessions");
    for (key, roots) in expected {
        let item = entries
            .iter()
            .find(|item| item["sessionId"] == *key)
            .unwrap_or_else(|| panic!("missing session at {stage} ({} listed)", entries.len()));
        assert_eq!(item["cwd"], serde_json::json!(project));
        let actual = item
            .get("additionalDirectories")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        assert_eq!(actual, serde_json::json!(roots));
    }
}

async fn choose_agent(agent: &mut Process, menu: &mut Menu, name: &str) {
    let key = ["mode", "agent"]
        .into_iter()
        .find(|key| menu.values(key).any(|value| value == name))
        .expect("advertised agent");
    let selected = call(agent, |client| menu.select(client, key, name)).await;
    menu.refresh(&selected).unwrap();
    assert_eq!(menu.current(key), Some(name));
}

#[test]
#[ignore = "requires a disposable host, AGENT_KIT_LIVE_BINARY and AGENT_KIT_LIVE_ACP_LOOPBACK=1"]
fn isolated_opencode_acp_session_survives_process_replacement() {
    let binary = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").unwrap());
    assert!(binary.is_absolute());
    let program = binary.canonicalize().unwrap();
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(!root.starts_with(&home));
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let shared = [root.join("shared")];
    let independent = [root.join("independent")];
    fs::create_dir(&shared[0]).unwrap();
    fs::create_dir(&independent[0]).unwrap();
    let launch_agent = || launch(&root, &project, &program, &home);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let options = Session {
            cwd: &project,
            servers: &[],
            additional_directories: Some(&shared),
        };
        let (first, mut agent) = launch_agent();
        initialize(&mut agent).await;
        let opened = call(&mut agent, |client| client.open(Open::New, &options)).await;
        let mut menu = Menu::opened(&opened).unwrap();
        // Give the session a history boundary before replacing the process.
        choose_agent(&mut agent, &mut menu, "plan").await;
        let session = menu.session();
        check_roots(&mut agent, &project, "created", &[(session, &shared)]).await;
        call(&mut agent, |client| client.close(session)).await;
        assert!(
            agent
                .shutdown(Limits {
                    timeout: Some(Duration::from_secs(15)),
                    ..Limits::default()
                })
                .await
                .unwrap()
                .success()
        );

        drop(first);
        let (_second, mut agent) = launch_agent();
        initialize(&mut agent).await;
        check_roots(&mut agent, &project, "restarted", &[(session, &shared)]).await;
        let resumed = call(&mut agent, |client| {
            client.open(
                Open::Resume(session),
                &Session {
                    additional_directories: Some(&[]),
                    ..options
                },
            )
        })
        .await;
        assert_eq!(Menu::opened(&resumed).unwrap().session(), session);
        check_roots(&mut agent, &project, "resumed", &[(session, &[])]).await;
        call(&mut agent, |client| client.close(session)).await;
        let loaded = call(&mut agent, |client| {
            client.open(Open::Load(session), &options)
        })
        .await;
        let mut loaded = Menu::opened(&loaded).unwrap();
        assert_eq!(loaded.session(), session);
        choose_agent(&mut agent, &mut loaded, "build").await;
        let branch = call(&mut agent, |client| {
            client.open(
                Open::Fork(session),
                &Session {
                    additional_directories: Some(&independent),
                    ..options
                },
            )
        })
        .await;
        let copy = Menu::opened(&branch).unwrap();
        assert_ne!(copy.session(), session);
        check_roots(
            &mut agent,
            &project,
            "forked",
            &[(session, &shared), (copy.session(), &independent)],
        )
        .await;
        call(&mut agent, |client| client.delete(copy.session())).await;
        call(&mut agent, |client| client.delete(session)).await;
        call(&mut agent, |client| client.delete(session)).await;
        assert!(
            agent
                .shutdown(Limits {
                    timeout: Some(Duration::from_secs(15)),
                    ..Limits::default()
                })
                .await
                .unwrap()
                .success()
        );
    });
}
