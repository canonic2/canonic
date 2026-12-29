//! Exercises Shield's setup handoff through the real Hub publisher.
use super::*;
use crate::operator::{interactive, query};
use assert_fs::TempDir;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn companion_hub() -> PathBuf {
    std::env::var_os("SHIELD_TEST_HUB_BINARY")
        .map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../hub/target/debug/hub"),
            PathBuf::from,
        )
        .canonicalize()
        .expect("build the companion Hub or set SHIELD_TEST_HUB_BINARY")
}

#[test]
#[ignore = "requires a companion Hub build and a PTY"]
fn combined_setup_hub_offers_shields_own_approval_for_agy_startup() {
    if crate::isolated_home() {
        return;
    }
    let hub = companion_hub();
    let shield = assert_cmd::cargo::cargo_bin!("shield");
    let temp = TempDir::new_in(if cfg!(target_os = "macos") {
        "/private/tmp"
    } else {
        "/tmp"
    })
    .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let settings = crate::fixture_home(&root).join(".gemini/antigravity-cli/settings.json");
    fs::create_dir_all(root.join(".hub")).unwrap();
    fs::write(root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let initial = hub_cli(&hub, &root, &["setup", "--agent", "agy", "--yes", "--json"]);
    assert_eq!(initial["ok"], true, "{initial}");
    fs::create_dir_all(root.join(".shield")).unwrap();
    fs::write(
        root.join(".shield/config.yml"),
        "schema_version: 1\npacks: []\n",
    )
    .unwrap();
    let registered = interactive(&temp, &["setup", "--agent", "hub"], "yes\n");
    assert_eq!(registered["code"], 0, "{registered}");
    let path = std::env::join_paths([shield.parent().unwrap(), hub.parent().unwrap()]).unwrap();
    let setup = |answers: Value| {
        let result = successful_json(
            hub_command(Path::new("python3"), &root)
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/operator_prompts.py"
                ))
                .arg(&hub)
                .arg(json!(["--project", root, "setup"]).to_string())
                .arg(format!("@{answers}"))
                .arg("strict")
                .arg(&path)
                .env("TERM", "xterm-256color")
                .env("NO_COLOR", "1"),
        );
        assert_eq!(result["code"], 0, "{result}");
        result
    };
    let offer = "Antigravity CLI for all projects";
    let first = setup(json!([
        {"wait":"Set up these agents?", "keys":"\u{1b}[B\r"},
        {"wait":offer, "keys":"\r"}
    ]));
    assert_eq!(query(&temp, &["status"])["state"], "configured", "{first}");
    assert!(!settings.exists());
    let hooks = root.join(".agents/hooks.json");
    let installed = fs::read(&hooks).unwrap();
    let approved = setup(json!([{"wait":offer, "keys":"2\r"}]));
    assert!(settings.is_file(), "{approved}");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&settings).unwrap()).unwrap(),
        json!({"agentMode":"accept-edits","enableTerminalSandbox":true})
    );
    setup(json!([]));
    assert_eq!(fs::read(&hooks).unwrap(), installed);
}

#[test]
#[ignore = "requires a companion Hub build and a PTY"]
#[expect(
    clippy::too_many_lines,
    reason = "one temporary checkout exercises both publishers, confirmation and retained ownership"
)]
fn combined_setup_uses_scoped_reviews_and_preserves_each_owner() {
    if crate::isolated_home() {
        return;
    }
    let hub = companion_hub();
    // Hub's per-user socket address must fit the Unix path limit.
    let temp = TempDir::new_in(if cfg!(target_os = "macos") {
        "/private/tmp"
    } else {
        "/tmp"
    })
    .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let definitions = root.join(".hub/mcp");
    fs::create_dir_all(&definitions).unwrap();
    fs::write(root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let other = "schema_version: 1\nconnection: {transport: stdio, command: acme-tool}\n";
    let policy = root.join(".shield/config.yml");
    let policy_text = "schema_version: 1\npacks: []\n";
    fs::create_dir_all(policy.parent().unwrap()).unwrap();
    fs::write(&policy, policy_text).unwrap();
    let definition = definitions.join("shield.yml");
    let settings = root.join(".codex/config.toml");
    let hooks = root.join(".codex/hooks.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let padding = "Acme native setting ".repeat(4_000);
    let native = format!("model = \"acme\"\nacme_padding = \"{padding}\"\n");
    fs::write(&settings, &native).unwrap();
    let initial = hub_cli(
        &hub,
        &root,
        &["setup", "--agent", "codex", "--yes", "--json"],
    );
    assert_eq!(initial["ok"], true, "{initial}");
    let before_publication = fs::read_to_string(&settings).unwrap();
    // Hub may already own its own tracing hooks in this file.
    let original_hooks = fs::read(&hooks).ok();
    let unpublished = || assert_eq!(fs::read(&hooks).ok(), original_hooks);
    assert!(before_publication.contains("model = \"acme\""));
    assert!(before_publication.contains(&padding));
    for index in 0..100 {
        fs::write(definitions.join(format!("acme-{index:03}.yml")), other).unwrap();
    }

    let declined = interactive(&temp, &["setup", "--agent", "hub"], "no\n");
    assert_eq!(declined["code"], 130, "{declined}");
    unpublished();
    assert!(!definition.exists());
    assert_eq!(fs::read_to_string(&settings).unwrap(), before_publication);
    let approved = interactive(&temp, &["setup", "--agent", "hub"], "yes\n");
    assert_eq!(approved["code"], 0, "{approved}");
    let authored = fs::read(&definition).unwrap();
    unpublished();

    let pending = query(&temp, &["status"]);
    assert_eq!(pending["next"]["server"], "hub", "{pending}");
    assert_eq!(pending["next"]["tool"], "setup");
    let arguments = &pending["next"]["arguments"];
    assert_eq!(arguments, &json!({"project":root,"servers":["shield"]}));
    let mut no_forms = hub_session(&hub, &root, &json!({}));
    let blocked = call(&mut no_forms, 2, "setup", arguments);
    assert_eq!(
        blocked["error"]["code"], "confirmation_unavailable",
        "{blocked}"
    );
    let recovery = blocked["error"]["context"]["message"].as_str().unwrap();
    assert!(recovery.contains(root.to_str().unwrap()), "{recovery}");
    unpublished();
    assert_eq!(fs::read_to_string(&settings).unwrap(), before_publication);
    drop(no_forms);

    let mut server = hub_session(&hub, &root, &json!({"elicitation":{"form":{}}}));
    let preview = call(&mut server, 3, "setup_preview", arguments);
    assert_eq!(preview["ok"], true, "{preview}");
    assert_eq!(preview["data"]["applied"], false, "{preview}");
    assert_eq!(fs::read_to_string(&settings).unwrap(), before_publication);
    for (id, answer) in [(4, "decline"), (5, "stale"), (6, "accept")] {
        send(&mut server, id, "setup", arguments);
        let review = server.receive();
        assert_eq!(review["method"], "elicitation/create", "{review}");
        let message = review["params"]["message"].as_str().unwrap();
        assert!(message.len() < 2_000, "{} bytes", message.len());
        assert!(message.to_lowercase().contains("shield"), "{message}");
        assert!(!message.contains("101 integrations"), "{message}");
        assert!(message.contains(root.to_str().unwrap()), "{message}");
        assert!(!message.contains("Acme native setting"));
        unpublished();
        assert_eq!(fs::read_to_string(&settings).unwrap(), before_publication);
        if answer == "stale" {
            fs::write(
                &settings,
                format!("{before_publication}\nmodel_provider = \"other\"\n"),
            )
            .unwrap();
        }
        let action = if answer == "stale" { "accept" } else { answer };
        server.send(&json!({"jsonrpc":"2.0","id":review["id"],"result":{"action":action}}));
        let receipt = envelope(&server.receive());
        if answer == "accept" {
            assert_eq!(receipt["ok"], true, "{receipt}");
            assert_ne!(fs::read(&hooks).ok(), original_hooks);
        } else {
            if answer == "stale" {
                assert_eq!(receipt["ok"], false, "{receipt}");
                assert!(
                    fs::read_to_string(&settings)
                        .unwrap()
                        .contains("model_provider")
                );
                fs::write(&settings, &before_publication).unwrap();
            } else {
                assert_eq!(receipt["data"]["cancelled_by_user"], true, "{receipt}");
            }
            unpublished();
            assert_eq!(fs::read_to_string(&settings).unwrap(), before_publication);
        }
    }
    let configured = fs::read_to_string(&settings).unwrap();
    assert!(!configured.contains("acme-tool"));
    assert!(configured.contains("model = \"acme\""));
    assert!(configured.contains(&padding));
    let published = query(&temp, &["status"]);
    assert_eq!(
        published["enforcement_evidence"]["published_hooks"], "configured",
        "{published}"
    );
    assert_eq!(
        published["enforcement_evidence"]["interception"],
        "unchecked"
    );

    let mut shield = Server::start_with(&temp, &["mcp", "serve", "--agent", "codex"]);
    shield.initialize_with(&json!({"elicitation":{"form":{}}}));
    let repeat = call(&mut shield, 2, "setup", &json!({}));
    assert_eq!(repeat["data"]["setup_status"], "unchanged", "{repeat}");
    assert!(repeat["data"]["next"].is_null(), "{repeat}");
    drop(shield);
    let repeat = hub_cli(
        &hub,
        &root,
        &["setup", "--server", "shield", "--yes", "--json"],
    );
    assert_eq!(repeat["data"]["changed"], false, "{repeat}");

    let before_hooks: Value = serde_json::from_slice(&fs::read(&hooks).unwrap()).unwrap();
    fs::remove_file(&hooks).unwrap();
    let recovery = query(&temp, &["doctor"]);
    assert_eq!(recovery["next"]["server"], "hub", "{recovery}");
    let repair_args = &recovery["next"]["arguments"];
    assert_eq!(repair_args["servers"], json!(["shield"]));
    send(&mut server, 7, "setup", repair_args);
    let review = server.receive();
    assert_eq!(review["method"], "elicitation/create", "{review}");
    let message = review["params"]["message"].as_str().unwrap();
    assert!(message.contains(".codex/hooks.json"), "{message}");
    assert!(message.contains("1 integration: shield"), "{message}");
    server.send(&json!({"jsonrpc":"2.0","id":review["id"],"result":{"action":"decline"}}));
    let declined = envelope(&server.receive());
    assert_eq!(declined["data"]["cancelled_by_user"], true, "{declined}");
    assert!(!hooks.exists());
    send(&mut server, 8, "setup", repair_args);
    let repair = server.receive();
    assert_eq!(repair["method"], "elicitation/create", "{repair}");
    assert!(!hooks.exists());
    server.send(&json!({"jsonrpc":"2.0","id":repair["id"],"result":{"action":"accept"}}));
    let repaired = envelope(&server.receive());
    assert_eq!(repaired["ok"], true, "{repaired}");
    // A Shield-only repair restores exactly its own callbacks. Explicitly
    // deleting the file also deleted Hub tracing, which was outside the review.
    let mut restored: Value = serde_json::from_slice(&fs::read(&hooks).unwrap()).unwrap();
    if let Some(bytes) = original_hooks {
        let original: Value = serde_json::from_slice(&bytes).unwrap();
        for (event, groups) in original["hooks"].as_object().unwrap() {
            let mut expected = groups.as_array().unwrap().clone();
            if let Some(added) = restored["hooks"][event].as_array() {
                expected.extend_from_slice(added);
            }
            restored["hooks"][event] = json!(expected);
        }
    }
    assert_eq!(restored, before_hooks);
    assert_eq!(query(&temp, &["status"])["state"], "configured");
    assert_eq!(fs::read(&definition).unwrap(), authored);
    assert_eq!(fs::read_to_string(policy).unwrap(), policy_text);

    // The CLI can take the same scoped action without a second command.
    fs::remove_file(&hooks).unwrap();
    let published = terminal_setup(&hub, &root, &json!(["yes", {"keys":"\u{1b}[B\r"}]));
    assert_eq!(published["code"], 0, "{published}");
    assert_eq!(
        query(&temp, &["status"])["state"],
        "configured",
        "{published}"
    );
    let repeat = terminal_setup(&hub, &root, &json!([]));
    assert_eq!(repeat["code"], 0, "{repeat}");
    assert_eq!(
        repeat["stdout"].as_str().unwrap().trim(),
        "✓ Shield is configured."
    );
    assert_eq!(fs::read(&definition).unwrap(), authored);
    assert!(!fs::read_to_string(&settings).unwrap().contains("acme-tool"));
}

fn terminal_setup(hub: &Path, root: &Path, answers: &Value) -> Value {
    successful_json(
        hub_command(Path::new("python3"), root)
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/operator_prompts.py"
            ))
            .arg(assert_cmd::cargo::cargo_bin!("shield"))
            .arg(json!(["--project", root, "setup"]).to_string())
            .arg(format!("@{answers}"))
            .arg("operator")
            .arg(hub.parent().unwrap())
            .env("TERM", "xterm-256color")
            .env("NO_COLOR", "1"),
    )
}

fn hub_command(binary: &Path, root: &Path) -> Command {
    let home = crate::fixture_home(root).canonicalize().unwrap();
    let mut command = Command::new(binary);
    command
        .current_dir(root)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("CODEX_HOME", home.join("codex"))
        .env("CLAUDE_CONFIG_DIR", home.join("claude"))
        .env("HUB_TEST_USER_DIR", root.join("u"));
    command
}

fn hub_cli(binary: &Path, root: &Path, args: &[&str]) -> Value {
    successful_json(hub_command(binary, root).args(args))
}

fn successful_json(command: &mut Command) -> Value {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn hub_session(binary: &Path, root: &Path, capabilities: &Value) -> Server {
    let mut server = Server::spawn(hub_command(binary, root).args(["mcp", "serve"]));
    server.send(
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-11-25","capabilities":capabilities,
        "clientInfo":{"name":"Acme","version":"1"}}}),
    );
    let initialized = server.receive();
    assert!(
        initialized["result"]["capabilities"]["tools"].is_object(),
        "{initialized}"
    );
    server.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    server
}

fn send(server: &mut Server, id: u64, name: &str, args: &Value) {
    server.send(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":name,"arguments":args}}));
}

fn call(server: &mut Server, id: u64, name: &str, args: &Value) -> Value {
    send(server, id, name, args);
    envelope(&server.receive())
}

fn envelope(reply: &Value) -> Value {
    let value = &reply["result"]["structuredContent"];
    assert!(value.is_object(), "{reply}");
    value.clone()
}
