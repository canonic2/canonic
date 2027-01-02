//! Command and MCP program targets and goal suites through the published
//! `testrun` binary: a declared, built binary; a cached fixture whose setup
//! runs that binary; the same goal through the headless CLI and the MCP
//! server; and snapshots that fail under CI until accepted.
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn binary() -> std::path::PathBuf {
    env!("CARGO_BIN_EXE_testrun").into()
}

/// The program under test: a CLI with `init`, `--version` and a stdio MCP
/// server that sends a progress notification before answering `greet`.
const ACME: &str = r#"#!/bin/sh
case "$1" in
  --version) echo "acme 1.0.0";;
  init) printf 'name = "%s"\n' "$2" > acme.toml; echo "Initialized $2";;
  mcp)
    while IFS= read -r line; do
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      case "$line" in
        *'"initialize"'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"acme","version":"1.0.0"}}}\n' "$id";;
        *'"tools/list"'*)
          printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"greet","inputSchema":{"type":"object"}}]}}\n' "$id";;
        *'"name":"greet"'*)
          printf '{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":1,"progress":1}}\n'
          printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"hi"}]}}\n' "$id";;
        *'"id"'*)
          printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unknown"}}\n' "$id";;
      esac
    done;;
  *) echo "usage: acme init NAME | --version | mcp" >&2; exit 2;;
esac
"#;

const CONFIG: &str = r#"version: 2
projects:
  acme:
    root: .
    kind: cli
    cli:
      binaries:
        acme:
          path: target/acme
          build:
            command: [/bin/sh, -c, "mkdir -p target && cp src/acme.sh target/acme && chmod +x target/acme"]
          version: [--version]
      fixtures:
        repo:
          files:
            README.md: "Acme\n"
          setup:
            - command: [acme, init, demo]
"#;

const GOAL: &str = r#"version: 1
name: Acme starts a project
use: [repo]
inputs:
  version: {type: string, default: 1.0.0}
steps:
  - id: build
    run: [acme, --version]
  - id: expected
    set: "acme ${{ inputs.version }}\n"
  - id: check
    assert: steps.build.result.stdout == steps.expected.result
  - id: files
    run: [/bin/test, -f, README.md]
  - id: content
    run: [/usr/bin/grep, -Fx, 'name = "demo"', acme.toml]
  - id: capture
    snapshot: version
    value: ${{ steps.build.result.stdout }}
  - id: server
    mcp_start: [acme, mcp]
  - id: hello
    mcp: local.greet
  - id: greeting
    assert: steps.hello.result.content[0].text == "hi"
"#;

fn project() -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix("tr-acme-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("goals")).unwrap();
    std::fs::write(root.join("src/acme.sh"), ACME).unwrap();
    std::fs::write(root.join("testrun.yml"), CONFIG).unwrap();
    std::fs::write(root.join("goals/acme.yaml"), GOAL).unwrap();
    dir
}

fn testrun(root: &Path, data: &Path, args: &[&str], ci: bool) -> Output {
    let mut command = Command::new(binary());
    command
        .current_dir(root)
        .env("TESTRUN_DATA_ROOT", data)
        .env_remove("GITHUB_ACTIONS")
        .args(args);
    if ci {
        command.env("CI", "true");
    } else {
        command.env_remove("CI");
    }
    command.output().unwrap()
}

fn json(output: &Output) -> Value {
    let bytes = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    serde_json::from_slice(bytes).unwrap_or_else(|error| panic!("{error}: {output:?}"))
}

fn outcome(report: &Value) -> &str {
    report["goals"][0]["outcome"]
        .as_str()
        .unwrap_or_else(|| panic!("no goal outcome: {report:#}"))
}

#[test]
fn the_same_goal_passes_through_the_cli_and_mcp_after_accepting_snapshots() {
    let dir = project();
    let root = dir.path();
    let data = tempfile::Builder::new()
        .prefix("tr-")
        .tempdir_in("/tmp")
        .unwrap();
    let data = data.path().join("state");

    // Under CI a new snapshot fails, is written as pending and is never accepted.
    let first = testrun(
        root,
        &data,
        &["--json", "suite", "run", "--report-dir", "report"],
        true,
    );
    assert_eq!(first.status.code(), Some(1), "{first:?}");
    assert!(first.stderr.is_empty(), "one JSON document: {first:?}");
    let refused = testrun(
        root,
        &data,
        &["--json", "suite", "run", "--update-snapshots"],
        true,
    );
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert_eq!(
        json(&refused)["error"]["code"],
        "SNAPSHOT_UPDATE_REFUSED",
        "{refused:?}"
    );
    let pending = root.join("goals/snapshots/acme.yaml/version.snap.pending");
    assert!(pending.exists(), "{first:?}");
    assert!(!root.join("goals/snapshots/acme.yaml/version.snap").exists());
    let junit = std::fs::read_to_string(root.join("report/junit.xml")).unwrap();
    assert!(junit.contains("failures=\"1\""), "{junit}");

    // Accepting is its own explicit step; then the CLI run passes.
    let accepted = testrun(root, &data, &["--json", "snapshot", "accept"], false);
    assert!(accepted.status.success(), "{accepted:?}");
    assert_eq!(json(&accepted)["count"], 1);
    let passed = testrun(root, &data, &["--json", "suite", "run"], true);
    assert!(passed.status.success(), "{passed:?}");
    let report = json(&passed);
    assert_eq!(outcome(&report), "passed", "{report:#}");

    // Another value reaches the goal's check, from either surface.
    let args = ["--json", "suite", "run", "--arg", "version=2.0.0"];
    let other = testrun(root, &data, &args, true);
    assert_eq!(other.status.code(), Some(1), "{other:?}");
    let failure = &json(&other)["goals"][0]["failure"];
    assert_eq!(failure["section"], "Acme starts a project", "{failure:#}");
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("assertion failed"),
        "{failure:#}"
    );

    // Add a YAML sibling to the same project. Both entry points must pass
    // the caller's argument, expand the fixture, and report both files.
    std::fs::write(
        root.join("goals/check.yml"),
        r#"version: 1
inputs:
  version: {type: string}
use: [repo]
steps:
  - id: build
    run: [acme, --version]
  - id: expected
    set: "acme ${{ inputs.version }}\n"
  - id: matches
    assert: steps.build.result.stdout == steps.expected.result
"#,
    )
    .unwrap();
    let mixed = testrun(
        root,
        &data,
        &["--json", "suite", "run", "--arg", "version=1.0.0"],
        true,
    );
    assert!(mixed.status.success(), "{mixed:?}");
    assert_workflow_suite(&json(&mixed));
    assert_workflow_suite_through_mcp(root, &data);
}

fn assert_workflow_suite(report: &Value) {
    let goals = report["goals"].as_array().unwrap();
    assert_eq!(goals.len(), 2, "{report:#}");
    for path in ["goals/acme.yaml", "goals/check.yml"] {
        assert!(
            goals
                .iter()
                .any(|g| g["goal"] == path && g["outcome"] == "passed"),
            "{report:#}"
        );
    }
}

fn assert_workflow_suite_through_mcp(root: &Path, data: &Path) {
    let reply = mcp_tool(
        root,
        data,
        "suite_run",
        json!({"root":root,"args":{"version":"1.0.0"}}),
    );
    assert_workflow_suite(&reply["structuredContent"]["data"]);
}

#[test]
fn terminal_capture_cli_and_mcp_share_a_live_grid() {
    let dir = project();
    let root = dir.path();
    std::fs::write(
        root.join("testrun.yml"),
        CONFIG.replace(
            "    cli:",
            "    cli:\n      terminal: {cell_width: 9, cell_height: 19}",
        ),
    )
    .unwrap();
    let temp = tempfile::Builder::new()
        .prefix("tr-")
        .tempdir_in("/tmp")
        .unwrap();
    let data = temp.path().join("state");
    let call = |args: &[&str]| {
        let output = testrun(root, &data, args, false);
        assert!(output.status.success(), "{output:?}");
        json(&output)
    };
    let connection = call(&[
        "--json",
        "connect",
        "--kind",
        "terminal",
        "--program",
        "acme",
        "--",
        "--version",
    ]);
    let id = connection["targetId"].as_str().unwrap();
    call(&[
        "--json",
        "--target",
        id,
        "wait",
        r#"{"exit":0}"#,
        "--timeout-ms",
        "20000",
    ]);
    let plain = call(&["--json", "--target", id, "observe"]);
    assert!(plain.get("screenshot").is_none());
    let captured = call(&["--json", "--target", id, "observe", "--screenshot"]);
    assert_eq!(plain["screen"], captured["screen"]);
    let reply = mcp_tool(
        root,
        &data,
        "observe",
        json!({"targetId":id,"screenshot":true}),
    );
    call(&["--json", "--target", id, "disconnect"]);
    let mcp = &reply["structuredContent"]["data"];
    assert_eq!(mcp["screen"], plain["screen"]);
    assert!(reply["content"].as_array().unwrap().iter().any(|item| {
        item["type"] == "image"
            && item["mimeType"] == "image/png"
            && item["data"]
                .as_str()
                .is_some_and(|data| data.starts_with("iVBOR"))
    }));
    let mut images = Vec::new();
    for shot in [&captured["screenshot"], &mcp["screenshot"]] {
        assert_eq!(shot["source"], "emulated");
        let frame: Value =
            serde_json::from_slice(&std::fs::read(shot["framePath"].as_str().unwrap()).unwrap())
                .unwrap();
        assert_eq!(frame["version"], 1);
        let text: String = frame["cells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|cell| cell["text"].as_str().unwrap())
            .collect();
        assert!(text.contains("acme") && text.contains("1.0.0"), "{text}");
        let bytes = std::fs::read(shot["path"].as_str().unwrap()).unwrap();
        let image = image::load_from_memory(&bytes).unwrap();
        assert_eq!(shot["width"], image.width());
        assert_eq!(shot["height"], image.height());
        assert_eq!(
            u64::from(image.width()),
            frame["cols"].as_u64().unwrap() * 9
        );
        assert_eq!(
            u64::from(image.height()),
            frame["rows"].as_u64().unwrap() * 19
        );
        images.push(bytes);
    }
    assert_eq!(images[0], images[1]);
}

#[test]
fn terminal_capture_replays_the_failure_png_from_the_report() {
    let dir = tempfile::Builder::new()
        .prefix("tr-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = dir.path();
    let data = root.join("state");
    std::fs::create_dir(root.join("goals")).unwrap();
    std::fs::write(
        root.join("goals/mark.yml"),
        r#"version: 1
steps:
  - {id: start, terminal: open, with: {argv: [/bin/echo, '✓ saved'], cols: 40, rows: 10}}
  - {id: finish, terminal: wait_exit, with: {code: 0}}
  - {id: check, terminal: expect, with: {text: Missing}, timeout_ms: 300}
"#,
    )
    .unwrap();
    let run = testrun(
        root,
        &data,
        &[
            "--json",
            "suite",
            "run",
            "--no-keep-failed",
            "--report-dir",
            "report",
        ],
        false,
    );
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    let evidence = root.join("report/evidence/goals_mark.yml");
    let cast = evidence.join("terminal-1.cast");
    let replay = testrun(
        root,
        &data,
        &["--json", "snapshot", "render", cast.to_str().unwrap()],
        false,
    );
    assert!(replay.status.success(), "{replay:?}");
    let shot = json(&replay);
    assert_eq!(shot["source"], "replayed");
    assert_eq!(shot["missingGlyphs"], 0);
    let frame: Value =
        serde_json::from_slice(&std::fs::read(shot["framePath"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(frame["cells"][0]["text"], "✓");
    let expected = std::fs::read(evidence.join("failure.png")).unwrap();
    assert!(expected == std::fs::read(shot["path"].as_str().unwrap()).unwrap());
}

#[test]
fn terminal_capture_never_saves_masked_programs() {
    let dir = tempfile::Builder::new()
        .prefix("tr-")
        .tempdir_in("/tmp")
        .unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("goals")).unwrap();
    std::fs::write(
        root.join("goals/private.yml"),
        r#"version: 1
secrets: [token]
steps:
  - {id: start, terminal: open, with: {argv: [/bin/echo, Ready]}}
  - {id: ready, terminal: expect, with: {text: Ready}}
  - {id: check, terminal: expect, with: {text: Missing}, timeout_ms: 300}
"#,
    )
    .unwrap();
    let output = Command::new(binary())
        .current_dir(root)
        .env("TESTRUN_DATA_ROOT", root.join("state"))
        .env("TESTRUN_SECRET_TOKEN", "redacted-value")
        .args([
            "--json",
            "suite",
            "run",
            "--no-keep-failed",
            "--report-dir",
            "report",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let evidence = root.join("report/evidence/goals_private.yml");
    let transcript = std::fs::read_to_string(evidence.join("transcript.txt")).unwrap();
    assert!(
        transcript.contains("Terminal screenshot skipped"),
        "{transcript}"
    );
    for file in ["failure.png", "failure.frame.json", "terminal-1.cast"] {
        assert!(!evidence.join(file).exists());
    }
}

fn mcp_tool(root: &Path, data: &Path, name: &str, arguments: Value) -> Value {
    let mut server = Command::new(binary())
        .current_dir(root)
        .env("TESTRUN_DATA_ROOT", data)
        .env("CI", "true")
        .args(["mcp", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acme-test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":arguments}}),
    ];
    {
        use std::io::Write as _;
        let mut stdin = server.stdin.take().unwrap();
        for request in requests {
            writeln!(stdin, "{request}").unwrap();
        }
        let reader = std::io::BufReader::new(server.stdout.take().unwrap());
        let mut answer = None;
        for line in std::io::BufRead::lines(reader) {
            let message: Value = serde_json::from_str(&line.unwrap()).unwrap();
            if message["id"] == 2 {
                answer = Some(message);
                break;
            }
        }
        drop(stdin);
        let Some(answer) = answer else {
            let mut stderr = String::new();
            std::io::Read::read_to_string(&mut server.stderr.take().unwrap(), &mut stderr).unwrap();
            panic!("{name} did not answer: {stderr}");
        };
        let _ = server.wait();
        assert_ne!(answer["result"]["isError"], true, "{answer:#}");
        answer["result"].clone()
    }
}

/// Goals given as absolute paths match the known-failures baseline and are
/// reported by their root-relative names; a failed `--json` suite prints one
/// document; and a caller's `HOME` override leaves no real home in evidence.
#[test]
fn absolute_goal_paths_match_the_baseline_and_json_prints_one_document() {
    let dir = project();
    let root = dir.path();
    std::fs::write(
        root.join("testrun.yml"),
        format!("{CONFIG}      suite:\n        baseline: tests/known-failures.txt\n"),
    )
    .unwrap();
    for (name, code) in [("known", 3), ("fixed", 0)] {
        std::fs::write(
            root.join(format!("goals/{name}.yml")),
            format!("version: 1\nsteps:\n  - id: check\n    run: [/bin/sh, -c, 'exit {code}']\n"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(
        root.join("tests/known-failures.txt"),
        "goals/known.yml\ngoals/fixed.yml\n",
    )
    .unwrap();
    let data = tempfile::Builder::new()
        .prefix("tr-")
        .tempdir_in("/tmp")
        .unwrap();
    let real_home = dirs::home_dir().unwrap();
    let fake_home = data.path().join("home");
    std::fs::create_dir_all(&fake_home).unwrap();
    let data = data.path().join("state");
    let suite = |goal: &str| {
        Command::new(binary())
            .current_dir(root)
            .env("TESTRUN_DATA_ROOT", &data)
            .env("HOME", &fake_home)
            .env(
                "PATH",
                format!("{}/.acme-bin:/usr/bin:/bin", real_home.display()),
            )
            .env_remove("GITHUB_ACTIONS")
            .env_remove("CI")
            .args(["--json", "suite", "run", "--root"])
            .arg(root)
            .arg(root.join(goal))
            .args(["--report-dir", "report"])
            .output()
            .unwrap()
    };

    let known = suite("goals/known.yml");
    assert!(known.status.success(), "{known:?}");
    let report = json(&known);
    assert_eq!(report["goals"][0]["goal"], "goals/known.yml");
    assert_eq!(outcome(&report), "known", "{report:#}");
    let evidence =
        std::fs::read_to_string(root.join("report/evidence/goals_known.yml/result.json")).unwrap();
    let real_home = real_home.to_string_lossy();
    assert!(!evidence.contains(real_home.as_ref()), "{evidence}");
    assert!(evidence.contains("[HOST_HOME]/.acme-bin"), "{evidence}");

    let fixed = suite("goals/fixed.yml");
    assert_eq!(fixed.status.code(), Some(1), "{fixed:?}");
    let report = json(&fixed);
    assert_eq!(report["goals"][0]["goal"], "goals/fixed.yml");
    assert_eq!(outcome(&report), "fixed", "{report:#}");
    // `--json` promises one document: the report, and nothing on stderr.
    assert_eq!(
        String::from_utf8_lossy(&fixed.stdout).lines().count(),
        1,
        "{fixed:?}"
    );
    assert!(fixed.stderr.is_empty(), "{fixed:?}");
    assert!(!String::from_utf8_lossy(&fixed.stdout).contains(real_home.as_ref()));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one connect, act and disconnect session through the real CLI, checked step by step"
)]
fn connect_runs_the_declared_binary_and_refuses_path_lookup() {
    let dir = project();
    let root = dir.path();
    let data = tempfile::Builder::new()
        .prefix("tr-")
        .tempdir_in("/tmp")
        .unwrap();
    let data = data.path().join("state");
    let refused = testrun(
        root,
        &data,
        &[
            "--json",
            "connect",
            "--kind",
            "command",
            "--program",
            "git",
            "--",
            "--version",
        ],
        false,
    );
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(
        json(&refused)["error"]["code"],
        "BINARY_NOT_DECLARED",
        "{refused:?}"
    );

    let connected = testrun(
        root,
        &data,
        &[
            "--json",
            "connect",
            "--kind",
            "command",
            "--program",
            "acme",
            "--fixture",
            "repo",
            "--",
            "--version",
        ],
        false,
    );
    assert!(connected.status.success(), "{connected:?}");
    let connected = json(&connected);
    let target = connected["targetId"].as_str().unwrap().to_owned();
    assert_eq!(connected["binary"]["source"], "declared", "{connected:#}");
    assert_eq!(
        connected["binary"]["version"], "acme 1.0.0",
        "{connected:#}"
    );
    let run_root = connected["runRoot"].as_str().unwrap().to_owned();
    assert!(
        !run_root.starts_with(root.to_str().unwrap()),
        "the run root is not the project: {connected:#}"
    );

    let waited = testrun(
        root,
        &data,
        &[
            "--json",
            "--target",
            &target,
            "wait",
            "{\"exit\":0}",
            "--timeout-ms",
            "20000",
        ],
        false,
    );
    assert!(waited.status.success(), "{waited:?}");
    assert_eq!(json(&waited)["outcome"], "settled");
    let observed = testrun(
        root,
        &data,
        &["--json", "--target", &target, "observe"],
        false,
    );
    let observed = json(&observed);
    assert!(
        observed["output"]["text"]
            .as_str()
            .unwrap()
            .contains("acme 1.0.0"),
        "{observed:#}"
    );
    let closed = testrun(
        root,
        &data,
        &["--json", "--target", &target, "disconnect"],
        false,
    );
    assert!(closed.status.success(), "{closed:?}");
    assert!(
        !Path::new(&run_root).exists(),
        "disconnect removes only this run root"
    );
    let stop = testrun(root, &data, &["--json", "manager", "stop"], false);
    assert!(stop.status.success(), "{stop:?}");
}
