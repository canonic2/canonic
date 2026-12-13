//! Workspace registration, native publication and agent admission through Hub.

use super::*;
use mcp::Client;
use toml_edit::DocumentMut;

#[cfg(target_os = "macos")]
mod hook_review;
#[cfg(target_os = "macos")]
mod live;

const KINDS: [&str; 2] = ["claude", "codex"];
const SERVER: &str = "workspace-parity";
const SERVER_COMMAND: &str = "/usr/bin/python3";
const SERVER_SCRIPT: &str = "./agent-parity-mcp.py";
const HOOK: &str = "/bin/true";

struct Project {
    manager: Manager,
    path: std::ffi::OsString,
}

impl Project {
    fn new(path: std::ffi::OsString, hub_config: &str) -> Self {
        let manager = Manager::create(true);
        let project = &manager.project;
        fs::create_dir_all(project.join(".hub/mcp")).unwrap();
        fs::write(project.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        fs::write(project.join(".hub/.gitignore"), "/local/\n").unwrap();
        fs::write(project.join("hub.yml"), hub_config).unwrap();
        // Keep host MCP checks confined to the deliberately seeded server.
        fs::write(
            project.join(".hub/mcp/hub.yml"),
            "schema_version: 1\nenabled: false\nconnection: {transport: stdio, command: hub, args: [mcp, serve]}\n",
        )
        .unwrap();
        fs::write(
            project.join(format!(".hub/mcp/{SERVER}.yml")),
            format!(
                "schema_version: 1\nagents: [claude, codex]\nconnection: {{transport: stdio, command: {SERVER_COMMAND}, args: ['{SERVER_SCRIPT}']}}\nhooks:\n  - agents: [claude, codex]\n    events: [pre_tool_use]\n    matcher: '.*'\n    command: '{HOOK}'\n"
            ),
        )
        .unwrap();
        fs::write(
            project.join(SERVER_SCRIPT),
            include_str!("../../fixtures/agent-parity-mcp.py"),
        )
        .unwrap();
        Self { manager, path }
    }

    fn home(&self) -> &Path {
        self.manager.home.as_deref().unwrap()
    }

    fn command(&self, executable: &str) -> Command {
        let mut command = isolated_command(executable, self.home(), &self.path);
        command.envs(scope_env(&self.manager.root));
        command
    }

    fn initialize(&self) {
        git::initialize_using(&self.manager.project, || self.command("/usr/bin/git"));
    }

    fn install_host_fixtures(&mut self, scripts: [&str; 2]) {
        let tools = self.home().join("bin");
        fs::create_dir(&tools).unwrap();
        for (kind, script) in KINDS.into_iter().zip(scripts) {
            let path = tools.join(kind);
            fs::write(&path, script).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        self.path =
            std::env::join_paths([tools.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
                .unwrap();
    }

    fn mcp(&self, cwd: &Path) -> Client {
        Client::start_command(
            &self.manager.root,
            cwd,
            self.command(env!("CARGO_BIN_EXE_hub")),
        )
    }

    fn setup(&self) {
        self.setup_at(&self.manager.project);
    }

    fn setup_at(&self, checkout: &Path) {
        let output = self
            .command(env!("CARGO_BIN_EXE_hub"))
            .current_dir(checkout)
            .args([
                "--json", "setup", "--agent", "claude", "--agent", "codex", "--yes",
            ])
            .output()
            .unwrap();
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.status.success(), "{reply}");
        assert_eq!(reply["data"]["applied"], true, "{reply}");
    }

    fn create(&self, name: &str, expected_setup: &str) -> PathBuf {
        self.create_from(name, expected_setup, json!({"from":"HEAD"}))
    }

    fn create_from(&self, name: &str, expected_setup: &str, mut selection: Value) -> PathBuf {
        let mut client = self.mcp(&self.manager.project);
        let path = self.manager.project.with_file_name(name);
        selection["name"] = json!(name);
        selection["path"] = json!(path);
        selection["no_fetch"] = json!(true);
        let created = client.call("workspace_create", selection);
        assert_eq!(created["ok"], true, "{created}");
        let created = git::settled(&self.manager, created);
        let workspace = &created["data"]["workspace"];
        assert_eq!(
            created["data"]["preparation"]["outcome"], "ready",
            "{created}"
        );
        assert_eq!(
            workspace["agent_setup"]["status"], expected_setup,
            "{created}"
        );
        assert!(client.close().success());
        path
    }
}

/// Require the seeded hook in each document before considering equality.
fn has_fixture_hook(hooks: &Value) -> bool {
    hooks["PreToolUse"].as_array().is_some_and(|groups| {
        groups.iter().any(|group| {
            group["matcher"] == ".*"
                && group["hooks"].as_array().is_some_and(|commands| {
                    commands
                        .iter()
                        .any(|command| command["type"] == "command" && command["command"] == HOOK)
                })
        })
    })
}

fn read_json(root: &Path, relative: &str) -> Value {
    let file = root.join(relative);
    let bytes = fs::read(&file).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    serde_json::from_slice(&bytes).unwrap_or_else(|error| panic!("{}: {error}", file.display()))
}

fn publication(root: &Path) -> (Value, String, [Value; 2]) {
    let claude = read_json(root, ".mcp.json")["mcpServers"].take();
    assert_eq!(claude.as_object().unwrap().len(), 1, "{root:?}: {claude}");
    assert_eq!(claude[SERVER]["command"], SERVER_COMMAND, "{root:?}");
    assert_eq!(claude[SERVER]["args"], json!([SERVER_SCRIPT]), "{root:?}");

    let codex = fs::read_to_string(root.join(".codex/config.toml"))
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    let servers = codex["mcp_servers"].as_table().unwrap();
    assert_eq!(servers.len(), 1, "{root:?}: {servers}");
    let fixture = &servers[SERVER];
    assert_eq!(
        fixture["command"].as_str(),
        Some(SERVER_COMMAND),
        "{root:?}"
    );
    let args = fixture["args"].as_array().unwrap();
    assert_eq!(args.len(), 1, "{root:?}");
    assert_eq!(
        args.get(0).and_then(toml_edit::Value::as_str),
        Some(SERVER_SCRIPT)
    );

    let hooks = [".claude/settings.local.json", ".codex/hooks.json"].map(|relative| {
        let hooks = read_json(root, relative)["hooks"].take();
        assert!(
            has_fixture_hook(&hooks),
            "{root:?}/{relative} missing {HOOK}: {hooks}"
        );
        hooks
    });
    (claude, servers.to_string(), hooks)
}

fn assert_publication_parity(main: &Path, checkout: &Path) {
    // The seeded command is absolute and its script is checkout-relative, so
    // both native files must preserve the same literal command and argument.
    assert_eq!(publication(main), publication(checkout));
}

#[test]
fn workspace_agent_tool_parity() {
    let mut project = Project::new("/usr/bin:/bin".into(), "version: 2\n");
    let launched = project.home().join("agent-launched");
    let script = format!("#!/bin/sh\ntouch '{}'\n", launched.display());
    project.install_host_fixtures([&script, &script]);
    project.initialize();

    let unready = project.create("unconfigured", "project_review_required");
    let mut client = project.mcp(&unready);
    for kind in KINDS {
        let refused = client.call(
            "agent_start",
            json!({"kind":kind,"prompt":"Check workspace parity"}),
        );
        assert_eq!(refused["error"]["code"], "workspace_not_ready", "{refused}");
        assert_eq!(
            refused["error"]["context"]["reason"], "project_review_required",
            "{refused}"
        );
        assert_eq!(
            refused["error"]["context"]["next"]["arguments"]["project"],
            json!(unready)
        );
        assert!(refused["data"]["execution"].is_null(), "{refused}");
    }
    let listed = client.call("agent_list", json!({}));
    assert_eq!(listed["data"]["agents"], json!([]), "{listed}");
    let processes = client.call("process_list", json!({}));
    assert_eq!(processes["data"]["items"], json!([]), "{processes}");
    assert!(client.close().success());
    assert!(!launched.exists(), "an unconfigured agent was launched");

    project.setup();
    let checkout = project.create("configured", "configured");
    assert_publication_parity(&project.manager.project, &checkout);
}

#[test]
fn a_codex_checkout_publishes_hub_workspace_task_access() {
    let project = Project::new("/usr/bin:/bin".into(), "version: 2\n");
    // Exercise the built-in publication used by projects without a Hub override.
    fs::remove_file(project.manager.project.join(".hub/mcp/hub.yml")).unwrap();
    project.initialize();
    project.setup();
    let checkout = project.create("task-access", "configured");
    let codex = fs::read_to_string(checkout.join(".codex/config.toml"))
        .unwrap()
        .parse::<DocumentMut>()
        .unwrap();
    let hub = &codex["mcp_servers"]["hub"];
    assert_eq!(hub["command"].as_str(), Some("hub"));
    assert_eq!(
        hub["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect::<Vec<_>>(),
        ["mcp", "serve"]
    );

    let mut client = project.mcp(&checkout);
    let task = client.call("task_show", json!({"section":"summary"}));
    assert_eq!(task["ok"], true, "{task}");
    let note = client.call(
        "task_note_add",
        json!({"if_revision":task["data"]["revision"], "text":"Workspace task access verified"}),
    );
    assert_eq!(note["ok"], true, "{note}");
    let task = client.call("task_show", json!({"section":"summary"}));
    assert_eq!(task["data"]["notes"][0]["id"], note["data"]["id"]);
    assert_eq!(
        task["data"]["notes"][0]["text"],
        "Workspace task access verified"
    );
    assert!(client.close().success());
}

#[cfg(target_os = "macos")]
#[test]
fn cli_and_mcp_render_a_macos_manager_connection_denial() {
    let project = Project::new("/usr/bin:/bin".into(), "version: 2\n");
    project.initialize();
    project.setup();
    let checkout = project.create("task-denial", "configured");
    let args = ["--json", "task", "show"];
    let normal = project
        .command(env!("CARGO_BIN_EXE_hub"))
        .current_dir(&checkout)
        .args(args)
        .output()
        .unwrap();
    assert!(normal.status.success(), "{normal:?}");
    let task: Value = serde_json::from_slice(&normal.stdout).unwrap();
    let revision = &task["data"]["revision"];

    let denied_hub = || {
        let mut command = project.command("/usr/bin/sandbox-exec");
        command
            .current_dir(&checkout)
            .args(["-p", "(version 1) (allow default) (deny network-outbound)"])
            .arg(env!("CARGO_BIN_EXE_hub"));
        command
    };
    let denied = denied_hub().args(args).output().unwrap();
    assert_eq!(denied.status.code(), Some(1), "{denied:?}");
    let reply: Value = serde_json::from_slice(&denied.stdout).unwrap();
    assert_eq!(reply["error"]["code"], "io_error", "{reply}");
    let context = &reply["error"]["context"];
    assert_eq!(context["request_sent"], false, "{reply}");
    let cause = std::io::Error::from_raw_os_error(nix::errno::Errno::EPERM as i32);
    let neutral =
        format!("OS denied access to the Hub manager before sending the request: {cause}");
    let guidance = context["message"].as_str().unwrap();
    assert!(guidance.starts_with(&neutral), "{reply}");
    assert!(guidance.contains("task_show and task_note_add"), "{reply}");
    assert!(guidance.contains("retry from the same checkout"), "{reply}");

    let denied = denied_hub().args(["task", "show"]).output().unwrap();
    assert_eq!(denied.status.code(), Some(1), "{denied:?}");
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains(guidance),
        "{denied:?}"
    );

    let mut client = Client::start_command(&project.manager.root, &checkout, denied_hub());
    let read = client.call("task_show", json!({"section":"summary"}));
    let write = client.call(
        "task_note_add",
        json!({"if_revision":revision,"text":"This note must not be sent"}),
    );
    for reply in [read, write] {
        assert_eq!(reply["ok"], false, "{reply}");
        assert_eq!(reply["error"]["code"], "io_error", "{reply}");
        assert_eq!(
            reply["error"]["context"],
            json!({"code":"io_error","message":neutral,"request_sent":false}),
            "{reply}"
        );
    }
    assert!(client.close().success());

    let mut client = project.mcp(&checkout);
    let task = client.call("task_show", json!({"section":"summary"}));
    assert_eq!(&task["data"]["revision"], revision, "{task}");
    assert!(client.close().success());
}

#[test]
fn workspace_agent_tool_parity_ignores_foreign_git_selectors() {
    let foreign = TempDir::new_in(short_parent()).unwrap();
    let git_dir = foreign.path().join("foreign.git");
    let index = foreign.path().join("foreign-index");
    let output = Command::new(std::env::current_exe().unwrap())
        .env("GIT_DIR", &git_dir)
        .env("GIT_WORK_TREE", foreign.path())
        .env("GIT_INDEX_FILE", &index)
        .args([
            "--exact",
            "workspaces::agent_parity::workspace_agent_tool_parity",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("test result: ok. 1 passed;")),
        "expected the exact parity test to run once: {stdout}"
    );
    assert!(!git_dir.exists());
    assert!(!index.exists());
}
