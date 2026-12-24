//! `hub setup` through the actual Hub executable: reviews, refusals, terminal
//! confirmation, unfinished publications and marker creation. The library
//! tests cover publication effects.

use assert_cmd::Command;
use assert_fs::TempDir;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const SOURCE: &str = "# Preserve this comment\nschema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth:\n    owner: hub\n    method: oauth\n";
/// The same server with each agent's own preregistered OAuth client.
const NATIVE_SOURCE: &str = "# Preserve this comment\nschema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth:\n    owner: native\n    method: oauth\n    client_id: '123.456'\n    callback_url: http://localhost:3118/callback\n    callback_port: 3118\n";

struct TestProject {
    _temp: TempDir,
    project: PathBuf,
    home: PathBuf,
}

impl TestProject {
    fn new() -> Self {
        // Setup registers the folder through a manager, whose socket path under
        // the Hub directory must fit; a platform temporary folder can be too long.
        let temp = if cfg!(unix) {
            TempDir::new_in("/tmp")
        } else {
            TempDir::new()
        }
        .expect("create setup fixture");
        let directory = temp.path().canonicalize().unwrap();
        let project = directory.join("project");
        let home = directory.join("home");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&home).unwrap();
        Self {
            _temp: temp,
            project,
            home,
        }
    }

    fn path(&self) -> &Path {
        &self.project
    }
}

/// A configured project whose developer set up Claude Code and Codex.
fn fixture() -> TestProject {
    let root = unchosen();
    choose(&root, &["claude", "codex"]);
    root
}

/// A configured project, as cloned: no agents are set up yet.
fn unchosen() -> TestProject {
    let root = TestProject::new();
    fs::create_dir_all(root.path().join(".hub/mcp")).expect("create source directory");
    fs::write(root.path().join(".hub/config.yml"), "schema_version: 1\n")
        .expect("write project configuration");
    fs::write(root.path().join(".hub/mcp/acme.yml"), SOURCE).expect("write server source");
    root
}

/// Record `agents` as this checkout's choice, where `hub setup` records it.
fn choose(root: &TestProject, agents: &[&str]) {
    let state = root.path().join(".hub/local/agent-config");
    fs::create_dir_all(&state).expect("create the state folder");
    let receipts = json!({"schema_version":1,"next_sequence":1,"agents":agents,"entries":{}});
    fs::write(state.join("receipts.json"), receipts.to_string()).expect("record the choice");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [root.path().join(".hub/local"), state.clone()] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .expect("restrict the state folder");
        }
        fs::set_permissions(
            state.join("receipts.json"),
            fs::Permissions::from_mode(0o600),
        )
        .expect("restrict the receipts");
    }
}

/// Hub at `root`, with a test-owned user folder and no installed agents.
fn command(root: &TestProject, args: &[&str]) -> Command {
    let mut command = raw_command(root, args);
    if args.first() == Some(&"setup") {
        command.arg("--details");
    }
    command
}

fn raw_command(root: &TestProject, args: &[&str]) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("hub"));
    command
        .arg("--project")
        .arg(root.path())
        .args(args)
        .env("HOME", &root.home)
        .env("XDG_CONFIG_HOME", root.home.join(".config"))
        .env("CLAUDE_CONFIG_DIR", root.home.join(".claude"))
        .env("CODEX_HOME", root.home.join(".codex"))
        .env("PATH", root.path().join("no-agents"))
        .env("HUB_TEST_USER_DIR", root.path().join("user"))
        .env("HUB_TEST_CREDENTIAL_STORE", "memory");
    command
}

#[cfg(unix)]
#[test]
fn setup_missing_home_reports_the_exact_path() {
    let root = unchosen();
    let missing = root.home.join("missing-home");
    let output = command(
        &root,
        &["setup", "--agent", "claude", "--dry-run", "--json"],
    )
    .env("HOME", &missing)
    .assert()
    .failure()
    .get_output()
    .clone();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let message = value["error"]["context"]["message"].as_str().unwrap();
    assert!(message.contains(missing.to_str().unwrap()), "{value}");
    assert!(message.contains("home directory"), "{value}");
    assert!(!missing.exists(), "a dry-run must not create the home");
}

#[cfg(unix)]
#[test]
fn isolated_user_scope_setup_stays_in_the_test_home() {
    let root = TestProject::new();
    let home = &root.home;
    fs::create_dir_all(home.join(".hub/mcp")).unwrap();
    // Hub's server reads approvals only from the project marker.
    fs::write(
        home.join(".hub/config.yml"),
        "schema_version: 1\napprovals: {acme_missing: ask}\n",
    )
    .unwrap();
    fs::write(home.join(".hub/mcp/acme.yml"), SOURCE).unwrap();
    let setup = |mode: &str| {
        let mut command = Command::new(assert_cmd::cargo::cargo_bin!("hub"));
        command
            .args([
                "setup", "--scope", "user", "--agent", "codex", "--json", mode,
            ])
            .current_dir(root.path())
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("PATH", root.path().join("no-agents"))
            .env("HUB_TEST_USER_DIR", root.path().join("user"))
            .env("HUB_TEST_CREDENTIAL_STORE", "memory");
        command
    };
    // Check the selected folder before anything can be written.
    let preview = json(setup("--dry-run").assert().success().get_output());
    assert_eq!(preview["data"]["root"], json!(home), "{preview}");
    setup("--yes").assert().success();
    let codex = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex.contains("[mcp_servers.acme]"), "{codex}");
    // Without `hub` on PATH, the entry names the running executable.
    assert!(codex.contains("/hub mcp auth headers"), "{codex}");
    assert!(home.join(".hub/agent-config/receipts.json").exists());

    // Isolation refuses a missing test home, and an agent home in the real one.
    let refused = |mut command: Command| {
        let output = command.assert().failure().get_output().clone();
        json(&output)["error"].to_string()
    };
    let mut homeless = setup("--dry-run");
    homeless.env_remove("HOME");
    let error = refused(homeless);
    assert!(error.contains("set HOME"), "{error}");
    let account = nix::unistd::User::from_uid(nix::unistd::getuid())
        .unwrap()
        .unwrap();
    let mut outside = setup("--dry-run");
    outside.env("CODEX_HOME", account.dir.join(".codex"));
    let error = refused(outside);
    assert!(error.contains("agent home variable"), "{error}");
}

#[test]
fn setup_dry_run_tolerates_missing_optional_configuration_directories() {
    for variable in ["XDG_CONFIG_HOME", "CLAUDE_CONFIG_DIR", "HUB_TEST_USER_DIR"] {
        let root = unchosen();
        let missing = root.home.join(format!("missing-{variable}"));
        command(
            &root,
            &["setup", "--agent", "claude", "--dry-run", "--json"],
        )
        .env(variable, &missing)
        .assert()
        .success();
        assert!(
            !missing.exists(),
            "{variable}: dry-run created its directory"
        );
    }
}

fn json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("one JSON result")
}

fn assert_setup_rows(entries: &[Value], servers: &[&str], registration_destinations: &[&str]) {
    let mut trace_rows = 0;
    for (destination, host) in [(".mcp.json", "claude"), (".codex/config.toml", "codex")] {
        if registration_destinations.contains(&destination) {
            trace_rows += assert_trace_hook_rows(entries, host, "add");
        }
    }
    assert_eq!(
        entries.len(),
        servers.len() * (registration_destinations.len() + 1) + trace_rows,
        "{entries:?}"
    );
    assert!(entries.iter().all(|entry| entry["action"] == "add"));
    for &server in servers {
        for &destination in registration_destinations {
            assert!(
                entries
                    .iter()
                    .any(|entry| entry["destination"] == destination
                        && entry["server"] == server
                        && entry["alias"] == server
                        && entry["connection_approval"].is_null()),
                "missing {server} registration in {destination}: {entries:?}"
            );
        }
        assert!(
            entries.iter().any(
                |entry| entry["destination"] == ".claude/settings.local.json"
                    && entry["server"] == server
                    && entry["alias"] == server
                    && entry["surfaces"] == json!(["claude"])
                    && entry["connection_approval"] == true
                    && entry["entry"] == true
            ),
            "missing Claude Code connection approval for {server}: {entries:?}"
        );
    }
}

/// Trace callbacks are reviewed hook entries, not connection approvals.
fn assert_trace_hook_rows(entries: &[Value], host: &str, action: &str) -> usize {
    let group = json!({"hooks":[{
        "type":"command", "command":format!("hub __trace-hook {host}"), "timeout":5
    }]})
    .to_string();
    let hooks = entries
        .iter()
        .filter(|entry| entry["alias"] == group)
        .collect::<Vec<_>>();
    let expected = if cfg!(target_os = "macos") {
        if host == "claude" { 10 } else { 8 }
    } else {
        0
    };
    assert_eq!(hooks.len(), expected, "{entries:?}");
    let destination = if host == "claude" {
        ".claude/settings.local.json"
    } else {
        ".codex/hooks.json"
    };
    assert!(
        hooks.iter().all(|entry| entry["action"] == action
            && entry["destination"] == destination
            && entry["server"] == "hub"
            && entry["surfaces"] == json!([host])
            && entry["connection_approval"].is_null()
            && entry["entry"] == true),
        "{entries:?}"
    );
    expected
}

fn assert_codex_setup_rows(entries: &[Value], action: &str) {
    let trace_rows = assert_trace_hook_rows(entries, "codex", action);
    assert_eq!(entries.len(), 2 + trace_rows, "{entries:?}");
    for server in ["acme", "hub"] {
        assert!(
            entries.iter().any(|entry| entry["action"] == action
                && entry["destination"] == ".codex/config.toml"
                && entry["server"] == server
                && entry["alias"] == server
                && entry["surfaces"] == json!(["codex"])
                && entry["connection_approval"].is_null()),
            "{entries:?}"
        );
    }
}

fn isolated_command(root: &TestProject, home: &TempDir, args: &[&str]) -> Command {
    let mut command = raw_command(root, args);
    command.env("HOME", home.path());
    command.env("XDG_CONFIG_HOME", home.path().join(".config"));
    command.env("CLAUDE_CONFIG_DIR", home.path().join(".claude"));
    command.env("CODEX_HOME", home.path().join(".codex"));
    command.env("HUB_TEST_USER_DIR", home.path().join("hub"));
    command
}
mod simple;

#[cfg(target_os = "macos")]
#[test]
fn workspace_setup_does_not_offer_claude_profile_writes() {
    let project = fixture();
    let user_state = tempfile::tempdir_in("/private/tmp").unwrap();
    let reply = json(
        command(&project, &["setup", "--json", "--yes"])
            .env("HUB_TEST_USER_DIR", user_state.path())
            .assert()
            .success()
            .get_output(),
    );
    assert_eq!(reply["data"]["applied"], true, "{reply}");
    let receipts: Value = serde_json::from_slice(
        &fs::read(project.path().join(".hub/local/agent-config/receipts.json")).unwrap(),
    )
    .unwrap();
    assert!(receipts["workspace_approval"].is_string(), "{receipts}");
    assert!(receipts.get("claude_workspace_trust").is_none());

    let preview = json(
        command(&project, &["setup", "--json", "--dry-run"])
            .env("HUB_TEST_USER_DIR", user_state.path())
            .assert()
            .success()
            .get_output(),
    );
    assert!(
        preview["data"]
            .get("approve_claude_workspace_trust")
            .is_none(),
        "{preview}"
    );
}

#[test]
fn setup_details_publish_allowances_without_a_catalog() {
    let root = fixture();
    let folder = root.path().join("alternate config");
    let marker = folder.join("config.yml");
    fs::create_dir_all(folder.join("mcp")).unwrap();
    fs::write(&marker, "schema_version: 1\n").unwrap();
    fs::write(
        folder.join("mcp/acme.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp}\npermissions: {tools: {search: allow}}\n",
    )
    .unwrap();

    let setup = |details| {
        let mut command = raw_command(&root, &["setup", "--dry-run", "--json"]);
        command.arg("--agent-config").arg(&marker);
        if details {
            command.arg("--details");
        }
        json(command.assert().success().get_output())
    };
    let compact = setup(false);
    assert!(
        compact["data"]["permission_notices"]
            .to_string()
            .contains("acme: confirm Allow for 1 named tool"),
        "{compact}"
    );
    assert!(compact["data"].get("deferred_allowances_total").is_none());
    let detailed = setup(true);
    let data = &detailed["data"];
    assert!(data.get("deferred_allowances").is_none(), "{detailed}");
    assert!(
        data["entries"].as_array().unwrap().iter().any(|entry| {
            entry["destination"] == ".claude/settings.local.json"
                && entry["alias"] == "mcp__acme__search"
        }),
        "{detailed}"
    );
    assert!(data["files"].to_string().contains(".codex/config.toml"));
}

#[test]
fn setup_dry_run_reviews_passthrough_entries_without_writing_or_starting_a_manager() {
    let root = fixture();
    let state = root.path().join(".hub/local/agent-config");
    let receipts = fs::read(state.join("receipts.json")).unwrap();
    let preview = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .success();
    let preview = json(preview.get_output());
    assert_eq!(preview["version"], 2);
    assert_eq!(preview["data"]["applied"], false);
    assert_eq!(preview["data"]["local_layer"], "absent");
    assert_eq!(preview["data"]["agent_choice"], "recorded");
    let entries = preview["data"]["entries"].as_array().unwrap();
    assert_setup_rows(
        entries,
        &["acme", "hub"],
        &[".mcp.json", ".codex/config.toml"],
    );
    let claude = entries
        .iter()
        .find(|entry| entry["destination"] == ".mcp.json" && entry["server"] == "acme")
        .unwrap();
    assert_eq!(claude["entry"]["type"], "http");
    assert_eq!(claude["entry"]["headersHelper"], "hub mcp auth headers");
    assert!(
        claude["entry"]["url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:4850/p/")
    );
    assert!(!root.path().join(".mcp.json").exists());
    assert!(!root.path().join(".codex/config.toml").exists());
    assert!(!root.path().join(".claude/settings.local.json").exists());
    assert_eq!(fs::read(state.join("receipts.json")).unwrap(), receipts);
    assert!(!state.join("operations").exists());
    assert!(!root.path().join("user").exists());
}

#[test]
fn setup_reads_the_grouped_or_selected_source_tree_and_keeps_receipts_in_place() {
    let root = TestProject::new();
    let grouped = root.path().join(".config/hub");
    fs::create_dir_all(grouped.join("mcp")).unwrap();
    fs::write(grouped.join("config.yml"), "schema_version: 1\n").unwrap();
    fs::write(grouped.join("mcp/acme.yml"), SOURCE).unwrap();
    // Publication receipts stay under .hub/local whatever tree holds sources.
    choose(&root, &["claude"]);
    let receipts_path = root.path().join(".hub/local/agent-config/receipts.json");
    let receipts = fs::read(&receipts_path).unwrap();
    let preview = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .success();
    let preview = json(preview.get_output());
    assert_eq!(preview["data"]["agent_choice"], "recorded");
    assert_eq!(
        preview["data"]["sources"],
        json!({"marker":".config/hub/config.yml","shadowed":[]})
    );
    let entries = preview["data"]["entries"].as_array().unwrap();
    assert_setup_rows(entries, &["acme", "hub"], &[".mcp.json"]);

    // An explicit marker replaces both defaults; another tree is never merged.
    let other = root.path().join("agents");
    fs::create_dir_all(other.join("mcp")).unwrap();
    fs::write(other.join("config.yml"), "schema_version: 1\n").unwrap();
    fs::write(other.join("mcp/docs.yml"), SOURCE).unwrap();
    let marker = other.join("config.yml");
    let preview = command(
        &root,
        &[
            "setup",
            "--dry-run",
            "--json",
            "--agent-config",
            marker.to_str().unwrap(),
        ],
    )
    .assert()
    .success();
    let preview = json(preview.get_output());
    assert_eq!(preview["data"]["agent_choice"], "recorded");
    assert_eq!(preview["data"]["sources"]["marker"], "agents/config.yml");
    assert_eq!(
        preview["data"]["sources"]["shadowed"],
        json!([".config/hub/config.yml"])
    );
    let entries = preview["data"]["entries"].as_array().unwrap();
    assert_setup_rows(entries, &["docs", "hub"], &[".mcp.json"]);
    assert_eq!(fs::read(&receipts_path).unwrap(), receipts);

    // A malformed selected marker refuses rather than using a default tree.
    fs::write(&marker, "schema_version: [").unwrap();
    command(
        &root,
        &[
            "setup",
            "--dry-run",
            "--json",
            "--agent-config",
            marker.to_str().unwrap(),
        ],
    )
    .assert()
    .failure()
    .stdout(predicates::str::contains("agents/config.yml"));
}

#[test]
fn setup_without_yes_refuses_new_integrations_without_writes() {
    let root = fixture();
    let refused = command(&root, &["setup", "--json"]).assert().code(2);
    let refused = json(refused.get_output());
    assert_eq!(
        refused["error"]["code"],
        "agent_setup_confirmation_required"
    );
    assert!(!root.path().join(".mcp.json").exists());
    assert!(
        !root
            .path()
            .join(".hub/local/agent-config/operations")
            .exists()
    );
    assert_eq!(
        fs::read_to_string(root.path().join(".hub/mcp/acme.yml")).unwrap(),
        SOURCE
    );
}

/// Run a configuration command on a pseudo-terminal, answer confirmation with
/// `keys` and return its exit status and visible output.
#[cfg(unix)]
fn confirm_in_terminal(
    root: &TestProject,
    home: &std::path::Path,
    keys: &str,
    arguments: &[&str],
    prompt: &str,
) -> (i32, String) {
    confirm_path_in_terminal(root.path(), home, keys, arguments, prompt)
}

#[cfg(unix)]
pub(super) fn confirm_path_in_terminal(
    root: &std::path::Path,
    home: &std::path::Path,
    keys: &str,
    arguments: &[&str],
    prompt: &str,
) -> (i32, String) {
    confirm_path_in_terminal_with(root, home, keys, arguments, prompt, |_| {})
}

#[cfg(unix)]
pub(super) fn confirm_path_in_terminal_with(
    root: &std::path::Path,
    home: &std::path::Path,
    keys: &str,
    arguments: &[&str],
    prompt: &str,
    configure: impl FnOnce(&mut std::process::Command),
) -> (i32, String) {
    confirm_paths_in_terminal_with(root, home, keys, arguments, &[prompt], configure)
}

#[cfg(unix)]
pub(super) fn confirm_paths_in_terminal_with(
    root: &std::path::Path,
    home: &std::path::Path,
    keys: &str,
    arguments: &[&str],
    prompts: &[&str],
    configure: impl FnOnce(&mut std::process::Command),
) -> (i32, String) {
    let steps: Vec<(&str, &str)> = prompts.iter().map(|prompt| (*prompt, keys)).collect();
    confirm_steps_in_terminal_with(root, home, arguments, &steps, configure)
}

#[cfg(unix)]
fn confirm_steps_in_terminal(
    root: &TestProject,
    home: &std::path::Path,
    arguments: &[&str],
    steps: &[(&str, &str)],
) -> (i32, String) {
    confirm_steps_in_terminal_with(root.path(), home, arguments, steps, |_| {})
}

#[cfg(unix)]
fn confirm_steps_in_terminal_with(
    root: &std::path::Path,
    home: &std::path::Path,
    arguments: &[&str],
    steps: &[(&str, &str)],
    configure: impl FnOnce(&mut std::process::Command),
) -> (i32, String) {
    let script = r"
import json,os,pty,select,subprocess,sys,time,termios,fcntl,struct,re
master,slave=pty.openpty()
fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',40,120,0,0))
child=subprocess.Popen([sys.argv[1],'--project',sys.argv[2]]+sys.argv[5:],
    stdin=slave,stdout=slave,stderr=slave,start_new_session=True,
    env=dict(os.environ,TERM='xterm-256color',NO_COLOR='1',HOME=sys.argv[3],
        XDG_CONFIG_HOME=os.path.join(sys.argv[3],'.config'),
        CLAUDE_CONFIG_DIR=os.path.join(sys.argv[3],'.claude'),CODEX_HOME=os.path.join(sys.argv[3],'.codex')))
output=b''
def pump():
    global output
    if select.select([master],[],[],0.1)[0]:
        try: chunk=os.read(master,65536)
        except OSError: return
        output+=chunk
        for _ in range(chunk.count(b'\x1b[6n')): os.write(master,b'\x1b[2;1R')
def visible():
    return re.sub(rb'\x1b\[[0-9;?]*[A-Za-z]',b'',output)
deadline=time.monotonic()+20
for prompt,keys in json.loads(sys.argv[4]):
    prompt=re.sub(rb'\s+',b'',prompt.encode())
    while prompt not in re.sub(rb'\s+',b'',visible()):
        assert child.poll() is None and time.monotonic()<deadline,output.decode(errors='replace')
        pump()
    os.write(master,keys.encode().decode('unicode_escape').encode())
while child.poll() is None:
    assert time.monotonic()<deadline,output.decode(errors='replace')
    pump()
pump()
sys.stdout.write(str(child.returncode)+'\n'+visible().decode(errors='replace'))
";
    let mut command = std::process::Command::new("python3");
    configure(&mut command);
    let output = command
        .args(["-c", script])
        .arg(assert_cmd::cargo::cargo_bin!("hub"))
        .arg(root)
        .arg(home)
        .arg(json!(steps).to_string())
        .args(arguments)
        .output()
        .expect("run the terminal fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let (status, rest) = text.split_once('\n').unwrap_or((&text, ""));
    (status.trim().parse().unwrap_or(-1), rest.to_owned())
}

#[cfg(unix)]
#[test]
fn terminal_confirmation_applies_and_cancel_changes_nothing() {
    let root = fixture();
    let home = TempDir::new().unwrap();
    let home = home.path().canonicalize().unwrap();
    // Escape at the agent picker or at confirmation picks Cancel: nothing is written.
    let (status, _) = confirm_steps_in_terminal(
        &root,
        &home,
        &["setup", "--select"],
        &[("Choose your agents", "\\x1b")],
    );
    assert_eq!(status, 130);
    assert!(!root.path().join(".mcp.json").exists());
    let (status, _) = confirm_steps_in_terminal(
        &root,
        &home,
        &["setup", "--select"],
        &[
            ("Choose your agents", "\\r"),
            ("Set up these agents?", "\\x1b"),
        ],
    );
    assert_eq!(status, 130);
    assert!(!root.path().join(".mcp.json").exists());
    // Enter keeps the saved agents; Down then Enter chooses "Apply reviewed changes".
    let (status, output) = confirm_steps_in_terminal(
        &root,
        &home,
        &["setup", "--select"],
        &[
            ("Choose your agents", "\\r"),
            ("Set up these agents?", "\\x1b[B\\r"),
        ],
    );
    assert_eq!(status, 0, "{output}");
    let config: Value =
        serde_json::from_slice(&fs::read(root.path().join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(
        config["mcpServers"]["acme"]["headersHelper"],
        "hub mcp auth headers"
    );
    assert!(
        root.path()
            .join(".hub/local/agent-config/receipts.json")
            .exists()
    );
    // Destination locks live in this test's home, not the developer's.
    assert!(home.join("Library").exists() || home.join(".config").exists());
}

#[cfg(unix)]
#[test]
fn own_server_tool_approval_requires_a_terminal_and_uses_the_bundled_catalog() {
    let root = fixture();
    let home = TempDir::new().unwrap();
    let home = home.path().canonicalize().unwrap();
    let define = ["mcp", "setup", "--agent", "hub", "--approve-tool", "status"];
    let mut unattended = define.to_vec();
    unattended.extend(["--yes", "--json"]);
    let failed = raw_command(&root, &unattended).assert().failure();
    let error = json(failed.get_output());
    assert!(
        error["error"]["context"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("Tool approvals need review")),
        "{error}"
    );
    assert!(!root.path().join(".hub/mcp/hub.yml").exists());
    let (code, shown) = confirm_in_terminal(
        &root,
        &home,
        "\\x1b[B\\r",
        &define,
        "Apply reviewed changes",
    );
    assert_eq!(code, 0, "{shown}");
    assert!(
        shown.contains("Run without asking (hub): status"),
        "{shown}"
    );
    let preview = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .success();
    assert!(
        json(preview.get_output())["data"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["server"] == "hub" && entry["action"] == "add")
    );
    let (code, shown) = confirm_steps_in_terminal(
        &root,
        &home,
        &["setup", "--select"],
        &[
            ("Choose your agents", "\\r"),
            ("Apply reviewed changes", "\\x1b[B\\r"),
        ],
    );
    assert_eq!(code, 0, "{shown}");
    let config = fs::read_to_string(root.path().join(".codex/config.toml")).unwrap();
    let config = config.parse::<toml_edit::DocumentMut>().unwrap();
    assert_eq!(
        config["mcp_servers"]["hub"]["tools"]["status"]["approval_mode"].as_str(),
        Some("approve"),
        "{config}"
    );
}

#[test]
fn managed_auth_setup_yes_refuses_pending_tool_approvals() {
    let root = fixture();
    let definition = root.path().join(".hub/mcp/acme.yml");
    let approved = format!(
        "{SOURCE}targets: {{codex: {{alias: acme-personal}}}}\npermissions:\n  default: allow\n"
    );
    fs::write(&definition, &approved).unwrap();
    let list = root.path().join("catalog.json");
    fs::write(
        &list,
        json!([{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}]).to_string(),
    )
    .unwrap();
    command(
        &root,
        &[
            "mcp",
            "catalog",
            "import",
            "acme",
            "--from",
            list.to_str().unwrap(),
        ],
    )
    .assert()
    .success();
    let refused = command(
        &root,
        &["mcp", "auth", "setup", "acme-personal", "--yes", "--json"],
    )
    .assert()
    .failure();
    let error = json(refused.get_output());
    assert!(error["error"]["context"]["message"].as_str().is_some_and(|message| message.contains("Hook and tool permission changes need review")), "{error}");
    assert_eq!(fs::read_to_string(definition).unwrap(), approved);
    assert!(!root.path().join(".mcp.json").exists());
}

/// An interrupted publication whose entry was edited by hand: setup reviews
/// the changed entry without its value, refuses without a terminal, and
/// discards the publication only after confirmation, keeping the edit.
#[cfg(unix)]
#[test]
fn an_unfinished_publication_with_an_edited_entry_is_discarded_after_terminal_confirmation() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture();
    let home = TempDir::new().unwrap();
    let home = home.path().canonicalize().unwrap();
    let id = "0123456789abcdef0123456789abcdef";
    for directory in [
        ".hub/local",
        ".hub/local/agent-config",
        ".hub/local/agent-config/operations",
    ] {
        let path = root.path().join(directory);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let accepted = json!({"command":"acme","env":{"ACME_VALUE":"accepted-fixture-value"}});
    let edited = json!({"command":"acme","env":{"ACME_VALUE":"private-fixture-value"}});
    fs::write(
        root.path().join(".mcp.json"),
        json!({"mcpServers":{"acme":edited}}).to_string(),
    )
    .unwrap();
    let operation = json!({"schema_version":1,"id":id,"sequence":1,"state":"recovery_required",
        "catalog":"fixture","sources":"fixture","effects":[{
            "destination":".mcp.json","key":["mcpServers"],"alias":"acme","format":"json",
            "before":null,"desired":accepted,"done":true
        }],"receipts":{"schema_version":1,"next_sequence":2,"entries":{}}});
    let journal = root
        .path()
        .join(format!(".hub/local/agent-config/operations/{id}.json"));
    fs::write(&journal, operation.to_string()).unwrap();
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
    let native_before = fs::read(root.path().join(".mcp.json")).unwrap();
    let journal_before = fs::read(&journal).unwrap();

    let preview = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .success();
    let preview = json(preview.get_output());
    let unfinished = &preview["data"]["unfinished_publication"];
    assert_eq!(unfinished["action"], "discard");
    assert_eq!(
        unfinished["changed"],
        json!([{"destination":".mcp.json","alias":"acme"}])
    );
    assert!(!preview.to_string().contains("fixture-value"));
    assert_eq!(fs::read(&journal).unwrap(), journal_before);
    let refused = command(&root, &["setup", "--json"]).assert().code(2);
    let refused = json(refused.get_output());
    assert_eq!(
        refused["error"]["code"],
        "agent_setup_confirmation_required"
    );
    assert!(refused.to_string().contains("acme in .mcp.json"));
    assert_eq!(fs::read(&journal).unwrap(), journal_before);

    let prompt = "Discard the unfinished publication?";
    let (status, _) = confirm_in_terminal(&root, &home, "\\x1b", &["setup"], prompt);
    assert_eq!(status, 130);
    assert_eq!(fs::read(&journal).unwrap(), journal_before);
    // Confirming discards it; the ordinary review that follows keeps the
    // edited entry, which Hub does not own, and refuses to replace it.
    let (status, output) =
        confirm_steps_in_terminal(&root, &home, &["setup"], &[(prompt, "\\x1b[B\\r")]);
    assert_eq!(status, 1, "{output}");
    assert!(output.contains("acme in .mcp.json"), "{output}");
    assert!(!output.contains("fixture-value"));
    assert_eq!(
        fs::read(root.path().join(".mcp.json")).unwrap(),
        native_before
    );
    assert!(!journal.exists());
    let archived = root.path().join(format!(
        ".hub/local/agent-config/operations/completed/{:020}-{id}.json",
        1
    ));
    let saved: Value = serde_json::from_slice(&fs::read(archived).unwrap()).unwrap();
    assert_eq!(saved["state"], "discarded");
    assert!(saved.get("receipts").is_none());
    // Nothing is unfinished any more.
    let preview = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .failure();
    assert_eq!(
        json(preview.get_output())["error"]["code"],
        "ownership_conflict"
    );
}

#[test]
fn unowned_entries_and_unsupported_hosts_refuse_in_review() {
    let root = fixture();
    let owned = r#"{"mcpServers":{"acme":{"command":"user-owned"}}}"#;
    fs::write(root.path().join(".mcp.json"), owned).unwrap();
    let refused = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .failure();
    assert_eq!(
        json(refused.get_output())["error"]["code"],
        "ownership_conflict"
    );
    assert_eq!(
        fs::read_to_string(root.path().join(".mcp.json")).unwrap(),
        owned
    );

    // Cursor lacks NativeOAuth callback support: omitted `agents:` skips it
    // on cursor while publishing claude; explicit `agents:` still refuses.
    let root = unchosen();
    choose(&root, &["claude", "cursor"]);
    fs::write(root.path().join(".hub/mcp/acme.yml"), NATIVE_SOURCE).unwrap();
    let brief = raw_command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .success();
    assert!(
        json(brief.get_output())["data"]
            .get("servers_skipped")
            .is_none()
    );
    let preview = raw_command(&root, &["setup", "--dry-run", "--json", "--details"])
        .assert()
        .success();
    let preview = json(preview.get_output());
    assert_eq!(preview["data"]["servers_skipped"][0]["server"], "acme");
    assert_eq!(preview["data"]["servers_skipped"][0]["agent"], "cursor");

    let explicit = NATIVE_SOURCE.replace(
        "schema_version: 1\n",
        "schema_version: 1\nagents: [claude, cursor]\n",
    );
    fs::write(root.path().join(".hub/mcp/acme.yml"), explicit).unwrap();
    let refused = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .failure();
    assert_eq!(
        json(refused.get_output())["error"]["code"],
        "capability_unavailable"
    );
    command(
        &root,
        &["setup", "--agent", "claude", "--dry-run", "--json"],
    )
    .assert()
    .success();
}

#[test]
fn setup_and_catalog_check_refuse_the_same_approvals_as_startup() {
    let root = unchosen();
    for (name, approval) in [("acme_missing", "ask"), ("setup", "allow")] {
        fs::write(
            root.path().join(".hub/config.yml"),
            format!("schema_version: 1\napprovals:\n  {name}: {approval}\n"),
        )
        .unwrap();
        for args in [
            &["setup", "--agent", "codex", "--dry-run", "--json"][..],
            &["setup", "--agent", "codex", "--yes"][..],
            &["mcp", "serve", "--check"][..],
            &["mcp", "serve"][..],
        ] {
            let result = command(&root, args).assert().failure();
            let output = result.get_output();
            let error = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                error.contains("config.yml") && error.contains("approvals") && error.contains(name),
                "{args:?}: {error}"
            );
        }
        assert!(!root.path().join(".codex/config.toml").exists());
    }
    fs::write(
        root.path().join(".hub/config.yml"),
        "schema_version: 1\napprovals: {process_list: ask}\n",
    )
    .unwrap();
    command(&root, &["mcp", "serve", "--check"])
        .assert()
        .success();
    command(&root, &["setup", "--agent", "codex", "--dry-run"])
        .assert()
        .success();
}

#[test]
fn setup_identifies_builtins_and_explicit_defaults_in_both_formats() {
    let root = fixture();
    let preview = || {
        json(
            command(&root, &["setup", "--dry-run", "--json"])
                .assert()
                .success()
                .get_output(),
        )
    };
    let initial = preview();
    let servers = initial["data"]["configuration"]["servers"]
        .as_array()
        .unwrap();
    let hub = servers.iter().find(|s| s["id"] == "hub").unwrap();
    assert_eq!(hub["definition"], "builtin");
    assert_eq!(hub["connection_from"]["layer"], "builtin");
    assert!(hub["connection_from"].get("file").is_none());
    let acme = servers.iter().find(|s| s["id"] == "acme").unwrap();
    for field in [
        &acme["enabled"],
        &acme["agents"]["requested"],
        &acme["permissions"]["default"],
        &acme["exposure"],
    ] {
        assert_eq!(field["from"]["layer"], "default", "{field}");
        assert!(field["from"].get("file").is_none());
    }
    let plain = command(&root, &["setup", "--dry-run"]).assert().success();
    let text = String::from_utf8_lossy(&plain.get_output().stdout);
    assert!(
        text.contains("builtin") && !text.contains(".hub/mcp/hub.yml"),
        "{text}"
    );

    let path = ".hub/mcp/hub.yml";
    fs::write(root.path().join(path), "schema_version: 1\nenabled: true\nconnection: {transport: stdio, command: hub, args: [mcp, serve]}\npermissions: {default: ask}\n").unwrap();
    let authored = preview();
    let hub = authored["data"]["configuration"]["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "hub")
        .unwrap();
    for from in [
        &hub["connection_from"],
        &hub["enabled"]["from"],
        &hub["permissions"]["default"]["from"],
    ] {
        assert_eq!(from["layer"], "shared");
        assert_eq!(from["file"], path);
    }
}

#[test]
fn dry_run_reports_provenance_and_redacts_private_connections() {
    let root = fixture();
    fs::create_dir_all(root.path().join(".hub/local/mcp")).unwrap();
    let private = root.path().join(".hub/local/mcp/acme-private.yml");
    fs::write(
        &private,
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: /opt/acme/private-tool\n  args: [--token-file, /opt/acme/secret]\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let shown = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .success();
    let output = String::from_utf8_lossy(&shown.get_output().stdout).into_owned();
    assert!(!output.contains("/opt/acme"), "{output}");
    let shown: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(shown["data"]["local_layer"], "present");
    let servers = shown["data"]["configuration"]["servers"]
        .as_array()
        .unwrap();
    let private = servers.iter().find(|s| s["id"] == "acme-private").unwrap();
    assert_eq!(private["definition"], "local_only");
    assert_eq!(private["connection"]["command"], "<private>");
    let shared = servers.iter().find(|s| s["id"] == "acme").unwrap();
    assert_eq!(shared["connection_from"]["layer"], "shared");
    assert_eq!(shared["connection"]["url"], "https://mcp.example.com/mcp");
}

#[test]
fn setup_creates_a_missing_marker_in_the_reviewed_publication() {
    let root = TestProject::new();
    fs::create_dir(root.path().join(".git")).unwrap();
    let review = command(&root, &["setup", "--agent", "codex", "--dry-run", "--json"])
        .assert()
        .success();
    let review = json(review.get_output());
    assert_eq!(
        review["data"]["creates"]["files"],
        json!([".hub/config.yml", ".hub/.gitignore"])
    );
    assert_eq!(review["data"]["agents"], json!(["codex"]));
    let refused = command(&root, &["setup", "--agent", "codex", "--json"])
        .assert()
        .code(2);
    assert_eq!(
        json(refused.get_output())["error"]["code"],
        "agent_setup_confirmation_required"
    );
    assert!(!root.path().join(".hub").exists());
}

#[cfg(unix)]
#[test]
fn setup_refuses_a_hub_directory_too_long_for_a_manager_before_writing() {
    let root = unchosen();
    let long = root.path().join("u".repeat(80));
    let files = || {
        let mut names: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = files();
    for apply in ["--dry-run", "--yes"] {
        let refused = command(&root, &["setup", "--agent", "codex", apply, "--json"])
            .env("HUB_TEST_USER_DIR", &long)
            .assert()
            .code(1);
        let refused = json(refused.get_output());
        let message = refused["error"]["context"]["message"].as_str().unwrap();
        assert!(message.starts_with("socket_path: "), "{refused}");
        assert!(message.contains(long.to_str().unwrap()), "{refused}");
        assert_eq!(files(), before, "{apply}");
    }
}

#[test]
fn setup_creates_the_grouped_marker_only_for_a_grouped_tree_with_sources() {
    let root = TestProject::new();
    fs::create_dir(root.path().join(".git")).unwrap();
    let grouped = root.path().join(".config/hub");
    fs::create_dir_all(&grouped).unwrap();
    // OS metadata alone is no configuration: the root marker is the default.
    fs::write(grouped.join(".DS_Store"), "").unwrap();
    let marker = |root: &TestProject| {
        let review = command(root, &["setup", "--agent", "codex", "--dry-run", "--json"])
            .assert()
            .success();
        json(review.get_output())["data"]["creates"]["files"][0].clone()
    };
    assert_eq!(marker(&root), ".hub/config.yml");
    // A grouped tree with sources and no marker is completed in place.
    fs::create_dir(grouped.join("mcp")).unwrap();
    fs::write(grouped.join("mcp/acme.yml"), SOURCE).unwrap();
    assert_eq!(marker(&root), ".config/hub/config.yml");
}

/// A `PATH` holding only executables named `agents`, found without running them.
#[cfg(unix)]
fn installed(root: &TestProject, agents: &[&str]) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.path().join("bin");
    fs::create_dir_all(&bin).expect("create the bin folder");
    for agent in agents {
        let path = bin.join(agent);
        fs::write(&path, "#!/bin/sh\nexit 1\n").expect("write the agent stub");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("make the agent stub executable");
    }
    bin
}

#[cfg(unix)]
#[test]
fn a_fresh_checkout_sets_up_installed_agents_without_a_choice() {
    let root = unchosen();
    let path = installed(&root, &["codex", "opencode", "auggie"]);
    let review = command(&root, &["setup", "--dry-run", "--json"])
        .env("PATH", &path)
        .assert()
        .success();
    let review = json(review.get_output());
    assert_eq!(review["data"]["agent_choice"], "installed");
    let entries = review["data"]["entries"].as_array().unwrap();
    assert_codex_setup_rows(entries, "add");
    assert_eq!(
        review["data"]["agents_skipped"].as_array().unwrap().len(),
        2
    );
    // A review records no choice.
    assert!(!root.path().join(".hub/local").exists());
    // Without a terminal, applying it refuses.
    let refused = command(&root, &["setup", "--json"])
        .env("PATH", &path)
        .assert()
        .code(2);
    assert_eq!(
        json(refused.get_output())["error"]["code"],
        "agent_setup_confirmation_required"
    );

    // With no agent installed, setup refuses with the --agent route.
    let root = unchosen();
    let path = installed(&root, &[]);
    let refused = command(&root, &["setup", "--dry-run", "--json"])
        .env("PATH", &path)
        .assert()
        .failure();
    let refused = json(refused.get_output());
    assert_eq!(refused["error"]["code"], "selection_empty");
    assert!(
        refused["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("hub setup --agent")
    );
}

/// Installed-agent detection is Unix-only, so elsewhere a fresh checkout's
/// setup needs `--agent`.
#[cfg(not(unix))]
#[test]
fn a_fresh_checkout_needs_agents_where_they_are_not_detected() {
    let root = unchosen();
    let refused = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .failure();
    let refused = json(refused.get_output());
    assert_eq!(refused["error"]["code"], "selection_empty");
    assert!(
        refused["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("hub setup --agent")
    );
}

#[test]
fn an_explicitly_empty_selection_survives_repeat_setup() {
    let root = unchosen();
    choose(&root, &[]);
    let result = raw_command(&root, &["setup", "--json"]).output().unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(json(&result)["data"]["state"], "disabled");
    assert!(!root.path().join(".codex/config.toml").exists());
    assert!(!root.path().join(".mcp.json").exists());
}

#[test]
fn setup_reviews_only_the_chosen_agents() {
    let root = unchosen();
    // Setup reviews the chosen agents only, and a review records nothing.
    let review = command(&root, &["setup", "--agent", "codex", "--dry-run", "--json"])
        .assert()
        .success();
    let review = json(review.get_output());
    assert_eq!(review["data"]["agent_choice"], "selected");
    let entries = review["data"]["entries"].as_array().unwrap();
    assert_codex_setup_rows(entries, "add");
    assert!(!root.path().join(".hub/local").exists());
    // Unknown agents refuse as invalid arguments.
    let refused = command(
        &root,
        &["setup", "--agent", "acme-agent", "--dry-run", "--json"],
    )
    .assert()
    .code(2);
    assert_eq!(
        json(refused.get_output())["error"]["code"],
        "agent_setup_invalid_selection"
    );
    // Removal reviews forgetting the choice and chooses no agents itself.
    let root = fixture();
    let review = command(&root, &["setup", "--remove", "--dry-run", "--json"])
        .assert()
        .success();
    assert_eq!(json(review.get_output())["data"]["entries"], json!([]));
    for conflict in ["--agent", "--adopt"] {
        let mut args = vec!["setup", "--remove", conflict];
        if conflict == "--agent" {
            args.push("claude");
        }
        command(&root, &args).assert().code(2);
    }
}

#[cfg(unix)]
#[test]
fn setup_records_the_choice_after_terminal_confirmation() {
    let root = unchosen();
    let home = TempDir::new().unwrap();
    let home = home.path().canonicalize().unwrap();
    let arguments = ["setup", "--agent", "codex"];
    let (status, _) =
        confirm_in_terminal(&root, &home, "\\x1b", &arguments, "Set up these agents?");
    assert_eq!(status, 130);
    assert!(!root.path().join(".hub/local").exists());
    let (status, output) = confirm_in_terminal(
        &root,
        &home,
        "\\x1b[B\\r",
        &arguments,
        "Set up these agents?",
    );
    assert_eq!(status, 0, "{output}");
    assert!(
        fs::read_to_string(root.path().join(".codex/config.toml"))
            .unwrap()
            .contains("acme")
    );
    assert!(!root.path().join(".mcp.json").exists());
    // Later setups reuse the saved choice without asking for it.
    let review = command(&root, &["setup", "--dry-run", "--json"])
        .assert()
        .success();
    let review = json(review.get_output());
    assert_eq!(review["data"]["agent_choice"], "recorded");
    assert_eq!(review["data"]["agents"], json!(["codex"]));
    assert_codex_setup_rows(review["data"]["entries"].as_array().unwrap(), "unchanged");
}

#[test]
fn setup_hook_repair_preview_preserves_files_and_refuses_removal_conflicts() {
    let root = unchosen();
    fs::write(root.path().join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-guard\nhooks:\n  - agents: [codex]\n    events: [pre_tool_use]\n    matcher: '.*'\n    command: '{command} check --context'\n").unwrap();
    fs::create_dir(root.path().join(".codex")).unwrap();
    let hooks = json!({"hooks":{"PreToolUse":[{"matcher":".*","hooks":[
        {"type":"command","command":"'/opt/acme/acme-guard' check --context"},
        {"type":"command","command":"lint"}
    ]}]}})
    .to_string();
    fs::write(root.path().join(".codex/hooks.json"), &hooks).unwrap();
    let result = command(
        &root,
        &[
            "setup",
            "--agent",
            "codex",
            "--repair-hooks",
            "--dry-run",
            "--json",
        ],
    )
    .assert()
    .success();
    let review = json(result.get_output());
    assert_eq!(review["data"]["hook_reconciliation_required"], false);
    assert!(
        review["data"]["notes"].to_string().contains("reconciles"),
        "{review}"
    );
    assert!(!review.to_string().contains("lint"));
    assert_eq!(
        fs::read_to_string(root.path().join(".codex/hooks.json")).unwrap(),
        hooks
    );
    for flag in ["--repair-hooks", "--agent"] {
        let mut args = vec!["setup", "--remove", flag];
        if flag == "--agent" {
            args.push("codex");
        }
        command(&root, &args).assert().code(2);
    }
    assert!(!root.path().join(".hub/local").exists());
}

#[cfg(unix)]
#[test]
fn doctor_reports_detected_agent_hosts() {
    let root = TestProject::new();
    let path = installed(&root, &["codex", "opencode", "auggie"]);
    fs::create_dir(path.join("gemini")).unwrap();
    std::os::unix::fs::symlink("kimi", path.join("kimi")).unwrap();
    let report = command(&root, &["doctor", "--json"])
        .env("PATH", &path)
        .assert()
        .success();
    let report = json(report.get_output());
    let hosts = report["data"]["agent_hosts"].as_array().unwrap();
    let detected = |id: &str| {
        hosts
            .iter()
            .find(|host| host["id"] == id)
            .map(|host| host["detected"].clone())
    };
    assert_eq!(detected("codex"), Some(json!(true)));
    assert_eq!(detected("claude"), Some(json!(false)));
    assert_eq!(detected("opencode"), Some(json!(true)));
    let status =
        |id: &str| hosts.iter().find(|host| host["id"] == id).unwrap()["cli_status"].clone();
    assert_eq!(status("codex"), "detected");
    assert_eq!(status("opencode"), "detected");
    assert_eq!(status("claude"), "missing");
    assert_eq!(status("gemini"), "not_executable");
    assert_eq!(status("kimi"), "unverified");
    assert_eq!(status("copilot-vscode"), "no_command");
    assert!(
        !serde_json::to_string(hosts)
            .unwrap()
            .contains(path.to_str().unwrap())
    );
    let opencode = hosts.iter().find(|host| host["id"] == "opencode").unwrap();
    assert!(
        opencode["project_selection_reason"]
            .as_str()
            .unwrap()
            .contains("select opencode explicitly")
    );
    let auggie = hosts
        .iter()
        .find(|host| host["id"] == "augment-cli")
        .unwrap();
    assert!(auggie["project_selection_reason"].is_string());
    assert!(auggie["user_selection_reason"].is_null());
    assert!(!root.path().join(".hub").exists());
}
