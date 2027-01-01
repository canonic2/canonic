//! Public plugin workflows in disposable projects; no installed Spec Kit or agent needed.

use assert_cmd::cargo::cargo_bin;
#[cfg(target_os = "macos")]
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

struct Fixture {
    temp: assert_fs::TempDir,
    project: PathBuf,
    checkout: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = assert_fs::TempDir::new_in(if cfg!(target_os = "macos") {
            "/private/tmp"
        } else {
            "/tmp"
        })
        .unwrap();
        let project = temp.path().join("p");
        let checkout = temp.path().join("c");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&checkout).unwrap();
        fs::write(
            project.join("hub.yml"),
            "version: 2\nservices: {}\ncommands: {}\n",
        )
        .unwrap();
        fs::write(
            checkout.join("hub.yml"),
            "version: 2\nservices: {}\ncommands: {}\n",
        )
        .unwrap();
        Self {
            temp,
            project,
            checkout,
        }
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.checkout.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn call(&self, args: &[&str]) -> Value {
        let output = self.command(args).output().unwrap();
        let value: Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{output:?}"));
        let success =
            value["ok"] == true && value["data"]["exit_status"].as_u64().unwrap_or(0) == 0;
        assert_eq!(output.status.success(), success, "{value}");
        value
    }

    fn command(&self, args: &[&str]) -> std::process::Command {
        let mut command = std::process::Command::new(cargo_bin!("hub"));
        command
            .current_dir(&self.project)
            .env("HUB_TEST_USER_DIR", self.temp.path().join("u"))
            .args(["--json", "--project", self.project.to_str().unwrap()])
            .args(args);
        command
    }

    fn setup(&self) {
        assert_eq!(
            self.call(&[
                "workspace",
                "attach",
                "api",
                self.checkout.to_str().unwrap()
            ])["ok"],
            true
        );
        assert_eq!(self.call(&["plugin", "enable", "speckit"])["ok"], true);
        self.write(
            ".specify/scripts/bash/common.sh",
            include_str!("../fixtures/plugins/spec-kit-v1.3.1/common.sh"),
        );
        self.write(
            ".specify/feature.json",
            "{\"feature_directory\":\"specs/unrelated\"}\n",
        );
        self.write("specs/001-api/spec.md", "# Serve the API\n");
        self.write("specs/001-api/tasks.md", "- [x] T001 External task\n");
    }

    fn bind(&self, work: &str, revision: &str) -> String {
        let result = self.call(&[
            "plugin",
            "binding",
            "add",
            "speckit",
            work,
            "--workspace",
            "api",
            "--if-revision",
            revision,
        ]);
        assert_eq!(result["ok"], true, "{result}");
        result["data"]["created_ids"]["binding"]
            .as_str()
            .unwrap()
            .into()
    }

    fn workflow_fixture(&self) {
        self.setup();
        self.bind("specs/001-api", "0");
        self.write(
            "specify-peer.py",
            include_str!("../fixtures/plugins/specify_fixture.py"),
        );
        fs::set_permissions(
            self.checkout.join("specify-peer.py"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let option = format!(
            "executable={}",
            self.checkout.join("specify-peer.py").display()
        );
        assert_eq!(
            self.call(&[
                "plugin", "enable", "speckit", "--local", "--option", &option
            ])["ok"],
            true
        );
        self.write("hub.yml", "version: 2\nservices: {}\ncommands:\n  verify:\n    command: [/usr/bin/true]\n  fail:\n    command: [/usr/bin/false]\n");
    }

    #[cfg(target_os = "macos")]
    fn peer_state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.checkout.join(".specify/test-runs.json")).unwrap())
            .unwrap()
    }

    #[cfg(target_os = "macos")]
    fn verify_publisher_coexistence(&self, specify: &std::ffi::OsStr) {
        let skill = self
            .checkout
            .join(".agents/skills/speckit-specify/SKILL.md");
        let skill_before = fs::read(&skill).unwrap();
        let home = self.temp.path().join("publisher-home");
        fs::create_dir(&home).unwrap();
        self.write(".hub/config.yml", "schema_version: 1\n");
        self.write(".hub/mcp/acceptance.yml", "schema_version: 1\nconnection:\n  transport: stdio\n  command: hub\n  args: [mcp, serve]\n");
        let (status, output) = super::setup::confirm_path_in_terminal(
            &self.checkout,
            &home,
            "\\x1b[B\\r",
            &["setup", "--agent", "codex"],
            "Set up these agents?",
        );
        assert_eq!(status, 0, "{output}");
        assert_eq!(fs::read(&skill).unwrap(), skill_before);
        self.write(".hub/mcp/acceptance.yml", "schema_version: 1\nconnection:\n  transport: stdio\n  command: hub\n  args: [mcp, serve, --read-only]\n");
        let (status, output) = super::setup::confirm_path_in_terminal(
            &self.checkout,
            &home,
            "\\x1b[B\\r",
            &["config", "sync"],
            "Publish these agent entries?",
        );
        assert_eq!(status, 0, "{output}");
        assert_eq!(fs::read(&skill).unwrap(), skill_before);
        let native_before_upgrade = fs::read(self.checkout.join(".codex/config.toml")).unwrap();
        assert!(String::from_utf8_lossy(&native_before_upgrade).contains("acceptance"));
        let upgraded = std::process::Command::new(specify)
            .current_dir(&self.checkout)
            .env_remove("SPECIFY_INIT_DIR")
            .args(["integration", "upgrade", "codex"])
            .output()
            .unwrap();
        assert!(upgraded.status.success(), "{upgraded:?}");
        assert_eq!(
            fs::read(self.checkout.join(".codex/config.toml")).unwrap(),
            native_before_upgrade
        );
    }
}

#[test]
fn detection_and_dry_run_enable_create_no_local_state() {
    let fixture = Fixture::new();
    let list = fixture.call(&["plugin", "list"]);
    let items = list["data"]["items"].as_array().expect("plugin entries");
    let speckit = items
        .iter()
        .find(|item| item["plugin"] == "speckit")
        .expect("Spec Kit entry");
    assert_eq!(speckit["roots"][0]["detection"]["detected"], false);
    for id in [
        "1password",
        "1password-cli",
        "akeyless",
        "bitwarden",
        "dashlane",
        "keepass",
        "lastpass",
        "nordpass",
        "openbao",
        "proton-pass",
        "pulumi-esc",
        "sops",
        "aws-secrets-manager",
        "azure-key-vault",
        "bitwarden-secrets-manager",
        "cyberark-conjur",
        "doppler",
        "google-secret-manager",
        "infisical",
        "keeper-secrets-manager",
        "keychain",
        "vault",
    ] {
        let registered = items
            .iter()
            .find(|item| item["plugin"] == id)
            .expect("provider entry");
        assert_eq!(registered["kind"], "secret_provider");
        assert_eq!(registered["selection"], "host_grant");
        assert_eq!(fixture.call(&["plugin", "show", id])["data"], *registered);
    }
    assert_eq!(
        fixture.call(&["plugin", "enable", "1password", "--dry-run"])["error"]["code"],
        "plugin_unsupported"
    );
    assert!(list["data"]["next_cursor"].is_null(), "{list}");
    assert_eq!(
        fixture.call(&["plugin", "enable", "speckit", "--dry-run"])["ok"],
        true
    );
    assert!(!fixture.project.join(".hub").exists());
    assert!(!fixture.temp.path().join("u").exists());
}

#[test]
fn mcp_binding_preview_inspects_the_selected_change() {
    let fixture = Fixture::new();
    fixture.setup();
    let mut client = crate::workspaces::mcp::Client::start(
        &fixture.project.join(".hub/local/state"),
        &fixture.project,
        json!({}),
    );
    let args = json!({"plugin":"speckit","workspace":"api","work":"specs/001-api","if_revision":0,"inspect":"change:0","offset":0});
    let id = client.request("plugin_binding_add_preview", args);
    let result = client.result(id);
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["data"]["preview"], true, "{result}");
    assert!(result["data"]["item"].is_object(), "{result}");
    assert!(client.close().success());
}

#[cfg(target_os = "macos")]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "The integration keeps the feature binding, native launch and isolation assertions in the same workspace"
)]
fn native_launch_receives_its_bound_feature_without_rewriting_the_pointer() {
    let fixture = Fixture::new();
    fixture.setup();
    let body = format!("# Serve the API\n{}\n", "λ\t".repeat(24_000));
    for name in [
        "spec.md",
        "plan.md",
        "tasks.md",
        "research.md",
        "data-model.md",
        "quickstart.md",
    ] {
        fixture.write(&format!("specs/001-api/{name}"), &body);
    }
    fixture.write(
        ".agents/skills/speckit-implement/SKILL.md",
        "native Spec Kit output\n",
    );
    fixture.bind("specs/001-api", "0");
    let context = fixture.call(&["plugin", "context", "show", "speckit", "--workspace", "api"]);
    assert_eq!(
        context["data"]["context"]["artifacts"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert!(context.to_string().len() < 4_096, "{context}");
    let artifact = &context["data"]["context"]["artifacts"][0];
    assert_eq!(artifact["summary"], "# Serve the API");
    assert_eq!(artifact["bytes"], body.len());
    assert!(artifact.get("text").is_none());
    let path = artifact["path"].as_str().unwrap();
    let digest = context["data"]["digest"].as_str().unwrap();
    let read = fixture.call(&[
        "plugin",
        "context",
        "show",
        "speckit",
        "--workspace",
        "api",
        "--artifact",
        path,
        "--if-digest",
        digest,
    ]);
    assert_eq!(read["ok"], true, "{read}");
    let page = &read["data"]["artifact"];
    let end = usize::try_from(page["next_offset"].as_u64().unwrap()).unwrap();
    assert_eq!(page["text"], &body[..end]);
    let mut client = crate::workspaces::mcp::Client::start(
        &fixture.project.join(".hub/local/state"),
        &fixture.project,
        json!({}),
    );
    let id = client.request(
        "plugin_context_show",
        json!({"plugin":"speckit","workspace":"api","artifact":path,"offset":end}),
    );
    assert_eq!(client.result(id)["error"]["code"], "invalid_arguments");
    let id = client.request("plugin_context_show", json!({"plugin":"speckit","workspace":"api","artifact":path,"offset":end,"if_digest":"stale"}));
    assert_eq!(client.result(id)["error"]["code"], "plugin_context_stale");
    let id = client.request("plugin_context_show", json!({"plugin":"speckit","workspace":"api","artifact":path,"offset":end,"if_digest":digest}));
    let next = client.result(id);
    assert_eq!(next["ok"], true, "{next}");
    let next = &next["data"]["artifact"];
    let next_end = usize::try_from(next["next_offset"].as_u64().unwrap()).unwrap();
    assert_eq!(next["text"], &body[end..next_end]);
    let id = client.request(
        "plugin_context_show",
        json!({"plugin":"speckit","workspace":"api","artifact":"../hub.yml"}),
    );
    assert_eq!(client.result(id)["error"]["code"], "plugin_artifact");
    assert!(client.close().success());
    let prepared = fixture.call(&[
        "plugin",
        "prepare",
        "speckit",
        "--workspace",
        "api",
        "--if-digest",
        digest,
        "--",
        "/usr/bin/printenv",
        "SPECIFY_FEATURE_DIRECTORY",
    ]);
    assert_eq!(prepared["ok"], true, "{prepared}");
    assert!(prepared.to_string().len() < 6_000);
    assert!(
        prepared["data"]["terminal_command"]
            .as_str()
            .unwrap()
            .contains(&format!(
                "--if-digest {digest} -- /usr/bin/printenv SPECIFY_FEATURE_DIRECTORY"
            ))
    );
    let argv = prepared["data"]["argv"].as_array().unwrap();
    assert_eq!(
        argv[argv.len() - 2..],
        [
            json!("/usr/bin/printenv"),
            json!("SPECIFY_FEATURE_DIRECTORY")
        ]
    );
    let expected = fixture.checkout.join("specs/001-api");
    assert_eq!(
        prepared["data"]["environment"]["SPECIFY_FEATURE_DIRECTORY"],
        json!(expected)
    );
    let output = cargo_bin_cmd!("hub")
        .current_dir(&fixture.project)
        .env("HUB_TEST_USER_DIR", fixture.temp.path().join("u"))
        .env("SPECIFY_FEATURE_DIRECTORY", "/wrong/inherited")
        .args([
            "--project",
            fixture.project.to_str().unwrap(),
            "plugin",
            "launch",
            "speckit",
            "--workspace",
            "api",
            "--if-digest",
            digest,
            "--",
            "/usr/bin/printenv",
            "SPECIFY_FEATURE_DIRECTORY",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(expected.to_str().unwrap()),
        "{output:?}"
    );
    assert_eq!(
        fs::read_to_string(fixture.checkout.join(".specify/feature.json")).unwrap(),
        "{\"feature_directory\":\"specs/unrelated\"}\n"
    );
    let steps = fixture.call(&["task", "step", "list", "--workspace", "api"]);
    assert_eq!(steps["data"]["objects"], json!([]));
    assert_eq!(
        fs::read_to_string(
            fixture
                .checkout
                .join(".agents/skills/speckit-implement/SKILL.md")
        )
        .unwrap(),
        "native Spec Kit output\n"
    );
    fixture.write(
        "specs/001-api/spec.md",
        &format!("{body}Changed after the preview pages\n"),
    );
    let stale = fixture.call(&[
        "plugin",
        "context",
        "show",
        "speckit",
        "--workspace",
        "api",
        "--artifact",
        path,
        "--if-digest",
        digest,
    ]);
    assert_eq!(stale["error"]["code"], "plugin_context_stale");
    let stale = fixture.call(&[
        "plugin",
        "prepare",
        "speckit",
        "--workspace",
        "api",
        "--if-digest",
        digest,
        "--",
        "codex",
    ]);
    assert_eq!(stale["error"]["code"], "plugin_context_stale");
}

#[test]
fn accepted_binding_retries_remain_available_after_disable_and_tool_removal() {
    let fixture = Fixture::new();
    fixture.setup();
    let arguments = [
        "plugin",
        "binding",
        "add",
        "speckit",
        "specs/001-api",
        "--workspace",
        "api",
        "--if-revision",
        "0",
        "--request-id",
        "11111111111111111111111111111111",
    ];
    let accepted = fixture.call(&arguments);
    assert_eq!(accepted["ok"], true, "{accepted}");
    assert_eq!(
        fixture.call(&["plugin", "disable", "speckit", "--local"])["ok"],
        true
    );
    fs::remove_dir_all(fixture.checkout.join(".specify")).unwrap();
    let retried = fixture.call(&arguments);
    assert_eq!(retried, accepted);
}

#[test]
fn ambiguity_disable_and_unbind_preserve_external_work() {
    let fixture = Fixture::new();
    fixture.setup();
    let first = fixture.bind("specs/001-api", "0");
    fixture.write("specs/002-web/spec.md", "# Web\n");
    let second = fixture.bind("specs/002-web", "1");
    assert_eq!(
        fixture.call(&["plugin", "context", "show", "speckit", "--workspace", "api"])["error"]["code"],
        "plugin_binding"
    );
    assert_eq!(
        fixture.call(&[
            "plugin",
            "context",
            "show",
            "speckit",
            "--workspace",
            "api",
            "--binding",
            &first
        ])["ok"],
        true
    );
    assert_eq!(
        fixture.call(&["plugin", "disable", "speckit", "--local"])["ok"],
        true
    );
    assert_eq!(
        fixture.call(&[
            "plugin",
            "context",
            "show",
            "speckit",
            "--workspace",
            "api",
            "--binding",
            &first
        ])["error"]["code"],
        "plugin_disabled"
    );
    assert_eq!(
        fixture.call(&[
            "plugin",
            "binding",
            "remove",
            &second,
            "--workspace",
            "api",
            "--if-revision",
            "2"
        ])["ok"],
        true
    );
    assert_eq!(fixture.call(&["plugin", "reset", "speckit"])["ok"], true);
    assert_eq!(
        fixture.call(&["plugin", "context", "show", "speckit", "--workspace", "api"])["data"]["binding"]
            ["id"],
        first
    );
    assert!(fixture.checkout.join("specs/002-web/spec.md").is_file());
}

#[cfg(target_os = "macos")]
#[test]
fn reconcile_during_admission_does_not_steal_the_launchers_version_or_owner() {
    let fixture = Fixture::new();
    fixture.workflow_fixture();
    let barrier = fixture.temp.path().join("admission");
    fs::create_dir(&barrier).unwrap();
    let id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let child = fixture
        .command(&[
            "plugin",
            "workflow",
            "run",
            "speckit",
            "wait",
            "--workspace",
            "api",
            "--request-id",
            id,
        ])
        .env("HUB_TEST_PLUGIN_ADMISSION_DIR", &barrier)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !barrier.join("ready").exists()
        || !fixture.checkout.join(".specify/native-waiting").exists()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "workflow did not reach the admission barrier"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let observed = fixture.call(&["plugin", "workflow", "reconcile", id, "--workspace", "api"]);
    assert_eq!(
        observed["data"]["workflow_operation"]["phase"], "running",
        "{observed}"
    );
    let stored = fixture.call(&["plugin", "workflow", "show", id, "--workspace", "api"]);
    assert_eq!(stored["data"]["workflow_operation"]["version"], 0);
    assert_eq!(stored["data"]["workflow_operation"]["phase"], "pending");
    fs::write(barrier.join("release"), "continue").unwrap();
    fixture.write(".specify/release-native", "continue");
    let output = child.wait_with_output().unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{result}");
    assert_eq!(
        result["data"]["workflow_operation"]["phase"], "paused",
        "{result}"
    );
}

#[test]
fn workflow_confirmation_shows_the_program_and_refuses_changed_selection() {
    let fixture = Fixture::new();
    fixture.workflow_fixture();
    let mut client = super::workspaces::mcp::Client::start(
        &fixture.project.join(".hub/local/state"),
        &fixture.project,
        json!({"elicitation":{"form":{}}}),
    );
    let arguments = json!({"workspace":"api","plugin":"speckit","workflow":"review","request_id":"77777777777777777777777777777777"});
    let id = client.request("plugin_workflow_run", arguments.clone());
    let form = client.recv();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    assert!(
        form["params"]["message"]
            .as_str()
            .unwrap()
            .contains(fixture.checkout.join("specify-peer.py").to_str().unwrap())
    );
    client.answer(&form, "decline");
    assert_eq!(client.result(id)["data"]["cancelled_by_user"], true);
    let id = client.request("plugin_workflow_run", arguments.clone());
    let form = client.recv();
    assert_eq!(
        fixture.call(&[
            "plugin",
            "enable",
            "speckit",
            "--local",
            "--option",
            "executable=/private/tmp/acme-changed-program"
        ])["ok"],
        true
    );
    client.answer(&form, "accept");
    let result = client.result(id);
    assert_eq!(result["error"]["code"], "plugin_context_stale", "{result}");
    assert!(!fixture.checkout.join(".specify/test-runs.json").exists());
    let original = format!(
        "executable={}",
        fixture.checkout.join("specify-peer.py").display()
    );
    assert_eq!(
        fixture.call(&[
            "plugin", "enable", "speckit", "--local", "--option", &original
        ])["ok"],
        true
    );
    // An accepted run launches through the native process runtime.
    #[cfg(target_os = "macos")]
    {
        let id = client.request("plugin_workflow_run", arguments.clone());
        let form = client.recv();
        assert_eq!(form["method"], "elicitation/create");
        client.answer(&form, "accept");
        let accepted = client.result(id);
        assert_eq!(
            accepted["data"]["workflow_operation"]["phase"], "paused",
            "{accepted}"
        );
        let id = client.request("plugin_workflow_run", arguments);
        assert_eq!(client.result(id), accepted);
        assert_eq!(fixture.peer_state()["calls"], json!([["run", "review"]]));
    }
    assert!(client.close().success());
}

#[cfg(target_os = "macos")]
#[test]
fn colliding_runtime_ids_cannot_supply_plugin_outcomes() {
    for command in ["exec", "run"] {
        let fixture = Fixture::new();
        fixture.workflow_fixture();
        let id = "88888888888888888888888888888888";
        if command == "exec" {
            assert_eq!(
                fixture.call(&[
                    "process",
                    "exec",
                    "--workspace",
                    "api",
                    "--request-id",
                    id,
                    "--",
                    "/usr/bin/true"
                ])["ok"],
                true
            );
        } else {
            assert_eq!(
                fixture.call(&[
                    "process",
                    "run",
                    "fail",
                    "--workspace",
                    "api",
                    "--request-id",
                    id
                ])["ok"],
                true
            );
        }
        let launched = if command == "exec" {
            fixture.call(&[
                "plugin",
                "workflow",
                "run",
                "speckit",
                "review",
                "--workspace",
                "api",
                "--request-id",
                id,
            ])
        } else {
            let added = fixture.call(&[
                "task",
                "check",
                "add",
                "--workspace",
                "api",
                "--if-revision",
                "1",
                "--text",
                "Verification passes",
            ]);
            fixture.call(&[
                "plugin",
                "check",
                "speckit",
                "verify",
                "--check",
                added["data"]["id"].as_str().unwrap(),
                "--workspace",
                "api",
                "--request-id",
                id,
            ])
        };
        assert_eq!(
            launched["data"]["workflow_operation"]["phase"], "unknown",
            "{launched}"
        );
        let refused = fixture.call(&["plugin", "workflow", "reconcile", id, "--workspace", "api"]);
        assert_eq!(
            refused["error"]["code"], "plugin_execution_mismatch",
            "{refused}"
        );
        assert!(!fixture.checkout.join(".specify/test-runs.json").exists());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn workflow_gate_resume_and_retries_keep_one_external_run() {
    let fixture = Fixture::new();
    fixture.workflow_fixture();
    let arguments = [
        "plugin",
        "workflow",
        "run",
        "speckit",
        "review",
        "--workspace",
        "api",
        "--request-id",
        "11111111111111111111111111111111",
        "--input",
        "id=@literal",
    ];
    let paused = fixture.call(&arguments);
    assert_eq!(paused["ok"], true, "{paused}");
    assert_eq!(
        paused["data"]["workflow_operation"]["phase"], "paused",
        "{paused}"
    );
    assert_eq!(fixture.peer_state()["inputs"]["id"], "@literal");
    let rejected = fixture.call(&[
        "plugin",
        "workflow",
        "abandon",
        "11111111111111111111111111111111",
        "--workspace",
        "api",
        "--reason",
        "Keep paused result",
    ]);
    assert_eq!(rejected["error"]["code"], "plugin_operation");
    assert_eq!(fixture.call(&arguments), paused);
    assert_eq!(fixture.peer_state()["calls"], json!([["run", "review"]]));
    let resumed = fixture.call(&[
        "plugin",
        "workflow",
        "resume",
        "11111111111111111111111111111111",
        "--workspace",
        "api",
        "--request-id",
        "22222222222222222222222222222222",
        "--input",
        "verdict=approve",
    ]);
    assert_eq!(
        resumed["data"]["workflow_operation"]["phase"], "completed",
        "{resumed}"
    );
    assert_eq!(
        resumed["data"]["workflow_operation"]["external"]["run_id"],
        paused["data"]["workflow_operation"]["external"]["run_id"]
    );
    assert_eq!(
        fixture.peer_state()["calls"],
        json!([["run", "review"], ["resume", "run-review"]])
    );
    let stale = fixture.call(&[
        "plugin",
        "workflow",
        "resume",
        "11111111111111111111111111111111",
        "--workspace",
        "api",
        "--request-id",
        "99999999999999999999999999999999",
    ]);
    assert_eq!(stale["error"]["code"], "plugin_operation");
}

#[cfg(target_os = "macos")]
#[test]
fn unknown_workflow_outcome_requires_reconciliation_and_never_replays() {
    let fixture = Fixture::new();
    fixture.workflow_fixture();
    let arguments = [
        "plugin",
        "workflow",
        "run",
        "speckit",
        "lost-output",
        "--workspace",
        "api",
        "--request-id",
        "33333333333333333333333333333333",
    ];
    let unknown = fixture.call(&arguments);
    assert_eq!(
        unknown["data"]["workflow_operation"]["phase"], "unknown",
        "{unknown}"
    );
    assert_eq!(fixture.call(&arguments), unknown);
    assert_eq!(
        fixture.call(&["plugin", "disable", "speckit", "--local"])["ok"],
        true
    );
    let recovered = fixture.call(&[
        "plugin",
        "workflow",
        "reconcile",
        "33333333333333333333333333333333",
        "--workspace",
        "api",
        "--external-run",
        "run-lost-output",
    ]);
    assert_eq!(
        recovered["data"]["workflow_operation"]["phase"], "paused",
        "{recovered}"
    );
    assert_eq!(
        fixture.peer_state()["calls"],
        json!([["run", "lost-output"], ["status", "run-lost-output"]])
    );
    let blocked = fixture.call(&[
        "plugin",
        "workflow",
        "resume",
        "33333333333333333333333333333333",
        "--workspace",
        "api",
        "--request-id",
        "44444444444444444444444444444444",
    ]);
    assert_eq!(blocked["error"]["code"], "plugin_disabled", "{blocked}");
}

#[cfg(target_os = "macos")]
#[test]
fn finite_hub_checks_record_evidence_on_the_task_check_once_without_meeting_it() {
    let fixture = Fixture::new();
    fixture.workflow_fixture();
    let added = fixture.call(&[
        "task",
        "check",
        "add",
        "--workspace",
        "api",
        "--if-revision",
        "1",
        "--text",
        "Owner review required",
    ]);
    assert_eq!(added["ok"], true, "{added}");
    let check = added["data"]["id"].as_str().unwrap().to_owned();
    let arguments = [
        "plugin",
        "check",
        "speckit",
        "verify",
        "--check",
        &check,
        "--workspace",
        "api",
        "--request-id",
        "55555555555555555555555555555555",
    ];
    let checked = fixture.call(&arguments);
    assert_eq!(
        checked["data"]["workflow_operation"]["phase"], "completed",
        "{checked}"
    );
    assert_eq!(checked["data"]["workflow_operation"]["check"], check);
    assert_eq!(
        checked["data"]["workflow_operation"]["evidence"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(fixture.call(&arguments), checked);
    let checks = fixture.call(&["task", "show", "--workspace", "api", "--section", "checks"]);
    let recorded = &checks["data"]["objects"][0];
    assert_eq!(recorded["state"], "pending", "{checks}");
    let evidence = recorded["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 1, "{checks}");
    assert_eq!(
        evidence[0]["execution_id"],
        "55555555555555555555555555555555"
    );
    assert_eq!(
        evidence[0]["id"],
        checked["data"]["workflow_operation"]["evidence"][0]
    );
    let failed = fixture.call(&[
        "plugin",
        "check",
        "speckit",
        "fail",
        "--check",
        &check,
        "--workspace",
        "api",
        "--request-id",
        "66666666666666666666666666666666",
    ]);
    assert_eq!(
        failed["data"]["workflow_operation"]["phase"], "failed",
        "{failed}"
    );
}

#[test]
fn finite_hub_checks_refuse_checks_of_done_work_before_running() {
    let fixture = Fixture::new();
    fixture.workflow_fixture();
    fixture.write(
        "changes.json",
        &json!([
            {"op":"step_add","key":"ship","fields":{"title":"Ship"}},
            {"op":"check_add","key":"smoke","fields":{"scope":{"kind":"step","step_id":"@ship"},"text":"Smoke test","state":"waived","reason":"Covered by verify"}},
            {"op":"step_update","fields":{"id":"@ship","status":"done"}}
        ])
        .to_string(),
    );
    let shown = fixture.call(&["task", "show", "--workspace", "api"]);
    let imported = fixture.call(&[
        "task",
        "import",
        "--workspace",
        "api",
        "--if-revision",
        &shown["data"]["revision"].to_string(),
        "--file",
        fixture.checkout.join("changes.json").to_str().unwrap(),
    ]);
    assert_eq!(imported["ok"], true, "{imported}");
    let smoke = imported["data"]["created_ids"]["smoke"].as_str().unwrap();
    let refused = fixture.call(&[
        "plugin",
        "check",
        "speckit",
        "verify",
        "--check",
        smoke,
        "--workspace",
        "api",
        "--request-id",
        "77777777777777777777777777777778",
    ]);
    assert_eq!(refused["error"]["code"], "task_precondition", "{refused}");
    let missing = fixture.call(&[
        "plugin",
        "check",
        "speckit",
        "verify",
        "--check",
        "f".repeat(32).as_str(),
        "--workspace",
        "api",
        "--request-id",
        "77777777777777777777777777777779",
    ]);
    assert_eq!(missing["error"]["code"], "task_not_found", "{missing}");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a pinned Spec Kit CLI: specify on PATH, or HUB_TEST_SPECIFY=/path/to/specify"]
fn speckit_real_workflow_preserves_gates_and_resumes_without_repeating_steps() {
    let fixture = Fixture::new();
    let specify = std::env::var_os("HUB_TEST_SPECIFY").unwrap_or_else(|| "specify".into());
    let initialized = std::process::Command::new(&specify)
        .current_dir(&fixture.checkout)
        .env_remove("SPECIFY_INIT_DIR")
        .env_remove("SPECIFY_FEATURE_DIRECTORY")
        .args([
            "init",
            "--here",
            "--force",
            "--non-interactive",
            "--ignore-agent-tools",
            "--integration",
            "codex",
            "--script",
            "sh",
        ])
        .output()
        .unwrap();
    assert!(initialized.status.success(), "{initialized:?}");
    fixture.write("specs/001-api/spec.md", "# API acceptance\n");
    fixture.write(
        ".specify/feature.json",
        "{\"feature_directory\":\"specs/unrelated\"}\n",
    );
    fixture.write("gate.yml", "repositories: {}\n");
    fixture.write(
        ".codex/config.toml",
        "[mcp_servers.hub]\ncommand = \"hub\"\nargs = [\"mcp\", \"serve\"]\n",
    );
    fixture.write("acceptance.yml", "schema_version: '1.0'\nworkflow:\n  id: acceptance\n  name: Hub acceptance\n  version: '1.0.0'\ninputs:\n  verdict:\n    type: string\n    default: ''\nsteps:\n  - id: first\n    type: shell\n    run: printf 'first\\n' >> steps.log\n  - id: review\n    type: gate\n    message: Review the specification\n    options: [approve, reject]\n    verdict_input: verdict\n    on_reject: abort\n  - id: second\n    type: shell\n    run: printf 'second\\n' >> steps.log\n");
    assert_eq!(
        fixture.call(&[
            "workspace",
            "attach",
            "api",
            fixture.checkout.to_str().unwrap()
        ])["ok"],
        true
    );
    let option = format!("executable={}", std::path::Path::new(&specify).display());
    assert_eq!(
        fixture.call(&[
            "plugin", "enable", "speckit", "--local", "--option", &option
        ])["ok"],
        true
    );
    fixture.bind("specs/001-api", "0");
    let start = [
        "plugin",
        "workflow",
        "run",
        "speckit",
        "acceptance.yml",
        "--workspace",
        "api",
        "--request-id",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ];
    let paused = fixture.call(&start);
    assert_eq!(
        paused["data"]["workflow_operation"]["phase"], "paused",
        "{paused}"
    );
    assert!(paused["data"]["workflow_operation"]["external"]["gate"].is_object());
    assert_eq!(
        fs::read_to_string(fixture.checkout.join("steps.log")).unwrap(),
        "first\n"
    );
    assert_eq!(fixture.call(&start), paused);
    let completed = fixture.call(&[
        "plugin",
        "workflow",
        "resume",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "--workspace",
        "api",
        "--request-id",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "--input",
        "verdict=approve",
    ]);
    assert_eq!(
        completed["data"]["workflow_operation"]["phase"], "completed",
        "{completed}"
    );
    assert_eq!(
        completed["data"]["workflow_operation"]["external"]["run_id"],
        paused["data"]["workflow_operation"]["external"]["run_id"]
    );
    assert_eq!(
        fs::read_to_string(fixture.checkout.join("steps.log")).unwrap(),
        "first\nsecond\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.checkout.join(".specify/feature.json")).unwrap(),
        "{\"feature_directory\":\"specs/unrelated\"}\n"
    );
    fixture.verify_publisher_coexistence(&specify);
}
