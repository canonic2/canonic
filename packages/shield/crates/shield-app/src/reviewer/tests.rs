//! Behavioral tests for Shield's pre-evaluation reviewer configuration,
//! bounded context gathering, verdict parsing, CLI execution and native hooks.
use super::*;
use assert_fs::prelude::*;
use serde_json::json;

#[test]
fn script_file_operand_identifies_files_and_skips_inline_code() {
    let args = |words: &[&str]| words.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        context::script_file_operand(
            "node",
            &args(&["--input-type", "module", "scripts/build.mjs", "--watch"])
        ),
        Some("scripts/build.mjs")
    );
    assert_eq!(
        context::script_file_operand("node", &args(&["-e", "console.log(1)"])),
        None
    );
    assert_eq!(
        context::script_file_operand("node", &args(&["--eval=1+1"])),
        None
    );
    assert_eq!(
        context::script_file_operand("python3", &args(&["-u", "tools/check.py", "arg1"])),
        Some("tools/check.py")
    );
    assert_eq!(
        context::script_file_operand("python3", &args(&["-c", "print(1)"])),
        None
    );
    assert_eq!(
        context::script_file_operand("python3", &args(&["-m", "pytest"])),
        None
    );
    assert_eq!(
        context::script_file_operand("bash", &args(&["-euo", "pipefail", "scripts/deploy.sh"])),
        Some("scripts/deploy.sh")
    );
    assert_eq!(
        context::script_file_operand("bash", &args(&["-c", "echo hi"])),
        None
    );
    assert_eq!(context::script_file_operand("sh", &args(&["-s"])), None);
    assert_eq!(
        context::script_file_operand("bun", &args(&["run", "scripts/gen.ts"])),
        Some("scripts/gen.ts")
    );
    assert_eq!(
        context::script_file_operand("pwsh", &args(&["-NoProfile", "-File", "run.ps1"])),
        Some("run.ps1")
    );
    assert_eq!(
        context::script_file_operand("pwsh", &args(&["-Command", "Get-ChildItem"])),
        None
    );
}

#[test]
fn verdict_parser_handles_direct_claude_gemini_fenced_and_rejects_malformed() {
    let direct = prompt::parse_verdict(
        "codex",
        r#"{"decision":"allow","reason":"Prints build metadata only."}"#,
    )
    .unwrap();
    assert_eq!(direct.decision, Decision::Allow);
    assert_eq!(direct.reason, "Prints build metadata only.");

    let claude_structured = prompt::parse_verdict(
        "claude",
        r#"{"type":"result","is_error":false,"structured_output":{"decision":"deny","reason":"Attempts to exfiltrate credentials."}}"#,
    )
    .unwrap();
    assert_eq!(claude_structured.decision, Decision::Deny);

    let claude_result_fenced = prompt::parse_verdict(
        "claude",
        r#"{"type":"result","result":"```json\n{\"decision\":\"ask\",\"reason\":\"Deletes build artifacts.\"}\n```"}"#,
    )
    .unwrap();
    assert_eq!(claude_result_fenced.decision, Decision::Ask);

    let gemini_wrapped = prompt::parse_verdict(
        "gemini",
        r#"{"response":"{\"decision\":\"allow\",\"reason\":\"Read-only inspection script.\"}"}"#,
    )
    .unwrap();
    assert_eq!(gemini_wrapped.decision, Decision::Allow);

    // Malformed / error envelopes must fail closed.
    for bad in [
        "",
        "allow",
        r#"{"type":"result","is_error":true,"result":"boom"}"#,
        r#"{"decision":"approve","reason":"wrong enum"}"#,
        r#"{"decision":"allow","reason":"   "}"#,
        r#"{"decision":"allow","reason":"ok","extra":true}"#,
    ] {
        assert!(
            prompt::parse_verdict("claude", bad).is_err(),
            "expected error for {bad:?}"
        );
    }
}

#[test]
fn context_gathering_reads_in_project_scripts_and_blocks_excluded_or_outside_files() {
    let temp = assert_fs::TempDir::new().unwrap();
    let project = temp.child("project");
    project.create_dir_all().unwrap();
    project
        .child("ok.js")
        .write_str("console.log('ok')\n")
        .unwrap();
    project
        .child("secrets/key.js")
        .write_str("SECRET=1\n")
        .unwrap();
    project
        .child(".shield/config.yml")
        .write_str("schema_version: 2\n")
        .unwrap();
    temp.child("outside.js").write_str("outside()\n").unwrap();

    let project_root = project.path().canonicalize().unwrap();
    let outside_path = temp.child("outside.js").path().canonicalize().unwrap();
    let mut access_paths = crate::configuration::AccessPaths::default();
    access_paths.deny_read.push("secrets".into());

    let analysis = |script: &str| {
        json!({
            "source": format!("node {script}"),
            "operations": [{
                "source_unit": 0,
                "cwd": project_root.to_str().unwrap(),
                "agent_review": true,
                "request": {"executable": "node", "arguments": [script]},
                "evaluation": {"matches": [{"applied": true, "agent_review": true, "rule_id": "r1"}]}
            }]
        })
    };

    // Allowed project file is read.
    let a = analysis("ok.js");
    let ctx = context::gather(&Request {
        project_root: &project_root,
        cwd: &project_root,
        shell_source: "node ok.js",
        shell_analysis: &a,
        access_paths: &access_paths,
        working_files: None,
    });
    assert_eq!(ctx.files.len(), 1);
    match &ctx.files[0].status {
        context::FileStatus::Read { content, truncated } => {
            assert_eq!(content, "console.log('ok')\n");
            assert!(!truncated);
        }
        other @ context::FileStatus::Skipped(_) => panic!("expected Read, got {other:?}"),
    }

    // Excluded, .shield, and outside files are never read.
    for (label, target) in [
        ("deny_read", "secrets/key.js"),
        (".shield", ".shield/config.yml"),
        ("outside", outside_path.to_str().unwrap()),
    ] {
        let a = analysis(target);
        let ctx = context::gather(&Request {
            project_root: &project_root,
            cwd: &project_root,
            shell_source: &format!("node {target}"),
            shell_analysis: &a,
            access_paths: &access_paths,
            working_files: None,
        });
        assert_eq!(ctx.files.len(), 1, "{label}");
        assert!(
            matches!(ctx.files[0].status, context::FileStatus::Skipped(_)),
            "{label} should be skipped, got {:?}",
            ctx.files[0].status
        );
    }
}

#[cfg(unix)]
mod unix_native_hook {
    use super::*;
    use crate::{
        agents::{Event, find, translate_event},
        configuration::settings::Reviewer,
    };
    use std::{fs, path::PathBuf};

    struct HookFixture {
        _root: assert_fs::TempDir,
        project_root: PathBuf,
        stub_dir: assert_fs::TempDir,
    }

    impl HookFixture {
        fn new() -> Self {
            let (root, _context) = crate::review::enrolled_fixture();
            let project_root = root.path().canonicalize().unwrap();
            fs::write(
                project_root.join(".shield/config.yml"),
                "schema_version: 2\npacks: []\nrules: rules.yml\n",
            )
            .unwrap();
            let rules = crate::policy::rules::document(&[json!({
                "id": "script-agent-review",
                "decision": "allow",
                "agent_review": true,
                "conditions": {
                    "domain": "argv",
                    "executable": {"one_of": ["node", "python3", "bash"]},
                    "cwd": {"within": {"root": "project"}},
                    "arguments": {"kind": "any"}
                }
            })])
            .unwrap();
            fs::write(project_root.join(".shield/rules.yml"), rules.to_string()).unwrap();
            fs::write(project_root.join("hello.js"), "console.log('hello');\n").unwrap();
            Self {
                _root: root,
                project_root,
                stub_dir: assert_fs::TempDir::new().unwrap(),
            }
        }

        fn write_stub(&self, name: &str, body: &str) -> PathBuf {
            use std::os::unix::fs::PermissionsExt;
            let path = self.stub_dir.path().join(name);
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        fn set_local_reviewer(
            &self,
            agent: &str,
            executable: &std::path::Path,
            timeout: Option<u64>,
        ) {
            use std::fmt::Write as _;
            let mut yaml = format!(
                "schema_version: 2\nreviewer:\n  agent: {agent}\n  executable: {}\n",
                serde_json::to_string(executable.to_str().unwrap()).unwrap()
            );
            if let Some(seconds) = timeout {
                let _ = writeln!(yaml, "  timeout_seconds: {seconds}");
            }
            fs::write(self.project_root.join(".shield/config.local.yml"), yaml).unwrap();
        }

        fn run_hook(&self, command: &str) -> serde_json::Value {
            let payload = json!({
                "session_id": "sess-agent-review",
                "cwd": self.project_root.to_str().unwrap(),
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": command},
                "tool_use_id": "tool-1"
            });
            translate_event(
                &self.project_root,
                find("claude").unwrap(),
                &serde_json::to_vec(&payload).unwrap(),
                Event::Before,
                &crate::diagnostics::Log::disabled(),
            )
        }
    }

    fn abstain() -> serde_json::Value {
        find("claude").unwrap().abstain(Event::Before)
    }

    #[test]
    fn native_hook_agent_review_handles_missing_allow_ask_and_deny() {
        let fx = HookFixture::new();

        // 1. Missing reviewer executable fails closed to Ask.
        let missing = fx.stub_dir.path().join("does-not-exist-reviewer");
        fx.set_local_reviewer("claude", &missing, None);
        let reply = fx.run_hook("node hello.js");
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "ask",
            "missing reviewer must fail closed to ask: {reply}"
        );

        // 2. Allow verdict passes script contents on stdin and records history.
        let captured = fx.stub_dir.path().join("stdin.txt");
        let allow_stub = fx.write_stub(
            "reviewer-allow.sh",
            &format!(
                "#!/bin/sh\ncat > '{}'\nprintf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"structured_output\":{{\"decision\":\"allow\",\"reason\":\"Harmless greeting script.\"}}}}'\n",
                captured.display()
            ),
        );
        fx.set_local_reviewer("claude", &allow_stub, Some(10));
        let reply = fx.run_hook("node hello.js");
        assert_eq!(reply, abstain(), "{reply}");
        assert!(
            fs::read_to_string(&captured)
                .unwrap()
                .contains("console.log('hello');")
        );
        let history = crate::review::history_events(&fx.project_root).unwrap();
        assert!(
            history["events"].as_array().unwrap().iter().any(|event| {
                event["details"]["agent_review"]["outcome"] == "allowed"
                    && event["details"]["agent_review"]["files_inspected"] == json!(["hello.js"])
                    && event["details"]["disposition"] == "allowed"
            }),
            "history must record agent_review allow outcome: {history}"
        );

        // 3. Ask verdict asks with the reviewer's reason.
        let ask_stub = fx.write_stub(
            "reviewer-ask.sh",
            "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"decision\":\"ask\",\"reason\":\"Modifies local files.\"}'\n",
        );
        fx.set_local_reviewer("claude", &ask_stub, None);
        let reply = fx.run_hook("node -e 'require(\"fs\").unlinkSync(\"x\")'");
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "ask",
            "{reply}"
        );
        assert!(
            reply["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap_or_default()
                .contains("Modifies local files."),
            "{reply}"
        );

        // 4. Deny verdict denies with the reviewer's reason.
        let deny_stub = fx.write_stub(
            "reviewer-deny.sh",
            "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"decision\":\"deny\",\"reason\":\"Exfiltrates SSH keys.\"}'\n",
        );
        fx.set_local_reviewer("claude", &deny_stub, None);
        let reply = fx.run_hook("python3 -c 'import urllib; ...'");
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "deny",
            "{reply}"
        );
        assert!(
            reply["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap_or_default()
                .contains("Exfiltrates SSH keys."),
            "{reply}"
        );
    }

    #[test]
    fn native_hook_agent_review_respects_protection_and_sibling_asks() {
        let fx = HookFixture::new();
        let marker = fx.stub_dir.path().join("should-not-run");
        let tracking_stub = fx.write_stub(
            "reviewer-track.sh",
            &format!(
                "#!/bin/sh\ntouch '{}'\nprintf '%s\\n' '{{\"decision\":\"allow\",\"reason\":\"ok\"}}'\n",
                marker.display()
            ),
        );
        fx.set_local_reviewer("claude", &tracking_stub, None);

        // Protected path blocks BEFORE reviewer runs.
        let reply = fx.run_hook("node hello.js > .shield/state/state.json");
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "deny",
            "{reply}"
        );
        assert!(!marker.exists());

        // Sibling unmatched Ask prevents reviewer from running.
        let reply = fx.run_hook("node hello.js && some_unknown_command");
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "ask",
            "{reply}"
        );
        assert!(!marker.exists());

        // `bash -c` allows when safe and blocks protected paths before reviewer.
        let reply = fx.run_hook("bash -c 'echo hi'");
        assert_eq!(reply, abstain(), "{reply}");
        assert!(marker.exists());
        fs::remove_file(&marker).unwrap();
        let reply = fx.run_hook("bash -c 'rm .shield/state/state.json'");
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "deny",
            "{reply}"
        );
        assert!(!marker.exists());
    }

    #[test]
    fn native_hook_agent_review_handles_timeout_and_codex_output_file() {
        let fx = HookFixture::new();

        // Timeout fails closed to Ask.
        let slow_stub = fx.write_stub("reviewer-slow.sh", "#!/bin/sh\nsleep 5\n");
        fx.set_local_reviewer("claude", &slow_stub, Some(1));
        let reply = fx.run_hook("node hello.js");
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "ask",
            "{reply}"
        );
        assert!(
            reply["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap_or_default()
                .contains("timed out"),
            "{reply}"
        );

        // Codex stub writing to --output-last-message works cleanly.
        let codex_stub = fx.write_stub(
            "reviewer-codex.sh",
            "#!/bin/sh\nout=''\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = '--output-last-message' ]; then out=\"$2\"; shift 2; continue; fi\n  shift\ndone\ncat >/dev/null\nprintf '%s\\n' '{\"decision\":\"allow\",\"reason\":\"Codex verified benign.\"}' > \"$out\"\n",
        );
        fx.set_local_reviewer("codex", &codex_stub, None);
        let reply = fx.run_hook("node hello.js");
        assert_eq!(reply, abstain(), "{reply}");

        let valid = Reviewer {
            agent: "gemini".into(),
            model: Some("gemini-2.5-flash".into()),
            executable: Some(codex_stub.to_str().unwrap().into()),
            timeout_seconds: Some(15),
        };
        assert!(valid.validate().is_ok());
    }
}
