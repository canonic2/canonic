//! Exercises app-command dispatch and terminal secrecy without live Slack writes.

use assert_cmd::Command;
use assert_fs::TempDir;
use predicates::prelude::*;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

#[test]
fn app_commands_are_distinct_from_chat_and_noninteractive_input_never_consumes_secrets() {
    Command::new(assert_cmd::cargo::cargo_bin!("hub"))
        .args(["mcp", "app", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--project"))
        .stdout(predicate::str::contains("--agent"));
    Command::new(assert_cmd::cargo::cargo_bin!("hub"))
        .args(["mcp", "app", "create", "slack"])
        .write_stdin("SECRET_INPUT\n")
        .assert()
        .failure()
        .stderr(predicate::str::contains("interactive terminal"))
        .stderr(predicate::str::contains("SECRET_INPUT").not());
    Command::new(assert_cmd::cargo::cargo_bin!("hub"))
        .arg("hello")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("unrecognized subcommand"));
}

/// A configured project whose developer set up Claude Code, recorded where
/// `hub setup` records it.
fn claude_project() -> TempDir {
    let root = TempDir::new().expect("create the project");
    std::fs::create_dir(root.path().join(".hub")).expect("create .hub");
    std::fs::write(root.path().join(".hub/config.yml"), "schema_version: 1\n")
        .expect("write the marker");
    let state = root.path().join(".hub/local/agent-config");
    std::fs::create_dir_all(&state).expect("create the state folder");
    for path in [root.path().join(".hub/local"), state.clone()] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .expect("restrict the state folder");
    }
    let receipts = state.join("receipts.json");
    std::fs::write(
        &receipts,
        r#"{"schema_version":1,"next_sequence":1,"agents":["claude"],"entries":{}}"#,
    )
    .expect("record the choice");
    std::fs::set_permissions(receipts, std::fs::Permissions::from_mode(0o600))
        .expect("restrict the receipts");
    root
}

#[test]
fn slack_app_preview_agrees_across_cli_and_mcp_without_a_terminal() {
    let root = claude_project();
    let root_path = root.path().canonicalize().unwrap();
    let elsewhere = TempDir::new().unwrap();
    let local = root_path.join(".hub/local/mcp");
    std::fs::create_dir(&local).unwrap();
    let overlay = local.join("hub.yml");
    std::fs::write(&overlay, "schema_version: 1\nenabled: true\n").unwrap();
    std::fs::set_permissions(overlay, std::fs::Permissions::from_mode(0o600)).unwrap();
    let definitions = root_path.join(".hub/mcp");
    std::fs::create_dir(&definitions).unwrap();
    for index in 0..120 {
        std::fs::write(
            definitions.join(format!("service-{index}.yml")),
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-tool\n",
        )
        .unwrap();
    }
    let cli = Command::new(assert_cmd::cargo::cargo_bin!("hub"))
        .env("HUB_TEST_USER_DIR", elsewhere.path().join("u"))
        .arg("--project")
        .arg(&root_path)
        .args([
            "--json",
            "mcp",
            "app",
            "create",
            "slack",
            "--dry-run",
            "--server-key",
            "slack-acme",
            "--name",
            "Acme's Slack",
            "--preset",
            "collaborate",
        ])
        .assert()
        .success();
    let cli: Value = serde_json::from_slice(&cli.get_output().stdout).unwrap();
    let mut client = crate::workspaces::mcp::Client::start(
        &elsewhere.path().join("root"),
        elsewhere.path(),
        json!({}),
    );
    let args = json!({"project":root_path, "server_key":"slack-acme", "name":"Acme's Slack", "preset":"collaborate"});
    let id = client.request("mcp_app_create_preview", args.clone());
    let reply = client.recv();
    assert_eq!(reply["id"], id, "{reply}");
    let report = reply["result"]["structuredContent"].clone();
    assert_eq!(report, cli);
    assert!(report.to_string().len() < 2_000, "{report}");
    let data = &report["data"];
    assert_eq!(data["redirects"]["required_count"], 10);
    assert!(data["redirects"]["callback"].is_null());
    assert_eq!(data["next"]["action"], "terminal_review");
    let command = data["next"]["command"].as_str().unwrap();
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Slack access") && text.ends_with(command),
        "{text}"
    );
    assert!(
        command.contains(&format!("--project {}", root_path.display())),
        "{command}"
    );
    assert!(
        command.contains("--name='Acme'\\''s Slack' --preset=collaborate"),
        "{command}"
    );
    assert!(!command.contains("--dry-run"));
    assert!(data["publication"]["entries"].is_null());
    let mut details = args;
    details["details"] = json!(true);
    let id = client.request("mcp_app_create_preview", details);
    let report = client.result(id);
    assert_eq!(report["ok"], true, "{report}");
    assert!(
        report["data"]["user_scopes"]
            .as_array()
            .unwrap()
            .contains(&json!("chat:write"))
    );
    assert_eq!(
        report["data"]["publication"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(client.close().success());
    assert!(!root_path.join(".hub/local/apps").exists());
    assert!(!root_path.join(".hub/local/write.lock").exists());
    assert!(!root_path.join(".mcp.json").exists());
    assert!(!definitions.join("slack-acme.yml").exists());
}

/// Drives each terminal scenario through a PTY. Arguments: the hub binary,
/// the native client stub, the Hub project and an empty folder outside it.
const TERMINAL_SCENARIOS: &str = r"
import os,pty,select,subprocess,sys,time,termios,fcntl,struct,re
for scenario in ['decline','cancel','paste','escape','apponly']:
    master,slave=pty.openpty()
    fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',24,100,0,0))
    before=termios.tcgetattr(slave)
    env=dict(os.environ,TERM='xterm-256color',NO_COLOR='1')
    if scenario=='apponly':
        # Outside any Hub project, with no native client to run.
        args=['--app-only','--server-key','slack-acme','--no-browser']
        env['PATH']='/usr/bin:/bin'
        cwd=sys.argv[4]
    else:
        args=['--claude-bin',sys.argv[2],'--project',sys.argv[3],'--agent','claude',
            '--server-key','slack-acme','--no-browser']
        cwd=None
    child=subprocess.Popen([sys.argv[1],'mcp','app','create','slack']+args,
        stdin=slave,stdout=slave,stderr=slave,start_new_session=True,cwd=cwd,env=env)
    output=b''
    def visible():
        return re.sub(rb'\s+',b'',re.sub(rb'\x1b\[[0-9;?]*[A-Za-z]',b'',output))
    def pump():
        global output
        if select.select([master],[],[],0.1)[0]:
            chunk=os.read(master,65536)
            output+=chunk
            for _ in range(chunk.count(b'\x1b[6n')): os.write(master,b'\x1b[2;1R')
    def wait_for(text):
        deadline=time.monotonic()+10
        while re.sub(rb'\s+',b'',text) not in visible():
            assert time.monotonic()<deadline,output.decode(errors='replace')
            pump()
    try:
        wait_for(b'Create this reviewed Slack app?')
        assert b'Slack access:' in output
        assert b'App configuration token (hidden)' not in output
        if scenario=='decline':
            os.write(master,b'\r')
        else:
            os.write(master,b'\x1b[B\r')
            wait_for(b'App configuration token (hidden)')
        if scenario=='paste':
            # A multiline paste is refused whole and the prompt keeps editing.
            os.write(master,b'\x1b[200~SECRET_TOKEN\nsecond\x1b[201~')
            wait_for(b'refused: one line within the limit')
            os.write(master,b'\x03')
        elif scenario in ('cancel','apponly'): os.write(master,b'SECRET_TOKEN\x03')
        elif scenario=='escape':
            os.write(master,b'\x1b')
        deadline=time.monotonic()+10
        while child.poll() is None:
            assert time.monotonic()<deadline,(scenario,output.decode(errors='replace'))
            pump()
        status=child.returncode
        assert status==130,(scenario,status,output)
        while select.select([master],[],[],0.1)[0]:
            chunk=os.read(master,65536)
            if not chunk: break
            output+=chunk
        assert b'SECRET_TOKEN' not in output,output
        if scenario=='decline': assert b'App configuration token (hidden)' not in output,output
        # Exercise restored canonical input before comparing Darwin's transient PENDIN flag.
        termios.tcflush(slave,termios.TCIFLUSH)
        os.write(master,b'restored\r')
        assert select.select([slave],[],[],1)[0]
        assert os.read(slave,1024)==b'restored\n'
        after=termios.tcgetattr(slave)
        assert before==after,(before,after)
    finally:
        if child.poll() is None: child.kill();child.wait()
        os.close(master);os.close(slave)
";

#[test]
fn hidden_input_cancellation_and_multiline_paste_restore_terminal_echo() {
    let root = claude_project();
    let native = root.path().join("native");
    std::fs::write(&native, "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.295 (Claude Code)'; else echo '--client-id --callback-port --no-browser'; fi\n").unwrap();
    std::fs::set_permissions(&native, std::fs::Permissions::from_mode(0o700)).unwrap();
    let outside = TempDir::new().unwrap();
    let output = std::process::Command::new("python3")
        .args(["-c", TERMINAL_SCENARIOS])
        .arg(assert_cmd::cargo::cargo_bin!("hub"))
        .arg(native)
        .arg(root.path())
        .arg(outside.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!root.path().join(".hub/local/apps").exists());
    assert!(!root.path().join(".mcp.json").exists());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}
