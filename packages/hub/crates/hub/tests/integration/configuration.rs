//! Real-file and executable acceptance for configuration-only workflows.

use assert_cmd::cargo::cargo_bin_cmd;
use assert_fs::TempDir;
use predicates::str::contains;
use serde_json::{Value, json};
use std::{fs, path::Path};

fn write(root: &Path, name: &str, bytes: impl AsRef<[u8]>) {
    fs::write(root.join(name), bytes).expect("write fixture file");
}

#[test]
fn plan_without_targets_inspects_the_whole_graph_without_launching() {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "hub.yml",
        json!({"version":2,
            "services":{"web":{"kind":"process","command":["touch","forbidden"]}},
            "commands":{"check":{"command":["check"]}}
        })
        .to_string(),
    );
    let output = cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["--json", "config", "plan"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let value: Value = serde_json::from_slice(&output).unwrap();
    assert!(value["data"]["configuration"]["services"]["web"].is_object());
    assert!(value["data"]["configuration"]["commands"]["check"].is_object());
    assert!(!dir.path().join("forbidden").exists());
}

#[test]
fn version_one_files_convert_when_read_and_are_never_rewritten() {
    let dir = TempDir::new().unwrap();
    let base = json!({"version":1,"services":{
        "api":{"kind":"process","command":["api"],"ready":{"exec":{"command":["check"]}}},
        "setup":{"kind":"process","lifecycle":"job","command":["setup"],"cwd":"tools",
            "timeout_ms":1234,"env":{"MODE":"base"},"sandbox":{"mode":"write_guard","writable":["${hub.checkout}/output"]},
            "depends_on":{"api":"ready"}}
    }}).to_string();
    let local = "version: 1\nservices:\n  setup:\n    env: {MODE: local}\n";
    write(dir.path(), "hub.yml", &base);
    write(dir.path(), "hub.local.yml", local);
    let output = cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["--json", "config", "plan"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output: Value = serde_json::from_slice(&output).unwrap();
    let converted = &output["data"]["configuration"];
    assert_eq!(converted["version"], 2);
    assert!(converted["services"]["setup"].is_null());
    let setup = &converted["commands"]["setup"];
    assert_eq!(setup["cwd"], "tools");
    assert_eq!(setup["timeout_ms"], 1234);
    // Provenance names the file each converted value came from.
    assert_eq!(
        output["data"]["provenance"]["/commands/setup/env/MODE"],
        "hub.local.yml"
    );
    assert_eq!(
        output["data"]["provenance"]["/commands/setup/cwd"],
        "hub.yml"
    );
    assert_eq!(setup["sandbox"]["mode"], "write_guard");
    assert_eq!(
        setup["sandbox"]["writable"],
        json!(["${hub.checkout}/output"])
    );
    assert_eq!(setup["depends_on"], json!({"api":"ready"}));
    assert_eq!(
        fs::read_to_string(dir.path().join("hub.yml")).unwrap(),
        base
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("hub.local.yml")).unwrap(),
        local
    );
    write(
        dir.path(),
        "hub.local.yml",
        "version: 1\ncommands:\n  setup:\n    command: [collision]\n",
    );
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["config", "check"])
        .assert()
        .code(1)
        .stderr(contains("share this name"));
}

#[test]
fn init_keeps_an_existing_local_ignore_rule_on_any_line() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), ".gitignore", "/hub.local.yml\n/node_modules\n");
    cargo_bin_cmd!("hub")
        .args(["--project", dir.path().to_str().unwrap(), "init"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
        "/hub.local.yml\n/node_modules\n"
    );
}

#[test]
fn init_creates_valid_yaml_preserves_ignore_bytes_and_never_overwrites() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), ".gitignore", "# Acme ignore\n/node_modules");
    cargo_bin_cmd!("hub")
        .args(["--project", dir.path().to_str().unwrap(), "init"])
        .assert()
        .success()
        .stdout(contains("hub.yml"));
    assert_eq!(
        fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
        "# Acme ignore\n/node_modules\n/hub.local.yml\n"
    );
    let base = fs::read(dir.path().join("hub.yml")).unwrap();
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["--json", "config", "check"])
        .assert()
        .success()
        .stdout(contains("\"valid\":true"));
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .arg("init")
        .assert()
        .code(1)
        .stderr(contains("refusing to overwrite"));
    assert_eq!(fs::read(dir.path().join("hub.yml")).unwrap(), base);
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["--json", "init", "--local"])
        .assert()
        .success()
        .stdout(contains("hub.local.yml"));
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["init", "--local"])
        .assert()
        .code(1);
    assert_eq!(
        fs::read_to_string(dir.path().join(".gitignore"))
            .unwrap()
            .matches("/hub.local.yml")
            .count(),
        1
    );
}

#[test]
fn init_without_an_ignore_file_and_nested_directory_selection_are_explicit() {
    let dir = TempDir::new().unwrap();
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["--json", "init"])
        .assert()
        .success()
        .stdout(contains(".gitignore"));
    assert_eq!(
        fs::read_to_string(dir.path().join(".gitignore")).unwrap(),
        "/hub.local.yml\n"
    );
    fs::create_dir(dir.path().join("child")).unwrap();
    cargo_bin_cmd!("hub")
        .current_dir(dir.path().join("child"))
        .args(["config", "check"])
        .assert()
        .code(1)
        .stderr(contains("hub.yml is missing"));
}

fn plan(dir: &Path, args: &[&str]) -> Value {
    let output = cargo_bin_cmd!("hub")
        .current_dir(dir)
        .args(["--json", "config", "plan"])
        .args(args)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    serde_json::from_slice::<Value>(&output).unwrap()["data"].clone()
}

#[test]
fn configuration_location_selects_one_base_and_its_sibling_overlay() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let recipe = |mode: &str| {
        json!({"version":2,"env":{"MODE":mode},"commands":{"build":{"command":["make"],"cwd":"tools"}}}).to_string()
    };
    // `hub init --config` creates the grouped base and its local file beside it.
    cargo_bin_cmd!("hub")
        .current_dir(root)
        .args(["--json", "--config", ".config/hub.yml", "init"])
        .assert()
        .success()
        .stdout(contains(".config/hub.yml"))
        .stdout(contains(".config/.gitignore"));
    cargo_bin_cmd!("hub")
        .current_dir(root)
        .args(["--json", "init", "--local"])
        .assert()
        .success()
        .stdout(contains(".config/hub.local.yml"));
    assert_eq!(
        fs::read_to_string(root.join(".config/.gitignore")).unwrap(),
        "/hub.local.yml\n"
    );
    assert!(!root.join("hub.yml").exists() && !root.join("hub.local.yml").exists());
    // A plain init refuses while the grouped base exists, creating no competitor.
    cargo_bin_cmd!("hub")
        .current_dir(root)
        .arg("init")
        .assert()
        .code(1)
        .stderr(contains(".config/hub.yml"));
    assert!(!root.join("hub.yml").exists());

    write(root, ".config/hub.yml", recipe("grouped"));
    write(
        root,
        ".config/hub.local.yml",
        "version: 2\nenv: {MODE: grouped-local}\n",
    );
    write(root, "hub.local.yml", "version: 2\nenv: {MODE: stray}\n");
    // Values are redacted; provenance shows which file each one came from.
    let grouped = plan(root, &[]);
    assert_eq!(grouped["provenance"]["/env/MODE"], ".config/hub.local.yml");
    assert_eq!(
        grouped["provenance"]["/commands/build/cwd"],
        ".config/hub.yml"
    );
    // Checkout-relative settings keep their meaning after the move.
    assert_eq!(
        grouped["configuration"]["commands"]["build"]["cwd"],
        "tools"
    );
    assert_eq!(grouped["location"]["file"], ".config/hub.yml");

    // The root base wins, with its own overlay, and reports the shadowed file.
    write(root, "hub.yml", recipe("root"));
    let rooted = plan(root, &[]);
    assert_eq!(rooted["provenance"]["/env/MODE"], "hub.local.yml");
    assert_eq!(rooted["provenance"]["/commands/build/cwd"], "hub.yml");
    assert_eq!(rooted["location"]["shadowed"], json!([".config/hub.yml"]));
    // An invalid root file is reported rather than falling back to the grouped one.
    write(root, "hub.yml", "version: 9\n");
    cargo_bin_cmd!("hub")
        .current_dir(root)
        .args(["config", "check"])
        .assert()
        .code(1)
        .stderr(contains("hub.yml: /version"));

    // An explicit file wins over both and resolves from the invoking folder.
    fs::create_dir(root.join("ci")).unwrap();
    write(&root.join("ci"), "hub.yml", recipe("ci"));
    let explicit = plan(
        &root.join("ci"),
        &["--project", root.to_str().unwrap(), "--config", "hub.yml"],
    );
    assert_eq!(explicit["location"]["explicit"], true);
    assert_eq!(explicit["provenance"]["/env/MODE"], "ci/hub.yml");
    // A missing or invalid explicit file refuses without trying a default.
    cargo_bin_cmd!("hub")
        .current_dir(root)
        .args(["config", "check", "--config", "absent.yml"])
        .assert()
        .code(1)
        .stderr(contains("absent.yml"));
    write(root, "broken.yml", "version: 2\nunknown: true\n");
    cargo_bin_cmd!("hub")
        .current_dir(root)
        .args(["config", "check", "--config", "broken.yml"])
        .assert()
        .code(1)
        .stderr(contains("broken.yml"));
}

#[test]
fn static_inspection_is_redacted_and_never_executes_commands() {
    let dir = TempDir::new().unwrap();
    let base = json!({"version":2,"env":{"MODE":"base","SECRET":"sensitive-value"},"services":{"app":{"kind":"process","command":["touch","unexpected-marker"],"cwd":"does-not-exist"}}});
    write(dir.path(), "hub.yml", base.to_string());
    write(
        dir.path(),
        "hub.local.yml",
        "version: 2\nenv:\n  MODE: local\n",
    );
    let output = cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args([
            "--json",
            "config",
            "plan",
            "app",
            "--set-env",
            "MODE=invocation",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(output["data"]["provenance"]["/env/MODE"], "invocation");
    assert_eq!(
        output["data"]["configuration"]["env"]["SECRET"],
        "<redacted>"
    );
    assert!(!output.to_string().contains("sensitive-value"));
    assert!(!dir.path().join("unexpected-marker").exists());
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["config", "check"])
        .assert()
        .success()
        .stdout(contains("1 services"));
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["config", "plan", "app"])
        .assert()
        .success()
        .stdout(contains("runtime_resolved"));
    assert_eq!(
        fs::read_to_string(dir.path().join("hub.yml")).unwrap(),
        base.to_string()
    );
}

#[test]
fn invocation_overrides_and_bad_fields_have_safe_diagnostics() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "hub.yml", "version: 2\n");
    for args in [
        vec!["config", "check", "--set-env", "bad"],
        vec!["config", "check", "--set-env", "X=1", "--set-env", "X=2"],
        vec!["config", "check", "--set-env", "HUB_WORKSPACE_ID=bad"],
    ] {
        cargo_bin_cmd!("hub")
            .current_dir(dir.path())
            .arg("--json")
            .args(args)
            .assert()
            .code(2)
            .stdout(contains("invocation"));
    }
    write(
        dir.path(),
        "hub.local.yml",
        "version: 2\nenv:\n  SECRET: [sensitive-value]\n",
    );
    let output = cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["--json", "config", "check"])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains("hub.local.yml"));
    assert!(!text.contains("sensitive-value"));
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["config", "check"])
        .assert()
        .code(1)
        .stderr(contains("hub.local.yml"));
}

#[test]
fn missing_nonregular_oversized_and_non_utf8_inputs_refuse() {
    let dir = TempDir::new().unwrap();
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["config", "check"])
        .assert()
        .code(1)
        .stderr(contains("hub.yml is missing"));
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["init", "--local"])
        .assert()
        .code(1);
    for bytes in [vec![b' '; 1024 * 1024 + 1], vec![0xff]] {
        write(dir.path(), "hub.yml", bytes);
        cargo_bin_cmd!("hub")
            .current_dir(dir.path())
            .args(["config", "check"])
            .assert()
            .code(1);
    }
    fs::remove_file(dir.path().join("hub.yml")).unwrap();
    fs::create_dir(dir.path().join("hub.yml")).unwrap();
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["config", "check"])
        .assert()
        .code(1)
        .stderr(contains("regular file"));
    cargo_bin_cmd!("hub")
        .args([
            "--project",
            dir.path().join("missing").to_str().unwrap(),
            "config",
            "check",
        ])
        .assert()
        .code(1)
        .stderr(contains("cannot resolve"));
    write(dir.path(), "file", "content");
    cargo_bin_cmd!("hub")
        .args([
            "--project",
            dir.path().join("file").to_str().unwrap(),
            "config",
            "check",
        ])
        .assert()
        .code(1)
        .stderr(contains("must be a directory"));
}

#[cfg(unix)]
#[test]
fn symlinked_config_and_ignore_paths_are_not_followed() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    write(outside.path(), "source", "version: 2\n");
    symlink(outside.path().join("source"), dir.path().join("hub.yml")).unwrap();
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["config", "check"])
        .assert()
        .code(1)
        .stderr(contains("symlink"));
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .arg("init")
        .assert()
        .code(1);
    fs::remove_file(dir.path().join("hub.yml")).unwrap();
    symlink(outside.path().join("source"), dir.path().join(".gitignore")).unwrap();
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .arg("init")
        .assert()
        .code(1)
        .stderr(contains("symlink"));
    assert!(!dir.path().join("hub.yml").exists());
    assert_eq!(
        fs::read_to_string(outside.path().join("source")).unwrap(),
        "version: 2\n"
    );
}

#[test]
fn schema_output_is_raw_offline_json_for_both_files() {
    for args in [
        vec!["config", "schema"],
        vec!["--json", "config", "schema", "--local"],
    ] {
        let output = cargo_bin_cmd!("hub")
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let schema: Value = serde_json::from_slice(&output).unwrap();
        assert!(schema["$schema"].is_string());
        assert!(schema["properties"]["version"].is_object());
        assert!(schema.get("ok").is_none());
    }
}

#[test]
fn init_records_the_directory_provider_and_create_requires_attachment() {
    let dir = TempDir::new().unwrap();
    cargo_bin_cmd!("hub")
        .args([
            "--project",
            dir.path().to_str().unwrap(),
            "init",
            "--provider",
            "directory",
        ])
        .assert()
        .success();
    let recipe = fs::read_to_string(dir.path().join("hub.yml")).unwrap();
    assert!(
        recipe.contains("checkout:\n  provider: directory\n"),
        "{recipe}"
    );
    write(
        dir.path(),
        "hub.yml",
        recipe.replace(
            "commands: {}",
            "commands:\n  inspect:\n    command: [inspect]",
        ),
    );
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["--json", "config", "plan", "inspect"])
        .assert()
        .success()
        .stdout(contains("\"provider\":\"directory\""));
    cargo_bin_cmd!("hub")
        .current_dir(dir.path())
        .args(["init", "--local", "--provider", "directory"])
        .assert()
        .code(2);
    // A directory provider has nothing to create from; attach registers folders.
    let other = TempDir::new().unwrap();
    cargo_bin_cmd!("hub")
        .args([
            "--project",
            other.path().to_str().unwrap(),
            "init",
            "--provider",
            "directory",
        ])
        .assert()
        .success();
    cargo_bin_cmd!("hub")
        .args(["--project", other.path().to_str().unwrap()])
        .env("HUB_TEST_USER_DIR", other.path().join("u"))
        .args(["workspace", "create", "feature"])
        .assert()
        .code(2)
        .stderr(contains("hub workspace attach NAME PATH"));
}
