//! Public workflows use a real controlling terminal, without a confirmation bypass.
use assert_cmd::cargo::cargo_bin_cmd;
use assert_fs::{TempDir, prelude::*};
#[cfg(any(unix, windows))]
use ring::digest::{SHA256, digest};
use serde_json::Value;
#[cfg(any(unix, windows))]
use serde_json::json;
#[cfg(any(unix, windows))]
use std::fmt::Write;

#[test]
fn history_of_a_missing_project_names_the_folder() {
    let root = TempDir::new().unwrap();
    let missing = root.path().join("removed-worktree");
    let output = cargo_bin_cmd!("shield")
        .args(["--json", "--no-debug-log", "history", "list", "--project"])
        .arg(&missing)
        .env("HOME", root.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"]["code"], "project-not-found", "{result}");
    let message = result["error"]["message"].as_str().unwrap();
    assert!(message.contains(missing.to_str().unwrap()), "{message}");
    assert!(message.contains("does not exist"), "{message}");
    assert!(!missing.exists());
}

#[test]
fn pack_updates_launch_preference_rejects_unknown_modes_without_starting_work() {
    let root = TempDir::new().unwrap();
    for mode in ["off", "cached"] {
        let output = cargo_bin_cmd!("shield")
            .args(["--json", "--no-debug-log", "status", "--project"])
            .arg(root.path())
            .env("HOME", root.path())
            .env("SHIELD_PACK_UPDATE_CHECK", mode)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(serde_json::from_slice::<Value>(&output.stdout).unwrap()["error"].is_object());
        assert_eq!(output.stderr, [] as [u8; 0]);
        assert!(!root.path().join(".shield/pack-updates").exists());
    }
    let output = cargo_bin_cmd!("shield")
        .args(["--no-debug-log", "status", "--project"])
        .arg(root.path())
        .env("HOME", root.path())
        .env("SHIELD_PACK_UPDATE_CHECK", "background")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("must be off or cached")
    );
    let output = cargo_bin_cmd!("shield")
        .args(["--json", "--no-debug-log", "status", "--project"])
        .arg(root.path())
        .env("HOME", root.path())
        .env("SHIELD_PACK_UPDATE_CHECK", "invalid")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stderr, [] as [u8; 0]);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["schema_version"], 1);
    assert_eq!(result["error"]["code"], "invalid-review");
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("must be off or cached")
    );
    assert!(result["error"]["recovery"].is_array());
    assert!(!root.path().join(".shield/pack-updates").exists());
    let output = cargo_bin_cmd!("shield")
        .args(["--json", "--no-debug-log", "--project"])
        .arg(root.path())
        .args(["mcp", "serve"])
        .env("HOME", root.path())
        .env("SHIELD_PACK_UPDATE_CHECK", "invalid")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        output.stdout.is_empty(),
        "MCP stdout is reserved for protocol frames"
    );
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("must be off or cached")
    );
}

/// A fresh checkout whose only configuration is a `--config` file, inside a
/// folder that is itself a Shield project: discovery stops at the checkout that
/// holds the file, from its root or a subfolder, and never uses the ancestor.
#[test]
fn an_explicit_only_checkout_is_its_own_project_without_prior_state() {
    let root = TempDir::new().unwrap();
    root.child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: []\n")
        .unwrap();
    let checkout = root.child("checkout");
    checkout
        .child("policy/acme.yml")
        .write_str("schema_version: 1\npacks: []\n")
        .unwrap();
    checkout.child("src").create_dir_all().unwrap();
    let expected = checkout.path().canonicalize().unwrap();
    for (cwd, config) in [
        (checkout.path().to_path_buf(), "policy/acme.yml"),
        (checkout.path().join("src"), "../policy/acme.yml"),
    ] {
        let output = cargo_bin_cmd!("shield")
            .args(["--json", "--no-debug-log", "--config", config, "status"])
            .current_dir(&cwd)
            .env("HOME", root.path())
            .env("SHIELD_PACK_UPDATE_CHECK", "off")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{config}: {stderr}");
        let status: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            status["project_root"],
            expected.to_str().unwrap(),
            "{config}"
        );
        assert_eq!(status["configuration"]["source"], "explicit", "{status}");
        assert_eq!(status["configuration"]["file"], "policy/acme.yml");
    }
    assert!(!checkout.path().join(".shield/state").exists());
    assert!(!checkout.path().join(".shield/config.yml").exists());
    // The ancestor project was never opened.
    assert!(!root.path().join(".shield/state").exists());
}

#[test]
fn policy_file_conflicts_are_visible_in_status_and_doctor() {
    let root = TempDir::new().unwrap();
    root.child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: []\n")
        .unwrap();
    let lock = root.child(".shield/shield.lock");
    let command = |verb| {
        let mut cmd = cargo_bin_cmd!("shield");
        cmd.args(["--no-debug-log", "--project"])
            .arg(root.path())
            .arg(verb)
            .env("HOME", root.path())
            .env("SHIELD_PACK_UPDATE_CHECK", "off");
        cmd
    };
    let broken = "<<<<<<< HEAD\n{\"packs\":[]}\n||||||| base\n{}\n=======\n{\"packs\":[],\"note\":\"Acme side\"}\n>>>>>>> acme-topic\n";
    lock.write_str(broken).unwrap();
    for verb in ["status", "doctor"] {
        let output = command(verb).output().unwrap();
        assert!(output.status.success(), "{verb}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains("Shield policy is unavailable"),
            "{verb}: {text}"
        );
        assert_eq!(text.matches("Git conflict").count(), 1, "{verb}: {text}");
        assert!(
            text.replace('\\', "/")
                .contains(".shield/shield.lock (line 1)"),
            "{verb}: {text}"
        );
        assert!(!text.contains("Acme side"), "{verb}: {text}");
    }
    let output = command("status").arg("--json").output().unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["policy_files"]["code"], "conflict", "{report}");
    assert_eq!(report["next"]["tool"], "doctor", "{report}");
    assert!(!root.path().join(".shield/state").exists());
    assert_eq!(std::fs::read_to_string(lock.path()).unwrap(), broken);
    lock.write_str(r#"{"packs":[]}"#).unwrap();
    let local = root.child(".shield/config.local.yml");
    local
        .write_str("schema_version: 1\r\n<<<<<<<<< HEAD\r\nhistory: {enabled: true}\r\n=========\r\nhistory: {enabled: false}\r\n>>>>>>>>> acme-topic\r\n")
        .unwrap();
    let output = command("status").arg("--json").output().unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        report["policy_files"]["error"]
            .as_str()
            .is_some_and(|message| message
                .replace('\\', "/")
                .contains(".shield/config.local.yml")),
        "{report}"
    );
    local.write_str("schema_version: 1\n").unwrap();
    let output = command("status").arg("--json").output().unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["policy_files"]["digest"].is_string(), "{report}");
}

#[test]
fn pack_for_another_shield_version_names_both_versions_and_recovery() {
    let root = TempDir::new().unwrap();
    root.child(".shield/config.yml")
        .write_str(
            "schema_version: 1\npacks:\n- id: acme/tools\n  version: 1.0.0\n  path: tools.yml\n",
        )
        .unwrap();
    root.child(".shield/tools.yml")
        .write_str(r#"{"schema_version":2,"kind":"pack","id":"acme/tools","version":"1.0.0","description":"Acme tools","license":"MIT","maintainers":["Acme"],"engines":{"shield":">9999.0.0"},"capabilities":["structured-rules-v1"],"rules":[]}"#)
        .unwrap();
    let command = |args: &[&str]| {
        let mut cmd = cargo_bin_cmd!("shield");
        cmd.args(["--no-debug-log", "--project"])
            .arg(root.path())
            .args(args)
            .env("HOME", root.path())
            .env("NO_COLOR", "1")
            .env("SHIELD_PACK_UPDATE_CHECK", "off");
        cmd.output().unwrap()
    };
    let running = env!("CARGO_PKG_VERSION");
    let problem = format!(
        "pack acme/tools requires Shield >9999.0.0, newer than the running Shield {running}"
    );
    let recovery = "Restart or reconnect the Shield MCP server or the agent session so it runs the installed Shield";
    for verb in ["status", "doctor"] {
        let output = command(&[verb]);
        assert!(output.status.success(), "{verb}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(&problem), "{verb}: {text}");
        assert!(text.contains(recovery), "{verb}: {text}");
        assert!(!text.contains("policy file problem"), "{verb}: {text}");
    }
    let output = command(&["doctor", "--json"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = &report["policy_files"];
    assert_eq!(files["code"], "engine_mismatch", "{report}");
    assert_eq!(files["pack"], "acme/tools", "{report}");
    assert_eq!(files["required"], ">9999.0.0", "{report}");
    assert_eq!(files["running"], running, "{report}");
    assert_eq!(files["error"], problem.as_str(), "{report}");
    assert!(
        report["next_action"]
            .as_str()
            .unwrap()
            .starts_with(recovery),
        "{report}"
    );
    // Restarting or installing Shield is not a Shield tool call.
    assert!(report["next"].is_null(), "{report}");
}

#[test]
fn human_errors_are_actionable_plain_text_and_json_errors_keep_their_contract() {
    let root = TempDir::new().expect("unenrolled project");
    let human = cargo_bin_cmd!("shield")
        .args(["status", "--no-debug-log", "--project"])
        .arg(root.path())
        .env("NO_COLOR", "1")
        .output()
        .expect("human error");
    assert_eq!(human.status.code(), Some(1));
    assert_eq!(human.stdout.as_slice(), b"");
    let stderr = String::from_utf8(human.stderr).expect("human UTF8");
    assert!(stderr.contains("Error: Shield is not initialized here"));
    assert!(stderr.contains("shield setup"));
    assert!(!stderr.contains("invalid review input or state"));
    assert!(!stderr.contains('\u{1b}'));
    let structured = cargo_bin_cmd!("shield")
        .args(["status", "--json", "--no-debug-log", "--project"])
        .arg(root.path())
        .output()
        .expect("JSON error");
    assert_eq!(structured.status.code(), Some(1));
    let result: Value = serde_json::from_slice(&structured.stdout).expect("error envelope");
    assert_eq!(result["error"]["code"], "invalid-review");
    assert_eq!(
        result["error"]["message"],
        "invalid review input or state: no enrolled project; run shield setup"
    );
    assert_eq!(
        result["error"]["details"],
        "No enrolled project was found for the selected directory."
    );
    assert_eq!(
        result["error"]["recovery"][0],
        "Run shield setup in the intended project."
    );
    assert_eq!(
        result["error"]["recovery"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(structured.stderr.as_slice(), b"");
    assert!(stderr.lines().count() <= 4, "{stderr}");
}

#[test]
#[cfg(any(unix, windows))]
fn onboarding_selects_both_agents_together_and_skip_leaves_integrations_absent() {
    let root = TempDir::new().expect("project");
    assert_eq!(
        guided(&root, &["init"], "claude,codex\n\nno\n")["code"],
        130
    );
    assert!(!root.path().join(".shield/state/state.json").exists());
    assert!(!root.path().join(".claude").exists());
    assert!(!root.path().join(".codex").exists());
    let result = guided(&root, &["init"], "claude,codex\n\nyes\n");
    assert_eq!(result["code"], 0, "{result}");
    let saved: Value = serde_json::from_slice(
        &std::fs::read(root.path().join(".shield/state/state.json")).expect("state"),
    )
    .expect("state JSON");
    assert_eq!(
        saved["operator"]["integration"]["agents"]
            .as_object()
            .expect("agents")
            .len(),
        2
    );
    // Fresh setup has no local default mode to publish.
    assert!(!root.path().join(".shield/config.local.yml").exists());
    // A folder whose review state is gone keeps its host entries: setup names
    // the entries it no longer owns and overwrites none of them.
    let paths = [
        ".mcp.json",
        ".claude/settings.local.json",
        ".codex/hooks.json",
        ".codex/config.toml",
    ];
    let before: Vec<_> = paths
        .iter()
        .map(|p| std::fs::read(root.path().join(p)).expect("host file"))
        .collect();
    std::fs::remove_dir_all(root.path().join(".shield/state")).expect("remove fixture state");
    let refused = guided(
        &root,
        &["mcp", "setup", "--agent", "claude", "--agent", "codex"],
        "yes\n",
    );
    assert_eq!(refused["code"], 1, "{refused}");
    assert!(
        refused["stderr"]
            .as_str()
            .is_some_and(|stderr| stderr.contains(".claude/settings.local.json")),
        "{refused}"
    );
    for (index, path) in paths.iter().enumerate() {
        assert_eq!(
            std::fs::read(root.path().join(path)).expect("preserved host file"),
            before[index]
        );
    }
    let skipped = TempDir::new().expect("skipped project");
    assert_eq!(guided(&skipped, &["init"], "\nyes\n")["code"], 0);
    assert!(!skipped.path().join(".claude").exists());
    assert!(!skipped.path().join(".codex").exists());
    assert!(!skipped.path().join(".mcp.json").exists());
}

#[cfg(any(unix, windows))]
pub(super) fn interactive(root: &TempDir, args: &[&str], answers: &str) -> Value {
    let mut selected = args.to_vec();
    if selected.first().is_some_and(|a| *a == "init") && !selected.contains(&"--agent") {
        selected.push("--no-setup");
    }
    guided(root, &selected, answers)
}

#[cfg(unix)]
fn guided(root: &TempDir, args: &[&str], answers: &str) -> Value {
    let binary = assert_cmd::cargo::cargo_bin!("shield");
    guided_binary(root, args, answers, binary)
}

#[cfg(unix)]
fn guided_binary(root: &TempDir, args: &[&str], answers: &str, binary: &std::path::Path) -> Value {
    guided_in_home(
        root,
        args,
        answers,
        binary,
        &super::fixture_home(root.path()),
    )
}

#[cfg(unix)]
fn guided_in_home(
    root: &TempDir,
    args: &[&str],
    answers: &str,
    binary: &std::path::Path,
    home: &std::path::Path,
) -> Value {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/operator_prompts.py"
    );
    let mut args: Vec<_> = args.iter().map(|s| (*s).to_owned()).collect();
    // These fixtures supply their own policy and must not depend on hosted discovery.
    if args.first().is_some_and(|a| a == "init") && !args.iter().any(|a| a == "--no-baseline") {
        args.push("--no-baseline".into());
    }
    args.extend([
        "--project".into(),
        root.path().to_string_lossy().into_owned(),
    ]);
    if args.first().is_some_and(|a| a == "init") {
        args.extend([
            "--cache-dir".into(),
            root.path()
                .join(".shield/cache")
                .to_string_lossy()
                .into_owned(),
        ]);
    }
    let output = std::process::Command::new("python3")
        .arg(script)
        .arg(binary)
        .arg(json!(args).to_string())
        .arg(answers)
        .arg("operator")
        .env("HOME", home)
        .env("LOCALAPPDATA", home)
        .env("TERM", "xterm-256color")
        .env("NO_COLOR", "1")
        .output()
        .expect("PTY harness runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("PTY harness receipt")
}

#[cfg(windows)]
fn guided(root: &TempDir, args: &[&str], answers: &str) -> Value {
    super::windows::prompts::run(root.path(), args, answers)
}

#[cfg(any(unix, windows))]
pub(super) fn query(root: &TempDir, args: &[&str]) -> Value {
    let output = cargo_bin_cmd!("shield")
        .args(args)
        .args(["--json", "--project"])
        .arg(root.path())
        .env("HOME", super::fixture_home(root.path()))
        .env("USERPROFILE", super::fixture_home(root.path()))
        .env("LOCALAPPDATA", super::fixture_home(root.path()))
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice(&output).expect("structured public inspection")
}

#[test]
#[cfg(any(unix, windows))]
fn guided_mcp_setup_cancellation_repair_and_removal_preserve_project_policy() {
    let root = TempDir::new().expect("project");
    root.child(".mcp.json")
        .write_str(r#"{"mcpServers":{"acme":{"command":"acme"}}}"#)
        .expect("other server");
    assert_eq!(
        interactive(&root, &["init", "--agent", "claude"], "\nno\n")["code"],
        130
    );
    assert!(!root.path().join(".shield/state/state.json").exists());
    // Enter on the permissions page keeps the default approvals.
    assert_eq!(guided(&root, &["init"], "claude\n\nyes\n")["code"], 0);
    let before = query(&root, &["status"]);
    assert_eq!(
        before["coverage"]["registered_integrations"][0]["status"],
        "registered"
    );
    assert_eq!(
        before["coverage"]["installed_integrations"][0]["surface"],
        "native-hooks"
    );
    let original = std::fs::read(root.path().join(".mcp.json")).expect("MCP bytes");
    assert_eq!(
        interactive(&root, &["mcp", "setup", "--agent", "claude"], "\nyes\n")["code"],
        0
    );
    assert_eq!(
        std::fs::read(root.path().join(".mcp.json")).expect("MCP bytes"),
        original
    );
    let mut settings: Value = serde_json::from_slice(&original).expect("MCP config");
    settings["mcpServers"]
        .as_object_mut()
        .expect("servers")
        .remove("shield");
    std::fs::write(root.path().join(".mcp.json"), settings.to_string()).expect("manual deletion");
    let persisted = std::fs::read(root.path().join(".shield/state/state.json")).expect("state");
    assert_eq!(query(&root, &["doctor"])["repair_needed"], true);
    assert_eq!(
        persisted,
        std::fs::read(root.path().join(".shield/state/state.json")).expect("state")
    );
    assert_eq!(
        interactive(&root, &["mcp", "setup", "--agent", "claude"], "\nyes\n")["code"],
        0
    );
    assert_eq!(query(&root, &["doctor"])["repair_needed"], false);
    let remove = ["mcp", "setup", "--remove", "--agent", "claude"];
    assert_eq!(interactive(&root, &remove, "no\n")["code"], 130);
    assert_eq!(
        query(&root, &["status"])["coverage"]["registered_integrations"]
            .as_array()
            .expect("registrations")
            .len(),
        1
    );
    // The common guided action can remove registrations too; it skips the
    // permissions page and still needs the separate safe confirmation.
    assert_eq!(
        interactive(&root, &["mcp", "setup"], "2\nclaude\nyes\n")["code"],
        0
    );
    let after = query(&root, &["status"]);
    assert_eq!(after["active"], before["active"]);
    assert_eq!(after["coverage"]["registered_integrations"], json!([]));
    let remaining: Value =
        serde_json::from_slice(&std::fs::read(root.path().join(".mcp.json")).expect("MCP config"))
            .expect("MCP JSON");
    assert_eq!(remaining["mcpServers"], json!({"acme":{"command":"acme"}}));
}

#[test]
#[cfg(any(unix, windows))]
fn invalid_mcp_setup_and_json_requests_never_enroll_or_modify_a_project() {
    let root = TempDir::new().expect("project");
    root.child(".mcp.json")
        .write_str("broken")
        .expect("malformed settings");
    assert_eq!(
        interactive(&root, &["init", "--agent", "claude"], "yes\n")["code"],
        1
    );
    assert!(!root.path().join(".shield/state/state.json").exists());
    cargo_bin_cmd!("shield")
        .args(["init", "--agent", "claude", "--json", "--project"])
        .arg(root.path())
        .assert()
        .failure();
    assert_eq!(
        std::fs::read_to_string(root.path().join(".mcp.json")).expect("preserved file"),
        "broken"
    );
}

#[test]
#[cfg(any(unix, windows))]
fn explicit_setup_omits_default_modes_and_ignores_unreviewed_checkpoint_edits() {
    let root = TempDir::new().expect("project");
    cargo_bin_cmd!("shield")
        .args(["mcp", "setup", "--agent", "codex", "--project"])
        .arg(root.path())
        .assert()
        .code(1)
        .stderr(predicates::boolean::PredicateBooleanExt::or(
            predicates::str::contains("Run shield setup in the intended project"),
            predicates::str::contains("Interactive confirmation is required"),
        ));
    assert!(!root.path().join(".shield/state/state.json").exists());
    assert_eq!(guided(&root, &["init"], "codex\n\nyes\n")["code"], 0);
    super::mcp::settle_startup(&root);
    let before = query(&root, &["status"]);
    assert_eq!(before["policy_contract"], "explicit", "{before}");
    let codex_row = &before["coverage"]["installed_integrations"][0];
    assert_eq!(codex_row["agent"], "codex", "{before}");
    assert!(codex_row.get("default_mode").is_none(), "{codex_row}");
    let state_path = root.path().join(".shield/state/state.json");
    let bytes = std::fs::read(&state_path).unwrap();
    let codex = ["mcp", "setup", "--agent", "codex"];
    assert_eq!(interactive(&root, &codex, "\nno\n")["code"], 130);
    assert_eq!(std::fs::read(&state_path).unwrap(), bytes);
    let cancelled_cache = root.path().join("cancelled-cache");
    assert_eq!(
        interactive(
            &root,
            &[
                "mcp",
                "setup",
                "--agent",
                "codex",
                "--cache-dir",
                cancelled_cache.to_str().unwrap()
            ],
            "\nno\n"
        )["code"],
        130
    );
    assert_eq!(std::fs::read(&state_path).unwrap(), bytes);
    assert!(!cancelled_cache.exists());
    assert_eq!(interactive(&root, &codex, "\nyes\n")["code"], 0);
    let repaired = query(&root, &["status"]);
    assert_eq!(
        repaired["coverage"]["installed_integrations"],
        before["coverage"]["installed_integrations"]
    );
    assert_eq!(
        interactive(&root, &["mcp", "setup", "--agent", "claude"], "\nyes\n")["code"],
        0
    );
    let after_add = query(&root, &["status"]);
    assert_eq!(after_add["active"], before["active"]);
    assert_eq!(interactive(&root, &["init"], "")["code"], 0);
    assert_eq!(
        interactive(&root, &["init", "--agent", "codex"], "")["code"],
        1
    );
    cargo_bin_cmd!("shield")
        .args(["mcp", "setup", "--agent", "codex", "--json", "--project"])
        .arg(root.path())
        .assert()
        .code(1);
    // An edited checkpoint cannot set a mode or replace a reviewed integration.
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    saved["operator"]["integration"]["ask_fallback"] = json!({"codex": "block"});
    std::fs::write(&state_path, serde_json::to_vec(&saved).unwrap()).unwrap();
    let forged = std::fs::read(&state_path).unwrap();
    let after = query(&root, &["status"]);
    assert_eq!(std::fs::read(&state_path).unwrap(), forged);
    assert_eq!(after["active"], before["active"]);
    assert_eq!(
        after["coverage"]["installed_integrations"],
        after_add["coverage"]["installed_integrations"]
    );
    let integrations = after["coverage"]["installed_integrations"]
        .as_array()
        .unwrap();
    assert_eq!(integrations.len(), 2, "{after}");
    assert!(
        integrations
            .iter()
            .all(|row| row.get("default_mode").is_none()),
        "{after}"
    );
}

#[test]
#[cfg(any(unix, windows))]
fn global_sources_work_before_enrollment_and_project_defaults_take_precedence() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    source
        .child("catalog.json")
        .write_str(r#"{"schema_version":1,"packs":[]}"#)
        .expect("empty catalog");
    let path = source.path().to_str().expect("source path");
    let added = interactive(
        &root,
        &["registry", "add", "acme", path, "--scope", "user"],
        "yes\n",
    );
    assert_eq!(added["code"], 0, "{added}");
    assert!(!root.path().join(".shield/state").exists());
    assert_eq!(
        interactive(
            &root,
            &["registry", "default", "acme", "--scope", "user"],
            "yes\n"
        )["code"],
        0
    );
    let user = ["registry", "list", "--scope", "user"];
    assert_eq!(query(&root, &user)["default"], "acme");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    assert_eq!(query(&root, &["registry", "list"])["default"], "acme");
    assert_eq!(
        interactive(&root, &["registry", "default", "main"], "yes\n")["code"],
        0
    );
    assert_eq!(query(&root, &["registry", "list"])["default"], "main");
    assert_eq!(query(&root, &user)["default"], "acme");
}

#[test]
#[cfg(any(unix, windows))]
fn guided_add_asks_setup_questions_in_declaration_order_and_reasks_refused_values() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    // Raw text keeps `profile` before `endpoint`; by name, endpoint would come first.
    let pack = r#"{"schema_version":2,"kind":"pack","id":"acme/cloud","version":"0.1.0","description":"Acme cloud","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":"*"},"capabilities":["structured-rules-v1","argument-rules-v1","settings-v1"],
        "settings":{
          "profile":{"type":"string","description":"Read-only profile","max_length":20,"setup":{"question":"Restrict the profile?","unset":"Any profile","value":"Only this profile","placeholder":"acme-read-only"}},
          "endpoint":{"type":"string","description":"Endpoint","setup":{"unset":"Any endpoint","ask_when":[{"setting":"profile","set":true}]}}},
        "rules":[{"id":"cloud","decision":"allow","conditions":{"domain":"argv","executable":"acme-cloud","arguments":{"kind":"sequence","prefix":[{"setting":"profile"}],"rest":{"kind":"any"}}}}]}"#;
    source.child("pack.json").write_str(pack).expect("artifact");
    let digest = fixture_digest(pack.as_bytes());
    source.child("catalog.json").write_str(&json!({"schema_version":1,"packs":[{"id":"acme/cloud","version":"0.1.0","path":"pack.json","sha256":digest}]}).to_string()).expect("catalog");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let source_path = source.path().to_str().expect("fixture path");
    let registered = interactive(&root, &["registry", "add", "acme", source_path], "yes\n");
    assert_eq!(registered["code"], 0, "{registered}");
    // Installation with --defaults skips optional setup without asking and
    // binds nothing. Configure walks those questions.
    let added = interactive(
        &root,
        &["pack", "add", "acme/cloud@0.1.0", "--defaults"],
        "yes\n",
    );
    assert_eq!(added["code"], 0, "{added}");
    let config = std::fs::read_to_string(root.path().join(".shield/config.yml")).expect("config");
    let config: Value = serde_saphyr::from_str(&config).expect("config YAML");
    let selection = config["packs"]
        .as_array()
        .expect("packs")
        .iter()
        .find(|p| p["id"] == "acme/cloud")
        .expect("selection");
    assert!(selection.get("settings").is_none());
    // Replace the refused profile in the same form, then leave the endpoint
    // unset. Save as suggested and mark the rule. Escape in its step returns
    // to the list with the mark kept, so Enter opens it again.
    let answers = format!(
        "@{}",
        json!([
            {"keys":"2acme-read-only-profile-too-long\r"},
            {"wait":"setting text is empty or too long", "keys":"\r\u{7}acme-read-only\r"},
            {"keys":"1"}, {"keys":"\r"}, {"keys":"\r"},
            {"keys":" \r"}, {"keys":"\u{1b}"}, {"keys":"\r"}, {"keys":"\r"}, "yes"
        ])
    );
    let configured = interactive(&root, &["pack", "configure", "acme/cloud"], &answers);
    assert_eq!(configured["code"], 0, "{configured}");
    let config = std::fs::read_to_string(root.path().join(".shield/config.yml")).expect("config");
    let config: Value = serde_saphyr::from_str(&config).expect("config YAML");
    let selection = config["packs"]
        .as_array()
        .expect("packs")
        .iter()
        .find(|p| p["id"] == "acme/cloud")
        .expect("selection");
    assert_eq!(selection["settings"], json!({"profile": "acme-read-only"}));
    assert_eq!(selection["overrides"], json!({"cloud": "off"}));
    // Back on the first question cancels and changes nothing.
    let before = std::fs::read_to_string(root.path().join(".shield/config.yml")).expect("config");
    let cancelled = interactive(&root, &["pack", "configure", "acme/cloud"], "back\n");
    assert_eq!(cancelled["code"], 130, "{cancelled}");
    assert_eq!(
        std::fs::read_to_string(root.path().join(".shield/config.yml")).expect("config"),
        before
    );
    // Keep the profile, go back from the endpoint to unset it (the endpoint
    // question then no longer applies), go back from the rule list to the
    // profile, type another one, answer the endpoint, use and save the answers,
    // then confirm the still-marked rule and keep its override.
    let answers = format!(
        "@{}",
        json!([
            {"keys":"\r"}, {"keys":"\u{1b}"}, {"keys":"1"},
            {"keys":"\u{1b}"}, {"keys":"2acme-other\r"}, {"keys":"1"},
            {"keys":"\r"}, {"keys":"\r"}, {"keys":"\r"}, {"keys":"\r"}, {"keys":"2\r"}
        ])
    );
    let revised = interactive(&root, &["pack", "configure", "acme/cloud"], &answers);
    assert_eq!(revised["code"], 0, "{revised}");
    let config = std::fs::read_to_string(root.path().join(".shield/config.yml")).expect("config");
    let config: Value = serde_saphyr::from_str(&config).expect("config YAML");
    let selection = config["packs"]
        .as_array()
        .expect("packs")
        .iter()
        .find(|p| p["id"] == "acme/cloud")
        .expect("selection");
    assert_eq!(selection["settings"], json!({"profile": "acme-other"}));
    assert_eq!(selection["overrides"], json!({"cloud": "off"}));
}

#[test]
#[cfg(any(unix, windows))]
fn guided_add_back_revisits_answered_packs_across_a_pack_without_questions() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    let mut entries = Vec::new();
    for name in ["a", "b", "c"] {
        let id = format!("acme/{name}");
        let path = format!("{name}.json");
        let mut pack = json!({"schema_version":2,"kind":"pack","id":id,"version":"0.1.0",
            "description":"Acme setup fixture","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":"*"},
            "capabilities":["structured-rules-v1","argument-rules-v1","settings-v1"],
            "settings":{"selection":{"type":"choice","description":"Select a value",
                "required":name != "b","values":["original","changed"]}},
            "rules":[{"id":"inspect","decision":"allow","conditions":{"domain":"argv","executable":format!("acme-{name}"),"arguments":{"kind":"any"}}}]});
        if name == "a" {
            pack["capabilities"]
                .as_array_mut()
                .unwrap()
                .push(json!("dependencies-v1"));
            pack["dependencies"] = json!([{"pack":"acme/b","requirement":"^0.1"},{"pack":"acme/c","requirement":"^0.1"}]);
        }
        // A grouped setting names its group in the question title.
        if name == "c" {
            pack["settings"]["selection"]["group"] = json!("Acme tools");
        }
        let bytes = pack.to_string();
        source.child(&path).write_str(&bytes).unwrap();
        entries.push(json!({"id":id,"version":"0.1.0","path":path,"sha256":fixture_digest(bytes.as_bytes())}));
    }
    source
        .child("catalog.json")
        .write_str(&json!({"schema_version":1,"packs":entries}).to_string())
        .unwrap();
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let registered = interactive(
        &root,
        &["registry", "add", "acme", source.path().to_str().unwrap()],
        "yes\n",
    );
    assert_eq!(registered["code"], 0, "{registered}");
    // Keep pack defaults: required settings without a value are still asked.
    let answers = format!(
        "@{}",
        json!([
            {"wait":"How would you like to set up this pack?","keys":"\r"},
            {"wait":"acme/a · setting 1 of 1","keys":"1"},
            {"wait":"acme/c · Acme tools · setting 1 of 1","keys":"\u{1b}"},
            {"wait":"acme/a · setting 1 of 1","keys":"2"},
            {"wait":"acme/c · Acme tools · setting 1 of 1","keys":"1"},
            "yes"
        ])
    );
    let added = interactive(&root, &["pack", "add", "acme/a@0.1.0"], &answers);
    assert_eq!(added["code"], 0, "{added}");
    let config = std::fs::read_to_string(root.path().join(".shield/config.yml")).unwrap();
    let config: Value = serde_saphyr::from_str(&config).unwrap();
    let packs = config["packs"].as_array().unwrap();
    let settings = |id: &str| &packs.iter().find(|pack| pack["id"] == id).unwrap()["settings"];
    assert_eq!(settings("acme/a"), &json!({"selection":"changed"}));
    assert!(settings("acme/b").is_null());
    assert_eq!(settings("acme/c"), &json!({"selection":"original"}));
}

#[test]
#[cfg(any(unix, windows))]
fn guided_rule_overrides_mark_a_filtered_rule_with_space() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    // Ten rules give the list a filter row.
    let rules: Vec<Value> = (0..10)
        .map(|n| json!({"id": format!("tool-{n}"), "decision": "allow", "conditions": {"domain": "argv", "executable": format!("acme-x{n}"), "arguments": {"kind": "any"}}}))
        .collect();
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/tools","version":"0.1.0","description":"Acme tools","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":"*"},"capabilities":["structured-rules-v1","argument-rules-v1"],"rules":rules}).to_string();
    source
        .child("pack.json")
        .write_str(&pack)
        .expect("artifact");
    let digest = fixture_digest(pack.as_bytes());
    source.child("catalog.json").write_str(&json!({"schema_version":1,"packs":[{"id":"acme/tools","version":"0.1.0","path":"pack.json","sha256":digest}]}).to_string()).expect("catalog");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let source_path = source.path().to_str().expect("fixture path");
    let registered = interactive(&root, &["registry", "add", "acme", source_path], "yes\n");
    assert_eq!(registered["code"], 0, "{registered}");
    let added = interactive(&root, &["pack", "add", "acme/tools@0.1.0"], "yes\n");
    assert_eq!(added["code"], 0, "{added}");
    // Typing narrows the list to one rule; Space marks it with the filter
    // visible and Enter confirms the marked set, then Off is chosen for it.
    let answers = format!(
        "@{}",
        json!([
            {"keys":"tool-7 \r"}, {"keys":"\r"}, "yes"
        ])
    );
    let configured = interactive(&root, &["pack", "configure", "acme/tools"], &answers);
    assert_eq!(configured["code"], 0, "{configured}");
    let config = std::fs::read_to_string(root.path().join(".shield/config.yml")).expect("config");
    let config: Value = serde_saphyr::from_str(&config).expect("config YAML");
    let selection = config["packs"]
        .as_array()
        .expect("packs")
        .iter()
        .find(|p| p["id"] == "acme/tools")
        .expect("selection");
    assert_eq!(selection["overrides"], json!({"tool-7": "off"}));
}

#[test]
#[cfg(any(unix, windows))]
fn going_back_through_rule_overrides_keeps_an_existing_override() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    let rules: Vec<Value> = (0..2)
        .map(|n| json!({"id": format!("tool-{n}"), "decision": "allow", "conditions": {"domain": "argv", "executable": format!("acme-x{n}"), "arguments": {"kind": "any"}}}))
        .collect();
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/tools","version":"0.1.0","description":"Acme tools","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":"*"},"capabilities":["structured-rules-v1","argument-rules-v1"],"rules":rules}).to_string();
    source
        .child("pack.json")
        .write_str(&pack)
        .expect("artifact");
    let digest = fixture_digest(pack.as_bytes());
    source.child("catalog.json").write_str(&json!({"schema_version":1,"packs":[{"id":"acme/tools","version":"0.1.0","path":"pack.json","sha256":digest}]}).to_string()).expect("catalog");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let source_path = source.path().to_str().expect("fixture path");
    let registered = interactive(&root, &["registry", "add", "acme", source_path], "yes\n");
    assert_eq!(registered["code"], 0, "{registered}");
    let added = interactive(&root, &["pack", "add", "acme/tools@0.1.0"], "yes\n");
    assert_eq!(added["code"], 0, "{added}");
    let denied = interactive(
        &root,
        &[
            "pack",
            "configure",
            "acme/tools",
            "--override",
            "tool-0=deny",
        ],
        "yes\n",
    );
    assert_eq!(denied["code"], 0, "{denied}");
    // Unmark tool-0, mark tool-1 and continue; go back from tool-1's step;
    // mark tool-0 again. Its step must still start on its existing Deny, so
    // Enter keeps it, and tool-1 takes the default Off.
    let answers = format!(
        "@{}",
        json!([
            {"keys":"\x1b[H \x1b[B \r"}, "back",
            {"keys":"\x1b[H \r"}, {"keys":"\r"}, {"keys":"\r"}, "yes"
        ])
    );
    let configured = interactive(&root, &["pack", "configure", "acme/tools"], &answers);
    assert_eq!(configured["code"], 0, "{configured}");
    let config = std::fs::read_to_string(root.path().join(".shield/config.yml")).expect("config");
    let config: Value = serde_saphyr::from_str(&config).expect("config YAML");
    let selection = config["packs"]
        .as_array()
        .expect("packs")
        .iter()
        .find(|p| p["id"] == "acme/tools")
        .expect("selection");
    assert_eq!(
        selection["overrides"],
        json!({"tool-0": "deny", "tool-1": "off"})
    );
}

#[test]
#[cfg(any(unix, windows))]
fn pack_add_saves_required_local_answer_in_local_policy() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/tools","version":"0.1.0",
        "description":"Acme tools","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","argument-rules-v1","settings-v1"],
        "settings":{"tool":{"type":"string","description":"Machine-specific executable","required":true,"layer":"local"}},
        "rules":[{"id":"tool","decision":"allow","conditions":{"domain":"argv","executable":{"setting":"tool"},"arguments":{"kind":"any"}}}]})
    .to_string();
    source.child("pack.json").write_str(&pack).unwrap();
    source.child("catalog.json").write_str(&json!({"schema_version":1,"packs":[{
        "id":"acme/tools","version":"0.1.0","path":"pack.json","sha256":fixture_digest(pack.as_bytes())}]}).to_string()).unwrap();
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let registered = interactive(
        &root,
        &["registry", "add", "acme", source.path().to_str().unwrap()],
        "yes\n",
    );
    assert_eq!(registered["code"], 0, "{registered}");
    // A pack with only a required setting skips the defaults-or-customize
    // page and asks that setting directly.
    let installed = interactive(&root, &["pack", "add", "acme/tools"], "acme-machine\nyes\n");
    assert_eq!(installed["code"], 0, "{installed}");
    let shared = std::fs::read_to_string(root.path().join(".shield/config.yml")).unwrap();
    let local = std::fs::read_to_string(root.path().join(".shield/config.local.yml")).unwrap();
    assert!(!shared.contains("acme-machine"), "{shared}");
    assert!(local.contains("acme-machine"), "{local}");
    let listed = &query(&root, &["pack", "list"])["packs"][0];
    assert_eq!(listed["id"], "acme/tools");
    assert!(listed.get("profile").is_none(), "{listed}");
}

#[test]
#[cfg(any(unix, windows))]
fn customizing_a_pack_offers_compatible_installed_answers_and_names_their_source() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    let mut entries = Vec::new();
    for name in ["first", "second"] {
        let id = format!("acme/{name}");
        let path = format!("{name}.json");
        let pack = json!({"schema_version":2,"kind":"pack","id":id,"version":"0.1.0",
            "description":"Acme reuse fixture","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":"*"},
            "capabilities":["structured-rules-v1","argument-rules-v1","settings-v1"],
            "settings":{"region":{"type":"string","description":"Region","default":"us"}},
            "rules":[{"id":"deploy","decision":"allow","conditions":{"domain":"argv","executable":format!("acme-{name}"),
                "arguments":{"kind":"sequence","prefix":[{"setting":"region"}],"rest":{"kind":"any"}}}}]})
        .to_string();
        source.child(&path).write_str(&pack).unwrap();
        entries.push(
            json!({"id":id,"version":"0.1.0","path":path,"sha256":fixture_digest(pack.as_bytes())}),
        );
    }
    source
        .child("catalog.json")
        .write_str(&json!({"schema_version":1,"packs":entries}).to_string())
        .unwrap();
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let registered = interactive(
        &root,
        &["registry", "add", "acme", source.path().to_str().unwrap()],
        "yes\n",
    );
    assert_eq!(registered["code"], 0, "{registered}");
    let first = interactive(
        &root,
        &[
            "pack",
            "add",
            "acme/first",
            "--defaults",
            "--set",
            "region=eu",
        ],
        "yes\n",
    );
    assert_eq!(first["code"], 0, "{first}");
    // Customize, take acme/first's answer from the offer, and see its source
    // in the review before the separate permission confirmation.
    let answers = format!(
        "@{}",
        json!([
            {"wait":"How would you like to set up this pack?","keys":"\u{1b}[B\r"},
            {"wait":"Use acme/first answers","keys":"\u{1b}[B\r"},
            {"wait":"from acme/first","keys":"\r"},
            "yes"
        ])
    );
    let second = interactive(&root, &["pack", "add", "acme/second"], &answers);
    assert_eq!(second["code"], 0, "{second}");
    let config = std::fs::read_to_string(root.path().join(".shield/config.yml")).unwrap();
    let config: Value = serde_saphyr::from_str(&config).unwrap();
    let packs = config["packs"].as_array().unwrap();
    let settings = |id: &str| &packs.iter().find(|pack| pack["id"] == id).unwrap()["settings"];
    assert_eq!(settings("acme/first"), &json!({"region":"eu"}));
    assert_eq!(settings("acme/second"), &json!({"region":"eu"}));
    // Keeping defaults binds nothing and asks no setting question.
    let third = interactive(&root, &["pack", "remove", "acme/second"], "yes\n");
    assert_eq!(third["code"], 0, "{third}");
    let answers = format!(
        "@{}",
        json!([{"wait":"How would you like to set up this pack?","keys":"\r"}, "yes"])
    );
    let kept = interactive(&root, &["pack", "add", "acme/second"], &answers);
    assert_eq!(kept["code"], 0, "{kept}");
    let config = std::fs::read_to_string(root.path().join(".shield/config.yml")).unwrap();
    let config: Value = serde_saphyr::from_str(&config).unwrap();
    let second = config["packs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pack| pack["id"] == "acme/second")
        .unwrap();
    assert!(second.get("settings").is_none(), "{second}");
}

#[test]
#[cfg(any(unix, windows))]
fn local_registration_install_offline_readd_and_removal_are_atomic() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    let path = super::policy::candidate(&source);
    let bytes = std::fs::read_to_string(path.path()).expect("artifact");
    let digest = fixture_digest(bytes.as_bytes());
    source.child("catalog.json").write_str(&json!({"schema_version":1,"packs":[{"id":"acme/test","version":"0.1.0","path":"pack.json","sha256":digest}]}).to_string()).expect("catalog");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let source_path = source.path().to_str().expect("fixture path");
    let registered = interactive(&root, &["registry", "add", "acme", source_path], "yes\n");
    assert_eq!(registered["code"], 0, "{registered}");
    let installed = interactive(&root, &["pack", "add", "acme/test@0.1.0"], "yes\n");
    assert_eq!(installed["code"], 0, "{installed}");
    let packs = query(&root, &["pack", "list"]);
    assert_eq!(packs["packs"][0]["pinned"], true);
    assert!(packs["packs"][0].get("profile").is_none(), "{packs}");
    let selector = packs["packs"][0]["selector"]
        .as_str()
        .expect("stable selection");
    assert_eq!(
        interactive(&root, &["registry", "remove", "acme"], "yes\n")["code"],
        0
    );
    // Adding the installed selection again works offline and changes nothing.
    let readded = interactive(&root, &["pack", "add", selector], "yes\n");
    assert_eq!(readded["code"], 0, "{readded}");
    assert_eq!(query(&root, &["pack", "list"])["packs"][0]["pinned"], true);
    let before = query(&root, &["status"])["active"].clone();
    assert_eq!(
        interactive(&root, &["pack", "remove", selector], "no\n")["code"],
        130
    );
    assert_eq!(query(&root, &["status"])["active"], before);
    assert_eq!(
        interactive(&root, &["pack", "remove", selector], "yes\n")["code"],
        0
    );
    assert_eq!(
        query(&root, &["pack", "list"])["packs"]
            .as_array()
            .expect("packs")
            .as_slice(),
        &[] as &[Value]
    );
}

#[test]
#[cfg(any(unix, windows))]
fn a_project_holding_a_format_one_pack_follows_its_recovery() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    let path = super::policy::candidate(&source);
    let bytes = std::fs::read_to_string(path.path()).expect("artifact");
    let digest = fixture_digest(bytes.as_bytes());
    source.child("catalog.json").write_str(&json!({"schema_version":1,"packs":[{"id":"acme/test","version":"0.1.0","path":"pack.json","sha256":digest}]}).to_string()).expect("catalog");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let source_path = source.path().to_str().expect("fixture path");
    let registered = interactive(&root, &["registry", "add", "acme", source_path], "yes\n");
    assert_eq!(registered["code"], 0, "{registered}");
    let installed = interactive(&root, &["pack", "add", "acme/test@0.1.0"], "yes\n");
    assert_eq!(installed["code"], 0, "{installed}");
    // An older Shield stored the same pack in format 1.
    let old = bytes.replacen("\"schema_version\":2", "\"schema_version\":1", 1);
    assert_ne!(old, bytes);
    let old_digest = fixture_digest(old.as_bytes());
    let shield = root.path().join(".shield");
    std::fs::write(shield.join(format!("cache/{old_digest}.yml")), &old).expect("old pack");
    for name in ["config.yml", "shield.lock"] {
        let text = std::fs::read_to_string(shield.join(name)).expect("project file");
        assert!(text.contains(&digest), "{name}: {text}");
        std::fs::write(shield.join(name), text.replace(&digest, &old_digest)).expect("old file");
    }
    // Every pack command names the refusal and the recovery, in JSON and text.
    let output = cargo_bin_cmd!("shield")
        .args(["pack", "list", "--json", "--project"])
        .arg(root.path())
        .env("HOME", super::fixture_home(root.path()))
        .env("USERPROFILE", super::fixture_home(root.path()))
        .env("LOCALAPPDATA", super::fixture_home(root.path()))
        .output()
        .expect("pack list runs");
    assert!(!output.status.success());
    let refused: Value = serde_json::from_slice(&output.stdout).expect("JSON error");
    let message = refused["error"]["message"].as_str().expect("message");
    assert!(message.contains("unsupported pack format 1"), "{refused}");
    assert!(
        refused["error"]["recovery"][0]
            .as_str()
            .is_some_and(|step| step.starts_with("Delete the `packs` and `disabled` entries")),
        "{refused}"
    );
    let readd = interactive(&root, &["pack", "add", "acme/test@0.1.0"], "yes\n");
    assert_eq!(readd["code"], 1, "{readd}");
    let text = readd["stderr"].as_str().expect("stderr");
    assert!(
        text.contains("The project's packs need re-adding"),
        "{text}"
    );
    assert!(text.contains("shield pack add"), "{text}");
    // Following the recovery re-adds the pack and makes the policy files valid again.
    std::fs::write(shield.join("config.yml"), "schema_version: 2\npacks: []\n").expect("edit");
    let readded = interactive(&root, &["pack", "add", "acme/test@0.1.0"], "yes\n");
    assert_eq!(readded["code"], 0, "{readded}");
    let packs = query(&root, &["pack", "list"]);
    assert_eq!(packs["packs"][0]["id"], "acme/test", "{packs}");
    assert_eq!(packs["packs"][0]["digest"], digest, "{packs}");
}

#[test]
fn old_public_commands_and_unattended_mutations_are_refused() {
    let root = TempDir::new().expect("fixture");
    for command in [
        "review",
        "proposals",
        "runtime",
        "read-approvals",
        "run-approvals",
        "packs",
        "registries",
        "rules",
        "approvals",
        "approve",
        "deny",
        "add",
        "remove",
        "search",
        "info",
    ] {
        cargo_bin_cmd!("shield").arg(command).assert().code(2);
    }
    for args in [
        vec!["update", "acme/tools"],
        vec!["mcp", "setup", "all"],
        vec!["mcp", "setup", "--agent", "all"],
        vec!["init", "--integration", "skip"],
        vec!["registry", "list", "--global"],
    ] {
        cargo_bin_cmd!("shield").args(&args).assert().code(2);
    }
    // Retained MCP launch syntax can wait for an approved first-run setup.
    cargo_bin_cmd!("shield")
        .current_dir(root.path())
        .args(["__internal", "mcp"])
        .assert()
        .success()
        .stdout("");
    cargo_bin_cmd!("shield")
        .args(["setup", "--json", "--project"])
        .arg(root.path())
        .assert()
        .code(1);
    cargo_bin_cmd!("shield")
        .args(["init", "--json", "--project"])
        .arg(root.path())
        .assert()
        .code(1);
    assert!(!root.path().join(".shield").exists());
    root.child("config.json")
        .write_str(r#"{"schema_version":1,"packs":[]}"#)
        .expect("candidate");
    let config = root.path().join("config.json");
    for args in [
        vec![
            "review",
            "init",
            "--project-config",
            config.to_str().expect("path"),
        ],
        vec![
            "runtime",
            "activate",
            "--revision",
            "untrusted",
            "--candidate-digest",
            "untrusted",
        ],
        vec!["read-approvals", "approve", "untrusted"],
        vec!["run-approvals", "approve", "untrusted"],
        vec!["history", "purge"],
    ] {
        cargo_bin_cmd!("shield")
            .arg("__internal")
            .args(args)
            .arg("--project")
            .arg(root.path())
            .assert()
            .code(2);
    }
    assert!(!root.path().join(".shield").exists());
}

/// Run an interactive command, confirm its review and require success.
#[cfg(any(unix, windows))]
fn confirmed(root: &TempDir, args: &[&str]) {
    let result = interactive(root, args, "yes\n");
    assert_eq!(result["code"], 0, "{result}");
}

#[test]
#[cfg(any(unix, windows))]
fn fresh_initialization_creates_projection_directory_only_after_confirmation() {
    let root = TempDir::new().unwrap();
    let args = ["init", "--no-setup", "--no-baseline", "--no-debug-log"];
    let cancelled = guided(&root, &args, "no\n");
    assert_eq!(cancelled["code"], 130, "{cancelled}");
    assert!(!root.path().join(".shield").exists());
    let initialized = guided(&root, &args, "yes\n");
    assert_eq!(initialized["code"], 0, "{initialized}");
    assert!(root.path().join(".shield/state/state.json").is_file());
    assert!(root.path().join(".shield/config.yml").is_file());
    assert_eq!(query(&root, &["doctor"])["repair_needed"], false);
}

#[test]
#[cfg(unix)]
fn fresh_initialization_refuses_linked_or_file_projection_directory() {
    for linked in [false, true] {
        let root = TempDir::new().unwrap();
        let target = TempDir::new().unwrap();
        let path = root.path().join(".shield");
        if linked {
            std::os::unix::fs::symlink(target.path(), &path).unwrap();
        } else {
            std::fs::write(&path, "preserved file").unwrap();
        }
        let result = guided(
            &root,
            &["init", "--no-setup", "--no-baseline", "--no-debug-log"],
            "yes\n",
        );
        assert_ne!(result["code"], 0, "{result}");
        assert_eq!(std::fs::read_dir(target.path()).unwrap().count(), 0);
        if linked {
            assert!(
                std::fs::symlink_metadata(path)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        } else {
            assert_eq!(std::fs::read_to_string(path).unwrap(), "preserved file");
        }
    }
}

#[test]
#[cfg(any(unix, windows))]
fn fresh_initialization_refuses_existing_authoring_files_before_confirmation() {
    for name in [
        "config.local.yml",
        "rules.local.yml",
        "shield.local.lock",
        "rules.yml",
    ] {
        let root = TempDir::new().unwrap();
        let path = root.child(format!(".shield/{name}"));
        path.write_str("# preserved authoring file\n").unwrap();
        for _ in 0..2 {
            let result = guided(
                &root,
                &["init", "--no-setup", "--no-baseline", "--no-debug-log"],
                "yes\n",
            );
            assert_ne!(result["code"], 0, "{result}");
            let output = result.to_string().to_lowercase();
            assert!(
                output.contains("existing shield authoring files need inspection"),
                "{result}"
            );
            assert!(!output.contains("initialize project"), "{result}");
            assert_eq!(
                std::fs::read_to_string(path.path()).unwrap(),
                "# preserved authoring file\n"
            );
            assert!(!root.path().join(".shield/state/state.json").exists());
        }
    }
}

#[test]
#[cfg(unix)]
#[ignore = "requires SHIELD_PREVIOUS_BINARY pointing to a pre-continuity Shield executable"]
fn previous_binary_unreceipted_checkpoint_upgrades_in_place() {
    let previous = std::env::var_os("SHIELD_PREVIOUS_BINARY").expect("set SHIELD_PREVIOUS_BINARY");
    let previous = std::path::Path::new(&previous);
    let root = TempDir::new().unwrap();
    let initialized = guided_binary(
        &root,
        &["init", "--no-setup", "--no-baseline", "--no-debug-log"],
        "yes\n",
        previous,
    );
    assert_eq!(initialized["code"], 0, "{initialized}");
    let path = root.path().join(".shield/review/state.json");
    let bytes = std::fs::read(&path).unwrap();
    let checkpoint: Value = serde_json::from_slice(&bytes).unwrap();
    // Status reads the older record without converting it.
    let diagnostic = query(&root, &["status"]);
    assert_eq!(diagnostic["project_id"], checkpoint["project_id"]);
    assert_eq!(
        diagnostic["checkpoint_upgrade_pending"], true,
        "{diagnostic}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    // The first command that opens the runtime converts once and continues.
    let listed = query(&root, &["rule", "list"]);
    assert!(listed.get("error").is_none_or(Value::is_null), "{listed}");
    // The earlier `.shield/review` folder moves to `.shield/state` on that open.
    assert!(!path.exists());
    let path = root.path().join(".shield/state/state.json");
    let upgraded: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["project_id"], checkpoint["project_id"]);
    // The converted checkpoint holds no copy of the policy or its activation.
    for field in ["active", "candidates", "policy_revision"] {
        assert!(upgraded.get(field).is_none(), "{field} kept: {upgraded}");
    }
    let converted = std::fs::read(&path).unwrap();
    assert_eq!(
        query(&root, &["status"])["project_id"],
        checkpoint["project_id"]
    );
    assert_eq!(std::fs::read(&path).unwrap(), converted);
}

#[test]
#[cfg(any(unix, windows))]
fn registry_short_refs_preserve_pins_and_unchanged_activation() {
    let root = TempDir::new().expect("project");
    let source = TempDir::new().expect("registry");
    let pack = super::policy::candidate(&source);
    let bytes = std::fs::read(pack.path()).expect("pack");
    let digest = fixture_digest(&bytes);
    source.child("catalog.json").write_str(&json!({"schema_version":1,"packs":[{"id":"acme/test","version":"0.1.0","path":"pack.json","sha256":digest}]}).to_string()).expect("catalog");
    for args in [
        vec!["init", "--no-baseline"],
        vec![
            "registry",
            "add",
            "company",
            source.path().to_str().expect("path"),
        ],
        vec!["pack", "add", "company/test@0.1.0"],
    ] {
        confirmed(&root, &args);
    }
    let before = query(&root, &["status"])["active"].clone();
    confirmed(&root, &["pack", "add", "company/test"]);
    let packs = query(&root, &["pack", "list"]);
    assert_eq!(packs["packs"][0]["pinned"], true);
    assert_eq!(packs["packs"][0]["version"], "0.1.0");
    assert_eq!(query(&root, &["status"])["active"], before);
    let other = TempDir::new().expect("other source");
    other.child("pack.json").write_binary(&bytes).expect("pack");
    other
        .child("catalog.json")
        .write_str(&std::fs::read_to_string(source.child("catalog.json").path()).expect("catalog"))
        .expect("catalog");
    for args in [
        vec![
            "registry",
            "add",
            "other",
            other.path().to_str().expect("source"),
        ],
        vec!["registry", "default", "company"],
        vec!["pack", "add", "other/test@0.1.0"],
    ] {
        confirmed(&root, &args);
    }
    let before = query(&root, &["status"])["active"].clone();
    // A bare add names the default source, so only company's row is a match;
    // it is already installed, so nothing changes.
    confirmed(&root, &["pack", "add", "test"]);
    assert_eq!(query(&root, &["status"])["active"], before);
    // An installed reference spans every source and reports both instances.
    let result = interactive(&root, &["pack", "update", "test"], "yes\n");
    assert_eq!(result["code"], 1, "{result}");
    let stderr = result["stderr"].as_str().expect("stderr");
    for alternative in ["company/acme/test", "other/acme/test"] {
        assert!(stderr.contains(alternative), "{result}");
    }
    assert_eq!(query(&root, &["status"])["active"], before);
    let output = cargo_bin_cmd!("shield")
        .args(["pack", "show", "test", "--json", "--project"])
        .arg(root.path())
        .env("HOME", root.path())
        .output()
        .expect("pack show");
    let refused: Value = serde_json::from_slice(&output.stdout).expect("json error");
    assert_eq!(
        refused["error"]["alternatives"],
        json!(["company/acme/test", "other/acme/test"]),
        "{refused}"
    );
    assert_eq!(refused["error"]["alternatives_total"], 2, "{refused}");
}

#[test]
#[cfg(any(unix, windows))]
fn init_from_project_files_writes_a_portable_lock() {
    let locks: Vec<String> = (0..2)
        .map(|_| {
            let root = TempDir::new().expect("project");
            let pack = super::policy::candidate(&root);
            root.child(".shield/packs/test.json")
                .write_binary(&std::fs::read(pack.path()).expect("pack"))
                .expect("project pack");
            root.child(".shield/config.yml")
                .write_str(r#"{"schema_version":1,"packs":[{"id":"acme/test","version":"0.1.0","path":"packs/test.json"}]}"#)
                .expect("config");
            let result = interactive(&root, &["init", "--no-baseline"], "yes\n");
            assert_eq!(result["code"], 0, "{result}");
            let lock = std::fs::read_to_string(root.path().join(".shield/shield.lock"))
                .expect("lock");
            let canonical = root.path().canonicalize().expect("canonical root");
            for path in [root.path(), canonical.as_path()] {
                let path = path.to_str().expect("path");
                assert!(!lock.contains(path), "{lock}");
            }
            assert!(lock.contains("acme/test"), "{lock}");
            lock
        })
        .collect();
    assert_eq!(locks[0], locks[1]);
}

#[test]
#[cfg(any(unix, windows))]
fn rule_edit_preserves_conditions_and_only_changes_explicit_values() {
    let root = TempDir::new().expect("project");
    let conditions = json!({"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["read"]},"cwd":{"exact":{"root":"absolute","path":root.path()}}});
    root.child(".shield/config.yml")
        .write_str(r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#)
        .expect("config");
    root.child(".shield/rules.yml").write_str(&json!({"schema_version":1,"rules":[{"id":"read","decision":"allow","reason":"Old reason","conditions":conditions}],"kind":"custom","capabilities":["structured-rules-v1","argument-rules-v1","location-v1"]}).to_string()).expect("rules");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let result = interactive(
        &root,
        &["rule", "edit", "read"],
        "\n\n\n\nNew reason\nyes\n",
    );
    assert_eq!(result["code"], 0, "{result}");
    let rules = query(&root, &["rule", "list"]);
    assert_eq!(rules["rules"][0]["conditions"], conditions);
    assert_eq!(rules["rules"][0]["reason"], "New reason");
}

#[test]
#[cfg(any(unix, windows))]
fn rule_add_and_edit_accept_absolute_node_arguments_in_both_layers() {
    for (flags, rules_file) in [
        (&[][..], ".shield/rules.yml"),
        (&["--local"][..], ".shield/rules.local.yml"),
    ] {
        let root = TempDir::new().expect("project");
        let checkout = root.path().canonicalize().expect("project path");
        let arguments = json!([checkout.join("scripts/start.mjs")]);
        let edited = json!([checkout.join("scripts/release.mjs")]);
        assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
        let add = ["rule", "add"]
            .into_iter()
            .chain(flags.iter().copied())
            .collect::<Vec<_>>();
        let result = interactive(
            &root,
            &add,
            &format!("acme-script\nargv\nnode\n{arguments}\nallow\nRun Acme script\n\nyes\n"),
        );
        assert_eq!(result["code"], 0, "{result}");
        let persisted_arguments = || {
            let source = std::fs::read_to_string(root.path().join(rules_file)).unwrap();
            let rules: Value = serde_saphyr::from_str(&source).unwrap();
            rules["rules"][0]["conditions"]["arguments"]["values"].clone()
        };
        assert_eq!(persisted_arguments(), arguments);

        let edit = ["rule", "edit", "acme-script"]
            .into_iter()
            .chain(flags.iter().copied())
            .collect::<Vec<_>>();
        let result = interactive(&root, &edit, &format!("\n\n{edited}\n\n\nyes\n"));
        assert_eq!(result["code"], 0, "{result}");
        assert_eq!(persisted_arguments(), edited);
    }
}

#[test]
#[cfg(any(unix, windows))]
fn rule_add_defaults_to_a_recurring_command_with_reviewed_variants() {
    let root = TempDir::new().expect("project");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let result = interactive(
        &root,
        &["rule", "add"],
        concat!(
            "verify\n\nacme-check\n[\"verify\"]\n[\"--verbose\"]\n",
            "[{\"name\":\"--format\",\"match\":{\"one_of\":[\"text\",\"json\"]}}]\n\n",
            "within\nallow\nRead the project with the reviewed reporting options\n\nyes\n"
        ),
    );
    assert_eq!(result["code"], 0, "{result}");
    let rules = query(&root, &["rule", "list"]);
    let conditions = &rules["rules"][0]["conditions"];
    assert_eq!(conditions["cwd"], json!({"within":{"root":"project"}}));
    assert_eq!(
        conditions["arguments"],
        json!({"kind":"options","prefix":["verify"],
        "flags":["--verbose"],"values":[{"name":"--format","match":{"one_of":["text","json"]}}],
        "operands":false})
    );
}
#[test]
#[cfg(any(unix, windows))]
fn confirmed_rules_publish_immediately_and_cancellation_preserves_authority() {
    let root = TempDir::new().expect("fixture");
    let cancelled = interactive(&root, &["init"], "no\n");
    assert_eq!(cancelled["code"], 130);
    assert!(!root.path().join(".shield").exists());
    let initialized = interactive(&root, &["init"], "yes\n");
    assert_eq!(initialized["code"], 0, "{initialized}");
    let before = query(&root, &["status"]);
    assert!(before["policy_files"]["digest"].is_string(), "{before}");
    assert_eq!(before["history"]["limit"], 5000);
    let cancelled = interactive(
        &root,
        &["rule", "add"],
        "status\nargv\ngit\n[\"status\"]\nallow\nRead repository state\n\nno\n",
    );
    assert_eq!(cancelled["code"], 130);
    assert_eq!(
        query(&root, &["status"])["policy_files"],
        before["policy_files"]
    );
    let changed = interactive(
        &root,
        &["rule", "add"],
        "status\nargv\ngit\n[\"status\"]\nallow\nRead repository state\n\nyes\n",
    );
    assert_eq!(changed["code"], 0, "{changed}");
    // The rule is in the files, which decide the next request.
    let after = query(&root, &["status"]);
    assert_ne!(after["policy_files"], before["policy_files"]);
    assert!(
        std::fs::read_to_string(root.path().join(".shield/rules.yml"))
            .expect("rules")
            .contains("status")
    );
    assert_eq!(after["pending_change"], false);
    assert_eq!(after["repair_needed"], false);
    assert_eq!(
        query(&root, &["history", "list"])["entries"]
            .as_array()
            .expect("history")
            .as_slice(),
        &[] as &[Value]
    );
    root.child(".shield/rules.yml")
        .write_str("manual edit")
        .expect("manual projection edit");
    assert_eq!(
        query(&root, &["status"])["project_file_inspection"],
        "unchecked"
    );
    assert_eq!(
        interactive(&root, &["rule", "remove", "status"], "yes\n")["code"],
        1
    );
}

#[test]
#[cfg(unix)]
#[ignore = "profiles policy edits through a controlling terminal"]
fn trace_terminal_pack_and_rule_changes_with_fresh_and_aged_state() {
    let source = local_dependency_source();
    let registry = source.path().to_str().unwrap();
    for (age, retained_edits) in [("fresh", 0), ("aged", 4)] {
        let root = TempDir::new().unwrap();
        confirmed(&root, &["init"]);
        confirmed(&root, &["registry", "add", "fixture", registry]);
        for index in 0..retained_edits {
            let id = format!("seed-{index}");
            let result = interactive(
                &root,
                &["rule", "add"],
                &format!("{id}\nargv\nacme\n[\"inspect\"]\nallow\nInspect Acme\n\nyes\n"),
            );
            assert_eq!(result["code"], 0, "{result}");
            confirmed(&root, &["rule", "remove", &id]);
        }
        trace_terminal_edit(&root, age, &["pack", "add", "fixture/parent"], "yes\n");
        trace_terminal_edit(
            &root,
            age,
            &["rule", "add"],
            "acme-inspect\nargv\nacme\n[\"inspect\"]\nallow\nInspect Acme\n\nyes\n",
        );
        assert_eq!(
            query(&root, &["pack", "list"])["packs"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let rules = std::fs::read_to_string(root.path().join(".shield/rules.yml")).unwrap();
        assert!(rules.contains("acme-inspect"), "{rules}");
    }
}

#[cfg(unix)]
fn trace_terminal_edit(root: &TempDir, age: &str, command: &[&str], answers: &str) {
    let logs = TempDir::new().unwrap();
    let mut args = command.to_vec();
    args.extend(["--debug-log-dir", logs.path().to_str().unwrap()]);
    let result = interactive(root, &args, answers);
    assert_eq!(result["code"], 0, "{result}");
    let log = std::fs::read_dir(logs.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .expect("diagnostic log");
    let records = std::fs::read_to_string(log).unwrap();
    let mut completed = false;
    for record in records
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
    {
        let fields = &record["fields"];
        match record["event"].as_str() {
            Some("request_end") => {
                completed = true;
                assert_eq!(fields["outcome"], "success", "{fields}");
                eprintln!("terminal_edit {age} {} {fields}", command[0]);
            }
            Some("request_span")
                if matches!(
                    fields["stage"].as_str(),
                    Some(
                        "policy.files"
                            | "policy.capture_sources"
                            | "policy.write"
                            | "projection.generate"
                            | "state.write"
                    )
                ) =>
            {
                eprintln!("terminal_span {age} {} {fields}", command[0]);
            }
            _ => {}
        }
    }
    assert!(
        completed,
        "{age} {} must record its completed trace",
        command[0]
    );
}

#[cfg(any(unix, windows))]
pub(super) fn local_dependency_source() -> TempDir {
    let source = TempDir::new().expect("registry");
    let child_file = super::policy::candidate(&source);
    let child: Value =
        serde_json::from_slice(&std::fs::read(child_file.path()).expect("child")).expect("pack");
    let mut parent = child.clone();
    parent["schema_version"] = json!(2);
    parent["id"] = json!("acme/parent");
    parent["capabilities"] = json!(["structured-rules-v1", "dependencies-v1"]);
    parent["rules"] = json!([]);
    parent["dependencies"] = json!([{"pack":"acme/test","requirement":"^0.1"}]);
    let mut incompatible = parent.clone();
    incompatible["version"] = json!("0.2.0");
    incompatible["dependencies"][0]["requirement"] = json!("^2");
    let mut entries = Vec::new();
    for (path, pack) in [
        ("child.yml", child),
        ("parent.yml", parent),
        ("newer.yml", incompatible),
    ] {
        let bytes = pack.to_string();
        source.child(path).write_str(&bytes).expect("artifact");
        let digest = fixture_digest(bytes.as_bytes());
        entries
            .push(json!({"id":pack["id"],"version":pack["version"],"path":path,"sha256":digest.to_ascii_uppercase()}));
    }
    source
        .child("catalog.json")
        .write_str(&json!({"schema_version":1,"packs":entries}).to_string())
        .expect("catalog");
    source
}

#[cfg(any(unix, windows))]
pub(super) fn fixture_digest(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").expect("hex fixture digest");
            out
        })
}

#[cfg(any(unix, windows))]
fn cross_source_sources() -> (TempDir, TempDir, String) {
    let a = local_dependency_source();
    let b = local_dependency_source();
    let identity = fixture_digest(
        b.path()
            .canonicalize()
            .expect("canonical foreign fixture directory")
            .to_str()
            .expect("UTF-8 fixture directory")
            .as_bytes(),
    );
    let parent_path = a.path().join("parent.yml");
    let mut parent: Value =
        serde_json::from_slice(&std::fs::read(&parent_path).expect("parent artifact"))
            .expect("parent document");
    parent["dependencies"][0]["registry"] = json!(identity);
    let bytes = parent.to_string();
    std::fs::write(parent_path, &bytes).expect("foreign parent artifact");
    let catalog_path = a.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).expect("source catalog"))
            .expect("catalog document");
    catalog["packs"][1]["sha256"] = json!(fixture_digest(bytes.as_bytes()));
    std::fs::write(catalog_path, catalog.to_string()).expect("foreign source catalog");
    (a, b, identity)
}

#[test]
#[cfg(any(unix, windows))]
fn cross_source_cli_reviews_foreign_updates_and_prunes_offline() {
    let root = TempDir::new().unwrap();
    let (a, b, identity) = cross_source_sources();
    for args in [
        vec!["init", "--no-baseline"],
        vec!["registry", "add", "a", a.path().to_str().unwrap()],
    ] {
        assert_eq!(interactive(&root, &args, "yes\n")["code"], 0);
    }
    let before = query(&root, &["status"])["active"].clone();
    let add = ["pack", "add", "a/acme/parent"];
    let unregistered = interactive(&root, &add, "yes\n");
    assert_eq!(unregistered["code"], 1, "{unregistered}");
    assert_eq!(query(&root, &["status"])["active"], before);
    assert_eq!(
        interactive(
            &root,
            &["registry", "add", "b", b.path().to_str().unwrap()],
            "yes\n"
        )["code"],
        0
    );
    let installed = interactive(&root, &add, "yes\n");
    assert_eq!(installed["code"], 0, "{installed}");
    let rows = query(&root, &["pack", "list"])["packs"].clone();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    let child = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "acme/test")
        .unwrap();
    assert_eq!(child["source_identity"], identity);
    let mut pack: Value =
        serde_json::from_slice(&std::fs::read(b.path().join("child.yml")).unwrap()).unwrap();
    pack["version"] = json!("0.1.1");
    let bytes = pack.to_string();
    std::fs::write(b.path().join("updated.json"), &bytes).unwrap();
    let catalog_path = b.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    catalog["packs"].as_array_mut().unwrap().push(json!({"id":pack["id"],"version":"0.1.1","path":"updated.json","sha256":fixture_digest(bytes.as_bytes())}));
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
    let before = query(&root, &["status"])["active"].clone();
    assert_eq!(
        interactive(&root, &["pack", "update", "acme/parent"], "no\n")["code"],
        130
    );
    assert_eq!(query(&root, &["status"])["active"], before);
    assert_eq!(
        interactive(&root, &["pack", "update", "acme/parent"], "yes\n")["code"],
        0
    );
    let updated = query(&root, &["pack", "list"])["packs"].clone();
    let after = updated
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["selector"] == child["selector"])
        .unwrap();
    assert_eq!(after["version"], "0.1.1");
    assert_eq!(after["source_identity"], identity);
    drop(a);
    drop(b);
    assert_eq!(
        interactive(
            &root,
            &["pack", "remove", child["selector"].as_str().unwrap()],
            "yes\n"
        )["code"],
        1
    );
    assert_eq!(
        interactive(&root, &["pack", "remove", "acme/parent"], "yes\n")["code"],
        0
    );
    assert_eq!(query(&root, &["pack", "list"])["packs"], json!([]));
}

#[test]
#[cfg(any(unix, windows))]
fn dependency_update_cli_reviews_all_changes_and_preserves_cancelled_activation() {
    let root = TempDir::new().unwrap();
    let source = local_dependency_source();
    for args in [
        vec!["init", "--no-baseline"],
        vec!["registry", "add", "acme", source.path().to_str().unwrap()],
        vec!["pack", "add", "acme/acme/parent"],
    ] {
        assert_eq!(interactive(&root, &args, "yes\n")["code"], 0);
    }
    let catalog_path = source.path().join("catalog.json");
    let mut catalog: Value =
        serde_json::from_slice(&std::fs::read(&catalog_path).unwrap()).unwrap();
    for template in ["child.yml", "parent.yml"] {
        let mut pack: Value =
            serde_json::from_slice(&std::fs::read(source.path().join(template)).unwrap()).unwrap();
        pack["version"] = json!("0.1.1");
        let path = format!("updated-{template}");
        let bytes = pack.to_string();
        std::fs::write(source.path().join(&path), &bytes).unwrap();
        let digest = fixture_digest(bytes.as_bytes());
        catalog["packs"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":pack["id"],"version":"0.1.1","path":path,"sha256":digest}));
    }
    std::fs::write(catalog_path, catalog.to_string()).unwrap();
    let before = query(&root, &["status"])["active"].clone();
    let rows = query(&root, &["pack", "list"])["packs"].clone();
    assert_eq!(interactive(&root, &["pack", "update"], "no\n")["code"], 130);
    assert_eq!(query(&root, &["status"])["active"], before);
    assert_eq!(query(&root, &["pack", "list"])["packs"], rows);
    let updated = interactive(&root, &["pack", "update"], "yes\n");
    assert_eq!(updated["code"], 0, "{updated}");
    let after = query(&root, &["pack", "list"])["packs"].clone();
    for row in after.as_array().unwrap() {
        assert_eq!(row["version"], "0.1.1");
        let previous = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == row["id"])
            .unwrap();
        assert_eq!(row["selector"], previous["selector"]);
    }
    let active = query(&root, &["status"])["active"].clone();
    assert_eq!(interactive(&root, &["pack", "update"], "yes\n")["code"], 0);
    assert_eq!(query(&root, &["status"])["active"], active);
}

/// The shared lock records the local registry by identity, not its path.
#[cfg(any(unix, windows))]
fn assert_lock_names_source_by_identity(root: &TempDir, source: &TempDir) {
    let lock = std::fs::read_to_string(root.path().join(".shield/shield.lock")).expect("lock");
    let canonical = source.path().canonicalize().expect("canonical source");
    for path in [source.path(), canonical.as_path()] {
        assert!(!lock.contains(path.to_str().expect("path")), "{lock}");
    }
    let locked: Value = serde_json::from_str(&lock).expect("lock json");
    assert!(locked["packs"].as_array().expect("rows").iter().all(|r| {
        r["source_identity"].is_string()
            && r["source_alias"] == "acme"
            && r["source"]["identity"] == r["source_identity"]
    }));
}

#[test]
#[cfg(any(unix, windows))]
fn local_dependency_installation_reviews_complete_closure_and_works_offline() {
    let root = TempDir::new().expect("project");
    let source = local_dependency_source();
    for args in [
        vec!["init", "--no-baseline"],
        vec![
            "registry",
            "add",
            "acme",
            source.path().to_str().expect("path"),
        ],
    ] {
        let result = interactive(&root, &args, "yes\n");
        assert_eq!(result["code"], 0, "{result}");
    }
    let before = query(&root, &["status"])["active"].clone();
    let add = ["pack", "add", "acme/acme/parent"];
    let cancelled = interactive(&root, &add, "no\n");
    assert_eq!(cancelled["code"], 130, "{cancelled}");
    assert_eq!(query(&root, &["status"])["active"], before);
    let installed = interactive(&root, &add, "yes\n");
    assert_eq!(installed["code"], 0, "{installed}");
    assert_lock_names_source_by_identity(&root, &source);
    let packs = query(&root, &["pack", "list"]);
    let rows = packs["packs"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    let parent = rows
        .iter()
        .find(|r| r["id"] == "acme/parent")
        .expect("parent");
    let child = rows.iter().find(|r| r["id"] == "acme/test").expect("child");
    assert_eq!(
        parent["version"], "0.1.0",
        "backtrack from incompatible newer closure"
    );
    assert_eq!(parent["direct"], true);
    assert_eq!(parent["pinned"], false);
    assert_eq!(child["direct"], false);
    assert_eq!(child["incoming"][0]["requirement"], "^0.1");
    let parent_selector = parent["selector"].as_str().expect("selector");
    let child_selector = child["selector"].as_str().expect("selector");
    let before = query(&root, &["status"])["active"].clone();
    assert_eq!(interactive(&root, &["pack", "update"], "yes\n")["code"], 0);
    let required = interactive(&root, &["pack", "remove", child_selector], "yes\n");
    assert_eq!(required["code"], 1);
    assert!(required["stderr"].as_str().unwrap().contains("acme/parent"));
    assert_eq!(query(&root, &["status"])["active"], before);
    assert_eq!(
        interactive(&root, &["registry", "remove", "acme"], "yes\n")["code"],
        0
    );
    drop(source);
    // Adding the installed parent again works offline and keeps the lock.
    let lock_before = std::fs::read(root.path().join(".shield/shield.lock")).expect("lock");
    let readded = interactive(&root, &["pack", "add", parent_selector], "yes\n");
    assert_eq!(readded["code"], 0, "{readded}");
    let lock_after = std::fs::read(root.path().join(".shield/shield.lock")).expect("lock");
    assert_eq!(lock_after, lock_before);
    let locked: Value = serde_json::from_slice(&lock_after).expect("json");
    assert!(
        locked["packs"]
            .as_array()
            .expect("rows")
            .iter()
            .all(|r| r.get("profile").is_none())
    );
    assert_eq!(locked["packs"][0]["selector"], parent["selector"]);
    let active = query(&root, &["status"])["active"].clone();
    assert_eq!(
        interactive(&root, &["pack", "remove", parent_selector], "no\n")["code"],
        130
    );
    assert_eq!(query(&root, &["status"])["active"], active);
    assert_eq!(
        interactive(&root, &["pack", "remove", parent_selector], "yes\n")["code"],
        0
    );
    assert_eq!(query(&root, &["pack", "list"])["packs"], json!([]));
}

/// An initialized project with an Ask rule for `/bin/echo`, a `company`
/// registry and its `acme/test` pack installed. Returns the project and the
/// registry folder, which must outlive the project's use of it.
#[cfg(any(unix, windows))]
fn inspected_project() -> (TempDir, TempDir) {
    let root = TempDir::new().expect("project");
    let rule = json!({"id":"echo","decision":"ask","reason":"Acme echo needs approval","conditions":{"domain":"argv","executable":"/bin/echo","arguments":{"kind":"any"}}});
    root.child(".shield/config.yml")
        .write_str(r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#)
        .expect("config");
    root.child(".shield/rules.yml")
        .write_str(&json!({"schema_version":1,"rules":[rule],"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]}).to_string())
        .expect("rules");
    let source = TempDir::new().expect("registry");
    let pack = super::policy::candidate(&source);
    let digest = fixture_digest(&std::fs::read(pack.path()).expect("pack"));
    source.child("catalog.json").write_str(&json!({"schema_version":1,"packs":[{"id":"acme/test","version":"0.1.0","path":"pack.json","sha256":digest}]}).to_string()).expect("catalog");
    for args in [
        vec!["init"],
        vec![
            "registry",
            "add",
            "company",
            source.path().to_str().expect("path"),
        ],
        vec!["pack", "add", "company/test@0.1.0"],
    ] {
        let result = interactive(&root, &args, "yes\n");
        assert_eq!(result["code"], 0, "{result}");
    }
    (root, source)
}

/// Every file under `root` with its bytes.
#[cfg(any(unix, windows))]
fn files(root: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).expect("folder") {
            let entry = entry.expect("entry");
            if entry.file_type().expect("type").is_dir() {
                folders.push(entry.path());
            } else {
                files.insert(
                    entry.path(),
                    std::fs::read(entry.path()).unwrap_or_default(),
                );
            }
        }
    }
    files
}

#[test]
#[cfg(any(unix, windows))]
fn every_inspection_result_carries_the_schema_version() {
    let (root, _source) = inspected_project();
    #[cfg_attr(not(target_os = "macos"), expect(unused_mut))]
    let mut inspections = vec![
        vec!["status"],
        vec!["doctor"],
        vec!["policy", "show"],
        vec!["rule", "list"],
        vec!["registry", "list"],
        vec!["registry", "list", "--scope", "user"],
        vec!["pack", "list"],
        vec!["pack", "show", "test"],
        vec!["pack", "search", "company/test"],
        vec!["pack", "info", "company/test"],
        vec!["request", "list"],
        vec!["history", "list"],
        vec!["mcp", "setup", "--agent", "codex", "--dry-run"],
    ];
    // A native Ask launch, which only macOS supports, leaves a request and an entry.
    #[cfg(target_os = "macos")]
    let entry = {
        let run = |extra: &[&str]| {
            cargo_bin_cmd!("shield")
                .args(["__internal", "run", "--project"])
                .arg(root.path())
                .args(extra)
                .args(["--", "/bin/echo", "Acme"])
                .env("HOME", root.path())
                .output()
                .expect("native run")
        };
        assert_eq!(run(&[]).status.code(), Some(3));
        let request = query(&root, &["request", "list"])["requests"][0]["request_id"]
            .as_str()
            .expect("request")
            .to_owned();
        // Approving consumes the request once its retry runs, so inspect it first.
        let pending = query(&root, &["request", "show", &request]);
        assert_eq!(pending["schema_version"], 1, "{pending}");
        let approved = interactive(&root, &["request", "approve", &request], "yes\n");
        assert_eq!(approved["code"], 0, "{approved}");
        assert!(run(&["--approval-request", &request]).status.success());
        query(&root, &["history", "list"])["entries"][0]["entry_id"]
            .as_str()
            .expect("history entry")
            .to_owned()
    };
    #[cfg(target_os = "macos")]
    inspections.push(vec!["history", "show", entry.as_str()]);
    for args in &inspections {
        let result = query(&root, args);
        assert_eq!(result["schema_version"], 1, "{args:?}: {result}");
    }
}

#[test]
#[cfg(any(unix, windows))]
fn every_mutation_refuses_json_before_preparing_anything() {
    let (root, source) = inspected_project();
    let location = source.path().to_str().expect("path");
    let before = files(root.path());
    for args in [
        vec!["pack", "add", "company/test@0.1.0"],
        vec!["pack", "update"],
        vec!["pack", "update", "test"],
        vec!["pack", "remove", "test"],
        vec!["pack", "configure", "test", "--override", "mutation=deny"],
        vec!["pack", "configure", "acme/unknown"],
        vec!["rule", "add"],
        vec!["rule", "edit", "echo"],
        vec!["rule", "remove", "echo"],
        vec!["registry", "add", "other", location],
        vec!["registry", "remove", "company"],
        vec!["registry", "default", "company"],
        vec!["registry", "add", "other", location, "--scope", "user"],
        vec!["registry", "remove", "company", "--scope", "user"],
        vec!["registry", "default", "company", "--scope", "user"],
        vec!["policy", "review"],
        vec!["mcp", "setup", "--agent", "claude"],
        vec!["request", "approve", "request-1"],
        vec!["request", "deny", "request-1"],
    ] {
        let output = cargo_bin_cmd!("shield")
            .args(&args)
            .args(["--json", "--no-debug-log", "--project"])
            .arg(root.path())
            .env("HOME", root.path())
            .output()
            .expect("refusal");
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let refused: Value = serde_json::from_slice(&output.stdout).expect("JSON error");
        assert_eq!(
            refused["error"]["message"],
            "invalid review input or state: JSON is read-only; run this command interactively",
            "{args:?}: {refused}"
        );
        assert!(files(root.path()) == before, "{args:?} changed state");
    }
}

#[test]
#[cfg(any(unix, windows))]
fn escape_in_init_and_setup_goes_back_with_answers_kept() {
    let root = TempDir::new().expect("project");
    // The agent page is init's first step without a baseline question.
    assert_eq!(guided(&root, &["init"], "back\n")["code"], 130);
    assert!(!root.path().join(".shield/state/state.json").exists());
    // Back from the permissions keeps the marked agent.
    let result = guided(&root, &["init"], "claude\nback\n\n\nyes\n");
    assert_eq!(result["code"], 0, "{result}");
    let agents = |root: &TempDir| -> Vec<String> {
        let saved: Value = serde_json::from_slice(
            &std::fs::read(root.path().join(".shield/state/state.json")).expect("state"),
        )
        .expect("state JSON");
        saved["operator"]["integration"]["agents"]
            .as_object()
            .map_or_default(|agents| agents.keys().cloned().collect())
    };
    assert_eq!(agents(&root), ["claude"]);
    let other = TempDir::new().expect("project");
    assert_eq!(interactive(&other, &["init"], "yes\n")["code"], 0);
    // Back from the permissions returns to the agent page with the agent kept.
    let result = interactive(&other, &["mcp", "setup"], "\nclaude\nback\n\n\nyes\n");
    assert_eq!(result["code"], 0, "{result}");
    assert_eq!(agents(&other), ["claude"]);
}

#[test]
#[cfg(any(unix, windows))]
fn mcp_setup_dry_run_reviews_without_writing() {
    let root = TempDir::new().expect("project");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    let state = root.path().join(".shield/state/state.json");
    let before = std::fs::read(&state).expect("state");
    let review = query(&root, &["mcp", "setup", "--agent", "codex", "--dry-run"]);
    assert_eq!(review["dry_run"], true, "{review}");
    assert_eq!(review["operation"], "set up agent integrations", "{review}");
    assert_eq!(review["default_modes"], json!({}), "{review}");
    assert_eq!(std::fs::read(&state).expect("state"), before);
    assert!(!root.path().join(".codex").exists());
    assert!(!root.path().join(".mcp.json").exists());
}

#[test]
#[cfg(unix)]
fn agy_startup_is_a_separate_personal_choice_after_project_setup() {
    let root = TempDir::new().expect("project");
    let hooks = root.child(".agents/hooks.json");
    let other = json!({"acme": {"enabled": true, "PreToolUse": [{
        "matcher": "*", "hooks": [{"type": "command", "command": "acme check"}]
    }]}});
    hooks.write_str(&other.to_string()).unwrap();
    let read_hooks =
        || serde_json::from_slice::<Value>(&std::fs::read(hooks.path()).unwrap()).unwrap();
    let home = TempDir::new().expect("personal home");
    let home = home.path().canonicalize().unwrap();
    let settings = home.join(".gemini/antigravity-cli/settings.json");
    let run = |args: &[&str], answers: &str| {
        let result = guided_in_home(
            &root,
            args,
            answers,
            assert_cmd::cargo::cargo_bin!("shield"),
            &home,
        );
        assert_eq!(result["code"], 0, "{result}");
    };
    let query_home = |args: &[&str]| -> Value {
        let output = cargo_bin_cmd!("shield")
            .args(args)
            .args(["--json", "--project"])
            .arg(root.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("LOCALAPPDATA", &home)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&output).expect("structured public inspection")
    };
    let setup = ["setup", "--agent", "agy"];
    run(&setup, "yes\nno\n");
    assert!(read_hooks().get("shield-project-enforcement").is_some());
    assert!(!settings.exists());
    for command in ["status", "doctor"] {
        let report = query_home(&[command]);
        assert_eq!(report["state"], "configured", "{command}: {report}");
        assert!(
            report["coverage"]["advisories"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row
                    .as_str()
                    .is_some_and(|text| text.contains("Antigravity CLI's auto mode")))),
            "{command}: {report}"
        );
    }
    run(&["setup", "--agent", "agy", "--dry-run"], "");
    assert!(!settings.exists());
    run(&setup, "yes\n");
    let saved = std::fs::read(&settings).expect("approved user preference");
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        json!({"agentMode":"accept-edits","enableTerminalSandbox":true})
    );
    for command in ["status", "doctor"] {
        let report = query_home(&[command]);
        assert!(
            report["coverage"]["advisories"].is_null(),
            "{command}: {report}"
        );
    }
    run(&setup, "");
    run(&["setup", "--agent", "agy", "--remove"], "yes\n");
    assert_eq!(read_hooks(), other);
    assert_eq!(std::fs::read(settings).unwrap(), saved);
}

#[test]
#[cfg(unix)]
fn init_with_agy_offers_startup_preference() {
    let root = TempDir::new().expect("project");
    let home = TempDir::new().expect("personal home");
    let home = home.path().canonicalize().unwrap();
    let settings = home.join(".gemini/antigravity-cli/settings.json");
    let result = guided_in_home(
        &root,
        &["init", "--agent", "agy"],
        "\nyes\nyes\n",
        assert_cmd::cargo::cargo_bin!("shield"),
        &home,
    );
    assert_eq!(result["code"], 0, "{result}");
    let saved = std::fs::read(&settings).expect("approved user preference from init");
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        json!({"agentMode":"accept-edits","enableTerminalSandbox":true})
    );
}

#[test]
#[cfg(any(unix, windows))]
fn mcp_setup_agy_dry_run_reviews_without_writing() {
    let root = TempDir::new().expect("project");
    root.child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: []\n")
        .expect("fixture policy");
    query(&root, &["init", "--no-debug-log"]);
    let state = root.path().join(".shield/state/state.json");
    let before = std::fs::read(&state).expect("state");
    let review = query(&root, &["mcp", "setup", "--agent", "agy", "--dry-run"]);
    assert_eq!(review["dry_run"], true, "{review}");
    assert_eq!(
        review["agents"][0]["hooks"],
        json!(["PostToolUse", "PreToolUse"])
    );
    assert_eq!(review["agents"][0]["mcp_server"], "shield");
    let files = review["files"].as_array().expect("planned files");
    for path in [".agents/hooks.json", ".agents/mcp_config.json"] {
        assert!(files.iter().any(|file| file["path"] == path), "{review}");
        assert!(!root.path().join(path).exists(), "{path}");
    }

    assert_eq!(std::fs::read(&state).expect("state"), before);
}

#[test]
#[cfg(any(unix, windows))]
fn escape_in_policy_history_and_rule_add_goes_back_with_answers_kept() {
    let root = TempDir::new().expect("project");
    assert_eq!(interactive(&root, &["init"], "yes\n")["code"], 0);
    // Back from recording returns to the policy menu at the history row.
    let review = ["policy", "review"];
    let inspected = interactive(&root, &review, "history\nback\n1\n");
    assert_eq!(inspected["code"], 0, "{inspected}");
    assert_eq!(query(&root, &["status"])["history"]["enabled"], true);
    // Back from clearing returns to recording with the earlier answers kept.
    let changed = interactive(&root, &review, "history\nno\n7\nback\n\n\n\nyes\n");
    assert_eq!(changed["code"], 0, "{changed}");
    let history = query(&root, &["status"])["history"].clone();
    assert_eq!(history["enabled"], false, "{history}");
    assert_eq!(history["limit"], 7, "{history}");
    // Back from the decision returns to matching, which keeps its choice.
    let added = interactive(
        &root,
        &["rule", "add"],
        "status\nargv\ngit\n[\"status\"]\nback\n\ngit\n[\"log\"]\nallow\nRead the log\n\nyes\n",
    );
    assert_eq!(added["code"], 0, "{added}");
    let rules = query(&root, &["rule", "list"]).to_string();
    assert!(rules.contains(r#""values":["log"]"#), "{rules}");
    assert!(!rules.contains(r#""values":["status"]"#), "{rules}");
}
