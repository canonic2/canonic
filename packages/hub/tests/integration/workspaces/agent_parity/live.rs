//! Explicit macOS acceptance through Hub's local MCP terminal path.

use super::*;
use crate::owned_child::OwnedChild;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use rustix::process::{WaitId, WaitIdOptions, waitid};
use std::{collections::BTreeMap, os::unix::process::CommandExt, sync::LazyLock};

const PROMPT: &str = "Join the word PARITY, an ASCII hyphen, and the word READY. Reply with only that result. Do not use any tools.";
const RESPONSE: &str = "parity-ready";
const CLAUDE_TOKEN: &str = "HUB_AGENT_PARITY_CLAUDE_TOKEN";
const CODEX_KEY: &str = "HUB_AGENT_PARITY_CODEX_KEY";
const TERMINAL_WAIT: Duration = Duration::from_secs(40);
const NATIVE_WAIT: Duration = Duration::from_secs(15);
// Hub passes only recipe-requested values in addition to its baseline.
const LIVE_RECIPE: &str = "version: 2\ninherit_env: [CLAUDE_CODE_OAUTH_TOKEN]\n";

#[test]
#[ignore = "macOS acceptance with explicitly provisioned Claude Code and Codex test credentials"]
fn workspace_agent_tool_parity_real_hosts() {
    let claude_token = credential(CLAUDE_TOKEN);
    let codex_key = credential(CODEX_KEY);
    let project = Project::new(
        std::env::var_os("PATH").expect("PATH to the test host CLIs"),
        LIVE_RECIPE,
    );
    eprintln!(
        "Disposable Hub parity fixture at {}",
        project.manager.temp().display()
    );
    provision(&project, &codex_key);
    project.initialize();
    project.setup();
    let main = project.manager.project.as_path();
    let checkout = project.create("configured", "configured");
    assert_publication_parity(main, &checkout);

    let mut failures = Vec::new();
    for kind in KINDS {
        if let Err(error) = start_terminal(&project, &checkout, kind, &claude_token) {
            failures.push(format!("{kind} checkout terminal: {error}"));
        }
    }
    for kind in KINDS {
        let listings = [("main", main), ("checkout", checkout.as_path())].map(|(label, path)| {
            listing(&project, path, kind, &claude_token)
                .inspect_err(|error| failures.push(format!("{kind} {label} MCP listing: {error}")))
                .ok()
        });
        if let [Some(baseline), Some(actual)] = listings
            && baseline != actual
        {
            failures.push(format!("{kind}: main and checkout MCP listings differ"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn credential(name: &str) -> String {
    let value = std::env::var(name).unwrap_or_else(|_| panic!("provision {name} for this run"));
    assert!(
        !value.is_empty() && value.len() < 4096 && !value.contains(char::is_whitespace),
        "invalid test credential in {name}"
    );
    value
}

fn provision(project: &Project, codex_key: &str) {
    let main = project.manager.project.canonicalize().unwrap();
    // The baseline represents a test user who already uses the main checkout.
    // Leave the new checkout's trust and both checkouts' MCP approvals unset.
    fs::write(
        project.home().join(".claude.json"),
        json!({"hasCompletedOnboarding":true,"theme":"dark","projects":{
            main.to_str().unwrap(): {"hasTrustDialogAccepted":true}
        }})
        .to_string(),
    )
    .unwrap();
    let codex_home = project.home().join(".codex");
    fs::create_dir(&codex_home).unwrap();
    let config = format!(
        "cli_auth_credentials_store = 'file'\n[projects.{}]\ntrust_level = 'trusted'\n",
        toml_edit::Key::new(main.to_str().unwrap())
    );
    fs::write(codex_home.join("config.toml"), config).unwrap();
    let mut login = project.command("codex");
    login
        .current_dir(project.home())
        .args(["login", "--with-api-key"]);
    bounded_output(project.home(), login, Some(codex_key), NATIVE_WAIT)
        .expect("provision Codex using the disposable account API key");
}

fn bounded_output(
    home: &Path,
    mut command: Command,
    input: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    let file = home.join("host-output");
    let mut child = OwnedChild(
        command
            .process_group(0)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(fs::File::create(&file).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("could not start native CLI: {error}"))?,
    );
    let pid = i32::try_from(child.0.id()).unwrap();
    let completed = (|| {
        if let Some(value) = input {
            writeln!(child.0.stdin.take().unwrap(), "{value}")
                .map_err(|error| format!("could not provide test credential: {error}"))?;
        }
        await_native_exit(rustix::process::Pid::from_raw(pid).unwrap(), timeout)
    })();
    // The unreaped launcher still reserves the process group ID.
    if let Err(error) = killpg(Pid::from_raw(pid), Signal::SIGKILL)
        && error != nix::errno::Errno::ESRCH
        && !(error == nix::errno::Errno::EPERM
            && completed.is_ok()
            && native_group_has_no_descendants(child.0.id()))
    {
        return Err(format!("stop native CLI process group: {error}"));
    }
    let status = child
        .0
        .wait()
        .map_err(|error| format!("wait for native CLI: {error}"))?;
    completed?;
    if !status.success() {
        return Err(format!("native CLI exited with {status}"));
    }
    fs::read_to_string(&file).map_err(|error| format!("read native CLI output: {error}"))
}

fn native_group_has_no_descendants(launcher: u32) -> bool {
    // macOS can refuse a signal when the unreaped launcher is the only member.
    // A failed inventory probe cannot establish that the group is empty.
    use libproc::processes::{ProcFilter, pids_by_type};

    nix::errno::Errno::set_raw(0);
    match pids_by_type(ProcFilter::ByProgramGroup { pgrpid: launcher }) {
        Ok(pids) => pids.into_iter().all(|pid| pid == launcher),
        Err(error) => error.raw_os_error() == Some(nix::errno::Errno::ESRCH as i32),
    }
}

fn await_native_exit(pid: rustix::process::Pid, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
        ) {
            Ok(Some(_)) => return Ok(()),
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(format!("observe native CLI: {error}")),
        }
        if Instant::now() >= deadline {
            return Err("native CLI did not exit before its deadline".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn start_terminal(
    project: &Project,
    checkout: &Path,
    kind: &str,
    claude_token: &str,
) -> Result<(), String> {
    let mut command = project.command(env!("CARGO_BIN_EXE_hub"));
    // The recipe requires this key even for Codex. Only Claude gets its value.
    command.env(
        "CLAUDE_CODE_OAUTH_TOKEN",
        if kind == "claude" { claude_token } else { "" },
    );
    let mut client = Client::start_command(&project.manager.root, checkout, command);
    let outcome = check_terminal(&mut client, kind);
    assert!(client.close().success());
    outcome
}

fn check_terminal(client: &mut Client, kind: &str) -> Result<(), String> {
    let start = client.call("agent_start", json!({"kind":kind,"prompt":PROMPT}));
    if start["data"]["outcome"] != "terminal_started" {
        return Err(format!("agent_start did not admit a terminal: {start}"));
    }
    let execution = start["data"]["execution"].as_str().unwrap();
    let signal = if start["data"]["pending_prompt"].is_null() {
        wait_for_response(client, execution)
    } else {
        Err("Hub returned the startup prompt for manual entry".into())
    };
    let stop = client.call("process_stop", json!({"execution":execution}));
    assert_eq!(stop["ok"], true, "stop {kind} terminal: {stop}");
    signal
}

fn wait_for_response(client: &mut Client, execution: &str) -> Result<(), String> {
    let deadline = Instant::now() + TERMINAL_WAIT;
    let mut cursor = Value::Null;
    let mut output = String::new();
    loop {
        let mut request = json!({"execution":execution});
        if !cursor.is_null() {
            request["cursor"] = cursor;
        }
        let mut read = client.call("agent_terminal_read", request);
        if read["ok"] != true {
            return Err(format!("cannot read the startup terminal: {read}"));
        }
        let page = &mut read["data"];
        if page["truncated"] == true || page["capture_paused"] == true {
            return Err("startup terminal capture lost output".into());
        }
        output.push_str(page["output"].as_str().unwrap());
        if startup_signal(&output)? {
            return Ok(());
        }
        cursor = page["next_cursor"].take();
        if cursor.is_null() && page["closed"] == true {
            return Err("terminal closed before the prompt response".into());
        }
        if output.len() > 256 * 1024 || Instant::now() >= deadline {
            return Err("no response to the startup prompt within the capture budget".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn terminal_text(output: &str) -> std::borrow::Cow<'_, str> {
    static ANSI: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[()][A-Za-z]|[=>78cM])",
        )
        .unwrap()
    });
    ANSI.replace_all(output, |sequence: &regex::Captures<'_>| {
        // Claude's Ink UI uses horizontal positioning in place of the spaces
        // between words on its native MCP approval screen.
        let command = &sequence[0];
        if command.starts_with("\x1b[") && command.ends_with(['G', 'H', 'f', 'C']) {
            " "
        } else {
            ""
        }
    })
}

fn startup_signal(output: &str) -> Result<bool, &'static str> {
    let screen = terminal_text(output);
    let normalized = screen.to_ascii_lowercase();
    let screen = normalized.split_whitespace().collect::<Vec<_>>().join(" ");
    let blockers: &[(&str, &[&str])] = &[
        (
            "folder trust required",
            &[
                "trust this folder",
                "do you trust",
                "trust the contents",
                "trust this workspace",
                "is this a project you created or one you trust",
            ],
        ),
        (
            "project MCP approval required",
            &[
                "wish to enable",
                "new mcp servers found",
                "new mcp server found",
                "approve this mcp server",
            ],
        ),
        (
            "login or authentication required",
            &[
                "sign in with chatgpt",
                "select login method",
                "not logged in",
                "please run /login",
                "401 unauthorized",
                "authentication failed",
                "invalid api key",
            ],
        ),
    ];
    for (blocker, phrases) in blockers {
        if phrases.iter().any(|phrase| screen.contains(phrase)) {
            return Err(blocker);
        }
    }
    Ok(screen.contains(RESPONSE))
}

fn listing(
    project: &Project,
    checkout: &Path,
    kind: &str,
    claude_token: &str,
) -> Result<Value, String> {
    let mut command = project.command(kind);
    command.current_dir(checkout).args(["mcp", "list"]);
    if kind == "codex" {
        command.arg("--json");
    } else {
        // The managed terminal resolves Claude state from HOME alone.
        command
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("CLAUDE_CODE_OAUTH_TOKEN", claude_token);
    }
    let output = bounded_output(project.home(), command, None, NATIVE_WAIT)?;
    parse_listing(kind, checkout, &output)
}

fn parse_listing(kind: &str, checkout: &Path, output: &str) -> Result<Value, String> {
    // The host may expand its checkout-relative script or show a configured cwd.
    let root = checkout.to_str().unwrap();
    let script = format!("{root}/{}", SERVER_SCRIPT.trim_start_matches("./"));
    if kind == "claude" {
        let rows: BTreeMap<_, _> = terminal_text(output)
            .lines()
            .filter_map(|line| line.trim().split_once(": "))
            .filter(|(_, details)| details.contains(" - "))
            .map(|(name, details)| (name.to_owned(), details.replace(&script, SERVER_SCRIPT)))
            .collect();
        let expected = format!("{SERVER_COMMAND} {SERVER_SCRIPT} - ");
        if rows.len() != 1
            || !rows
                .get(SERVER)
                .is_some_and(|line| line.starts_with(&expected) && line.ends_with("✓ Connected"))
        {
            return Err(format!("expected only the connected {SERVER} stdio server"));
        }
        return Ok(json!(rows));
    }
    let rows: Vec<Value> =
        serde_json::from_str(output).map_err(|_| "invalid Codex MCP list JSON")?;
    let absolute_args = json!([script]);
    let fixture_args = json!([SERVER_SCRIPT]);
    let mut servers = BTreeMap::new();
    for mut row in rows {
        let name = row["name"]
            .as_str()
            .ok_or("missing Codex MCP server name")?
            .to_owned();
        let transport = &mut row["transport"];
        if transport["cwd"] == root {
            transport["cwd"] = json!("<checkout>");
        }
        if transport["args"] == absolute_args {
            transport["args"] = fixture_args.clone();
        }
        if servers.insert(name, row).is_some() {
            return Err("duplicate Codex MCP server in listing".into());
        }
    }
    let fixture = servers
        .get(SERVER)
        .ok_or_else(|| format!("missing {SERVER}"))?;
    if servers.len() != 1
        || fixture["enabled"] != true
        || fixture["transport"]["type"] != "stdio"
        || fixture["transport"]["command"] != SERVER_COMMAND
        || fixture["transport"]["args"] != fixture_args
    {
        return Err(format!("expected only the enabled {SERVER} stdio server"));
    }
    Ok(json!(servers))
}

#[test]
fn workspace_agent_tool_parity_shares_claude_home_and_scopes_credentials() {
    let mut project = Project::new("/usr/bin:/bin".into(), LIVE_RECIPE);
    fs::write(project.home().join(".claude.json"), "{}").unwrap();
    project.install_host_fixtures([
        r#"#!/bin/sh
[ -z "${CLAUDE_CONFIG_DIR+x}" ] || exit 1
[ -f "$HOME/.claude.json" ] || exit 1
[ "$CLAUDE_CODE_OAUTH_TOKEN" = fixture-claude-token ] || exit 1
if [ "$1" = mcp ] && [ "$2" = list ]; then
    printf '%s\n' 'workspace-parity: /usr/bin/python3 ./agent-parity-mcp.py - ✓ Connected'
    exit 0
fi
printf 'PARITY-READY\n'
while IFS= read -r line; do :; done
"#,
        "#!/bin/sh\n[ -z \"$CLAUDE_CODE_OAUTH_TOKEN\" ] || exit 1\nprintf 'PARITY-READY\\n'\nwhile IFS= read -r line; do :; done\n",
    ]);
    project.initialize();
    project.setup();
    let checkout = project.create("configured", "configured");
    for kind in KINDS {
        start_terminal(&project, &checkout, kind, "fixture-claude-token").unwrap();
    }
    assert_eq!(
        listing(
            &project,
            &project.manager.project,
            "claude",
            "fixture-claude-token"
        )
        .unwrap(),
        listing(&project, &checkout, "claude", "fixture-claude-token").unwrap(),
    );
}

#[test]
fn workspace_agent_tool_parity_reaps_exited_native_launcher() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let mut launcher = Command::new("/bin/echo");
    launcher.arg("exited");
    assert_eq!(
        bounded_output(temp.path(), launcher, None, NATIVE_WAIT).unwrap(),
        "exited\n"
    );
}

#[test]
fn workspace_agent_tool_parity_times_out_native_process_group() {
    let temp = TempDir::new_in(short_parent()).unwrap();
    let mut launcher = Command::new("/bin/sh");
    launcher.args(["-c", "/bin/sleep 60 & printf '%s\\n' \"$!\"; wait"]);
    let outcome = bounded_output(temp.path(), launcher, None, Duration::from_secs(1));
    assert_eq!(
        outcome.unwrap_err(),
        "native CLI did not exit before its deadline"
    );
    let pid = fs::read_to_string(temp.path().join("host-output"))
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match nix::sys::signal::kill(Pid::from_raw(pid), None) {
            Err(nix::errno::Errno::ESRCH) => break,
            Ok(()) => assert!(
                Instant::now() < deadline,
                "native CLI descendant survived cleanup"
            ),
            Err(error) => panic!("observe native CLI descendant: {error}"),
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn workspace_agent_tool_parity_detects_startup_blockers() {
    for (output, expected) in [
        // #98: the terminal opens, but a new Codex checkout is untrusted.
        (
            "\x1b[1mTrust this folder?\x1b[0m\r\n  1. Yes, continue",
            "folder trust required",
        ),
        // #83: starting Claude is not enough to approve a project MCP server.
        (
            "\x1b[3G1\x1b[5Gnew\x1b[9GMCP\x1b[13Gserver\x1b[20Gfound\x1b[26Gin\x1b[29Gthis\x1b[34Gproject\r\n\x1b[3GSelect\x1b[10Gany\x1b[14Gyou\x1b[18Gwish\x1b[23Gto\x1b[26Genable.",
            "project MCP approval required",
        ),
        (
            "\x1b[2KSign in with ChatGPT",
            "login or authentication required",
        ),
    ] {
        assert_eq!(startup_signal(output), Err(expected));
    }
    assert_eq!(startup_signal(PROMPT), Ok(false));
    assert_eq!(startup_signal("Welcome to Codex"), Ok(false));
    assert_eq!(
        startup_signal("\x1b[32mPARITY-\x1b[1mREADY\x1b[0m"),
        Ok(true)
    );
    assert_eq!(
        startup_signal("Trust this folder?\nPARITY-READY"),
        Err("folder trust required")
    );
}

#[test]
fn workspace_agent_tool_parity_rejects_empty_and_wrong_listings() {
    let main = Path::new("/tmp/main");
    let checkout = Path::new("/tmp/checkout");
    for checkout in [main, checkout] {
        assert!(parse_listing("claude", checkout, "No MCP servers configured").is_err());
        assert!(parse_listing("codex", checkout, "[]").is_err());
    }
    assert!(!has_fixture_hook(&json!({"PreToolUse": []})));
    let claude = |root: &Path| {
        format!(
            "Checking MCP server health...\n\n{SERVER}: {SERVER_COMMAND} {}/agent-parity-mcp.py - ✓ Connected\n",
            root.display()
        )
    };
    let baseline = parse_listing("claude", main, &claude(main)).unwrap();
    assert_eq!(
        baseline,
        parse_listing("claude", checkout, &claude(checkout)).unwrap()
    );
    assert!(parse_listing("claude", checkout, &claude(main)).is_err());
    let unexpected_hub = format!("{}hub: hub mcp serve - ✗ Failed to connect\n", claude(main));
    assert!(parse_listing("claude", main, &unexpected_hub).is_err());
    let codex = |root: &Path| {
        json!([{"name":SERVER,"enabled":true,"transport":{"type":"stdio","command":SERVER_COMMAND,"args":[root.join("agent-parity-mcp.py")],"cwd":root}}]).to_string()
    };
    let baseline = parse_listing("codex", main, &codex(main)).unwrap();
    assert_eq!(
        baseline,
        parse_listing("codex", checkout, &codex(checkout)).unwrap()
    );
    assert!(parse_listing("codex", checkout, &codex(main)).is_err());
}
