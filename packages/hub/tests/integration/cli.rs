//! Checks CLI discovery, identity and argument refusals.

use assert_cmd::cargo::cargo_bin_cmd;
use canonic_hub::interface::cli::{Cli, Command, ProcessCommand, shortcut};
use clap::Parser;
use predicates::str::contains;

const HUB_EXE: &str = if cfg!(windows) { "hub.exe" } else { "hub" };

/// A temporary folder short enough for manager endpoint socket paths below it.
pub(crate) fn short_temp() -> assert_fs::TempDir {
    assert_fs::TempDir::new_in(if cfg!(target_os = "macos") {
        "/private/tmp"
    } else {
        "/tmp"
    })
    .unwrap()
}

/// A fixture project folder with a `.hub/` marker and no project state yet,
/// with the folder Hub uses instead of `~/.hub/`.
fn empty_project(temp: &assert_fs::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    assert!(
        temp.path().as_os_str().len() < 40,
        "endpoint paths need a short temporary folder"
    );
    let project = temp.path().join("project");
    std::fs::create_dir_all(project.join(".hub")).unwrap();
    (project, temp.path().join("u"))
}

#[test]
fn caller_context_without_project_state_is_read_only_and_does_not_trust_hints() {
    let temp = short_temp();
    let (project, user) = empty_project(&temp);
    let output = cargo_bin_cmd!("hub")
        .current_dir(&project)
        .env("HUB_TEST_USER_DIR", &user)
        .args(["--json", "status"])
        .env("HUB_WORKSPACE_ID", "unverified-workspace")
        .env("HUB_EXECUTION_ID", "unverified-execution")
        .output()
        .unwrap();
    assert!(output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["data"]["caller"]["evidence"], "hinted");
    assert_eq!(result["data"]["caller"]["hosting"], serde_json::json!([]));
    assert!(!project.join(".hub/local").exists());
    assert!(!user.exists());
}

#[test]
fn trace_reports_phases_without_changing_command_output() {
    let temp = short_temp();
    let (project, user) = empty_project(&temp);
    let state = project.join(".hub/local");
    let run = |trace: Option<&std::ffi::OsStr>| {
        let mut command = cargo_bin_cmd!("hub");
        command
            .current_dir(&project)
            .env("HUB_TEST_USER_DIR", &user)
            .args(["--json", "workspace", "list"])
            .env_remove("HUB_TRACE");
        if let Some(trace) = trace {
            command.env("HUB_TRACE", trace);
        }
        command.output().unwrap()
    };
    let plain = run(None);
    assert!(plain.status.success());
    assert_eq!(String::from_utf8_lossy(&plain.stderr), "");
    // The breakdown goes to standard error; JSON on standard output is unchanged.
    let printed = run(Some("1".as_ref()));
    assert_eq!(printed.stdout, plain.stdout);
    let report = String::from_utf8(printed.stderr).unwrap();
    assert!(report.starts_with("hub trace: "), "{report}");
    assert!(report.contains("state.snapshot"), "{report}");
    // A file receives one JSON line per process, naming only the subcommand.
    let file = temp.path().join("trace.jsonl");
    let written = run(Some(file.as_os_str()));
    assert_eq!(written.stdout, plain.stdout);
    assert_eq!(String::from_utf8_lossy(&written.stderr), "");
    let lines = std::fs::read_to_string(&file).unwrap();
    let line: serde_json::Value = serde_json::from_str(lines.trim()).unwrap();
    assert_eq!(line["command"], serde_json::json!(["workspace", "list"]));
    assert!(
        line["phases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|phase| phase["phase"] == "state.snapshot" && phase["calls"] == 1),
        "{line}"
    );
    assert!(!state.exists());
}

#[cfg(unix)]
#[test]
fn directory_status_without_a_manager_reads_offline_and_creates_no_project_state() {
    let temp = short_temp();
    let (project, user) = empty_project(&temp);
    let here = project.join("work");
    std::fs::create_dir(&here).unwrap();
    for command in [
        &["workspace", "show"][..],
        &["process", "logs", "--service", "web"],
    ] {
        let output = cargo_bin_cmd!("hub")
            .current_dir(&here)
            .env("HUB_TEST_USER_DIR", &user)
            .arg("--json")
            .args(command)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["error"]["code"], "workspace_selection", "{command:?}");
        // A launched manager would create project state and its endpoints.
        assert!(!project.join(".hub/local").exists(), "{command:?}");
        assert!(!user.exists(), "{command:?}");
    }
}

/// A disposable home beside, not inside, the project: setup refuses a project
/// that contains the home folder.
fn separate_home() -> assert_fs::TempDir {
    assert_fs::TempDir::new().unwrap()
}

#[test]
fn mcp_setup_unattended_refusals_exit_two_without_writes() {
    let root = assert_fs::TempDir::new().unwrap();
    let home = separate_home();
    for selected in [false, true] {
        for json in [false, true] {
            let mut command = cargo_bin_cmd!("hub");
            command
                .current_dir(root.path())
                .env("HOME", home.path())
                .args(["mcp", "setup"]);
            if selected {
                command.args(["--agent", "qwen"]);
            }
            if json {
                command.arg("--json");
            }
            let output = command.output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(2),
                "stdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            if json {
                let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(value["ok"], false);
                assert_eq!(value["error"]["code"], "agent_setup_confirmation_required");
            } else {
                assert_eq!(output.stdout, b"");
                let message = if selected { "--yes" } else { "Pass --agent" };
                assert!(String::from_utf8_lossy(&output.stderr).contains(message));
            }
            assert!(!root.path().join(".qwen").exists());
            assert!(!root.path().join(".hub").exists());
        }
    }
}

#[test]
fn mcp_setup_rejects_obsolete_digest_confirmation_before_writes() {
    let root = assert_fs::TempDir::new().unwrap();
    let home = separate_home();
    for remove in [false, true] {
        let mut command = cargo_bin_cmd!("hub");
        command
            .current_dir(root.path())
            .env("HOME", home.path())
            .args(["mcp", "setup", "--agent", "codex", "--confirm", "obsolete"]);
        if remove {
            command.arg("--remove");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("--confirm"));
        assert!(!root.path().join(".codex").exists());
        assert!(!home.path().join(".codex").exists());
    }
}

#[test]
fn mcp_setup_unknown_or_unsupported_agents_exit_two() {
    let root = assert_fs::TempDir::new().unwrap();
    let home = separate_home();
    for agent in ["example-unknown", "windsurf"] {
        let output = cargo_bin_cmd!("hub")
            .current_dir(root.path())
            .env("HOME", home.path())
            .args(["mcp", "setup", "--agent", agent, "--dry-run", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{agent}");
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["error"]["code"], "agent_setup_invalid_selection");
    }
}

#[test]
fn mcp_setup_json_preview_and_unattended_refusal_preserve_files() {
    let root = assert_fs::TempDir::new().unwrap();
    let home = separate_home();
    for dry_run in [true, false] {
        let mut command = cargo_bin_cmd!("hub");
        command
            .current_dir(root.path())
            .env("HOME", home.path())
            .args(["mcp", "setup", "--agent", "qwen", "--json", "--details"]);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert_eq!(
            output.status.success(),
            dry_run,
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["ok"], dry_run);
        if dry_run {
            assert_eq!(value["data"]["scope"], "project");
            assert_eq!(
                value["data"]["registrations"][0]["entry"]["args"],
                serde_json::json!(["mcp", "serve"])
            );
        } else {
            assert_eq!(value["error"]["code"], "agent_setup_confirmation_required");
        }
        assert!(!root.path().join(".qwen").exists());
        assert!(!root.path().join(".hub").exists());
    }
    std::fs::write(root.path().join("hub.yml"), "# project boundary").unwrap();
    let nested = root.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    for (root_arguments, expected) in [
        (vec![], root.path()),
        (vec!["--project", "."], nested.as_path()),
        (vec!["--project=."], nested.as_path()),
    ] {
        let output = cargo_bin_cmd!("hub")
            .current_dir(&nested)
            .env("HOME", home.path())
            .args(root_arguments)
            .args(["mcp", "setup", "--agent", "qwen", "--dry-run", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            value["data"]["root"],
            serde_json::json!(expected.canonicalize().unwrap())
        );
    }
}

#[cfg(unix)]
#[test]
fn mcp_setup_terminal_confirmation_install_repeat_and_remove() {
    let output = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/agent_setup_terminal.py"
        ))
        .arg(assert_cmd::cargo::cargo_bin!("hub"))
        .arg("hub")
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "Could not launch the MCP setup terminal fixture: {error}. \
                 This Unix integration test requires Python 3 on PATH as python3; \
                 see docs/development.md."
            )
        });
    assert!(
        output.status.success(),
        "MCP setup terminal fixture failed ({}).\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn help_lists_available_commands() {
    cargo_bin_cmd!("hub")
        .arg("--help")
        .assert()
        .success()
        .stdout(contains(format!("Usage: {HUB_EXE} [OPTIONS] <COMMAND>")))
        .stdout(contains("init"))
        .stdout(contains("config"))
        .stdout(contains("setup"))
        .stdout(predicates::prelude::PredicateBooleanExt::not(contains(
            "recipe",
        )));
}

#[test]
fn about_and_version_report_the_package_version() {
    let expected = format!("hub {}\n", env!("CARGO_PKG_VERSION"));
    for argument in ["-V", "--version"] {
        cargo_bin_cmd!("hub")
            .arg(argument)
            .assert()
            .success()
            .stdout(expected.clone());
    }
}

#[test]
fn missing_command_shows_usage() {
    cargo_bin_cmd!("hub")
        .assert()
        .code(2)
        .stderr(contains("Usage: hub [OPTIONS] <COMMAND>"));
}

#[test]
fn unknown_command_is_refused() {
    cargo_bin_cmd!("hub")
        .arg("unknown")
        .assert()
        .code(2)
        .stderr(contains("unrecognized subcommand 'unknown'"));
}

#[test]
fn explicit_target_usage_and_legacy_launch_refusals_are_discoverable() {
    cargo_bin_cmd!("hub")
        .args(["process", "run", "--help"])
        .assert()
        .success()
        .stdout(contains("<TARGETS>..."))
        .stdout(contains("--workspace"))
        .stdout(contains("--detach"));
    for command in [
        "session", "start", "run", "exec", "stop", "logs", "url", "gateway", "watch",
    ] {
        cargo_bin_cmd!("hub")
            .arg(command)
            .assert()
            .code(2)
            .stderr(contains("unrecognized subcommand"));
    }
    cargo_bin_cmd!("hub")
        .arg("workspace")
        .assert()
        .code(2)
        .stderr(contains(format!(
            "Usage: {HUB_EXE} workspace [OPTIONS] <COMMAND>"
        )));
    for arguments in [
        vec!["workspace", "create", "feature", "--start"],
        vec!["process", "run"],
        vec!["process", "run", "web", "--start-missing"],
        vec!["process", "watch"],
    ] {
        cargo_bin_cmd!("hub").args(arguments).assert().code(2);
    }
}

#[test]
fn windows_cli_groups_workspace_lifecycle_commands() {
    for arguments in [
        &["create", "feature"][..],
        &["attach", "feature", "checkout"],
        &["list"],
        &["show", "-w", "feature"],
        &["remove", "-w", "feature"],
        &["data-reset", "-w", "feature"],
    ] {
        let grouped = Cli::try_parse_from(
            ["hub", "workspace"]
                .into_iter()
                .chain(arguments.iter().copied()),
        );
        assert!(matches!(
            grouped.unwrap().command,
            Command::Workspace { .. }
        ));
        cargo_bin_cmd!("hub")
            .args(arguments)
            .assert()
            .code(2)
            .stderr(contains("unrecognized subcommand"));
    }
}

#[test]
fn windows_cli_preserves_terminal_workspace_and_child_arguments() {
    for selector in [
        &["--workspace", "acme#feature"][..],
        &["--workspace=acme#feature"],
        &["-w", "acme#feature"],
    ] {
        let arguments = ["hub", "--json"]
            .into_iter()
            .chain(selector.iter().copied())
            .chain(["--", "acme-tool", "a b", "--child-option"]);
        let cli = Cli::try_parse_from(shortcut(arguments.map(Into::into))).unwrap();
        let Command::Shell {
            workspace, command, ..
        } = cli.command
        else {
            panic!("expected terminal shortcut to select a shell");
        };
        assert!(cli.json);
        assert_eq!(workspace.as_deref(), Some("acme#feature"));
        assert_eq!(command, ["acme-tool", "a b", "--child-option"]);
    }
}

#[test]
fn windows_cli_requires_unambiguous_process_selectors() {
    let cli = Cli::try_parse_from([
        "hub",
        "process",
        "run",
        "api",
        "web",
        "-w",
        "acme#feature",
        "--detach",
    ])
    .unwrap();
    let Command::Process {
        command:
            ProcessCommand::Run {
                targets,
                workspace,
                detach,
                ..
            },
    } = cli.command
    else {
        panic!("expected target execution");
    };
    assert_eq!(targets, ["api", "web"]);
    assert_eq!(workspace.as_deref(), Some("acme#feature"));
    assert!(detach);

    for verb in ["pause", "resume", "stats"] {
        assert!(Cli::try_parse_from(["hub", "process", verb, "--execution", "e"]).is_ok());
        assert!(Cli::try_parse_from(["hub", "process", verb]).is_err());
    }
    for selectors in [
        &["--target", "stack", "--service", "api"][..],
        &["--execution", "e", "--service", "api"],
    ] {
        let arguments = ["hub", "process", "exec"]
            .into_iter()
            .chain(selectors.iter().copied())
            .chain(["--", "acme-tool"]);
        assert!(Cli::try_parse_from(arguments).is_err());
    }
}
