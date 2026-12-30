#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::cli::{
    Account, Arguments, Connection, Conversation, Error, Format, Listener, Mcp, Mini, Notice,
    Password, Permissions, Plugin, Records, Run, Service, Session, Tool,
};
use serde_json::json;
use std::{ffi::OsString, path::Path, process::Command};

fn words(args: Arguments) -> Vec<String> {
    args.into_vec()
        .into_iter()
        .map(|s| s.into_string().expect("UTF-8 fixture argument"))
        .collect()
}

#[test]
fn run_and_mini_keep_explicit_options_separate_from_the_message() {
    use canonic_agent_kit::opencode::cli::{MiniOptions, RunOptions, Terminal, Worktree};
    let run = Run {
        prompt: Some("--auto"),
        ..Run::default()
    };
    let new = RunOptions {
        worktree: Some(Worktree::Named("review 1")),
        title: Some("--title"),
        thinking: true,
        ..RunOptions::default()
    };
    assert_eq!(
        words(run.arguments_with(new).unwrap()),
        [
            "run",
            "--worktree=review 1",
            "--title=--title",
            "--thinking",
            "--",
            "--auto"
        ]
    );
    let fork = || RunOptions {
        fork: true,
        ..RunOptions::default()
    };
    assert!(run.arguments_with(fork()).is_err());
    let resume = Run {
        conversation: Conversation::Latest,
        ..run
    };
    assert_eq!(
        words(resume.arguments_with(fork()).unwrap()),
        ["run", "--continue", "--fork", "--", "--auto"]
    );
    assert!(
        resume
            .arguments_with(RunOptions {
                worktree: Some(Worktree::Automatic),
                ..RunOptions::default()
            })
            .is_err()
    );
    assert!(
        Terminal {
            directory: Some(Path::new("upgrade")),
            ..Terminal::default()
        }
        .arguments()
        .is_err()
    );
    let mini = Mini {
        conversation: Conversation::Resume("ses_a"),
        ..Mini::default()
    };
    let options = MiniOptions {
        connection: Connection::Standalone,
        fork: true,
        agent: Some("plan"),
        replay: Some(false),
        replay_limit: Some(5),
    };
    assert_eq!(
        words(mini.arguments_with(options).unwrap()),
        [
            "mini",
            "--standalone",
            "--fork",
            "--agent",
            "plan",
            "--no-replay",
            "--replay-limit",
            "5",
            "--session",
            "ses_a"
        ]
    );
}

#[test]
fn administration_keeps_local_config_and_server_controls_separate() {
    use canonic_agent_kit::opencode::cli::{Detail, Machine, Period, Statistics, Target};
    let local = Connection::Standalone;
    let remote = Connection::Server("https://server.example");
    assert_eq!(
        words(Tool::Mcp(Mcp::List).arguments_with(local).unwrap()),
        ["mcp", "list", "--standalone"]
    );
    assert!(
        Tool::Mcp(Mcp::Stdio {
            id: "reader",
            command: &["read".into()],
            global: true
        })
        .arguments_with(remote)
        .is_err()
    );
    assert!(
        Tool::Service(Service::Status)
            .arguments_with(local)
            .is_err()
    );
    assert!(
        Tool::Plugin(Plugin::Add("sample"))
            .arguments_with(remote)
            .is_err()
    );
    assert_eq!(
        words(Plugin::Update.targeted("sample", remote).unwrap()),
        [
            "plugin",
            "update",
            "sample",
            "--server",
            "https://server.example"
        ]
    );
    assert!(Machine::List.arguments(local).is_err());
    assert_eq!(
        words(
            Machine::Update {
                target: Target::One("dev"),
                version: Some("1.2.3"),
                wait: true,
                force: false
            }
            .arguments(remote)
            .unwrap()
        ),
        [
            "machine",
            "update",
            "dev",
            "--to",
            "1.2.3",
            "--wait",
            "--server",
            "https://server.example"
        ]
    );
    let usage = Statistics {
        period: Period::Year(2026),
        details: &[Detail::Tools, Detail::Models],
        limit: Some(3),
        project: Some("."),
        format: Format::Json,
    };
    assert_eq!(
        words(usage.arguments(local).unwrap()),
        [
            "stats",
            "--year",
            "2026",
            "--project",
            ".",
            "--tools",
            "--models",
            "--limit",
            "3",
            "--json",
            "--standalone"
        ]
    );
    assert!(
        Statistics {
            period: Period::Year(1969),
            ..usage
        }
        .arguments(local)
        .is_err()
    );
}

#[test]
fn native_api_keeps_requests_on_the_selected_server() {
    use canonic_agent_kit::opencode::cli::{Call, Route};
    let local = Connection::Standalone;
    let request = Call {
        route: Route::Operation {
            id: "session.get",
            parameters: &[("sessionID", "ses_a")],
        },
        headers: &[("X-Example", "one value")],
        data: None,
    };
    assert_eq!(
        words(request.arguments(local).unwrap()),
        [
            "api",
            "session.get",
            "--param",
            "sessionID=ses_a",
            "--header=X-Example:one value",
            "--standalone"
        ]
    );
    for path in [
        "//other.example",
        "/\\other.example",
        "/\r/other.example",
        "https://other.example",
    ] {
        let call = Call {
            route: Route::Raw {
                method: "GET",
                path,
            },
            ..request
        };
        assert!(call.arguments(local).is_err());
    }
    for header in [
        ("Authorization", "secret"),
        ("Content-Type", "a\rb"),
        ("X:Name", "a"),
    ] {
        let call = Call {
            route: Route::Raw {
                method: "GET",
                path: "/api/info",
            },
            headers: &[header],
            data: None,
        };
        assert!(call.arguments(local).is_err());
    }
}

#[test]
fn policy_and_model_options_are_explicit_and_prompt_text_stays_literal() {
    assert_eq!(words(Run::default().arguments().unwrap()), ["run"]);
    let run = Run {
        connection: Connection::Standalone,
        conversation: Conversation::Resume("ses_1"),
        model: Some("private/model"),
        agent: Some("reviewer"),
        files: &[Path::new("path with spaces"), Path::new("notes.md")],
        archived: true,
        permissions: Permissions::Auto,
        format: Format::Json,
        extra: &["--custom".into(), "one value".into()],
        prompt: Some("  No changes.\nSecond line.  "),
    };
    assert_eq!(
        words(run.arguments().unwrap()),
        [
            "run",
            "--standalone",
            "--session",
            "ses_1",
            "--model",
            "private/model",
            "--agent",
            "reviewer",
            "--format",
            "json",
            "--auto",
            "--archived",
            "--file",
            "path with spaces",
            "--file",
            "notes.md",
            "--custom",
            "one value",
            "  No changes.\nSecond line.  ",
        ]
    );
    let prompt = Run {
        connection: Connection::Server("https://example.invalid"),
        conversation: Conversation::Latest,
        prompt: Some("--auto"),
        ..Run::default()
    };
    assert_eq!(
        words(prompt.arguments().unwrap()),
        [
            "run",
            "--server",
            "https://example.invalid",
            "--continue",
            "--",
            "--auto",
        ]
    );
    let mini = Mini {
        prompt: Some("--auto"),
        ..Mini::default()
    };
    assert_eq!(
        words(mini.arguments().unwrap()),
        ["mini", "--prompt=--auto"]
    );
    assert!(
        Run {
            agent: Some("--auto"),
            ..Run::default()
        }
        .arguments()
        .is_err()
    );
    for url in [
        "file:///tmp/a",
        "https://user:pass@example.invalid",
        "https://a/?token=b",
        "http://x#y",
    ] {
        assert!(
            Run {
                connection: Connection::Server(url),
                ..Run::default()
            }
            .arguments()
            .is_err()
        );
    }
}

#[test]
fn selects_native_session_actions_without_credentials_or_hidden_switches() {
    assert_eq!(
        words(
            Session::List {
                max_count: Some(3),
                format: Format::Json
            }
            .arguments()
            .unwrap()
        ),
        ["session", "list", "--max-count", "3", "--format", "json"]
    );
    assert_eq!(
        words(
            Session::Export {
                id: "ses_a",
                sanitize: true
            }
            .arguments()
            .unwrap()
        ),
        ["session", "export", "ses_a", "--sanitize"]
    );
    assert_eq!(
        words(
            Session::Import {
                source: "one two.json".as_ref(),
                directory: Some(Path::new("work"))
            }
            .arguments()
            .unwrap()
        ),
        ["session", "import", "one two.json", "--directory", "work"]
    );
    assert!(Session::Delete("--help").arguments().is_err());
    let preview = Session::Export {
        id: "ses_a",
        sanitize: true,
    };
    assert_eq!(
        words(preview.arguments_with(Connection::Standalone).unwrap()),
        ["session", "export", "ses_a", "--sanitize", "--standalone"]
    );
    assert_eq!(
        words(
            preview
                .arguments_with(Connection::Server("https://agent.example"))
                .unwrap()
        ),
        [
            "session",
            "export",
            "ses_a",
            "--sanitize",
            "--server",
            "https://agent.example"
        ]
    );
    assert!(
        preview
            .arguments_with(Connection::Server("https://agent.example/?token=private"))
            .is_err()
    );
    assert_eq!(
        words(
            Account::Login {
                provider: "custom",
                method: Some("key")
            }
            .arguments()
            .unwrap()
        ),
        ["auth", "login", "custom", "--method", "key"]
    );
    assert_eq!(
        words(
            Account::Switch {
                provider: "custom",
                account: "work"
            }
            .arguments()
            .unwrap()
        ),
        ["auth", "switch", "custom", "work"]
    );
}

#[test]
fn private_transfer_and_mcp_configuration_have_explicit_scope() {
    use canonic_agent_kit::opencode::cli::{Pairing, Transfer};
    let local = Connection::Standalone;
    assert_eq!(
        words(Transfer::ImportStdin.arguments(local).unwrap()),
        ["auth", "import", "--standalone"]
    );
    assert_eq!(
        words(
            Transfer::ExportIntegration("offline")
                .arguments(local)
                .unwrap()
        ),
        ["auth", "export", "offline", "--standalone"]
    );
    for bad in ["", "--help", "   "] {
        assert!(Transfer::ExportIntegration(bad).arguments(local).is_err());
    }
    let login = Account::Login {
        provider: "offline",
        method: Some("local"),
    };
    assert_eq!(
        words(
            login
                .login_with_answers(local, &[("region", "west")])
                .unwrap()
        ),
        [
            "auth",
            "login",
            "offline",
            "--method",
            "local",
            "--standalone",
            "--answer",
            "region=west"
        ]
    );
    let command = ["example".into(), "--".into(), "--global".into()];
    let child = Mcp::Stdio {
        id: "demo",
        command: &command,
        global: false,
    };
    assert_eq!(
        words(child.register(&[("MODE", "read only")]).unwrap()),
        [
            "mcp",
            "add",
            "demo",
            "--env",
            "MODE=read only",
            "--",
            "example",
            "--",
            "--global"
        ]
    );
    assert!(child.register(&[("MODE", "one"), ("MODE", "two")]).is_err());
    assert!(child.register(&[("A=B", "one")]).is_err());
    assert!(Mcp::List.register(&[]).is_err());
    assert_eq!(words(Pairing::Configured.arguments().unwrap()), ["pair"]);
    assert_eq!(
        words(Pairing::RemoteInteractive.arguments().unwrap()),
        ["pair", "--remote"]
    );
    assert!(
        Pairing::Address("https://user:secret@example.invalid")
            .arguments()
            .is_err()
    );
}

#[test]
fn nested_mcp_commands_and_administration_stay_separate() {
    let argv = [OsString::from("local"), "--global".into(), "a; b".into()];
    let add = Tool::Mcp(Mcp::Stdio {
        id: "local",
        command: &argv,
        global: false,
    });
    assert_eq!(
        words(add.arguments().unwrap()),
        ["mcp", "add", "local", "--", "local", "--global", "a; b"]
    );
    let remote = Tool::Mcp(Mcp::Http {
        id: "host",
        url: "https://mcp.example.invalid/a",
        global: true,
    });
    assert_eq!(
        words(remote.arguments().unwrap()),
        [
            "mcp",
            "add",
            "host",
            "--global",
            "--url",
            "https://mcp.example.invalid/a"
        ]
    );
    assert_eq!(
        words(Tool::Plugin(Plugin::Check).arguments().unwrap()),
        ["plugin", "check"]
    );
    assert_eq!(
        words(Tool::Service(Service::Status).arguments().unwrap()),
        ["service", "status"]
    );
    let setting = Tool::Service(Service::Set {
        key: "password",
        value: "private",
    });
    assert!(setting.arguments().is_err());
    let stats = Tool::Stats {
        days: Some(1),
        project: Some(Path::new(".")),
        models: true,
        cost: false,
        json: true,
    };
    assert_eq!(
        words(stats.arguments().unwrap()),
        [
            "stats",
            "--days",
            "1",
            "--project",
            ".",
            "--models",
            "--json"
        ]
    );
}

#[test]
fn readiness_binds_the_address_and_keeps_passwords_out_of_arguments() {
    let listener = Listener {
        bind: "127.0.0.1:4096".parse().unwrap(),
        cors: &["https://ui.example.invalid"],
    };
    let mut command = Command::new("opencode");
    listener.arguments().unwrap().apply(&mut command);
    assert!(matches!(listener.notice("other").unwrap(), Notice::Other));
    for wrong in [
        "http://127.0.0.1:9000",
        "http://127.0.0.2:4096",
        "http://127.0.0.1:4096/other",
    ] {
        assert!(
            listener
                .notice(&format!("server listening on {wrong}"))
                .is_err()
        );
    }
    let line = "server listening on http://127.0.0.1:4096\r\n";
    assert!(
        matches!(listener.notice(line), Ok(Notice::Listening(url)) if url.port() == Some(4096))
    );
    let Notice::Password(password) = listener.notice("server password fixture\n").unwrap() else {
        panic!("missing password")
    };
    password.apply(&mut command);
    assert!(!command.get_args().any(|a| a == "fixture"));
    assert_eq!(command.get_envs().next().unwrap().0, "OPENCODE_PASSWORD");
    assert_eq!(password.authorization(), "Basic b3BlbmNvZGU6Zml4dHVyZQ==");
    assert!(Password::new("a\nb".into()).is_err());
}

#[test]
fn incremental_output_preserves_private_extensions_and_poisoning_is_terminal() {
    let bytes = "{\"type\":\"text\",\"future\":\"🍎\"}\r\n\nfalse\nnull".as_bytes();
    let mut records = Records::new(80, bytes.len());
    let mut out = Vec::new();
    for part in bytes.chunks(1) {
        records.push(part, |v| out.push(v)).unwrap();
    }
    records.finish(|v| out.push(v)).unwrap();
    assert_eq!(
        out,
        [
            json!({"type":"text","future":"🍎"}),
            json!(false),
            json!(null)
        ]
    );
    let mut small = Records::new(4, 20);
    small.push(b"null", |_| panic!()).unwrap();
    assert_eq!(small.push(b"\n", |_| panic!()), Err(Error::Limit));
    assert!(small.push(b"0\n", |_| panic!()).is_err());
    let mut total = Records::new(10, 3);
    total.push(b"0\n", |_| {}).unwrap();
    assert_eq!(total.push(b"1\n", |_| panic!()), Err(Error::Limit));
    let mut malformed = Records::new(20, 20);
    malformed.push(b"{", |_| panic!()).unwrap();
    assert_eq!(malformed.finish(|_| panic!()), Err(Error::Output));
}

#[cfg(all(unix, feature = "sessions"))]
#[test]
fn captures_a_one_shot_run_with_host_supplied_stdin() {
    use canonic_agent_kit::sessions::Limits;
    let path = std::env::var_os("PATH").unwrap();
    let node = std::env::split_paths(&path)
        .map(|dir| dir.join("node"))
        .find(|item| item.is_absolute() && item.is_file())
        .expect("Node fixture");
    let temp = tempfile::tempdir().unwrap();
    let fixture = || {
        let mut command = Command::new(&node);
        command
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-run.mjs"))
            .current_dir(temp.path())
            .env_clear()
            .env("HOME", temp.path());
        command
    };
    let command = fixture();
    let run = Run {
        connection: Connection::Standalone,
        format: Format::Json,
        ..Run::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (status, bytes) = runtime
        .block_on(run.arguments().unwrap().capture(
            command,
            b"client input".to_vec(),
            Limits::default(),
        ))
        .unwrap();
    assert!(status.success());
    let mut records = Records::new(512, 1024);
    let mut events = Vec::new();
    records.push(&bytes, |v| events.push(v)).unwrap();
    records.finish(|v| events.push(v)).unwrap();
    assert_eq!(
        events,
        [
            json!({"args":["run","--standalone","--format","json"]}),
            json!({"received":"client input"})
        ]
    );

    let mut command = fixture();
    command.env("FIXTURE_DIAGNOSTIC", "1");
    let reply = runtime
        .block_on(run.arguments().unwrap().capture_with_tail(
            command,
            b"separate input".to_vec(),
            Limits::default(),
            4,
        ))
        .unwrap();
    assert_eq!(reply.status.code(), Some(6));
    assert!(reply.truncated && reply.input_written);
    assert!(
        String::from_utf8(reply.stdout)
            .unwrap()
            .contains("separate input")
    );
    assert_eq!(reply.stderr, b"stic");
}
