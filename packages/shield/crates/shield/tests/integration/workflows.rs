//! Checks supported commands and prevents unimplemented commands from executing.

use assert_cmd::cargo::cargo_bin_cmd;
use assert_fs::TempDir;
use assert_fs::prelude::*;
use predicates::prelude::*;
use serde_json::{Value, json};

#[test]
fn help_identifies_shield() {
    cargo_bin_cmd!("shield")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Usage: shield"));
}

#[test]
fn version_matches_package() {
    cargo_bin_cmd!("shield")
        .arg("--version")
        .assert()
        .success()
        .stdout(format!("shield {}\n", env!("CARGO_PKG_VERSION")));
}

#[test]
fn native_hook_rejects_an_unknown_pinned_event() {
    let project = assert_fs::TempDir::new().unwrap();
    cargo_bin_cmd!("shield")
        .args([
            "__internal",
            "native-hook",
            "--agent",
            "codex",
            "--event",
            "UnknownEvent",
            "--project",
        ])
        .arg(project.path())
        .write_stdin("not JSON")
        .assert()
        .code(2)
        .stdout("");
    project.child(".shield").assert(predicate::path::missing());
}

fn enroll_with_rules(project: &TempDir, rules: &Value) {
    project.child(".shield").create_dir_all().unwrap();
    project
        .child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap();
    let rules_file = json!({
        "schema_version":1,"kind":"custom","capabilities":["structured-rules-v1","argument-rules-v1"],
        "rules":rules
    });
    project
        .child(".shield/rules.yml")
        .write_str(&rules_file.to_string())
        .unwrap();
    assert_eq!(
        super::operator::interactive(project, &["init"], "yes\n")["code"],
        0
    );
}

#[test]
fn relative_native_hook_project_is_anchored_before_vendor_cwd() {
    let launch = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let rules = json!([
        {"id":"inspect","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"any"}}}
    ]);
    enroll_with_rules(&other, &rules);
    let host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","session_id":"acme-relative","tool_use_id":"acme-relative","cwd":other.path(),"tool_input":{"command":"git status"}});
    for (cwd, expected) in [(other.path(), "allow"), (launch.path(), "deny")] {
        let output = cargo_bin_cmd!("shield")
            .current_dir(cwd)
            .env("HOME", other.path())
            .args([
                "--no-debug-log",
                "__internal",
                "native-hook",
                "--project",
                ".",
                "--agent",
                "claude",
                "--event",
                "PreToolUse",
            ])
            .write_stdin(host.to_string())
            .assert()
            .success();
        let value: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], expected,
            "{value}"
        );
    }
}

#[test]
fn antigravity_hook_launch_dir_enforces_policy_from_workspace_hooks() {
    let project = TempDir::new().unwrap();
    let hooks = project.child(".agents");
    let nested_hooks = project.child("nested/.agents");
    hooks.create_dir_all().unwrap();
    nested_hooks.create_dir_all().unwrap();
    let rules = json!([
        {"id":"inspect","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["status"]}}},
        {"id":"reset","decision":"deny","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["reset","--hard"]}}},
        {"id":"publish","decision":"ask","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["push"]}}}
    ]);
    enroll_with_rules(&project, &rules);

    let run_hook = |cwd: &std::path::Path, source: &str| -> Value {
        let host = json!({"hookEventName":"PreToolUse","conversationId":"acme-hooks",
            "workspacePaths":[project.path()],"cwd":project.path(),"stepIdx":1,
            "toolCall":{"id":"acme-tool","name":"run_command",
                "args":{"CommandLine":source,"Cwd":project.path()}}});
        let output = cargo_bin_cmd!("shield")
            .current_dir(cwd)
            .env("HOME", project.path())
            .args([
                "--no-debug-log",
                "__internal",
                "native-hook",
                "--project",
                ".",
                "--agent",
                "agy",
                "--event",
                "PreToolUse",
            ])
            .write_stdin(host.to_string())
            .assert()
            .success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    };
    for (source, decision) in [
        ("git status", "auto_approve"),
        ("git reset --hard", "deny"),
        ("git push", "force_ask"),
    ] {
        let reply = run_hook(hooks.path(), source);
        assert_eq!(reply["decision"], decision, "{source}: {reply}");
    }
    let reply = run_hook(nested_hooks.path(), "git status");
    assert_eq!(reply["decision"], "deny", "{reply}");
    assert!(
        reply["reason"]
            .as_str()
            .unwrap()
            .contains("project enrollment is missing"),
        "{reply}"
    );
    // When both the parent project and `.agents` hold Shield markers, refuse
    // instead of splitting hook and MCP policy ownership.
    hooks.child(".shield").create_dir_all().unwrap();
    hooks
        .child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: []\n")
        .unwrap();
    let ambiguous = run_hook(hooks.path(), "git status");
    assert_eq!(ambiguous["decision"], "deny", "{ambiguous}");
    assert!(
        ambiguous["reason"]
            .as_str()
            .unwrap()
            .contains("belongs to `.agents` or its parent project"),
        "{ambiguous}"
    );
    let post = json!({"hookEventName":"PostToolUse","conversationId":"acme-hooks",
        "workspacePaths":[project.path()],"cwd":project.path(),"stepIdx":1,
        "toolCall":{"id":"acme-tool","name":"run_command",
            "args":{"CommandLine":"git status","Cwd":project.path()}}});
    let post_out = cargo_bin_cmd!("shield")
        .current_dir(hooks.path())
        .env("HOME", project.path())
        .args([
            "--no-debug-log",
            "__internal",
            "native-hook",
            "--project",
            ".",
            "--agent",
            "agy",
            "--event",
            "PostToolUse",
        ])
        .write_stdin(post.to_string())
        .assert()
        .success();
    assert_eq!(
        serde_json::from_slice::<Value>(&post_out.get_output().stdout).unwrap(),
        json!({})
    );
}

#[test]
fn antigravity_hook_launch_dir_respects_explicit_config_root_and_ambiguity() {
    let parent = TempDir::new().unwrap();
    let agents_project = parent.child(".agents");
    agents_project.child("custom").create_dir_all().unwrap();
    agents_project
        .child("custom/shield.yml")
        .write_str("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap();
    agents_project
        .child("custom/rules.yml")
        .write_str(
            &json!({
                "schema_version":1,"kind":"custom","capabilities":["structured-rules-v1","argument-rules-v1"],
                "rules":[{"id":"inspect","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["status"]}}}]
            })
            .to_string(),
        )
        .unwrap();
    let run_custom = |cwd: &std::path::Path| -> Value {
        let host = json!({"hookEventName":"PreToolUse","conversationId":"acme-custom",
            "workspacePaths":[parent.path(), agents_project.path()],
            "cwd":agents_project.path(),"stepIdx":1,
            "toolCall":{"id":"acme-tool","name":"run_command",
                "args":{"CommandLine":"git status","Cwd":agents_project.path()}}});
        let output = cargo_bin_cmd!("shield")
            .current_dir(cwd)
            .env("HOME", parent.path())
            .args([
                "--no-debug-log",
                "--config",
                "custom/shield.yml",
                "__internal",
                "native-hook",
                "--project",
                ".",
                "--agent",
                "agy",
                "--event",
                "PreToolUse",
            ])
            .write_stdin(host.to_string())
            .assert()
            .success();
        serde_json::from_slice(&output.get_output().stdout).unwrap()
    };
    let reply = run_custom(agents_project.path());
    assert_eq!(reply["decision"], "auto_approve", "{reply}");

    // Adding the same explicit config in the parent makes `.agents` vs parent ambiguous.
    parent.child("custom").create_dir_all().unwrap();
    parent
        .child("custom/shield.yml")
        .write_str("schema_version: 1\npacks: []\n")
        .unwrap();
    let ambiguous = run_custom(agents_project.path());
    assert_eq!(ambiguous["decision"], "deny", "{ambiguous}");
    assert!(
        ambiguous["reason"]
            .as_str()
            .unwrap()
            .contains("belongs to `.agents` or its parent project"),
        "{ambiguous}"
    );
}

#[test]
fn historical_hooks_continue_without_an_event_argument_and_fail_closed() {
    let project = assert_fs::TempDir::new().unwrap();
    for agent in ["claude", "codex"] {
        for (input, completion) in [
            (r#"{"hook_event_name":"PostToolUse"}"#, true),
            (r#"{"hook_event_name":"PostToolUseFailure"}"#, true),
            (r#"{"hook_event_name":"PreToolUse"}"#, false),
            ("not JSON", false),
            (r#"{"hook_event_name":"UnknownEvent"}"#, false),
            (
                r#"{"hook_event_name":"PreToolUse","hook_event_name":"PostToolUse"}"#,
                false,
            ),
        ] {
            let output = cargo_bin_cmd!("shield")
                .args(["__internal", "native-hook", "--agent", agent, "--project"])
                .arg(project.path())
                .write_stdin(input)
                .assert()
                .success();
            let value: serde_json::Value =
                serde_json::from_slice(&output.get_output().stdout).unwrap();
            if completion && !(agent == "codex" && input.contains("PostToolUseFailure")) {
                assert_eq!(value, serde_json::json!({}));
            } else {
                assert_eq!(
                    value["hookSpecificOutput"]["permissionDecision"], "deny",
                    "{agent}: {value}"
                );
            }
        }
        let output = cargo_bin_cmd!("shield")
            .args(["__internal", "native-hook", "--agent", agent, "--project"])
            .arg(project.path())
            .write_stdin(format!(
                r#"{{"hook_event_name":"PostToolUse","padding":"{}"}}"#,
                "x".repeat(8 * 1024 * 1024)
            ))
            .assert()
            .success();
        let value: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    }
    project.child(".shield").assert(predicate::path::missing());
}

#[test]
fn historical_hooks_preserve_active_policy_decisions() {
    let project = TempDir::new().unwrap();
    let rules = json!([
        {"id":"inspect","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["status"]}}},
        {"id":"destroy","decision":"deny","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["reset","--hard"]}}},
        {"id":"publish","decision":"ask","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["push"]}}}
    ]);
    enroll_with_rules(&project, &rules);
    for agent in ["claude", "codex"] {
        for (source, decision) in [
            ("git status", "allow"),
            ("git reset --hard", "deny"),
            ("git push", "ask"),
        ] {
            let host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash",
                "tool_use_id":"acme-historical","session_id":"acme-historical","cwd":project.path(),
                "tool_input":{"command":source}});
            for pinned in [false, true] {
                if !pinned {
                    super::mcp::historical_checkpoint(&project);
                }
                // 27343ffa installed the same native command without --event.
                let mut command = cargo_bin_cmd!("shield");
                command
                    .args(["__internal", "native-hook", "--agent", agent, "--project"])
                    .arg(project.path())
                    .env("HOME", project.path());
                if pinned {
                    command.args(["--event", "PreToolUse"]);
                }
                let output = command.write_stdin(host.to_string()).assert().success();
                let response: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
                let expected = match (agent, decision) {
                    ("codex", "allow") => None,
                    ("codex", "ask") => Some("deny"),
                    _ => Some(decision),
                };
                assert_eq!(
                    response["hookSpecificOutput"]["permissionDecision"].as_str(),
                    expected,
                    "{agent}, {source}, pinned={pinned}: {response}"
                );
            }
        }
    }
}

#[test]
fn pinned_permission_event_blocks_malformed_and_oversized_subprocess_input() {
    let project = assert_fs::TempDir::new().unwrap();
    // A supplied authorization event that disagrees with the pinned one is
    // denied in the supplied event's format, so that host honors it.
    let output = cargo_bin_cmd!("shield")
        .args([
            "__internal",
            "native-hook",
            "--agent",
            "codex",
            "--event",
            "PermissionRequest",
            "--project",
        ])
        .arg(project.path())
        .write_stdin(r#"{"hook_event_name":"PreToolUse"}"#)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(value["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    for input in [
        "not JSON".to_owned(),
        format!(
            r#"{{"hook_event_name":"PermissionRequest","padding":"{}"}}"#,
            "x".repeat(8 * 1024 * 1024)
        ),
    ] {
        let output = cargo_bin_cmd!("shield")
            .args([
                "__internal",
                "native-hook",
                "--agent",
                "codex",
                "--event",
                "PermissionRequest",
                "--project",
            ])
            .arg(project.path())
            .write_stdin(input)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(
            value["hookSpecificOutput"]["hookEventName"],
            "PermissionRequest"
        );
        assert_eq!(value["hookSpecificOutput"]["decision"]["behavior"], "deny");
    }
}

#[test]
fn unsupported_run_is_rejected_without_changing_project() {
    let project = assert_fs::TempDir::new().unwrap();
    let marker = project.child("marker.txt");
    marker.write_str("preserve me").unwrap();
    cargo_bin_cmd!("shield")
        .current_dir(project.path())
        .args(["__internal", "run", "--", "touch", "must-not-exist"])
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains("refused execution"));
    marker.assert("preserve me");
    project
        .child("must-not-exist")
        .assert(predicate::path::missing());
    project.child(".shield").assert(predicate::path::missing());
}

#[test]
fn missing_command_requests_a_command() {
    cargo_bin_cmd!("shield")
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains("Usage: shield"));
}

#[cfg(debug_assertions)]
fn isolated_test_init_cmd(home: &std::path::Path) -> assert_cmd::Command {
    let mut cmd = cargo_bin_cmd!("shield");
    for var in [
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "SHIELD_DEBUG_LOG_DIR",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "COPILOT_HOME",
        "GEMINI_CLI_HOME",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", home);
    cmd
}

#[cfg(debug_assertions)]
#[test]
fn dev_build_test_init_enrolls_agentless_and_repeats_cleanly() {
    let scratch = TempDir::new().unwrap();
    let home = scratch.path().join("home");
    let agentless = scratch.path().join("agentless");
    let first = isolated_test_init_cmd(&home)
        .args([
            "--no-debug-log",
            "__internal",
            "test-init",
            "--project",
            agentless.to_str().unwrap(),
        ])
        .assert()
        .success();
    let first_receipt: Value = serde_json::from_slice(&first.get_output().stdout).unwrap();
    assert_eq!(first_receipt["committed"], true, "{first_receipt}");
    assert!(agentless.join(".shield/config.yml").is_file());
    let repeat = isolated_test_init_cmd(&home)
        .args([
            "--no-debug-log",
            "__internal",
            "test-init",
            "--project",
            agentless.to_str().unwrap(),
        ])
        .assert()
        .success();
    let repeat_receipt: Value = serde_json::from_slice(&repeat.get_output().stdout).unwrap();
    assert!(
        repeat_receipt.get("committed").is_none(),
        "{repeat_receipt}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn dev_build_test_init_enrolls_temporary_project_for_mcp_and_hooks() {
    let scratch = TempDir::new().unwrap();
    let home = scratch.path().join("home");
    let project = scratch.path().join("project");
    let output = isolated_test_init_cmd(&home)
        .args([
            "--no-debug-log",
            "__internal",
            "test-init",
            "--project",
            project.to_str().unwrap(),
            "--agent",
            "claude",
        ])
        .assert()
        .success();
    let receipt: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(receipt["committed"], true, "{receipt}");
    assert!(receipt.get("setup_error").is_none(), "{receipt}");
    assert!(project.join(".shield/config.yml").is_file());

    // MCP server completes the initialize handshake and serves status.
    let mcp_requests = format!(
        "{}\n{}\n{}\n",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"qa","version":"1.0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"status","arguments":{}}})
    );
    let mcp_out = isolated_test_init_cmd(&home)
        .args([
            "--no-debug-log",
            "--project",
            project.to_str().unwrap(),
            "mcp",
            "serve",
        ])
        .write_stdin(mcp_requests)
        .assert()
        .success();
    let mcp_stdout = String::from_utf8_lossy(&mcp_out.get_output().stdout);
    let status_reply: Value = mcp_stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|message| message["id"] == 2)
        .expect("status response missing");
    assert!(status_reply.get("error").is_none(), "{status_reply}");
    assert_eq!(status_reply["result"]["isError"], false, "{status_reply}");

    // Registered Claude hook evaluates both an ordinary command and fixed protection.
    let run_hook = |id: &str, command: &str| {
        let payload = json!({
            "hook_event_name": "PreToolUse",
            "tool_use_id": id,
            "session_id": "qa-session",
            "cwd": project,
            "tool_name": "Bash",
            "tool_input": {"command": command}
        });
        let out = isolated_test_init_cmd(&home)
            .args([
                "--no-debug-log",
                "__internal",
                "native-hook",
                "--project",
                project.to_str().unwrap(),
                "--agent",
                "claude",
                "--event",
                "PreToolUse",
            ])
            .write_stdin(payload.to_string())
            .assert()
            .success();
        serde_json::from_slice::<Value>(&out.get_output().stdout).unwrap()
    };
    assert_eq!(run_hook("toolu_qa_1", "echo hello"), json!({}));
    let blocked = run_hook("toolu_qa_2", "rm -rf .shield/state");
    assert_eq!(
        blocked["hookSpecificOutput"]["permissionDecision"], "deny",
        "{blocked}"
    );
}

#[cfg(debug_assertions)]
#[test]
fn dev_build_test_init_refuses_outside_paths() {
    let scratch = TempDir::new().unwrap();
    let home = scratch.path().join("home");
    let outside = if cfg!(windows) {
        std::path::Path::new("C:\\Windows\\shield-test-outside")
    } else {
        std::path::Path::new("/etc/shield-test-outside")
    };
    for (label, target_home, args) in [
        (
            "outside project",
            home.as_path(),
            vec![
                "--no-debug-log",
                "__internal",
                "test-init",
                "--project",
                outside.to_str().unwrap(),
            ],
        ),
        (
            "temp root itself",
            home.as_path(),
            vec![
                "--no-debug-log",
                "__internal",
                "test-init",
                "--project",
                if cfg!(windows) { "C:\\" } else { "/" },
            ],
        ),
    ] {
        let out = isolated_test_init_cmd(target_home)
            .args(args)
            .assert()
            .code(2);
        let json: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert!(
            json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("shield init"),
            "{label}: {json}"
        );
    }

    // Refuses a relative --config that escapes temp without creating the project directory.
    let project_escaped_cfg = scratch.path().join("project-escaped-cfg");
    let refused_cfg = isolated_test_init_cmd(&home)
        .args([
            "--no-debug-log",
            "--config",
            "../../../../../../etc/shield-test.yml",
            "__internal",
            "test-init",
            "--project",
            project_escaped_cfg.to_str().unwrap(),
        ])
        .assert()
        .code(2);
    let refused_cfg_json: Value = serde_json::from_slice(&refused_cfg.get_output().stdout).unwrap();
    assert!(
        refused_cfg_json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("shield init"),
        "{refused_cfg_json}"
    );
    assert!(!project_escaped_cfg.exists());

    // Refuses a HOME outside temp without creating the project directory.
    let project_two = scratch.path().join("project-two");
    let refused_home = isolated_test_init_cmd(outside)
        .args([
            "--no-debug-log",
            "__internal",
            "test-init",
            "--project",
            project_two.to_str().unwrap(),
        ])
        .assert()
        .code(2);
    let refused_home_json: Value =
        serde_json::from_slice(&refused_home.get_output().stdout).unwrap();
    assert!(
        refused_home_json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("shield init"),
        "{refused_home_json}"
    );
    assert!(!project_two.exists());
}

#[cfg(debug_assertions)]
#[test]
fn setup_and_open_never_report_review_locked_under_publication_contention() {
    let scratch = TempDir::new().unwrap();
    let home = scratch.path().join("home");
    let project = scratch.path().join("project");
    isolated_test_init_cmd(&home)
        .args([
            "--no-debug-log",
            "__internal",
            "test-init",
            "--project",
            project.to_str().unwrap(),
            "--agent",
            "claude",
        ])
        .assert()
        .success();

    // Edit config.yml so opportunistic agent-output upkeep sees a changed
    // policy digest and attempts to enter the publication lease on open.
    let config_path = project.join(".shield/config.yml");
    let mut config = std::fs::read_to_string(&config_path).unwrap();
    config.push_str("\n# trigger upkeep check\n");
    std::fs::write(&config_path, &config).unwrap();

    let lock_path = project.join(".shield/state/publication/.objects.lock");
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    lock_file.lock().unwrap();

    // `rule list` calls `review::open`: opportunistic maintenance defers
    // immediately without blocking or printing `review-locked` to stderr.
    isolated_test_init_cmd(&home)
        .args([
            "--no-debug-log",
            "--json",
            "rule",
            "list",
            "--project",
            project.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stderr("");

    // Hold the publication lock across `shield setup --json`: opportunistic
    // open defers silently and explicit setup waits cleanly for release.
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        drop(lock_file);
    });
    let setup = isolated_test_init_cmd(&home)
        .args([
            "--no-debug-log",
            "--json",
            "setup",
            "--project",
            project.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stderr("");
    releaser.join().unwrap();
    let receipt: Value = serde_json::from_slice(&setup.get_output().stdout).unwrap();
    assert_eq!(receipt["setup_status"], "unchanged", "{receipt}");
}
