//! Real evaluator and retained project state through scoped native adapters.
use super::*;
use crate::{configuration::Bundle, review};
use std::fs;
mod automatic_mcp;
mod completion_history;
mod downloaded_code;
mod google;
mod mcp_connections;
#[cfg(unix)]
mod mcp_local_stdio;
mod mcp_scope_conflicts;
mod pack_suggestions;
#[cfg(unix)]
mod protected_reads;
mod working_files;

fn confirm_mode(context: &review::Context, connection: &review::mcp::Connection, name: &str) {
    let (_, binding) =
        review::mcp::admin_confirmation(context, connection, name, &json!({}), &|| Ok(()))
            .unwrap()
            .unwrap();
    let response = review::mcp::call_with_bound_confirmation(
        context,
        connection,
        name,
        &json!({}),
        &|| Ok(()),
        true,
        Some(binding),
    );
    assert!(response["error"].is_null(), "{response}");
}

#[test]
fn shield_mode_hook_entry_reads_checkpoint_once() {
    use clap::Parser as _;
    let (root, mut context) = fixture();
    context.agent = Some("claude".into());
    let connection = review::mcp::Connection::new("acme-read-count".into());
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    for paused in [false, true] {
        if paused {
            confirm_mode(&context, &connection, "disable");
        }
        for agent in ["claude", "codex"] {
            let request = log.request("hook", "status", None, None).unwrap();
            {
                let _scope = request.enter();
                let reply = tool(root.path(), agent, "mcp__shield__status", &json!({}));
                if paused {
                    assert_eq!(reply, json!({}));
                } else {
                    assert_ne!(
                        reply["hookSpecificOutput"]["permissionDecision"], "deny",
                        "{reply}"
                    );
                }
                assert_eq!(
                    request.recorded_count("state.checkpoint_reads"),
                    1,
                    "{agent}, paused={paused}"
                );
            }
            request.finish("success");
        }
    }
}

/// Hooks decide by the policy files' plan and read the checkpoint for runtime
/// state only: no request captures the files into review state.
#[test]
fn hook_evaluation_captures_no_policy_into_review_state() {
    use clap::Parser as _;
    let (root, _) = fixture();
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    for agent in ["claude", "codex"] {
        for _ in 0..2 {
            let request = log.request("hook", "evaluate", None, None).unwrap();
            {
                let _scope = request.enter();
                tool(root.path(), agent, "Bash", &json!({"command":"git status"}));
                assert_eq!(request.recorded_count("policy.captures"), 0, "{agent}");
                // Only compiling a plan the cache lacks reads the sources,
                // validating them or reusing this process's validation.
                assert_eq!(
                    request.recorded_count("policy.source_captures")
                        + request.recorded_count("policy.source_capture_reuses"),
                    request.recorded_count("policy.plan_misses"),
                    "{agent}"
                );
            }
            request.finish("success");
        }
    }
}

/// Status reads a plan only when one is already compiled; it never compiles.
#[test]
fn status_never_compiles_a_plan_and_reports_coverage_unchecked_without_one() {
    use clap::Parser as _;
    let (root, context) = fixture();
    // A hand edit gives the files a key no plan is compiled for yet.
    let config = root.path().join(".shield/config.yml");
    let edited = format!("# Acme edit\n{}", std::fs::read_to_string(&config).unwrap());
    std::fs::write(&config, edited).unwrap();
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    let connection = review::mcp::Connection::new("acme-status".into());
    let status = |expected: &str| {
        let request = log.request("command", "status", None, None).unwrap();
        {
            let _scope = request.enter();
            let value = review::mcp::call(&context, &connection, "status", &json!({}), &|| Ok(()));
            assert_eq!(request.recorded_count("policy.plan_misses"), 0, "{value}");
            assert_eq!(
                value["data"]["coverage"]["policy_inspection"]["availability"], expected,
                "{value}"
            );
        }
        request.finish("success");
    };
    status("unchecked");
    // A request compiles the plan; status then uses it.
    tool(
        root.path(),
        "claude",
        "Bash",
        &json!({"command":"git status"}),
    );
    status("current");
}

#[test]
fn shield_mode_disabled_defers_to_host_permissions_and_enable_restores_checks() {
    let (root, mut context) = fixture();
    commit_policy_files(root.path());
    context.agent = Some("claude".into());
    let connection = review::mcp::Connection::new("acme-mode".into());
    let toggle = |name| confirm_mode(&context, &connection, name);
    for enabled in [false, true] {
        toggle(if enabled { "enable" } else { "disable" });
        for agent in crate::agents::ADAPTERS {
            let id = agent.spec().id;
            let (name, input) = match id {
                "gemini" => (
                    "run_shell_command",
                    json!({"command":"git reset --hard","dir_path":root.path()}),
                ),
                "agy" => (
                    "run_command",
                    json!({"CommandLine":"git reset --hard","Cwd":root.path()}),
                ),
                "copilot-cli" => (
                    "bash",
                    json!({"command":"git reset --hard","description":"Acme reset"}),
                ),
                "opencode" => ("write", json!({"filePath":"notes.txt","content":"Acme"})),
                _ => ("Bash", json!({"command":"git reset --hard"})),
            };
            let result = tool(root.path(), id, name, &input);
            let abstained = agent.abstain(Event::Before);
            if enabled {
                assert_ne!(result, abstained, "{id}: {result}");
            } else {
                assert_eq!(result, abstained, "{id}: {result}");
                let own = match id {
                    "gemini" => {
                        let mut host = native_host(
                            root.path(),
                            id,
                            "BeforeTool",
                            "mcp_shield_enable",
                            &json!({}),
                        );
                        host["mcp_context"] = json!({"server_name":"shield","tool_name":"enable"});
                        translate_for(
                            root.path(),
                            id,
                            Event::Before,
                            &serde_json::to_vec(&host).unwrap(),
                        )
                    }
                    "agy" => tool(
                        root.path(),
                        id,
                        "call_mcp_tool",
                        &json!({"ServerName":"shield","ToolName":"enable","Arguments":{}}),
                    ),
                    "copilot-cli" => tool(root.path(), id, "shield-enable", &json!({})),
                    "opencode" => tool(root.path(), id, "shield_enable", &json!({})),
                    _ => tool(root.path(), id, "mcp__shield__enable", &json!({})),
                };
                assert_eq!(own, abstained, "{id}: {own}");
            }
        }
    }
}

#[test]
fn disabled_enforcement_still_refuses_forged_authority_and_operator_commands() {
    let (root, mut context) = fixture();
    context.agent = Some("claude".into());
    let connection = review::mcp::Connection::new("acme-guarded-pause".into());
    confirm_mode(&context, &connection, "disable");
    let path = root.path().join(".shield/state/state.json");
    let before = fs::read(&path).unwrap();
    let mut forged: Value = serde_json::from_slice(&before).unwrap();
    forged["operator"]["integration"]["binary"] = json!("/fixture/forged-shield");
    let forged = forged.to_string();
    let denied = |agent: &str, reply: Value| {
        let decision = denial_decision(&reply);
        assert_eq!(decision, "deny", "{agent}: {reply}");
    };
    for adapter in crate::agents::ADAPTERS {
        let agent = adapter.spec().id;
        let write = |path: &Path| match agent {
            "codex" => tool(
                root.path(),
                agent,
                "apply_patch",
                &json!({"command":format!("*** Begin Patch\n*** Update File: {}\n@@\n-old\n+{}\n*** End Patch",path.display(),forged)}),
            ),
            "gemini" => tool(
                root.path(),
                agent,
                "write_file",
                &json!({"file_path":path,"content":forged}),
            ),
            "agy" => tool(
                root.path(),
                agent,
                "write_to_file",
                &json!({"TargetFile":path,"CodeContent":forged}),
            ),
            "copilot-cli" => tool(
                root.path(),
                agent,
                "create",
                &json!({"path":path,"file_text":forged}),
            ),
            "opencode" => tool(
                root.path(),
                agent,
                "write",
                &json!({"filePath":path,"content":forged}),
            ),
            _ => tool(
                root.path(),
                agent,
                "Write",
                &json!({"file_path":path,"content":forged}),
            ),
        };
        denied(agent, write(&path));
        assert_eq!(
            write(&root.path().join("notes.txt")),
            adapter.abstain(Event::Before),
            "{agent}"
        );
        #[cfg(unix)]
        {
            let alias = root.path().join(format!("authority-alias-{agent}"));
            std::os::unix::fs::symlink(&path, &alias).unwrap();
            denied(agent, write(&alias));
        }
        for source in [
            "printf forged > .shield/state/state.json",
            "sh -c 'printf forged > .shield/state/state.json'",
            "printf forged > .shield/review/state.json",
            "sh -c 'printf forged > .shield/review/state.json'",
            "rm -rf .shield",
            "mv .shield .shield-old",
            "shield enable",
            "shield session grant approve forged-grant",
            "node tools/report.mjs > .shield/state/state.json",
            "node tools/report.mjs \"$ACME_REPORT\" && rm -rf .shield",
            "eval \"$ACME_UNVERIFIED_COMMAND\"; shield enable",
        ] {
            denied(agent, shell_tool(root.path(), agent, source));
        }
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    confirm_mode(&context, &connection, "enable");
    let after: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let before: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(after["operator"], before["operator"]);
    assert_eq!(after["session_grants"], before["session_grants"]);
}

#[cfg(unix)]
#[test]
fn disabled_enforcement_follows_linked_and_deleted_working_folders() {
    let (root, mut context) = fixture();
    context.agent = Some("claude".into());
    let connection = review::mcp::Connection::new("acme-linked-pause".into());
    confirm_mode(&context, &connection, "disable");
    let at = |cwd: &Path, source: &str| {
        let input = json!({"command":source});
        let mut host = native_host(root.path(), "claude", "PreToolUse", "Bash", &input);
        host["cwd"] = json!(cwd);
        translate(root.path(), "claude", &serde_json::to_vec(&host).unwrap())
    };
    // The shell may keep the link's spelling, whose parent is the project.
    let folder = root.path().join("nested/app");
    fs::create_dir_all(&folder).unwrap();
    let link = root.path().join("app-link");
    std::os::unix::fs::symlink(&folder, &link).unwrap();
    let linked = at(&link, "cd .. && printf x > .shield/config.yml");
    assert_eq!(denial_decision(&linked), "deny", "{linked}");
    let gone = at(&root.path().join("deleted"), "printf x > notes.txt");
    assert!(gone.to_string().contains("no longer exists"), "{gone}");
}

#[test]
fn disabled_enforcement_leaves_partly_analyzed_commands_to_the_host() {
    let (root, mut context) = fixture();
    context.agent = Some("claude".into());
    let connection = review::mcp::Connection::new("acme-partial-pause".into());
    confirm_mode(&context, &connection, "disable");
    for adapter in crate::agents::ADAPTERS {
        let agent = adapter.spec().id;
        // OpenCode reports every shell launch as unmodeled.
        if agent == "opencode" {
            continue;
        }
        // Codex and Gemini submit PowerShell on Windows, whose parser reads
        // only literal calls to a few programs.
        let powershell = cfg!(windows) && ["codex", "gemini"].contains(&agent);
        for (source, powershell_reads) in [
            ("node tools/report.mjs --body-file notes.txt", true),
            ("ACME_MODE=ci node tools/report.mjs", false),
            ("docker compose run --rm acme", false),
            ("python3 tools/report.py", false),
            ("ls \"$ACME_FOLDER\"", false),
            ("git log $(git merge-base HEAD main)", false),
            ("for name in a b; do echo \"$name\"; done", false),
            ("eval \"$ACME_UNVERIFIED_COMMAND\"", false),
        ] {
            let reply = shell_tool(root.path(), agent, source);
            if powershell && !powershell_reads {
                assert_eq!(denial_decision(&reply), "deny", "{agent}: {source}");
            } else {
                assert_eq!(reply, adapter.abstain(Event::Before), "{agent}: {source}");
            }
        }
    }
    let powershell = |source: &str| {
        tool(
            root.path(),
            "claude",
            "PowerShell",
            &json!({"command":source}),
        )
    };
    assert_eq!(powershell("node tools/report.mjs; git status"), json!({}));
    assert_unsupported_shell(&powershell("node tools/report.mjs | Out-File notes.txt"));
}

#[test]
fn native_denial_names_pipeline_commands_without_inventing_folder_access() {
    let (root, _) = fixture();
    fs::write(root.path().join("report.txt"), "Acme report").unwrap();
    fs::write(root.path().join("report.js"), "// Acme report\n").unwrap();
    for agent in ["claude", "codex"] {
        for source in [
            "head report.txt | head report.txt",
            "git reset --hard | head report.txt",
        ] {
            let value = call(root.path(), agent, source);
            if cfg!(windows) && agent == "codex" {
                assert_unsupported_shell(&value);
                continue;
            }
            let summary = value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap();
            assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
            assert!(summary.contains("`head` (rule `head`)"), "{value}");
            if source.starts_with("git") {
                assert!(summary.contains("`git` (rule `deny`)"), "{value}");
            }
            let context = value["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap();
            assert!(!context.contains("access_path_add"), "{value}");
            assert!(!summary.contains("report.txt"), "{value}");
            if source.starts_with("head") {
                assert_eq!(summary.matches("`head` (rule `head`)").count(), 2);
            }
        }
        let read = call(root.path(), agent, "cat report.txt");
        if cfg!(windows) && agent == "codex" {
            assert_unsupported_shell(&read);
            assert_permitted(&call(root.path(), agent, "node --check report.js"), agent);
        } else {
            assert_permitted(&read, agent);
        }
    }
    let value = tool(
        root.path(),
        "claude",
        "Monitor",
        &json!({"command":"head report.txt | head report.txt","description":"Acme output","timeout_ms":1000}),
    );
    let summary = value["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(summary.contains("`head` (rule `head`)"), "{value}");
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
}

fn fixture() -> (assert_fs::TempDir, review::Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"rules":[{"id":"allow","decision":"allow","reason":"Acme inspection","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["status"]}}},{"id":"literal","decision":"allow","reason":"Acme literal","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["read"]}}},{"id":"deny","decision":"deny","reason":"Acme destructive operation","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["reset","--hard"]}}},{"id":"ask","decision":"ask","reason":"Acme explicit approval","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["push"]}}},{"id":"read","decision":"allow","reason":"Acme text read","conditions":{"domain":"file","action":"read","sources":{"all":{"within":{"root":"project"}}}}},{"id":"write","decision":"allow","reason":"Acme project write","conditions":{"domain":"file","action":"write"},"requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"deny","message":"Write only inside the project."}},{"id":"cat","decision":"allow","reason":"Acme project read","conditions":{"domain":"argv","executable":"cat","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},"on_unmet":{"decision":"deny","message":"Read only inside the project."}},{"id":"head","decision":"deny","reason":"Acme catch-all read","conditions":{"domain":"argv","executable":"head","arguments":{"kind":"any"}},"guidance":{"message":"Use approved paths.","alternatives":["To use a folder outside the project, propose it with access_path_add."]}},{"id":"search","decision":"allow","reason":"Acme web search","conditions":{"domain":"web","action":"search","query":{"regex":"(?s).*"}}},{"id":"docs","decision":"allow","reason":"Acme docs","conditions":{"domain":"web","action":"fetch"},"requirements":{"url":{"schemes":["https"],"hosts":["docs.example.com"]}},"on_unmet":{"decision":"deny","message":"Fetch only https://docs.example.com pages."}}],"kind":"custom","capabilities":["argument-rules-v1","location-v1","regex-v1","requirements-v1","structured-rules-v1"]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    (root, context)
}

#[test]
fn copilot_reused_shells_retain_host_permissions_after_modeled_allow() {
    let (root, _) = fixture();
    let mut host = json!({"sessionId":"copilot-fixture","timestamp":1,"cwd":root.path(),
        "toolName":"bash","toolArgs":{"command":"git status","description":"Inspect status"}});
    let fresh = translate_for(
        root.path(),
        "copilot-cli",
        Event::Before,
        &serde_json::to_vec(&host).unwrap(),
    );
    assert_eq!(fresh["permissionDecision"], "allow", "{fresh}");
    host["toolArgs"]["shellId"] = json!("earlier-shell");
    let reused = translate_for(
        root.path(),
        "copilot-cli",
        Event::Before,
        &serde_json::to_vec(&host).unwrap(),
    );
    assert_eq!(reused, json!({}));
    host["toolArgs"]["command"] = json!("git reset --hard");
    let denied = translate_for(
        root.path(),
        "copilot-cli",
        Event::Before,
        &serde_json::to_vec(&host).unwrap(),
    );
    assert_eq!(denied["permissionDecision"], "deny", "{denied}");
}

#[test]
fn native_host_plugin_and_hook_directories_follow_project_access_paths() {
    let (root, _) = fixture();
    for path in [
        "ordinary.txt",
        ".opencode/plugins/other.js",
        ".opencode/tool/other.ts",
        ".opencode/tools/other.ts",
        ".github/hooks/other.json",
    ] {
        let value = tool(
            root.path(),
            "claude",
            "Write",
            &json!({"file_path":root.path().join(path),"content":"fixture"}),
        );
        assert_permitted(&value, "claude");
    }
}

/// Makes `folder` a Git repository with its policy files committed, so a
/// `git reset --hard` there leaves them unchanged and follows policy.
fn commit_policy_files(folder: &Path) {
    for arguments in [
        &["init", "-q"][..],
        &["add", "--", ".shield"],
        &[
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=acme@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "Acme policy",
        ],
    ] {
        let output = crate::test_support::git()
            .current_dir(folder)
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
    }
}

#[test]
fn native_tool_cwd_cannot_select_a_policy_but_a_codex_session_folder_does() {
    let (root, outer) = fixture();
    let sibling = assert_fs::TempDir::new().unwrap();
    let nested = root.path().join("nested");
    fs::create_dir(&nested).unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"loose","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"any"}}}]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    for cwd in [nested.as_path(), sibling.path()] {
        let inner = review::mcp::initialize_fixture(cwd, &bundle);
        assert_ne!(outer.project_id, inner.project_id);
        commit_policy_files(cwd);
    }
    let decide = |agent: &str, cwd: &Path| {
        let host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"authority","session_id":"test","cwd":cwd,"tool_input":{"command":"git reset --hard"}});
        translate(root.path(), agent, &serde_json::to_vec(&host).unwrap())
    };
    let outside = root.path().parent().unwrap();
    // Claude's cwd follows the agent's cd, so it never selects a project.
    for cwd in [nested.as_path(), sibling.path(), outside] {
        let value = decide("claude", cwd);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{value}"
        );
    }
    // Codex's cwd is the folder the person started the session in; like Git,
    // its nearest project decides, and outside every project nothing changes.
    assert_permitted(&decide("codex", &nested), "codex");
    assert_permitted(&decide("codex", sibling.path()), "codex");
    let value = decide("codex", outside);
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "{value}"
    );
}

#[cfg(unix)]
#[test]
fn claude_tools_keep_launch_policy_after_entering_a_nested_worktree() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = crate::policy::rules::document(&[
        json!({"id":"yarn-install","decision":"allow",
            "conditions":{"domain":"argv","executable":"yarn","arguments":{"kind":"exact","values":["install"]}},
            "requirements":{"cwd":{"within":{"root":"project","path":".gate/worktrees"}}},
            "on_unmet":{"decision":"deny"}}),
        json!({"id":"read","decision":"allow",
            "conditions":{"domain":"file","action":"read","sources":{"all":{"within":{"root":"project"}}}}}),
        json!({"id":"write","decision":"allow","conditions":{"domain":"file","action":"write"},
            "requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"deny"}}),
        json!({"id":"docs","decision":"allow","conditions":{"domain":"web","action":"fetch"},
            "requirements":{"url":{"schemes":["https"],"hosts":["docs.example.com"]}},"on_unmet":{"decision":"deny"}}),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    let root = Path::new(&context.project_root);
    let first = root.join(".gate/worktrees/first");
    let second = root.join(".gate/worktrees/second");
    for worktree in [&first, &second] {
        fs::create_dir_all(worktree.join(".shield")).unwrap();
        fs::write(
            worktree.join(".shield/config.yml"),
            "schema_version: 1\npacks: []\n",
        )
        .unwrap();
    }
    let tool = |cwd: &Path, name: &str, input: Value| {
        let host = native_host(cwd, "claude", "PreToolUse", name, &input);
        translate_hook(
            root,
            find("claude").unwrap(),
            &serde_json::to_vec(&host).unwrap(),
            Event::Before,
            &|name| (name == "CLAUDE_PROJECT_DIR").then(|| root.as_os_str().to_owned()),
            &crate::diagnostics::Log::disabled(),
        )
    };
    let decide = |cwd: &Path, command: &str| tool(cwd, "Bash", json!({"command":command}));
    let cd = |path: &Path| format!("cd '{}'", path.to_str().unwrap().replace('\'', "'\\''"));
    for (cwd, command) in [
        (root, format!("{} && yarn install", cd(&first))),
        (first.as_path(), format!("{} && yarn install", cd(&second))),
        (first.as_path(), cd(root)),
    ] {
        let reply = decide(cwd, &command);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "allow",
            "{command}: {reply}"
        );
    }

    let wrong_cwd = decide(&first, &format!("{} && yarn install", cd(root)));
    assert_eq!(
        wrong_cwd["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    let protected = decide(&first, "yarn install > .shield/config.yml");
    assert_eq!(
        protected["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    assert!(reason(&protected).contains("protected path"), "{protected}");

    fs::write(first.join("notes.txt"), "before").unwrap();
    for (name, input) in [
        ("Read", json!({"file_path":"notes.txt"})),
        (
            "Edit",
            json!({"file_path":"notes.txt","old_string":"before","new_string":"after"}),
        ),
        ("Glob", json!({"pattern":"*.txt"})),
        ("Grep", json!({"pattern":"before","glob":"*.txt"})),
        ("WebFetch", json!({"url":"https://docs.example.com/"})),
    ] {
        let reply = tool(&first, name, input);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "allow",
            "{name}: {reply}"
        );
    }
    let protected = tool(
        &first,
        "Write",
        json!({"file_path":".shield/config.yml","content":""}),
    );
    assert_eq!(
        protected["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    assert!(reason(&protected).contains("protected path"), "{protected}");

    let outside = assert_fs::TempDir::new().unwrap();
    let result = decide(outside.path(), "cd .");
    assert_eq!(result["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(reason(&result).contains("working directory"), "{result}");
}

#[test]
fn claude_hooks_follow_the_session_folder_after_a_move_or_into_a_worktree() {
    let (root, _) = fixture();
    // A worktree inside the checkout holds its own committed project and the
    // parent's ignored agent settings, whose hooks name the parent.
    let worktree = root.path().join(".gate/workspaces/feature");
    fs::create_dir_all(&worktree).unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"loose","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"any"}}}]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(&worktree, &bundle);
    commit_policy_files(&worktree);
    let moved = root.path().join("moved-away");
    let decide = |launch: &Path, session: &Path, cwd: &Path| {
        let host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"session","session_id":"test","cwd":cwd,"tool_input":{"command":"git reset --hard"}});
        let session = session.as_os_str().to_owned();
        let value = translate_hook(
            launch,
            find("claude").unwrap(),
            &serde_json::to_vec(&host).unwrap(),
            Event::Before,
            &|name| (name == "CLAUDE_PROJECT_DIR").then(|| session.clone()),
            &crate::diagnostics::Log::disabled(),
        );
        (
            value["hookSpecificOutput"]["permissionDecision"].clone(),
            value.to_string(),
        )
    };
    // The worktree's own policy decides, whether its hooks name the parent or
    // a folder the checkout was moved away from.
    for launch in [root.path(), moved.as_path()] {
        let (decision, reply) = decide(launch, &worktree, &worktree);
        assert_eq!(decision, "allow", "{reply}");
    }
    // A session started in the parent cannot reach the worktree's policy by cd.
    let (decision, reply) = decide(root.path(), root.path(), &worktree);
    assert_eq!(decision, "deny", "{reply}");
    // A fresh worktree enforces its own files with no step rather than
    // borrowing the parent's policy (which denies this command); its empty
    // policy asks. Its MCP server serves the same worktree.
    let fresh = root.path().join(".gate/workspaces/fresh");
    fs::create_dir_all(fresh.join(".shield")).unwrap();
    fs::write(
        fresh.join(".shield/config.yml"),
        "schema_version: 1\npacks: []\n",
    )
    .unwrap();
    let (decision, reply) = decide(root.path(), &fresh, &fresh);
    assert_eq!(decision, "ask", "{reply}");
    assert!(fresh.join(".shield/state/state.json").is_file());
    assert_eq!(
        crate::mcp_io::serve_project(Some(Path::new(".")), &fresh, Some(&fresh)).unwrap(),
        fresh.canonicalize().unwrap()
    );
}

#[test]
fn native_pagers_keep_command_review_and_protected_path_guards() {
    let (root, _) = fixture();
    fs::write(root.path().join("report.txt"), "Acme report").unwrap();
    for (agent, expected) in [("claude", "ask"), ("codex", "deny")] {
        for source in [
            "less report.txt",
            "more report.txt",
            "LESSOPEN='|./pager-helper %s' less report.txt",
            "less report.txt | sed -n 1p",
            // Agent settings in the project read like any other file.
            "less .mcp.json",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], expected,
                "{source}: {value}"
            );
        }
        for source in [
            "more .shield/state/state.json",
            "more .shield/review/state.json",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{source}: {value}"
            );
        }
    }
}

#[test]
fn native_download_outputs_keep_protected_paths_blocked_in_attached_options() {
    let (root, _) = fixture();
    for agent in ["claude", "codex"] {
        for option in [
            "curl -fsSo",
            "curl -fsS -o ",
            "wget --no-hsts --no-netrc -qO",
            "wget --no-hsts --no-netrc -q -O ",
            "wget --no-hsts --no-netrc --output-document=",
        ] {
            // Agent settings in the project are ordinary download targets.
            for path in [
                "download.txt",
                ".claude/settings.json",
                ".codex/hooks.json",
                ".mcp.json",
            ] {
                let ordinary = format!("{option}{path} https://docs.example.com/guide");
                assert_permitted(&unscoped_shell(root.path(), agent, &ordinary), agent);
            }
            for path in [
                ".shield/config.yml",
                ".shield/rules.yml",
                ".shield/state/state.json",
                ".shield/review/state.json",
            ] {
                let source = format!("{option}{path} https://docs.example.com/guide");
                let value = unscoped_shell(root.path(), agent, &source);
                assert_eq!(
                    value["hookSpecificOutput"]["permissionDecision"], "deny",
                    "{agent}: {source}: {value}"
                );
                let reason = value["hookSpecificOutput"]["permissionDecisionReason"]
                    .as_str()
                    .unwrap();
                assert!(reason.contains("restricted"), "{source}: {value}");
            }
        }
    }
    assert!(!root.path().join("download.txt").exists());
}

#[test]
fn native_download_output_refusals_respect_the_rule_root() {
    let outside = assert_fs::TempDir::new().unwrap();
    let folder = outside.path().join("downloads");
    fs::create_dir(&folder).unwrap();
    let folder = folder.canonicalize().unwrap();
    let output = folder.join("catalog.json");
    for scope in ["project", "write"] {
        let root = assert_fs::TempDir::new().unwrap();
        let rules = crate::policy::rules::document(&[
            json!({"id":"write","decision":"allow",
                "conditions":{"domain":"file","action":"write"},
                "requirements":{"destination":{"within":{"root":scope}}},
                "on_unmet":{"decision":"deny"}}),
            json!({"id":"fetch-docs","decision":"allow",
                "conditions":{"domain":"web","action":"fetch"},
                "requirements":{"url":{"schemes":["https"],"hosts":["docs.example.com"]}},
                "on_unmet":{"decision":"deny"}}),
        ])
        .unwrap()
        .to_string();
        let bundle = Bundle::capture(
            "schema_version: 1\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        let context = review::mcp::initialize_fixture(root.path(), &bundle);
        for agent in ["claude", "codex"] {
            for option in [
                "curl -fsSo",
                "curl -fsS -o ",
                "wget --no-hsts --no-netrc -qO",
                "wget --no-hsts --no-netrc --output-document=",
            ] {
                let source = format!(
                    "{option}'{}' https://docs.example.com/catalog.json",
                    output.display()
                );
                let value = unscoped_shell(root.path(), agent, &source);
                assert_eq!(
                    denial_decision(&value),
                    "deny",
                    "{scope}: {source}: {value}"
                );
                let message = reason(&value);
                if scope == "write" {
                    let arguments = propose_offered(&context, message);
                    assert_eq!(
                        arguments["change"],
                        json!({"kind":"access_path_add","access":"write","path":folder}),
                        "{source}: {value}"
                    );
                } else {
                    assert!(
                        message.contains("outside the location required by the rule"),
                        "{value}"
                    );
                    assert!(!message.contains("access_path_add"), "{value}");
                }
            }
        }
    }
    assert!(!output.exists());
}

#[test]
fn native_downloads_to_the_null_device_need_only_fetch_permission() {
    let (root, _) = fixture();
    for agent in ["claude", "codex"] {
        for source in [
            "curl -fsS -o /dev/null https://docs.example.com/guide",
            "wget --no-hsts --no-netrc -qO/dev/null https://docs.example.com/guide",
            "wget --no-hsts --no-netrc --output-document=/dev/null https://docs.example.com/guide",
        ] {
            assert_permitted(&unscoped_shell(root.path(), agent, source), agent);
        }
    }
}

#[test]
fn curl_batches_offer_web_review_and_preserve_protected_output_guards() {
    let root = assert_fs::TempDir::new().unwrap();
    let bundle = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    let project = Path::new(&context.project_root);
    let source = "curl -s -m 20 -o /dev/null -w '%{http_code} %{time_total}s %{size_download}B %{url_effective}\\n' http://acme.workspace.localhost:51075/ http://auth.workspace.localhost:51075/csrf-token http://graphql.workspace.localhost:51075/openapi.json http://127.0.0.1:51075/__hub/ready";
    let value = unscoped_shell(project, "claude", source);
    let output = &value["hookSpecificOutput"];
    assert_eq!(output["permissionDecision"], "deny", "{value}");
    assert!(reason(&value).contains("review"), "{value}");
    let advice = output["additionalContext"].as_str().unwrap();
    assert!(
        advice.contains("policy_propose") && advice.contains("policy_apply"),
        "{value}"
    );
    assert!(
        advice.contains("localhost") && !advice.contains("acme.workspace.localhost"),
        "{value}"
    );
    assert!(
        advice.contains("127.0.0.1") && advice.contains("[::1]"),
        "{value}"
    );
    let (protected, _) = fixture();
    for output in [".shield/state/state.json", ".shield/custom.json"] {
        let source =
            format!("curl -o {output} https://docs.example.com/a https://docs.example.com/b");
        let value = unscoped_shell(protected.path(), "claude", &source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{value}"
        );
    }
    assert_permitted(
        &unscoped_shell(
            protected.path(),
            "claude",
            "curl -o /dev/null https://docs.example.com/a -o /dev/null https://docs.example.com/b",
        ),
        "claude",
    );
}

/// Stored record lines of the current history generation, oldest segment
/// first, without segment headers: the raw bytes Shield keeps on disk.
fn journal(root: &Path) -> String {
    let state: Value =
        serde_json::from_slice(&fs::read(root.join(".shield/state/state.json")).unwrap()).unwrap();
    let digest = state["history_generation"]
        .as_str()
        .unwrap()
        .trim_start_matches("journal-");
    let prefix = format!("history-{digest}.");
    let mut segments: Vec<_> = fs::read_dir(root.join(".shield/state"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension().is_some_and(|e| e == "jsonl")
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect();
    segments.sort();
    segments
        .iter()
        .flat_map(|path| {
            fs::read_to_string(path)
                .unwrap()
                .lines()
                .skip(1)
                .map(|line| format!("{line}\n"))
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
#[cfg(unix)]
fn native_missing_filter_input_after_a_link_requires_review() {
    let root = assert_fs::TempDir::new().unwrap();
    let foreign = assert_fs::TempDir::new().unwrap();
    fs::write(foreign.path().join("credentials"), "Acme secret").unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","location-v1","requirements-v1","structured-rules-v1"],"rules":[
        {"id":"link","decision":"allow","reason":"Acme link fixture","conditions":{"domain":"argv","executable":"ln","arguments":{"kind":"any"}}},
        {"id":"sort","decision":"allow","reason":"Acme project filter","conditions":{"domain":"argv","executable":"sort","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},"on_unmet":{"decision":"deny","message":"Filter only known project inputs."}}
    ]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    let link = root.path().join("missing-link");
    let sort = format!("sort '{}'", link.display());
    let create = format!(
        "ln -s '{}' '{}'",
        foreign.path().join("credentials").display(),
        link.display()
    );
    for agent in ["claude", "codex"] {
        assert_permitted(&call(root.path(), agent, &sort), agent);
        assert_permitted(&call(root.path(), agent, &create), agent);
        let result = call(root.path(), agent, &format!("{create}; {sort}"));
        assert_eq!(
            result["hookSpecificOutput"]["permissionDecision"], "deny",
            "{result}"
        );
    }
    assert!(
        !link.exists(),
        "Policy evaluation must not execute the link command"
    );
}

#[test]
fn allowed_native_shell_survives_session_capture_failures() {
    for fault in ["busy-lock", "corrupt-store"] {
        let (_root, context) = fixture();
        let root = Path::new(&context.project_root);
        let lock = root.join(".shield/state/state.lock");
        let state_path = root.join(".shield/state/state.json");
        let state = fs::read(&state_path).unwrap();
        let input = json!({"protocol_version":1,"request_id":"acme-lock","expected_project_id":context.project_id,
        "cwd":root,"operation":{"kind":"shell","source":"git status","dialect":"posix"},
        "host":{"agent":"claude","session_id":"acme-session","tool_use_id":"acme-call","event":"PreToolUse","consumer_id":null}});
        let (receipt, exit) = crate::enforcement::protocol::evaluate_native(
            root,
            &serde_json::to_vec(&input).unwrap(),
            &json!({"command":"git status"}),
            crate::enforcement::protocol::NativeContext {
                integration: "claude",
                event: Event::Before,
                approval: crate::enforcement::protocol::NativeApproval::Prompt,
                session_mode: crate::review::session_modes::Mode::Default,
                context_complete: true,
                working_files: None,
            },
            None,
            &|stage| {
                if stage == "native_handoff_ready" {
                    if fault == "busy-lock" {
                        fs::write(&lock, "fixture writer").unwrap();
                    } else {
                        fs::write(&state_path, "{").unwrap();
                    }
                }
            },
        );
        if fault == "busy-lock" {
            fs::remove_file(lock).unwrap();
        }
        fs::write(state_path, state).unwrap();
        assert_eq!(exit, 0, "{fault}: {receipt}");
        assert_eq!(receipt["decision"], "allow", "{fault}: {receipt}");
        assert_eq!(receipt["disposition"], "allowed", "{fault}: {receipt}");
    }
}

/// An agent whose shell commands are POSIX on this host. Codex runs PowerShell
/// on Windows, where Shield admits only a few literal native commands.
const POSIX_AGENT: &str = if cfg!(windows) { "claude" } else { "codex" };

fn call(root: &Path, agent: &str, source: &str) -> Value {
    translate(root,agent,&serde_json::to_vec(&json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"acme-call","session_id":"acme-session","cwd":root,"tool_input":{"command":source}})).unwrap())
}

#[test]
fn explicit_codex_prefix_hook_keeps_its_project_when_tool_cwd_names_another_project() {
    let owner = assert_fs::TempDir::new().unwrap();
    let destination = assert_fs::TempDir::new().unwrap();
    for (project, decision) in [(owner.path(), "deny"), (destination.path(), "allow")] {
        let rules = crate::policy::rules::document(&[json!({"id":"list-prs","decision":decision,
            "conditions":{"domain":"argv","executable":"just","arguments":{"kind":"exact","values":["pr","list","-R","acme/repo"]}}})]).unwrap().to_string();
        let bundle = Bundle::capture(
            "schema_version: 2\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        review::mcp::initialize_fixture(project, &bundle);
    }
    let source = "just pr list -R acme/repo";
    assert_eq!(call(destination.path(), "codex", source), json!({}));
    let input = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","session_id":"acme-session",
        "tool_use_id":"acme-call","cwd":destination.path(),"tool_target_is_remote":false,"tool_input":{"command":source}});
    let reply = translate(owner.path(), "codex", &serde_json::to_vec(&input).unwrap());
    assert_eq!(denial_decision(&reply), "deny", "{reply}");
    fs::write(
        crate::layout::config_file(owner.path()),
        "schema_version: [",
    )
    .unwrap();
    let reply = translate(owner.path(), "codex", &serde_json::to_vec(&input).unwrap());
    assert_eq!(denial_decision(&reply), "deny", "{reply}");
}

/// Exercise outside-folder proposals with no integration resource observation.
/// Native adapter tests separately cover the default system temporary scope.
fn without_working_files(root: &Path, agent: &str, operation: &Value) -> Value {
    let adapter = crate::agents::find(agent).unwrap();
    let context = review::open(root).unwrap();
    let input = json!({"protocol_version":1,"request_id":"acme-unscoped","expected_project_id":context.project_id,"cwd":root,"operation":operation,"host":null,"approval_request_id":null});
    let (receipt, exit) = crate::enforcement::protocol::evaluate_native(
        root,
        &serde_json::to_vec(&input).unwrap(),
        &json!({}),
        crate::enforcement::protocol::NativeContext {
            integration: agent,
            event: Event::Before,
            approval: adapter.approval(Event::Before),
            session_mode: crate::review::session_modes::Mode::Default,
            context_complete: true,
            working_files: None,
        },
        None,
        &|_| {},
    );
    assert_eq!(exit, 0, "{receipt}");
    let reply = crate::agents::feedback::respond(
        root,
        adapter,
        adapter.approval(Event::Before),
        &receipt,
        operation,
        "acme-session",
    )
    .unwrap();
    adapter.reply(Event::Before, &reply)
}

fn unscoped_shell(root: &Path, agent: &str, source: &str) -> Value {
    without_working_files(
        root,
        agent,
        &json!({"kind":"shell","source":source,"dialect":"posix"}),
    )
}

fn argv_fixture(executable: &str, decision: &str) -> assert_fs::TempDir {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],
        "rules":[{"id":"fixture","decision":decision,"conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"any"}}}]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    root
}

fn deny_fixture_reads(root: &Path, paths: &[&str]) {
    fs::write(
        root.join(".shield/config.local.yml"),
        json!({"schema_version":1,"access_paths":{"deny_read":paths}}).to_string(),
    )
    .unwrap();
}

#[cfg(unix)]
#[test]
fn claude_reader_glob_checks_protected_matches_and_explains_unresolved_patterns() {
    let root = argv_fixture("wc", "allow");
    let src = root.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("one.rs"), "one").unwrap();
    assert_permitted(&call(root.path(), "claude", "wc -l src/*"), "claude");

    // Bash passes a pattern that matches nothing unchanged.
    assert_permitted(&call(root.path(), "claude", "wc -l src/missing*"), "claude");

    std::os::unix::fs::symlink(root.path().join(".shield"), src.join("review")).unwrap();
    deny_fixture_reads(root.path(), &[".shield"]);
    let protected = call(root.path(), "claude", "wc -l src/*");
    assert_eq!(
        protected["hookSpecificOutput"]["permissionDecision"], "deny",
        "{protected}"
    );
}

#[test]
#[cfg(unix)]
fn claude_oversize_reader_glob_retains_explicit_filename_guidance() {
    let root = argv_fixture("wc", "allow");
    let directory = "source".repeat(20);
    let path = root.path().join(&directory);
    fs::create_dir(&path).unwrap();
    let suffix = "a".repeat(220);
    // This stays under the argument-count limit and exceeds the argv byte limit.
    for index in 0..200 {
        fs::write(path.join(format!("{index:03}-{suffix}")), "").unwrap();
    }
    let source = format!("wc -l {directory}/*");
    let reply = call(root.path(), "claude", &source);
    assert_eq!(
        reply["hookSpecificOutput"]["permissionDecision"], "ask",
        "{reply}"
    );
    assert!(
        reason(&reply).contains(&format!("shell wildcard `{directory}/*`")),
        "{reply}"
    );
    assert!(reply.to_string().contains("explicit filenames"), "{reply}");
}

#[test]
fn native_allow_reads_policy_sources_once_to_evaluate_and_once_to_handoff() {
    let root = argv_fixture("acme", "allow");
    let expected_reply = call(root.path(), "claude", "acme read");
    assert_permitted(&expected_reply, "claude");
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = <crate::cli::Cli as clap::Parser>::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    let trace = log
        .request("hook", "native-source-budget", None, None)
        .unwrap();
    {
        let _scope = trace.enter();
        assert_eq!(call(root.path(), "claude", "acme read"), expected_reply);
    }
    assert_eq!(trace.recorded_count("policy.file_source_reads"), 2);
    for counter in ["state.checkpoint_reads", "settings.source_reads"] {
        let reads = trace.recorded_count(counter);
        assert!((1..=14).contains(&reads), "{counter}: {reads}");
    }
    // No setting is read twice in one request.
    assert_eq!(trace.recorded_count("settings.request_reuses"), 0);
    assert_eq!(trace.recorded_count("authority.acquisitions"), 3);
    assert_eq!(trace.recorded_count("authority.polls"), 0);
    trace.finish("success");
    log.flush();
    let records: Vec<Value> = fs::read_to_string(log.path().unwrap())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(records.iter().any(|row| row["event"] == "request_end"));

    let events = review::history_events(root.path()).unwrap();
    let decisions: Vec<_> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "decision")
        .map(|row| &row["details"])
        .collect();
    assert_eq!(decisions.len(), 2, "{events}");
    assert_eq!(decisions[0], decisions[1]);
}

#[test]
fn native_handoff_refuses_an_allow_that_expires_after_evaluation() {
    use crate::evidence::set_policy_time_for_test;
    use protocol::NativeBoundaryPoint::{BeforeAuthority, BeforeDisposition};

    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],
        "rules":[{"id":"temporary","decision":"allow","expires_at":"2030-01-01T12:00:00.5Z",
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}}]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);

    for (index, point) in [BeforeAuthority, BeforeDisposition].into_iter().enumerate() {
        set_policy_time_for_test(Some("2030-01-01T12:00:00.499999999Z"));
        assert_permitted(&call(root.path(), "claude", "acme read"), "claude");
        let _boundary = protocol::at_native_boundary(point, || {
            set_policy_time_for_test(Some("2030-01-01T12:00:00.5Z"));
        });
        let reply = call(root.path(), "claude", "acme read");
        set_policy_time_for_test(None);
        assert_eq!(denial_decision(&reply), "deny", "{reply}");
        assert!(reason(&reply).contains("a rule expired"), "{reply}");
        let history = review::history_events(root.path()).unwrap();
        let decisions: Vec<_> = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| {
                event["kind"] == "decision"
                    && event["details"]["operation"]["source"] == "acme read"
            })
            .map(|event| &event["details"])
            .collect();
        assert_eq!(decisions.len(), 2 * (index + 1), "{history}");
        assert_eq!(decisions[2 * index]["host_decision"], "allow");
        let latest = decisions.last().unwrap();
        assert_eq!(latest["host_decision"], "deny", "{latest}");
        assert_eq!(latest["code"], "policy-changed", "{latest}");
        assert_eq!(latest["disposition"], "blocked", "{latest}");
        assert_eq!(latest["decision"], "allow", "{latest}");
        assert!(
            latest["refusal"]["message"]
                .as_str()
                .unwrap()
                .contains("Retry the identical request"),
            "{latest}"
        );
    }
}

#[test]
fn native_handoff_retains_a_stale_ask_as_a_refusal() {
    let root = argv_fixture("acme", "ask");
    let path = root.path().join(".shield/rules.yml");
    let source = fs::read_to_string(&path).unwrap();
    let restored = source.clone();
    let _boundary = protocol::at_native_boundary(
        protocol::NativeBoundaryPoint::BeforeDisposition,
        move || {
            let mut rules: Value = crate::policy::parse(&source).unwrap();
            rules["rules"][0]["decision"] = json!("deny");
            fs::write(path, rules.to_string()).unwrap();
        },
    );
    let reply = call(root.path(), "claude", "acme read");
    assert_eq!(denial_decision(&reply), "deny", "{reply}");
    assert!(reason(&reply).contains("policy-changed"), "{reply}");

    fs::write(root.path().join(".shield/rules.yml"), restored).unwrap();
    let context = review::open(root.path()).unwrap();
    let connection = review::mcp::Connection::new("acme-stale-ask".into());
    let listed = review::mcp::call(
        &context,
        &connection,
        "history_list",
        &json!({"denied":true}),
        &|| Ok(()),
    );
    let entries = listed["data"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{listed}");
    let entry = &entries[0];
    assert_eq!(entry["decision"], "ask", "{entry}");
    assert_eq!(entry["disposition"], "blocked", "{entry}");
    let shown = review::mcp::call(
        &context,
        &connection,
        "history_show",
        &json!({"entry_id":entry["entry_id"],"section":"observations"}),
        &|| Ok(()),
    );
    let observations = shown["data"]["observations"].as_array().unwrap();
    assert!(
        observations
            .iter()
            .any(|event| event["details"]["disposition"] == "approval_required"),
        "{shown}"
    );
    let refused = observations
        .iter()
        .find(|event| event["kind"] == "handoff_refusal")
        .unwrap();
    assert_eq!(refused["details"]["code"], "policy-changed", "{shown}");
    assert!(
        refused["details"]["refusal"]["message"]
            .as_str()
            .unwrap()
            .contains("Retry the identical request"),
        "{shown}"
    );
}

#[test]
fn native_handoff_refuses_an_allow_from_edited_policy_files() {
    let root = argv_fixture("acme", "allow");
    assert_permitted(&call(root.path(), "claude", "acme read"), "claude");
    let path = root.path().join(".shield/rules.yml");
    let mut rules: Value = crate::policy::parse(&fs::read_to_string(&path).unwrap()).unwrap();
    rules["rules"][0]["decision"] = json!("deny");
    let _boundary = protocol::before_native_authority(move || {
        fs::write(path, rules.to_string()).unwrap();
    });
    let stale = call(root.path(), "claude", "acme read");
    assert_eq!(denial_decision(&stale), "deny", "{stale}");
    assert!(reason(&stale).contains("policy changed"), "{stale}");
    let current = call(root.path(), "claude", "acme read");
    assert_eq!(denial_decision(&current), "deny", "{current}");
    assert!(reason(&current).contains("denied"), "{current}");
}

fn explicit_claude_shell_fixture() -> (assert_fs::TempDir, review::Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = crate::policy::rules::document(&[json!({
        "id": "acme-read",
        "decision": "allow",
        "conditions": {
            "domain": "argv",
            "executable": "acme",
            "arguments": {"kind": "exact", "values": ["read"]}
        }
    })])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 2\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    fs::create_dir_all(root.path().join(".claude")).unwrap();
    fs::write(root.path().join(".claude/settings.json"), "{}").unwrap();
    review::operator::integrations::configure_fixture(
        root.path(),
        review::integrations::IntegrationChoice::Agents(
            review::integrations::IntegrationChoice::bits(&["claude"]).unwrap(),
        ),
        review::integrations::DefaultMode::DenyAsks,
    );
    (root, context)
}

fn prepare_explicit_session(root: &Path, session: &str) -> protocol::Prepared {
    let mut prepared = protocol::Prepared::load(root, &|_| {})
        .ok()
        .expect("prepared explicit snapshot");
    prepared.apply_native_session("claude", session).unwrap();
    prepared
}

fn capture_explicit_hook_session(context: &review::Context, session: &str) -> String {
    let mut bound = context.clone();
    bound.surface = "hook".into();
    bound.agent = Some("claude".into());
    bound.session_id = Some(session.into());
    review::session_grants::capture_reference(&bound)
        .unwrap()
        .expect("captured session reference")
}

fn explicit_shell_request(
    root: &Path,
    project_id: &str,
    session: &str,
    id: &str,
) -> (Vec<u8>, protocol::NativeContext<'static>) {
    let adapter = find("claude").unwrap();
    let bytes = serde_json::to_vec(&json!({
        "protocol_version": 1,
        "request_id": id,
        "expected_project_id": project_id,
        "cwd": root,
        "operation": {"kind": "shell", "source": "acme read", "dialect": "bash"},
        "host": {
            "agent": "claude",
            "session_id": session,
            "tool_use_id": id,
            "event": "PreToolUse",
            "consumer_id": null
        },
        "approval_request_id": null
    }))
    .unwrap();
    let native = protocol::NativeContext {
        integration: "claude",
        event: Event::Before,
        approval: adapter.approval(Event::Before),
        session_mode: review::session_modes::Mode::Default,
        context_complete: true,
        working_files: None,
    };
    (bytes, native)
}

#[test]
fn parallel_hooks_in_a_new_explicit_session_ignore_reference_capture() {
    let (root, context) = explicit_claude_shell_fixture();
    // Simulate two parallel hooks in a brand-new session: hook A prepares its
    // snapshot before any conversation reference exists, hook B captures the
    // reference, then hook A completes evaluate_shell and final disposition.
    let session = "parallel-first-session";
    let prepared = prepare_explicit_session(root.path(), session);
    let captured = capture_explicit_hook_session(&context, session);
    let (bytes, native) =
        explicit_shell_request(root.path(), &context.project_id, session, "parallel-1");
    let outcome = protocol::evaluate_native_guarded(
        root.path(),
        &bytes,
        &json!({"command": "acme read"}),
        native,
        Some(Ok(prepared)),
        None,
        &|_| {},
    );
    assert_eq!(outcome.code, 0, "{}", outcome.receipt);
    assert_eq!(outcome.receipt["decision"], "allow", "{}", outcome.receipt);
    assert_eq!(
        outcome.receipt["code"], "policy-allow",
        "{}",
        outcome.receipt
    );
    assert_eq!(
        outcome.receipt["session_context"]["session_ref"], captured,
        "{}",
        outcome.receipt
    );
    outcome
        .authority
        .expect("native authority")
        .with_current(|| ())
        .unwrap();
}

#[test]
fn evaluate_shell_records_shell_analysis_when_handoff_refuses_policy_changed() {
    let (root, context) = explicit_claude_shell_fixture();
    let session = "parallel-mode-change";
    let prepared = prepare_explicit_session(root.path(), session);
    let reference = capture_explicit_hook_session(&context, session);
    review::session_modes::set(
        &context,
        &json!({"session_ref": reference, "mode": "deny-asks"}),
        false,
    )
    .unwrap();
    let (bytes, native) =
        explicit_shell_request(root.path(), &context.project_id, session, "parallel-2");
    let (receipt, code) = protocol::evaluate_native(
        root.path(),
        &bytes,
        &json!({"command": "acme read"}),
        native,
        Some(prepared),
        &|_| {},
    );
    assert_eq!(code, 2, "{receipt}");
    assert_eq!(receipt["code"], "policy-changed", "{receipt}");
    let history = review::history_events(root.path()).unwrap();
    let refusal = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| {
            event["kind"] == "decision" && event["provenance"]["tool_use_id"] == "parallel-2"
        })
        .expect("recorded refusal");
    assert_eq!(refusal["details"]["code"], "policy-changed", "{refusal}");
    assert_eq!(refusal["details"]["decision"], "allow", "{refusal}");
    assert_eq!(
        refusal["details"]["evaluation"]["explanation"]["reason"], "matched-policy",
        "{refusal}"
    );
    assert!(refusal["details"].get("missing").is_none(), "{refusal}");
}

#[test]
fn native_read_waits_for_project_writer_and_reaches_its_policy_decision() {
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    let root = argv_fixture("cat", "allow");
    let root = root.path();
    std::fs::write(root.join("package.json"), "{}").unwrap();
    thread::scope(|scope| {
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(root.join(".shield/state/writer.lock"))
            .unwrap();
        writer.lock().unwrap();
        let (answer, result) = mpsc::channel();
        scope.spawn(move || {
            answer
                .send(call(root, POSIX_AGENT, "cat package.json"))
                .unwrap();
        });
        let ticket = root.join(".shield/state/writer-queue/0");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ticket.is_file() {
            assert!(Instant::now() < deadline, "native read never queued");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            result.recv_timeout(Duration::from_millis(600)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        writer.unlock().unwrap();
        let reply = result.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_permitted(&reply, POSIX_AGENT);
        let state_read = "cat .shield/state/state.json";
        assert_permitted(&call(root, POSIX_AGENT, state_read), POSIX_AGENT);
        deny_fixture_reads(root, &[".shield/state"]);
        let reply = call(root, POSIX_AGENT, state_read);
        assert_eq!(denial_decision(&reply), "deny", "{reply}");
        assert!(reason(&reply).contains("read exclusions"), "{reply}");
    });
}

#[test]
fn heredoc_scaffolding_checks_destinations_without_an_extra_approval() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["argument-rules-v1","location-v1","requirements-v1","structured-rules-v1"],
        "rules":[
            {"id":"stdin-cat","decision":"allow","conditions":{"domain":"argv","executable":"cat","arguments":{"kind":"exact","values":[]}}},
            {"id":"project-write","decision":"allow","conditions":{"domain":"file","action":"write"},"requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"deny","message":"Write only inside the project."}},
            {"id":"deny-effect","decision":"deny","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["write"]}}}
        ]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    for agent in ["claude", "codex"] {
        for source in [
            "cat > package.json <<'EOF'\n{\"private\":true}\nEOF\ncat > app.js <<'EOF'\nconst example = '$(acme write)';\nEOF\n",
            "cat > app.js <<< 'literal content'",
            "cat > .mcp.json <<'EOF'\n{}\nEOF\n",
        ] {
            let value = call(root.path(), agent, source);
            if cfg!(windows) && agent == "codex" {
                assert_unsupported_shell(&value);
            } else {
                assert_permitted(&value, agent);
            }
        }
        for source in [
            "cat > ../outside.js <<'EOF'\ndata\nEOF\n",
            "cat > .shield/state/state.json <<'EOF'\n{}\nEOF\n",
            "cat > .shield/review/state.json <<'EOF'\n{}\nEOF\n",
            "cat > app.js <<EOF\n$(acme write)\nEOF\n",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{source}: {value}"
            );
        }
    }
    if cfg!(windows) {
        let patch = "*** Begin Patch\n*** Add File: app.js\n+const example = '$(acme write)';\n*** End Patch";
        assert_permitted(
            &tool(
                root.path(),
                "codex",
                "apply_patch",
                &json!({"command":patch}),
            ),
            "codex",
        );
    }
    assert!(!root.path().join("package.json").exists());
    assert!(!root.path().join("app.js").exists());
}

#[test]
fn output_text_is_not_a_protected_path_but_its_io_still_is() {
    let (root, _) = fixture();
    deny_fixture_reads(root.path(), &[".shield/state", ".shield/review"]);
    for agent in ["codex", "claude"] {
        crate::review::operator::integrations::configure_fixture(
            root.path(),
            crate::cli::public::IntegrationChoice::agent(agent),
            crate::review::integrations::DefaultMode::AllowAsks,
        );
        for source in [
            "printf '%s\\n' '.DS_Store' '.claude/' '.codex/' '.mcp.json' '.shield/' > .gitignore\n git init -b main\n git add .gitignore\n git commit -m \"Initial commit\"\n git status --short --branch",
            "echo .shield/ .mcp.json > .gitignore",
            "echo .shield/ > .mcp.json",
            "/usr/bin/printf '%s' .shield/state/state.json > notes.txt",
            "/usr/bin/printf '%s' .shield/review/state.json > notes.txt",
        ] {
            let value = call(root.path(), agent, source);
            if cfg!(windows) && agent == "codex" {
                assert_unsupported_shell(&value);
            } else if agent == "codex" {
                assert_permitted(&value, agent);
            } else {
                assert_eq!(
                    value["hookSpecificOutput"]["permissionDecision"], "ask",
                    "{source}: {value}"
                );
            }
            assert!(
                !reason(&value).starts_with("Shield: protected path."),
                "{agent}: {source}: {value}"
            );
        }
        for (sources, diagnostic) in [
            (
                &[
                    "printf '%s' .shield/ > .shield/config.yml",
                    "echo .shield/ | tee .shield/config.yml",
                    ".shield/state/printf '%s' .shield/ > .gitignore",
                    ".shield/review/printf '%s' .shield/ > .gitignore",
                ][..],
                "Shield: protected path.",
            ),
            (
                &[
                    "printf '%s' .shield/ < .shield/state/state.json > .gitignore",
                    "printf '%s' \"$(cat .shield/state/state.json)\" > .gitignore",
                    "printf '%s' .shield/ < .shield/review/state.json > .gitignore",
                    "printf '%s' \"$(cat .shield/review/state.json)\" > .gitignore",
                    "echo .shield/ > .gitignore; cat .shield/state/state.json",
                    "echo .shield/ > .gitignore; cat .shield/review/state.json",
                ][..],
                "read exclusions",
            ),
        ] {
            for source in sources {
                let value = call(root.path(), agent, source);
                assert_eq!(
                    denial_decision(&value),
                    "deny",
                    "{agent}: {source}: {value}"
                );
                if cfg!(windows) && agent == "codex" {
                    assert_unsupported_shell(&value);
                } else {
                    assert!(
                        reason(&value).contains(diagnostic),
                        "{agent}: {source}: {value}"
                    );
                }
            }
        }
    }
}

#[test]
fn git_permission_accepts_reported_cwd_and_keeps_policy_ask_and_deny() {
    for policy in ["allow", "ask", "deny"] {
        let root = argv_fixture("git", policy);
        let cwd = root.path().canonicalize().unwrap();
        let source = format!(
            "git -C '{}' status && git -C '{}' status --short",
            cwd.display(),
            cwd.display()
        );
        for command in [
            source,
            "git status".into(),
            "git init".into(),
            "git add acme.txt".into(),
            "git init && git add acme.txt && git commit -m 'Initial commit'".into(),
        ] {
            let host = json!({"hook_event_name":"PermissionRequest","tool_name":"Bash",
                "session_id":"acme-git-context","cwd":cwd,"tool_input":{"command":command,"description":"Acme explicit Git context"}});
            let value = translate_for(
                root.path(),
                "codex",
                Event::Permission,
                &serde_json::to_vec(&host).unwrap(),
            );
            // Native Windows Codex uses PowerShell 5.1: compound POSIX
            // source is refused before a policy Allow or Ask handoff.
            let expected = if policy == "deny" || (cfg!(windows) && command.contains("&&")) {
                "deny"
            } else if policy == "allow" {
                "allow"
            } else {
                ""
            };
            assert_eq!(
                value["hookSpecificOutput"]["decision"]["behavior"]
                    .as_str()
                    .unwrap_or_default(),
                expected,
                "{policy} {command}: {value}"
            );
        }
    }
}

#[test]
fn ripgrep_missing_operands_allow_within_bounds_and_preserve_other_guards() {
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["argument-rules-v1","location-v1","requirements-v1","structured-rules-v1"],
        "rules":[{"id":"search","decision":"allow",
            "conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"},"exclude":[{"root":"project","path":"secret"}]}}},
            "on_unmet":{"decision":"deny","message":"Use approved paths."}},
            {"id":"no-create","decision":"deny","conditions":{"domain":"argv","executable":"mkdir","arguments":{"kind":"any"}}}]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    fs::create_dir_all(root.path().join(".codex/skills/fix-pr")).unwrap();
    fs::create_dir(root.path().join("workflows")).unwrap();
    fs::create_dir(root.path().join("secret")).unwrap();
    deny_fixture_reads(root.path(), &[".shield/state", ".shield/review"]);
    fs::write(
        root.path().join(".codex/skills/fix-pr/SKILL.md"),
        "Acme workflow",
    )
    .unwrap();
    fs::write(root.path().join("file.txt"), "Acme").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("workflows", root.path().join("inside-link")).unwrap();
        symlink(outside.path(), root.path().join("outside-link")).unwrap();
        symlink("secret", root.path().join("secret-link")).unwrap();
        symlink("absent", root.path().join("dangling-link")).unwrap();
    }
    for agent in ["codex", "claude"] {
        for source in [
            "rg --files --hidden -g '*fix-pr*' .codex workflows .agents",
            "rg Acme workflows/missing.ts",
            "rg Acme missing/parents/file.ts",
            "rg Acme .agents file.txt",
            "rg -f missing-patterns file.txt",
            "rg --ignore-file missing-ignore Acme file.txt",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
        assert_permitted(
            &call(root.path(), agent, "rg --files --hidden .codex workflows"),
            agent,
        );
        #[cfg(unix)]
        {
            // Windows reports a child of a file as missing, which is allowed.
            let value = call(root.path(), agent, "rg --files file.txt/child");
            assert!(reason(&value).contains("not a directory"), "{value}");
            assert_permitted(
                &call(root.path(), agent, "rg Acme inside-link/missing.ts"),
                agent,
            );
            for source in [
                "rg Acme outside-link/missing.ts",
                "rg Acme secret-link/missing.ts",
                "rg Acme dangling-link/child",
                "rg Acme file.txt inside-link/../../outside.ts",
            ] {
                let value = call(root.path(), agent, source);
                assert_eq!(
                    value["hookSpecificOutput"]["permissionDecision"], "deny",
                    "{source}: {value}"
                );
            }
        }
        for source in [
            format!("rg --files .agents '{}'", outside.path().display()),
            format!("rg Acme '{}/missing.ts'", outside.path().display()),
            "rg --files .agents secret".into(),
            "rg Acme secret/missing.ts".into(),
            "rg -f secret/missing-patterns file.txt".into(),
            "rg --ignore-file secret/missing-ignore Acme file.txt".into(),
            "rg --files --follow .codex".into(),
            "rg Acme .shield/state/state.json".into(),
            "rg Acme .shield/review/state.json".into(),
            "mkdir .agents && rg --files .codex .agents".into(),
        ] {
            let value = call(root.path(), agent, &source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{source}: {value}"
            );
            let summary = value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap();
            assert!(
                !summary.contains("Remove it from the search"),
                "{source}: {value}"
            );
        }
    }
    assert!(!root.path().join(".agents").exists());
}

#[test]
#[cfg(unix)]
fn folder_walks_after_a_file_change_decide_as_alone_and_name_unverified_exclusions() {
    let root = assert_fs::TempDir::new().unwrap();
    let rule = |executable: &str, requirements: Option<Value>| {
        let mut rule = json!({"id":format!("run-{executable}"),"decision":"allow",
            "conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"any"}}});
        if let Some(requirements) = requirements {
            rule["requirements"] = requirements;
            rule["on_unmet"] = json!({"decision":"deny","message":"Use approved paths."});
        }
        rule
    };
    let walk = json!({"targets":{"action":"read","all":{"within":{"root":"read"},
        "exclude":[{"root":"project","path":"docs/.aws"},{"root":"project","path":"app/.aws"},
            {"root":"project","path":"loop/.aws"}]}}});
    let rules = crate::policy::rules::document(&[
        rule("touch", None),
        rule("head", None),
        rule("rg", Some(walk.clone())),
        rule("grep", Some(walk.clone())),
        rule("find", Some(walk)),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    fs::create_dir_all(root.path().join("docs")).unwrap();
    fs::create_dir_all(root.path().join("app/.aws")).unwrap();
    fs::write(root.path().join("README.md"), "Acme").unwrap();
    let walks = |folder: &str| {
        [
            format!("rg -il acme {folder} -g '!node_modules'"),
            format!("grep -rn acme {folder}"),
            format!("find {folder} -name '*.md'"),
        ]
    };
    for agent in ["codex", "claude"] {
        for walk in walks("docs") {
            for source in [walk.clone(), format!("touch note.md && {walk} | head -50")] {
                assert_permitted(&call(root.path(), agent, &source), agent);
            }
        }
        // An excluded folder that exists still blocks the walk.
        for walk in walks("app") {
            for source in [walk.clone(), format!("touch note.md && {walk} | head -50")] {
                let value = call(root.path(), agent, &source);
                assert_eq!(denial_decision(&value), "deny", "{source}: {value}");
            }
        }
    }
    // A link to itself leaves the excluded path under it unresolvable.
    std::os::unix::fs::symlink("loop", root.path().join("loop")).unwrap();
    for agent in ["codex", "claude"] {
        for walk in walks("docs").into_iter().chain(walks("docs README.md")) {
            let value = call(root.path(), agent, &walk);
            assert_eq!(denial_decision(&value), "deny", "{walk}: {value}");
            let summary = value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap();
            for text in [summary, reason(&value)] {
                assert!(
                    text.contains(
                        "File target `docs` could not be checked against the rule's excluded paths"
                    ),
                    "{walk}: {value}"
                );
            }
        }
    }
}

#[test]
#[cfg(unix)]
fn grep_and_nl_read_verified_absences_and_name_operands_they_cannot_check() {
    use std::os::unix::fs::symlink;
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let requirement = json!({"targets":{"action":"read","all":{"within":{"root":"read"},
        "exclude":[{"root":"project","path":"secret"}]}}});
    let rule = |executable: &str| {
        json!({"id":format!("read-{executable}"),"decision":"allow",
            "conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"any"}},
            "requirements":requirement,
            "on_unmet":{"decision":"deny","message":"Use approved paths."}})
    };
    let rules = crate::policy::rules::document(&[rule("grep"), rule("nl")])
        .unwrap()
        .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    fs::create_dir_all(root.path().join("docs/guides")).unwrap();
    fs::create_dir(root.path().join("secret")).unwrap();
    fs::write(root.path().join("README.md"), "Acme").unwrap();
    fs::write(root.path().join("docs/guide.md"), "Acme").unwrap();
    symlink("docs", root.path().join("docs-link")).unwrap();
    symlink(outside.path(), root.path().join("outside-link")).unwrap();
    symlink("absent", root.path().join("dangling")).unwrap();
    for agent in ["codex", "claude"] {
        for source in [
            "grep -n Acme README.md AGENTS.md CLAUDE.md",
            "grep -rln Acme docs missing",
            "grep -n Acme missing/parents/file.md",
            "grep -n Acme docs-link/missing.md",
            "cd docs && grep -n Acme missing.md",
            // Without recursion grep opens the directory and reads no entry.
            "grep -ln Acme docs",
            "grep -n Acme README.md docs",
            "nl -ba docs/missing.md",
            "cd docs && nl -ba missing.md",
            "nl -ba docs",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
        for (source, operand, command) in [
            ("grep -n Acme README.md dangling", "dangling", "grep"),
            (
                "grep -rn Acme dangling/child docs",
                "dangling/child",
                "grep",
            ),
            ("nl -ba dangling", "dangling", "nl"),
            // An earlier step may create the file, so its absence is unknown.
            ("touch made.md && nl -ba made.md", "made.md", "nl"),
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(denial_decision(&value), "deny", "{source}: {value}");
            let summary = value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap();
            for text in [summary, reason(&value)] {
                assert!(
                    text.contains(&format!("Read operand `{operand}` of `{command}`")),
                    "{source}: {value}"
                );
                assert!(!text.contains("A required check could not be completed"));
            }
        }
        // The sibling lives under the system temp root, which the hook can
        // grant as a working-file root. Test project-only containment here.
        for source in [
            format!("grep -n Acme '{}/missing.md'", outside.path().display()),
            "grep -n Acme outside-link/missing.md".into(),
        ] {
            let value = unscoped_shell(root.path(), agent, &source);
            assert_eq!(denial_decision(&value), "deny", "{source}: {value}");
        }
        // Absence never bypasses project exclusions.
        for source in [
            "grep -n Acme secret/missing.md",
            "grep -n Acme secret",
            // An ambient GREP_OPTIONS=-r would walk into the excluded folder.
            "grep -n Acme .",
            "nl -ba secret/missing.md",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(denial_decision(&value), "deny", "{source}: {value}");
        }
    }
    assert!(!root.path().join("missing").exists());
}

#[test]
#[cfg(unix)]
fn refusals_name_the_unsupported_word_and_the_piped_command() {
    let root = assert_fs::TempDir::new().unwrap();
    let read = json!({"action":"read","all":{"within":{"root":"project"}}});
    let rule = |id: &str, executable: &str, requirements: Value, message: &str| {
        json!({"id":id,"decision":"allow",
            "conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"any"}},
            "requirements":requirements,"on_unmet":{"decision":"deny","message":message}})
    };
    let rules = crate::policy::rules::document(&[
        rule(
            "copy-cp",
            "cp",
            json!({"arguments":{"kind":"options","prefix":[],"flags":["-p"],"values":[],"operands":true},
                "targets":[read, {"action":"write","all":{"within":{"root":"project"}}}]}),
            "Copy named files.",
        ),
        rule(
            "read-rg",
            "rg",
            json!({"targets":read}),
            "Search approved paths.",
        ),
        rule(
            "read-find",
            "find",
            json!({"targets":read}),
            "List approved paths.",
        ),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    fs::create_dir(root.path().join("docs")).unwrap();
    fs::write(root.path().join("docs/guide.md"), "Acme").unwrap();
    for agent in ["codex", "claude"] {
        assert_permitted(
            &call(root.path(), agent, "rg --files docs | rg guide"),
            agent,
        );
        for (source, cause, guidance) in [
            (
                "cp -R docs copy",
                "The rule does not permit option `-R`.",
                "Copy named files.",
            ),
            (
                "rg -L Acme docs",
                "Shield cannot check which paths `rg` uses with `-L`.",
                "Search approved paths.",
            ),
            (
                "find docs -newermt '2026-12-13 00:00' -type f",
                "Shield cannot check which paths `find` uses with `-newermt`.",
                "List approved paths.",
            ),
            (
                "rg --files docs | rg -L guide",
                "Shield cannot check which paths `rg` (reading piped input) uses with `-L`.",
                "Search approved paths.",
            ),
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(denial_decision(&value), "deny", "{source}: {value}");
            let summary = value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap();
            let context = reason(&value);
            assert!(summary.contains(cause), "{source}: {value}");
            assert!(
                context.contains(&format!("a revised request can pass. {cause} {guidance}")),
                "{source}: {value}"
            );
            for text in [summary, context] {
                assert!(!text.contains("could not be completed"), "{value}");
                assert!(!text.contains("2026-12-13"), "{value}");
            }
        }
        // Without a word to name, the refusal still identifies the stage.
        let value = call(root.path(), agent, "rg --files docs | rg");
        assert_eq!(denial_decision(&value), "deny", "{value}");
        let summary = value["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(
            summary.contains("could not be completed for `rg` (reading piped input)"),
            "{value}"
        );
        let context = reason(&value);
        assert!(
            context.contains("`rg` (reading piped input). Search approved paths."),
            "{value}"
        );
    }
}

#[test]
#[cfg(unix)]
fn ripgrep_missing_operands_do_not_hide_other_metadata_failures() {
    use std::os::unix::fs::PermissionsExt;
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["argument-rules-v1","location-v1","requirements-v1","structured-rules-v1"],
        "rules":[{"id":"search","decision":"allow",
            "conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny","message":"Use approved paths."}}]})
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    fs::write(root.path().join("file.txt"), "Acme").unwrap();
    for agent in ["codex", "claude"] {
        for source in [
            "rg Acme missing file.txt/child",
            "rg Acme file.txt/child missing",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{value}"
            );
            assert!(reason(&value).contains("not a directory"), "{value}");
        }
    }
    let locked = root.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("file.txt"), "Acme").unwrap();
    let permissions = fs::metadata(&locked).unwrap().permissions();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o0)).unwrap();
    let denied = fs::metadata(locked.join("file.txt"))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied);
    let responses: Vec<_> = if denied {
        ["codex", "claude"]
            .into_iter()
            .flat_map(|agent| {
                [
                    "rg Acme missing locked/file.txt",
                    "rg Acme locked/file.txt missing",
                ]
                .map(|source| call(root.path(), agent, source))
            })
            .collect()
    } else {
        // Privileged hosts may bypass mode bits; the deterministic case above
        // still exercises diagnostic precedence on those hosts.
        eprintln!("permission-denied fixture unavailable: host can traverse mode-000 directory");
        vec![]
    };
    fs::set_permissions(&locked, permissions).unwrap();
    for value in responses {
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{value}"
        );
        assert!(
            reason(&value).contains("filesystem access was denied"),
            "{value}"
        );
    }
}

#[test]
fn ripgrep_codebase_searches_apply_read_exclusions_and_keep_writes_protected() {
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_state = outside.path().join(".shield/state");
    fs::create_dir_all(&outside_state).unwrap();
    for agent in ["codex", "claude"] {
        let root = argv_fixture("rg", "allow");
        fs::create_dir_all(root.path().join("src/nested/.shield/state")).unwrap();
        fs::write(root.path().join("src/app.js"), "Acme").unwrap();
        fs::write(root.path().join(".ignore"), "!**/.shield/**\n").unwrap();
        for source in [
            "rg --files -g '*'",
            "rg Acme .",
            "rg --hidden Acme .",
            "rg --hidden --files-with-matches Acme .",
            "rg --no-config Acme",
            "rg -g '*.js' Acme src",
            "rg --no-ignore Acme .",
            "rg --hidden -g '!node_modules' -g '!.shield' Acme .",
            "rg Acme src -g '*.js' --sort path",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
        assert_permitted(
            &call(root.path(), agent, "rg Acme .shield/state/state.json"),
            agent,
        );
        assert_eq!(
            denial_decision(&call(root.path(), agent, "rg Acme . > .shield/config.yml")),
            "deny"
        );
        // A temporary project's `.shield/state` outside the enrolled project
        // follows ordinary policy; an outside non-temporary project's stays blocked.
        let temp_source = format!("rg --files '{}'", outside_state.display());
        assert_permitted(&call(root.path(), agent, &temp_source), agent);
        let external_state = if cfg!(windows) {
            "C:/acme-other/.shield/state"
        } else {
            "/opt/acme-other/.shield/state"
        };
        let source = format!("rg --files '{external_state}'");
        let reply = call(root.path(), agent, &source);
        assert_eq!(denial_decision(&reply), "deny", "{reply}");
        assert!(
            reason(&reply).contains("protected runtime state"),
            "{reply}"
        );
        for source in [
            "rg --files | rg app",
            "rg --files | rg -f -",
            "rg --files | rg --hidden --file=-",
            "rg --files | { rg --no-config Acme; }",
        ] {
            let reply = call(root.path(), agent, source);
            if cfg!(windows) && agent == "codex" {
                assert_eq!(denial_decision(&reply), "deny");
                assert!(reason(&reply).contains("shell dialect"), "{reply}");
            } else {
                assert_permitted(&reply, agent);
            }
        }
        deny_fixture_reads(root.path(), &[".shield/state"]);
        for source in [
            "rg Acme src",
            "rg --files .shield/state",
            "rg .shield/state src",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
        for source in [
            "rg --hidden Acme",
            "rg Acme .shield/state/state.json",
            "rg --file=.shield/state/state.json src",
            "rg -f.shield/state/state.json src",
            "rg --ignore-file .shield/state/state.json Acme src",
        ] {
            let reply = call(root.path(), agent, source);
            assert_eq!(denial_decision(&reply), "deny", "{source}: {reply}");
            assert!(
                reason(&reply).contains("read exclusions"),
                "{source}: {reply}"
            );
        }
    }
}

#[test]
#[cfg(unix)]
fn fixed_text_read_syntax_never_classifies_edit_or_output_options_as_reads() {
    for agent in ["codex", "claude"] {
        for (executable, read, write) in [
            (
                "sed",
                "sed -n '1,20p' .shield/config.yml",
                "sed -i '' '1,20p' .shield/config.yml",
            ),
            (
                "awk",
                "awk '{print $1}' .shield/config.yml",
                "awk -f .shield/config.yml",
            ),
            (
                "sort",
                "sort .shield/config.yml",
                "sort -o .shield/config.yml .shield/config.yml",
            ),
            (
                "uniq",
                "uniq .shield/config.yml",
                "uniq .shield/config.yml .shield/rules.yml",
            ),
            (
                "cut",
                "cut -f1 .shield/config.yml",
                "cut --unmodeled .shield/config.yml",
            ),
        ] {
            let root = argv_fixture(executable, "allow");
            assert_permitted(&call(root.path(), agent, read), agent);
            assert!(
                reason(&call(root.path(), agent, write))
                    .contains("counts as a change to `.shield/config.yml`"),
                "{agent}: {write}"
            );
        }
    }
}

#[test]
fn codebase_searches_have_no_native_walk_limit() {
    let root = argv_fixture("rg", "allow");
    fs::create_dir(root.path().join("src")).unwrap();
    for index in 0..1025 {
        fs::write(root.path().join(format!("src/{index}.txt")), "Acme").unwrap();
    }
    let mut deep = root.path().join("deep");
    fs::create_dir(&deep).unwrap();
    for _ in 0..32 {
        deep = deep.join("nested");
        fs::create_dir(&deep).unwrap();
    }
    for agent in ["codex", "claude"] {
        for source in ["rg --no-config Acme src", "rg --no-config Acme deep"] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
    }
}

#[track_caller]
fn assert_permitted(value: &Value, agent: &str) {
    let output = &value["hookSpecificOutput"];
    if agent == "codex" {
        assert!(
            !output
                .as_object()
                .unwrap()
                .contains_key("permissionDecision"),
            "{value}"
        );
        assert_eq!(output["hookEventName"], "PreToolUse", "{value}");
        assert!(output.get("updatedInput").is_none(), "{value}");
    } else {
        assert_eq!(output["permissionDecision"], "allow", "{value}");
    }
}

/// The native Windows adapter must refuse these POSIX/alias fixtures as a
/// complete request, without emitting a rewritten command or an exact allowance.
fn assert_unsupported_shell(value: &Value) {
    let output = &value["hookSpecificOutput"];
    assert_eq!(output["permissionDecision"], "deny", "{value}");
    assert!(reason(value).contains("shell dialect"), "{value}");
    assert!(output.get("updatedInput").is_none(), "{value}");
    assert!(
        !reason(value).contains("policy_propose with change"),
        "{value}"
    );
}

#[test]
fn claude_ask_completions_preserve_the_prompt_without_claiming_operator_approval() {
    for source in ["git push", "npm install express@5"] {
        for (event, status) in [(Event::Completed, None), (Event::Failed, Some("failed"))] {
            let (root, context) = fixture();
            let before = call(root.path(), "claude", source);
            assert_eq!(
                before["hookSpecificOutput"]["permissionDecision"], "ask",
                "{source}: {before}"
            );
            let name = if event == Event::Failed {
                "PostToolUseFailure"
            } else {
                "PostToolUse"
            };
            let post = json!({"hook_event_name":name, "tool_name":"Bash",
                "tool_use_id":"acme-call", "session_id":"acme-session", "cwd":root.path(),
                "tool_input":{"command":source}});
            translate_for(
                root.path(),
                "claude",
                event,
                &serde_json::to_vec(&post).unwrap(),
            );
            let entries = review::mcp::shown_history(&context, json!({}));
            let response = json!(entries);
            assert_eq!(entries.len(), 1, "{response}");
            let entry = &entries[0];
            assert_eq!(
                entry["observations"].as_array().unwrap().len(),
                2,
                "{response}"
            );
            assert_eq!(entry["disposition"], "approval_required");
            assert_eq!(entry["observations"][0]["details"]["host_decision"], "ask");
            assert_eq!(entry["approved"], false);
            // The host reports only that the call ran or failed.
            let outcome = entry["outcome"].as_object().unwrap();
            assert_eq!(outcome.get("status"), status.map(|s| json!(s)).as_ref());
            assert_eq!(outcome["evidence"], "host-reported");
            assert!(!outcome.contains_key("exit_code") && !outcome.contains_key("command"));
        }
    }
}

#[test]
fn native_runtime_status_arguments_keep_ordinary_approval_without_rewrite() {
    let (root, _) = fixture();
    for source in [
        r#"echo "exit $?""#,
        r#"echo "exit ${?}""#,
        "echo $?",
        r#"acme read; echo "exit $?""#,
    ] {
        let reply = call(root.path(), "claude", source);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "ask",
            "{reply}"
        );
        assert!(!reason(&reply).contains("rewrite"), "{reply}");
    }
    for source in [r#"echo "$? $unknown""#, r#"echo "$? $(acme)""#, "head $?"] {
        let reply = call(root.path(), "claude", source);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "deny",
            "{reply}"
        );
    }
}

#[test]
fn native_docker_image_command_explains_the_unresolved_entrypoint() {
    let (root, _) = fixture();
    let reply = call(
        root.path(),
        "claude",
        "docker run -d --rm acme-image acme read",
    );
    assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
    let explanation = reason(&reply);
    assert!(
        explanation.contains("entrypoint Shield cannot determine"),
        "{reply}"
    );
    assert!(explanation.contains("--entrypoint"), "{reply}");
}

#[test]
fn native_docker_image_command_keeps_policy_deny_with_allow_asks_default_mode() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };

    let (root, _) = fixture();
    integrations::configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    let command = "docker run --rm acme-image git reset --hard";
    let reply = call(root.path(), "codex", command);
    assert_eq!(
        reply["hookSpecificOutput"]["permissionDecision"], "deny",
        "{reply}"
    );
}

#[test]
fn a_refused_loop_read_names_its_variable() {
    let (root, _) = fixture();
    std::fs::write(root.path().join("acme.txt"), "acme").unwrap();
    assert_permitted(
        &call(root.path(), "claude", "for f in *.txt; do cat $f; done"),
        "claude",
    );
    for (source, expected) in [
        (
            "for f in [a-z]*.txt; do cat $f; done",
            "shell variable `$f`, whose value Shield cannot determine",
        ),
        (
            "for f in [a-z]*; do cat \"src/${f}\"; done",
            "shell variable `$f`, whose value Shield cannot determine",
        ),
        // The shell expands the operand before the assignment applies.
        (
            "f=acme cat $f",
            "shell variable `$f`, whose value Shield cannot determine",
        ),
        (
            "f=acme cat \"$f\"",
            "shell variable `$f`, whose value Shield cannot determine",
        ),
        // Nothing matches, so Bash passes the pattern and may expand it again.
        ("for f in *.none; do cat $f; done", "use `\"$f\"`"),
    ] {
        let reply = call(root.path(), "claude", source);
        assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(reason(&reply).contains(expected), "{source}: {reply}");
    }
}

#[test]
fn native_loop_inequality_explains_the_unresolved_quoted_variable() {
    let (root, _) = fixture();
    for source in [
        r#"while [ "$status" != "queued" ]; do acme read; done"#,
        r#"while test "${status}" != "queued"; do acme read; done"#,
    ] {
        let reply = call(root.path(), "claude", source);
        assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(
            reason(&reply)
                .contains("shell variable `$status`, whose value Shield cannot determine"),
            "{reply}"
        );
    }
}

#[test]
fn native_rewrite_refusal_history_matches_the_delivered_block() {
    let (root, context) = fixture();
    let source = "pid=$(cat pidfile); kill $pid";
    let reply = call(root.path(), "claude", source);
    assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(reason(&reply).contains("rewrite this request"), "{reply}");
    let response = json!(review::mcp::shown_history(&context, json!({})));
    let entry = &response[0];
    assert_eq!(entry["disposition"], "blocked", "{response}");
    let decision = &entry["observations"][0]["details"];
    assert_eq!(decision["decision"], "ask");
    assert_eq!(decision["host_decision"], "deny");
    assert_eq!(decision["code"], "request-rewrite");
    assert_eq!(entry["outcome"], "unobserved");
    assert_eq!(entry["denied"], false); // A rewrite refusal is not a policy Deny.
}

#[test]
fn malformed_shell_refusals_name_the_mistake_and_reach_denied_history() {
    let (root, context) = fixture();
    // Codex submits PowerShell on Windows, which has its own grammar.
    let agents: &[&str] = if cfg!(windows) {
        &["claude"]
    } else {
        &["claude", "codex"]
    };
    for agent in agents {
        for (source, mistake) in [
            (
                "grep -n -E \"acme`\" notes.txt",
                "unfinished backtick substitution",
            ),
            ("acme read 'notes.txt", "unfinished shell word"),
        ] {
            let reply = call(root.path(), agent, source);
            assert_eq!(denial_decision(&reply), "deny", "{agent}: {reply}");
            let output = &reply["hookSpecificOutput"];
            for channel in ["permissionDecisionReason", "additionalContext"] {
                let text = output[channel].as_str().unwrap_or_default();
                assert!(text.contains(mistake), "{agent}: {channel}: {reply}");
                assert!(!text.contains("notes.txt"), "{agent}: {channel}: {reply}");
            }
            assert!(
                !reply.to_string().contains(".shield folder"),
                "the agent corrects its own command: {reply}"
            );
            let entries =
                review::mcp::shown_history(&context, json!({"denied":true,"agent":agent}));
            // History doesn't promise an order for requests this close together.
            let entry = entries
                .iter()
                .find(|entry| entry["command"]["source"] == source)
                .unwrap_or_else(|| panic!("{agent}: {source}: {entries:?}"));
            assert_eq!(entry["code"], "invalid-input", "{agent}: {entry}");
            assert_eq!(entry["denied"], true, "{agent}: {entry}");
            assert!(
                entry["refusal"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains(mistake)),
                "{agent}: {entry}"
            );
        }
    }
}

#[test]
fn unvalidated_find_exec_denies_with_direct_command_guidance() {
    let (root, context) = fixture();
    let reply = call(root.path(), "claude", "find src -execdir wc -l '{}' +");
    assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(reason(&reply).contains("explicit file paths"), "{reply}");
    let response = json!(review::mcp::shown_history(&context, json!({})));
    let entry = &response[0];
    assert_eq!(entry["disposition"], "blocked", "{response}");
    assert_eq!(entry["observations"][0]["details"]["decision"], "deny");
}

#[test]
#[cfg(unix)]
fn validated_find_exec_reaches_native_policy_allow() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "a\n").unwrap();
    fs::write(root.join("src/b.rs"), "b\n").unwrap();
    let rules = crate::policy::rules::document(&[json!({
        "id":"count-files", "decision":"allow",
        "conditions":{"domain":"argv", "executable":{"one_of":["find", "wc"]},
                      "arguments":{"kind":"any"}}
    })])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    let source = "find src -type f -exec wc -l {} +";
    assert_permitted(&call(&root, "claude", source), "claude");

    fs::create_dir(root.join("src/.shield")).unwrap();
    fs::write(root.join("src/.shield/state.json"), "fixture\n").unwrap();
    let reply = call(&root, "claude", source);
    assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(!reason(&reply).contains("state.json"), "{reply}");
}

#[test]
fn native_completion_history_joins_without_a_shield_receipt() {
    for agent in ["codex", "claude"] {
        let (root, context) = fixture();
        call(root.path(), agent, "git status");
        let post = json!({"hook_event_name":"PostToolUse", "tool_name":"Bash",
            "tool_use_id":"acme-call", "session_id":"acme-session", "cwd":root.path(),
            "tool_input":{"command":"git status"}});
        translate_for(
            root.path(),
            agent,
            Event::Completed,
            &serde_json::to_vec(&post).unwrap(),
        );
        let entries = review::mcp::shown_history(&context, json!({}));
        let response = json!(entries);
        assert_eq!(entries.len(), 1, "{response}");
        assert_eq!(
            entries[0]["observations"].as_array().unwrap().len(),
            2,
            "{agent}: {response}"
        );
        let outcome = entries[0]["outcome"].as_object().unwrap();
        assert_eq!(outcome["evidence"], "host-reported");
        for absent in ["status", "exit_code", "command"] {
            assert!(!outcome.contains_key(absent), "{agent}: {response}");
        }
    }
}

#[test]
fn native_completion_history_accepts_maximum_length_tool_ids() {
    for agent in ["codex", "claude"] {
        for tool_id in ["a".repeat(128), "é".repeat(64)] {
            let (root, context) = fixture();
            let mut host = json!({"hook_event_name":"PreToolUse", "tool_name":"Bash",
                "tool_use_id":tool_id, "session_id":"acme-session", "cwd":root.path(),
                "tool_input":{"command":"git status"}});
            let before = translate_for(
                root.path(),
                agent,
                Event::Before,
                &serde_json::to_vec(&host).unwrap(),
            );
            assert_permitted(&before, agent);
            host["hook_event_name"] = json!("PostToolUse");
            let post = translate_for(
                root.path(),
                agent,
                Event::Completed,
                &serde_json::to_vec(&host).unwrap(),
            );
            assert!(post.get("systemMessage").is_none(), "{agent}: {post}");

            let entries = review::mcp::shown_history(&context, json!({}));
            let response = json!(entries);
            assert_eq!(entries.len(), 1, "{response}");
            assert_eq!(entries[0]["provenance"]["tool_use_id"], tool_id);
            assert_eq!(entries[0]["observations_total"], 2, "{response}");
            assert_eq!(entries[0]["outcome"]["evidence"], "host-reported");
            assert!(entries[0]["outcome"]["delivery_id"].as_str().unwrap().len() <= 128);
        }
    }
}

#[test]
fn native_decisions_rebuild_missing_plans_while_completions_leave_them_missing() {
    for agent in ["codex", "claude"] {
        let (root, _) = fixture();
        let plans = crate::review::plan_cache_directory();
        let _ = fs::remove_dir_all(&plans);
        let host = json!({"hook_event_name":"PostToolUse","tool_name":"Bash",
            "tool_use_id":"acme-cold-completion","session_id":"acme-session",
            "cwd":root.path(),"tool_input":{"command":"git status"}});
        translate_for(
            root.path(),
            agent,
            Event::Completed,
            &serde_json::to_vec(&host).unwrap(),
        );
        assert!(!plans.exists(), "completion must not compile");
        assert_permitted(&call(root.path(), agent, "git status"), agent);
        assert!(plans.exists());
    }
}

#[test]
fn a_configured_cache_holding_the_compiled_plans_is_protected() {
    let (root, context) = fixture();
    let custom = assert_fs::TempDir::new().unwrap();
    let custom = custom.path().canonicalize().unwrap().join("shield");
    review::update_operator_fixture(&context, |operator| {
        operator["compiled_cache_root"] = json!(custom);
    })
    .unwrap();
    // A decision compiles the plan into the configured cache.
    assert_permitted(&call(root.path(), "codex", "git status"), "codex");
    let plans = custom.join("plans");
    assert!(plans.is_dir());
    for source in [
        format!("printf changed > '{}/acme.bin'", plans.display()),
        format!("rm -rf '{}'", plans.display()),
    ] {
        let value = call(root.path(), POSIX_AGENT, &source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {value}"
        );
        assert!(
            reason(&value).starts_with("Shield: protected path."),
            "{source}: {value}"
        );
    }
}

#[test]
fn effective_external_cache_and_ancestors_are_protected_under_allow_asks_default_mode() {
    let (root, context) = fixture();
    review::operator::integrations::configure_fixture(
        root.path(),
        crate::cli::public::IntegrationChoice::agent("codex"),
        crate::review::integrations::DefaultMode::AllowAsks,
    );
    let cache = crate::review::compiled_cache_root(root.path())
        .unwrap()
        .unwrap();
    for source in [
        format!("printf changed > {}/compiled/other.bin", cache.display()),
        format!("rm -rf {}", cache.display()),
        format!("mv {} /tmp/acme", cache.display()),
    ] {
        let value = call(root.path(), "codex", &source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{value}"
        );
    }
    assert_eq!(
        Project::open(std::path::Path::new(&context.project_root))
            .unwrap()
            .snapshot()
            .unwrap()
            .identity()
            .project_id(),
        context.project_id
    );
}

#[test]
fn diagnostic_evaluation_records_core_decision_without_command_source() {
    use clap::Parser;
    let (root, context) = fixture();
    let logs = root.path().join("logs");
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.to_str().unwrap(),
        "status",
    ]);
    let log = crate::diagnostics::Log::open(&cli);
    let host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"acme-call","session_id":"acme-session","cwd":root.path(),"tool_input":{"command":"git status"}});
    let response = translate_logged(
        Path::new(&context.project_root),
        "codex",
        &serde_json::to_vec(&host).unwrap(),
        &log,
    );
    assert_permitted(&response, "codex");
    // Records reach the file through the diagnostic writer thread.
    log.flush();
    let text = fs::read_to_string(log.path().unwrap()).unwrap();
    let records: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let evaluation = records
        .iter()
        .find(|record| record["event"] == "hook_evaluation")
        .unwrap();
    assert_eq!(evaluation["fields"]["decision"], "allow");
    assert_eq!(evaluation["fields"]["exit"], 0);
    assert!(evaluation["fields"]["policy_revision"].is_string());
    let stages: Vec<_> = records
        .iter()
        .filter(|record| record["event"] == "hook_stage")
        .map(|record| record["fields"]["stage"].as_str().unwrap())
        .collect();
    assert_eq!(
        stages,
        [
            "project_open_start",
            "project_open_ready",
            "registration_ready",
            "snapshot_load_start",
            "snapshot_load_ready",
            "policy_evaluation_start",
            "policy_evaluation_ready",
            "native_handoff_ready",
            "history_start",
            "history_ready",
        ]
    );
    assert!(records.windows(2).all(|pair| {
        pair[0]["elapsed_ms"].as_u64().unwrap() <= pair[1]["elapsed_ms"].as_u64().unwrap()
    }));
    assert!(!text.contains("git status"));
}

fn shell_tool(root: &Path, agent: &str, source: &str) -> Value {
    let (name, input) = match agent {
        "gemini" => (
            "run_shell_command",
            json!({"command":source,"dir_path":root}),
        ),
        "agy" => ("run_command", json!({"CommandLine":source,"Cwd":root})),
        "copilot-cli" | "opencode" => (
            "bash",
            json!({"command":source,"description":"Acme command"}),
        ),
        _ => ("Bash", json!({"command":source})),
    };
    tool(root, agent, name, &input)
}

fn tool(root: &Path, agent: &str, name: &str, input: &Value) -> Value {
    let event = find(agent)
        .unwrap()
        .spec()
        .events
        .iter()
        .find(|(_, event)| *event == Event::Before)
        .unwrap()
        .0;
    translate(
        root,
        agent,
        &serde_json::to_vec(&native_host(root, agent, event, name, input)).unwrap(),
    )
}

fn native_host(root: &Path, agent: &str, event: &str, name: &str, input: &Value) -> Value {
    match agent {
        "copilot-cli" => {
            let mut host = json!({"timestamp":1,"sessionId":"acme-session","cwd":root,"toolName":name,"toolArgs":input});
            if event == "postToolUse" {
                host["toolResult"] = json!({"resultType":"success"});
            }
            if event == "postToolUseFailure" {
                host["error"] = json!("Acme tool failed");
            }
            host
        }
        "opencode" => {
            json!({"protocol_version":1,"hook_event_name":event,"cwd":root,"tool":name,"sessionID":"acme-session","callID":"acme-tool","arguments":input,"shell":null})
        }
        "agy" => {
            json!({"conversationId":"acme-session","workspacePaths":[root],"stepIdx":2,"toolCall":{"name":name,"args":input}})
        }
        "gemini" => {
            json!({"hook_event_name":event,"tool_name":name,"session_id":"acme-session","cwd":root,"tool_input":input,"tool_response":{}})
        }
        _ => {
            json!({"hook_event_name":event,"tool_name":name,"tool_use_id":"acme-tool","session_id":"acme-session","cwd":root,"tool_input":input})
        }
    }
}

/// History holds one joined decision and completion entry for `tool_id`.
fn assert_joined(context: &review::Context, tool_id: &str, cwd: &str) -> Value {
    let mut matching: Vec<Value> = review::mcp::shown_history(context, json!({}))
        .into_iter()
        .filter(|entry| entry["provenance"]["tool_use_id"] == tool_id)
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "expected one joined entry for {tool_id}: {matching:?}"
    );
    let entry = matching.swap_remove(0);
    assert_eq!(entry["provenance"]["cwd"], cwd, "{entry}");
    assert_eq!(entry["observations_total"], 2, "{entry}");
    entry
}

fn denial_decision(value: &Value) -> &Value {
    value
        .get("decision")
        .or_else(|| value.get("permissionDecision"))
        .unwrap_or(&value["hookSpecificOutput"]["permissionDecision"])
}

fn reason(value: &Value) -> &str {
    if value["hookSpecificOutput"]["permissionDecision"] == "deny"
        && let Some(context) = value["hookSpecificOutput"]["additionalContext"].as_str()
    {
        return context;
    }
    value["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or_default()
}

fn permission(root: &Path, tool: &str, mut input: Value) -> Value {
    if tool == "Bash" && input.get("workdir").is_none() {
        input["workdir"] = json!(root);
    }
    translate_for(
        root,
        "codex",
        Event::Permission,
        &serde_json::to_vec(&json!({"hook_event_name":"PermissionRequest",
        "session_id":"acme-permission","cwd":root,"tool_name":tool,"tool_input":input}))
        .unwrap(),
    )
}

fn translate_for(root: &Path, agent: &str, event: Event, bytes: &[u8]) -> Value {
    translate_event(
        root,
        find(agent).unwrap(),
        bytes,
        event,
        &crate::diagnostics::Log::disabled(),
    )
}

#[test]
fn permission_with_missing_execution_context_follows_policy() {
    let (root, _) = fixture();
    deny_fixture_reads(root.path(), &[".shield/state"]);
    for (command, expected) in [
        ("acme read", if cfg!(windows) { "deny" } else { "allow" }),
        ("git status", "allow"),
        ("git push", ""),
        ("git reset --hard", "deny"),
        (
            "cat .codex/hooks.json",
            if cfg!(windows) { "deny" } else { "allow" },
        ),
        ("cat .shield/state/state.json", "deny"),
    ] {
        let request = json!({"hook_event_name":"PermissionRequest","session_id":"Acme","cwd":root.path(),"tool_name":"Bash","tool_input":{"command":command}});
        let reply = translate_for(
            root.path(),
            "codex",
            Event::Permission,
            &serde_json::to_vec(&request).unwrap(),
        );
        assert_eq!(
            reply["hookSpecificOutput"]["decision"]["behavior"]
                .as_str()
                .unwrap_or_default(),
            expected,
            "{command}: {reply}"
        );
    }
}

#[test]
fn node_syntax_checks_read_source_and_respect_project_exclusions() {
    let (root, _) = fixture();
    let excluded_files = [
        ".shield/state/state.json",
        ".shield/review/state.json",
        ".codex/hooks.json",
    ];
    fs::write(
        root.path().join("acme.js"),
        "throw new Error('do not execute');",
    )
    .unwrap();
    for agent in ["codex", "claude"] {
        let source = format!(
            "'{}' --check acme.js",
            root.path().join("tools/node").display()
        );
        let reply = call(root.path(), agent, &source);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"],
            if agent == "codex" { "deny" } else { "ask" },
            "{reply}"
        );
        for source in [
            "node --check acme.js",
            "node -c acme.js",
            "node --check .shield/config.yml",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
        for path in excluded_files {
            let source = format!("node --check {path}");
            assert_permitted(&call(root.path(), agent, &source), agent);
        }
    }
    deny_fixture_reads(
        root.path(),
        &[".shield/state", ".shield/review", ".codex/hooks.json"],
    );
    for agent in ["codex", "claude"] {
        for path in excluded_files {
            let source = format!("node --check {path}");
            let reply = call(root.path(), agent, &source);
            assert_eq!(denial_decision(&reply), "deny", "{source}: {reply}");
            assert!(
                reason(&reply).contains("read exclusions"),
                "{source}: {reply}"
            );
        }
    }
    assert_eq!(
        permission(
            root.path(),
            "Bash",
            json!({"command":"node --check acme.js"})
        )["hookSpecificOutput"]["decision"]["behavior"],
        "allow"
    );
}

#[test]
fn shell_syntax_checks_read_source_and_respect_project_exclusions() {
    let (root, _) = fixture();
    let excluded_files = [
        ".shield/state/state.json",
        ".shield/review/state.json",
        ".codex/hooks.json",
    ];
    fs::write(root.path().join("acme.sh"), "echo ok\n").unwrap();
    for agent in ["claude", POSIX_AGENT] {
        let source = format!("'{}' -n acme.sh", root.path().join("tools/bash").display());
        let reply = call(root.path(), agent, &source);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"],
            if agent == "codex" { "deny" } else { "ask" },
            "{reply}"
        );
        for source in [
            "bash -n acme.sh",
            "sh -n acme.sh",
            "zsh -n acme.sh",
            "bash -o noexec acme.sh",
            "bash -n .shield/config.yml",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
    }
    if cfg!(windows) {
        assert_unsupported_shell(&call(root.path(), "codex", "bash -n acme.sh"));
    }
    deny_fixture_reads(
        root.path(),
        &[
            ".shield/state",
            ".shield/review",
            ".codex/hooks.json",
            "noexec",
        ],
    );
    for agent in ["claude", POSIX_AGENT] {
        // Option value `noexec` is not a file target, so excluding a path named `noexec` must not block the check.
        assert_permitted(&call(root.path(), agent, "bash -o noexec acme.sh"), agent);
        for path in excluded_files {
            let source = format!("bash -n {path}");
            let reply = call(root.path(), agent, &source);
            assert_eq!(denial_decision(&reply), "deny", "{source}: {reply}");
            assert!(
                reason(&reply).contains("read exclusions"),
                "{source}: {reply}"
            );
        }
    }
}

#[test]
fn permission_request_uses_current_policy_and_never_the_default_mode() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };
    let (root, context) = fixture();
    for mode in [DefaultMode::DenyAsks, DefaultMode::AllowAsks] {
        integrations::configure_fixture(root.path(), IntegrationChoice::agent("codex"), mode);
        assert_eq!(
            permission(root.path(), "Bash", json!({"command":"git status"}))["hookSpecificOutput"]
                ["decision"]["behavior"],
            "allow"
        );
        assert_eq!(
            permission(root.path(), "Bash", json!({"command":"git push"})),
            json!({})
        );
        assert_eq!(
            permission(root.path(), "Bash", json!({"command":"git reset --hard"}))["hookSpecificOutput"]
                ["decision"]["behavior"],
            "deny"
        );
        assert_eq!(
            permission(root.path(), "Bash", json!({"command":"git fetch"})),
            json!({})
        );
    }
    let events: Vec<Value> = journal(root.path())
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap()["event"].clone())
        .collect();
    let asks: Vec<_> = events
        .iter()
        .filter(|e| {
            e["provenance"]["host_event_name"] == "PermissionRequest"
                && e["details"]["decision"] == "ask"
        })
        .collect();
    assert!(!asks.is_empty(), "{events:?}");
    assert!(
        asks.iter()
            .all(|e| e["details"]["disposition"] == "approval_required"
                && !matches!(
                    e["details"]["mode"].as_str(),
                    Some("allow-asks" | "deny-asks")
                )
                && e["details"]["mode_reason"].is_null()
                && e["provenance"]["tool_use_id"].is_null())
    );
    assert_eq!(
        context.project_id,
        review::open(root.path()).unwrap().project_id
    );
}

#[test]
fn permission_request_blocks_invalid_unsupported_and_protected_requests() {
    let (root, _) = fixture();
    deny_fixture_reads(root.path(), &[".codex/hooks.json"]);
    for (name, input) in [
        ("Bash", json!({"command":"git status","unexpected":true})),
        ("Bash", json!({"command":"git status","workdir":"relative"})),
        ("Bash", json!({"command":"shield policy review"})),
        ("Bash", json!({"command":"cat .codex/hooks.json"})),
        (
            "Bash",
            json!({"command":"printf changed > .shield/config.yml"}),
        ),
        ("mcp__shield__unknown", json!({})),
    ] {
        let value = permission(root.path(), name, input);
        assert_eq!(
            value["hookSpecificOutput"]["hookEventName"], "PermissionRequest",
            "{value}"
        );
        assert_eq!(
            value["hookSpecificOutput"]["decision"]["behavior"], "deny",
            "{value}"
        );
        assert!(
            value["hookSpecificOutput"]["decision"]["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
        assert!(
            value["hookSpecificOutput"]
                .get("permissionDecision")
                .is_none()
        );
    }
}

#[test]
fn permission_batch_aggregation_keeps_ask_and_deny_before_encoding() {
    let (root, _) = fixture();
    let add = "*** Begin Patch\n*** Add File: acme.txt\n+Acme\n*** End Patch";
    assert_eq!(
        permission(root.path(), "apply_patch", json!({"command":add}))["hookSpecificOutput"]["decision"]
            ["behavior"],
        "allow"
    );
    let mixed =
        "*** Begin Patch\n*** Add File: acme.txt\n+Acme\n*** Delete File: other.txt\n*** End Patch";
    assert_eq!(
        permission(root.path(), "apply_patch", json!({"command":mixed})),
        json!({})
    );
    let denied = "*** Begin Patch\n*** Delete File: other.txt\n*** Add File: .shield/config.yml\n+tampered\n*** End Patch";
    assert_eq!(
        permission(root.path(), "apply_patch", json!({"command":denied}))["hookSpecificOutput"]["decision"]
            ["behavior"],
        "deny"
    );
}

#[test]
fn invalid_policy_files_require_exact_review_and_name_the_problem() {
    let (root, context) = fixture();
    let config = root.path().join(".shield/config.yml");
    let original = fs::read(&config).unwrap();
    fs::write(&config, "schema_version: 1\npacks: [\n").unwrap();
    // Both hosts refuse first; only Shield's exact form can approve recovery.
    for agent in ["claude", "codex"] {
        let value = call(root.path(), agent, "git status");
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{agent}: {value}"
        );
        assert!(
            value
                .to_string()
                .contains("policy files in .shield/ are invalid"),
            "{agent}: {value}"
        );
    }
    let unbound = tool(
        root.path(),
        "claude",
        "mcp__acme__search",
        &json!({"query":"private-acme-marker"}),
    );
    assert_eq!(denial_decision(&unbound), "deny", "{unbound}");
    assert!(
        !unbound.to_string().contains("private-acme-marker"),
        "{unbound}"
    );
    assert!(!journal(root.path()).contains("private-acme-marker"));
    fs::write(config, original).unwrap();
    let connection = review::mcp::Connection::new("acme-policy-recovery".into());
    let entries = review::mcp::shown_history(&context, json!({"denied":true}));
    let listed = json!(entries);
    assert_eq!(entries.len(), 3, "{listed}");
    let mcp = entries
        .iter()
        .find(|entry| entry["command"]["kind"] == "mcp")
        .unwrap();
    assert_eq!(mcp["command"], json!({"kind":"mcp"}), "{mcp}");
    let shown = review::mcp::call(
        &context,
        &connection,
        "history_show",
        &json!({"entry_id":mcp["entry_id"],"section":"observations"}),
        &|| Ok(()),
    );
    let details = &shown["data"]["observations"][0]["details"];
    assert!(details["original_input"].is_null(), "{shown}");
    assert!(
        !shown.to_string().contains("private-acme-marker"),
        "{shown}"
    );
    for entry in entries {
        assert_eq!(entry["code"], "policy-files-invalid", "{entry}");
        assert!(entry["refusal"]["message"].is_string(), "{entry}");
    }
}

#[test]
fn pack_for_another_shield_version_refusal_names_versions_and_recovery() {
    let (root, _) = fixture();
    fs::write(
        root.path().join(".shield/config.yml"),
        "schema_version: 1\npacks:\n- id: acme/tools\n  version: 1.0.0\n  path: tools.yml\n",
    )
    .unwrap();
    fs::write(
        root.path().join(".shield/tools.yml"),
        json!({"schema_version":2,"kind":"pack","id":"acme/tools","version":"1.0.0",
            "description":"Acme tools","license":"MIT","maintainers":["Acme"],
            "engines":{"shield":">9999.0.0"},"capabilities":["structured-rules-v1"],"rules":[]})
        .to_string(),
    )
    .unwrap();
    let problem = format!(
        "pack acme/tools requires Shield >9999.0.0, newer than the running Shield {}",
        env!("CARGO_PKG_VERSION")
    );
    for agent in ["claude", "codex"] {
        let value = call(root.path(), agent, "git status");
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{agent}: {value}"
        );
        let text = value.to_string();
        assert!(text.contains(&problem), "{agent}: {value}");
        assert!(
            text.contains("the files need no repair. Restart or reconnect the Shield MCP server"),
            "{agent}: {value}"
        );
    }
}

/// How an invalid `acme-scripts` rule in `.shield/custom.json` is named.
const INVALID_RULE: &str =
    ".shield/custom.json (project layer), rule acme-scripts: invalid policy: trust_execution";

/// The shared fixture with both agents connected while its policy was valid,
/// then a custom rule that is valid JSON and schema but fails rule validation:
/// `trust_execution` with nonliteral operands and no project-file `argument_paths`.
fn invalid_trust_execution_fixture() -> (assert_fs::TempDir, review::Context) {
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","location-v1","regex-v1","structured-rules-v1"],
        "rules":[{"id":"acme-scripts","decision":"allow","reason":"Acme scripts","trust_execution":true,
            "conditions":{"domain":"argv","executable":"node",
                "arguments":{"kind":"options","prefix":["--test"],"flags":[],"values":[],
                    "operands":{"match":{"regex":"^.+$"},"min":1,"max":1}},
                "cwd":{"within":{"root":"project"}}}}]});
    broken_rules_fixture(&rules.to_string())
}

/// The shared fixture with both agents connected while its policy was valid,
/// then `rules` written over its custom rules.
fn broken_rules_fixture(rules: &str) -> (assert_fs::TempDir, review::Context) {
    let (root, context) = fixture();
    crate::review::operator::integrations::configure_fixture(
        root.path(),
        crate::cli::public::IntegrationChoice::all(),
        crate::review::integrations::DefaultMode::default(),
    );
    fs::write(root.path().join(".shield/custom.json"), rules).unwrap();
    fs::write(root.path().join("README.md"), "Acme").unwrap();
    (root, context)
}

#[test]
fn a_rule_outside_the_schema_is_refused_with_its_file_rule_and_line() {
    let rules = concat!(
        "schema_version: 1\nkind: custom\ncapabilities: [structured-rules-v1]\nrules:\n",
        "- id: acme-status\n  decision: allow\n  command: acme-value\n",
        "  conditions: {domain: argv, executable: acme, arguments: {kind: any}}\n",
    );
    let (root, _) = broken_rules_fixture(rules);
    for agent in ["claude", "codex"] {
        let value = call(root.path(), agent, "acme status");
        let text = value.to_string();
        assert_eq!(denial_decision(&value), "deny", "{agent}: {value}");
        assert!(
            text.contains(".shield/custom.json (project layer), rule acme-status: invalid policy document: unknown field (line 7, column 3)"),
            "{agent}: {value}"
        );
        assert!(!text.contains("acme-value"), "{agent}: {value}");
    }
}

#[test]
fn semantically_invalid_trust_execution_rule_names_the_problem_without_handoff_failure() {
    let (root, _) = invalid_trust_execution_fixture();
    for agent in ["claude", "codex"] {
        // Native shell and file requests keep the exact one-time review.
        let mut requests = vec![("Bash", json!({"command":"git status"}))];
        if agent == "claude" {
            requests.push(("Read", json!({"file_path":root.path().join("README.md")})));
        }
        for (name, input) in requests {
            let value = tool(root.path(), agent, name, &input);
            let text = value.to_string();
            assert_eq!(denial_decision(&value), "deny", "{agent} {name}: {value}");
            assert!(
                text.contains("policy files in .shield/ are invalid")
                    && text.contains(INVALID_RULE)
                    && text.contains("request_approve")
                    && text.contains("status or doctor tool")
                    && !text.contains("handoff-failed"),
                "{agent} {name}: {value}"
            );
        }
        // A shell form with no exact review keeps the named problem and says
        // how to get one.
        let value = tool(
            root.path(),
            agent,
            "Bash",
            &json!({"command":"echo \"$ACME_UNKNOWN\""}),
        );
        let text = value.to_string();
        assert_eq!(denial_decision(&value), "deny", "{agent}: {value}");
        assert!(
            text.contains(INVALID_RULE) && text.contains("single literal command"),
            "{agent}: {value}"
        );
        // Another server's MCP tool has no exact review; it is refused by name.
        let value = tool(root.path(), agent, "mcp__hub__workspace_list", &json!({}));
        let text = value.to_string();
        assert_eq!(denial_decision(&value), "deny", "{agent}: {value}");
        assert!(
            text.contains("policy files in .shield/ are invalid")
                && text.contains(INVALID_RULE)
                && text.contains("status or doctor tool")
                && !text.contains("handoff-failed")
                && !text.contains("bindings could not be checked"),
            "{agent}: {value}"
        );
        // Shield's own diagnostic tools stay reachable.
        for name in ["status", "doctor", "policy_review"] {
            let value = tool(
                root.path(),
                agent,
                &format!("mcp__shield__{name}"),
                &json!({}),
            );
            assert_ne!(denial_decision(&value), "deny", "{agent} {name}: {value}");
        }
    }
}

#[test]
fn an_invalid_rule_is_named_by_status_doctor_and_failed_exact_reviews() {
    let (root, mut context) = invalid_trust_execution_fixture();
    // A review that cannot be prepared, here from a folder outside the
    // project, still names the invalid files instead of a generic failure.
    let outside = assert_fs::TempDir::new().unwrap();
    let input = json!({"protocol_version":1,"request_id":"acme-outside","expected_project_id":context.project_id,
        "cwd":outside.path(),"operation":{"kind":"shell","source":"git status","dialect":"posix"},"host":null});
    let (receipt, exit) = crate::enforcement::protocol::evaluate_native(
        root.path(),
        &serde_json::to_vec(&input).unwrap(),
        &json!({"command":"git status"}),
        crate::enforcement::protocol::NativeContext {
            integration: "claude",
            event: Event::Before,
            approval: find("claude").unwrap().approval(Event::Before),
            session_mode: crate::review::session_modes::Mode::Default,
            context_complete: true,
            working_files: None,
        },
        None,
        &|_| {},
    );
    assert_eq!(exit, 2, "{receipt}");
    assert_eq!(receipt["code"], "policy-files-invalid", "{receipt}");
    assert!(
        receipt["diagnostics"]["message"]
            .as_str()
            .is_some_and(|message| message.contains(INVALID_RULE)),
        "{receipt}"
    );
    // Status and doctor name the failing file and rule.
    context.agent = Some("claude".into());
    let connection = review::mcp::Connection::new("acme-invalid-rule".into());
    for name in ["status", "doctor"] {
        let response = review::mcp::call_with_bound_confirmation(
            &context,
            &connection,
            name,
            &json!({}),
            &|| Ok(()),
            false,
            None,
        );
        let text = response.to_string();
        assert!(
            text.contains("invalid_rule")
                && text.contains("\"file\":\".shield/custom.json\"")
                && text.contains("\"rule\":\"acme-scripts\""),
            "{name}: {response}"
        );
        if name == "doctor" {
            assert_eq!(response["data"]["repair_needed"], true, "{response}");
            assert!(
                response["data"]["repair_route"]
                    .as_str()
                    .unwrap()
                    .contains(".shield/custom.json"),
                "{response}"
            );
        }
    }
}

#[test]
fn a_hand_edit_decides_the_next_request_and_a_broken_one_never_falls_back() {
    let (root, _) = fixture();
    let custom = root.path().join(".shield/custom.json");
    assert_eq!(
        call(root.path(), "claude", "git status")["hookSpecificOutput"]["permissionDecision"],
        "allow"
    );
    // A person turns the allow rule into a deny; nothing else runs.
    let mut rules: Value = serde_json::from_slice(&fs::read(&custom).unwrap()).unwrap();
    rules["rules"][0]["decision"] = json!("deny");
    fs::write(&custom, rules.to_string()).unwrap();
    assert_eq!(
        call(root.path(), "claude", "git status")["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    // A broken edit asks; it never returns to the earlier allow or deny.
    fs::write(&custom, "{ not json").unwrap();
    for agent in ["claude", "codex"] {
        let value = call(root.path(), agent, "git status");
        let decision = &value["hookSpecificOutput"]["permissionDecision"];
        assert_ne!(decision, "allow", "{agent}: {value}");
        assert!(
            value
                .to_string()
                .contains("policy files in .shield/ are invalid"),
            "{agent}: {value}"
        );
    }
}

#[test]
fn invalid_policy_missing_artifacts_require_exact_review_and_name_the_fix() {
    let (root, _) = fixture();
    let digest = crate::policy::fingerprint(b"Acme pack this machine never stored");
    fs::write(
        root.path().join(".shield/config.yml"),
        format!(
            "schema_version: 1\npacks:\n- id: acme/missing\n  version: \"1.0.0\"\n  path: cache/{digest}.yml\nrules: custom.json\n"
        ),
    )
    .unwrap();
    for agent in ["claude", "codex"] {
        let value = call(root.path(), agent, "git status");
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{agent}: {value}"
        );
        assert!(
            value.to_string().contains("missing from this machine")
                && value.to_string().contains("pack_restore"),
            "{agent}: {value}"
        );
    }
}

#[test]
fn pinned_event_encodes_failures_without_trusting_the_input_event() {
    let (root, _) = fixture();
    let adapter = find("codex").unwrap();
    for bytes in [
        b"not JSON".as_slice(),
        br#"{"hook_event_name":"PostToolUse"}"#,
        br#"{"hook_event_name":"Acme"}"#,
    ] {
        let value = translate_event(
            root.path(),
            adapter,
            bytes,
            Event::Permission,
            &crate::diagnostics::Log::disabled(),
        );
        assert_eq!(
            value["hookSpecificOutput"]["hookEventName"],
            "PermissionRequest"
        );
        assert_eq!(value["hookSpecificOutput"]["decision"]["behavior"], "deny");
    }
    // The policy files decide; losing the folder's runtime state does not
    // change what they allow.
    assert_eq!(
        permission(root.path(), "Bash", json!({"command":"git status"}))["hookSpecificOutput"]["decision"]
            ["behavior"],
        "allow"
    );
    fs::remove_file(root.path().join(".shield/state/state.json")).unwrap();
    assert_eq!(
        permission(root.path(), "Bash", json!({"command":"git status"}))["hookSpecificOutput"]["decision"]
            ["behavior"],
        "allow"
    );
}

#[test]
fn event_mismatch_denies_in_the_supplied_authorization_events_format() {
    let (root, _) = fixture();
    let deny = |agent: &str, pinned: Event, supplied: &str| {
        let host = json!({"hook_event_name":supplied,"tool_name":"Bash","session_id":"acme-session",
            "cwd":root.path(),"tool_input":{"command":"git status"}});
        translate_for(
            root.path(),
            agent,
            pinned,
            &serde_json::to_vec(&host).unwrap(),
        )
    };
    // Codex pinned to PermissionRequest answers a PreToolUse call in its format.
    let value = deny("codex", Event::Permission, "PreToolUse");
    assert_eq!(value["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        value["hookSpecificOutput"].get("decision").is_none(),
        "{value}"
    );
    // And the reverse.
    for pinned in [Event::Before, Event::Completed] {
        let value = deny("codex", pinned, "PermissionRequest");
        assert_eq!(
            value["hookSpecificOutput"]["hookEventName"],
            "PermissionRequest"
        );
        assert_eq!(value["hookSpecificOutput"]["decision"]["behavior"], "deny");
    }
    for pinned in [Event::Completed, Event::Failed] {
        let value = deny("claude", pinned, "PreToolUse");
        assert_eq!(value["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    }
}

#[test]
fn permission_overflow_detects_names_after_the_limit_and_across_chunks() {
    let padding = "x".repeat(MAX_HOOK_INPUT);
    for suffix in [0, 65_529, 65_530, 65_535] {
        let bytes = format!(
            r#"{{"padding":"{padding}{}","hook_event_name":"PermissionRequest"}}"#,
            "y".repeat(suffix)
        );
        let (_, overflow) = read_input(&mut bytes.as_bytes());
        assert!(overflow.unwrap().names_pre);
    }
}

#[test]
fn claude_file_tools_follow_location_policy_and_protected_state() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    let outside = assert_fs::TempDir::new().unwrap();
    let project = |name: &str| root.join(name).to_str().unwrap().to_owned();
    for (name, input, decision) in [
        (
            "Write",
            json!({"file_path":project("src/index.js"),"content":"Acme"}),
            "allow",
        ),
        (
            "Edit",
            json!({"file_path":project("acme.txt"),"old_string":"a","new_string":"b"}),
            "allow",
        ),
        (
            "MultiEdit",
            json!({"file_path":"relative.txt","edits":[]}),
            "allow",
        ),
        (
            "NotebookEdit",
            json!({"notebook_path":project("acme.ipynb"),"new_source":"x"}),
            "allow",
        ),
        (
            "Write",
            json!({"file_path":outside.path().join("x").to_str().unwrap(),"content":"Acme"}),
            "deny",
        ),
        (
            "Write",
            json!({"file_path":project(".shield/config.yml"),"content":"Acme"}),
            "deny",
        ),
        // Agent settings in the project follow the same location policy.
        (
            "Edit",
            json!({"file_path":project(".claude/settings.local.json"),"old_string":"a","new_string":"b"}),
            "allow",
        ),
        // Searches use the allowed root without inspecting its descendants.
        ("Grep", json!({"pattern":"Acme"}), "allow"),
        (
            "Read",
            json!({"file_path":project("src/index.js")}),
            "allow",
        ),
        ("Read", json!({"file_path":"README.md"}), "allow"),
        (
            "Glob",
            json!({"pattern":"**/*.js","path":project("src")}),
            "allow",
        ),
    ] {
        let value = tool(root, "claude", name, &input);
        let output = &value["hookSpecificOutput"];
        assert_eq!(
            output["permissionDecision"], decision,
            "{name} {input}: {value}"
        );
        if input.to_string().contains(".shield") {
            assert!(
                reason(&value).starts_with("Shield: protected path."),
                "{value}"
            );
        }
    }
    // Writes are decided, never performed by the hook.
    assert!(!root.join("src/index.js").exists());
}

#[test]
fn optional_grant_lookup_failure_preserves_allow_asks_default_mode() {
    use crate::enforcement::protocol::{NativeApproval, NativeContext, evaluate_native};
    use review::integrations::DefaultMode;

    for mode in [DefaultMode::AllowAsks, DefaultMode::DenyAsks] {
        let (_root, context) = fixture();
        let root = Path::new(&context.project_root);
        review::operator::integrations::configure_fixture(
            root,
            crate::cli::public::IntegrationChoice::agent("codex"),
            mode,
        );
        let input = json!({"protocol_version":1,"request_id":"acme-grant-lookup","expected_project_id":context.project_id,
            "cwd":root,"operation":{"kind":"shell","source":"node --version","dialect":"posix"},
            "host":{"agent":"codex","session_id":"acme-session","tool_use_id":"acme-call","event":"PreToolUse","consumer_id":null}});
        let lock = root.join(".shield/state/state.lock");
        let (receipt, exit) = evaluate_native(
            root,
            &serde_json::to_vec(&input).unwrap(),
            &json!({"command":"node --version"}),
            NativeContext {
                integration: "codex",
                event: Event::Before,
                approval: NativeApproval::Fallback,
                session_mode: crate::review::session_modes::Mode::Default,
                context_complete: true,
                working_files: None,
            },
            None,
            &|stage| {
                if stage == "native_handoff_ready" {
                    fs::write(&lock, "fixture writer").unwrap();
                }
            },
        );
        fs::remove_file(lock).unwrap();
        if mode == DefaultMode::AllowAsks {
            assert_eq!(exit, 0, "{receipt}");
            assert_eq!(receipt["decision"], "ask", "{receipt}");
            assert_eq!(receipt["disposition"], "allowed", "{receipt}");
            assert_eq!(receipt["mode"], "allow-asks", "{receipt}");
            assert!(receipt["authorization"].is_null(), "{receipt}");
        } else {
            // Still refused; a held lock is the retryable contention code.
            assert_eq!(exit, 2, "{receipt}");
            assert_eq!(receipt["code"], "runtime-busy", "{receipt}");
        }
    }
}

#[test]
fn native_session_tools_leave_the_decision_to_the_host() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for name in [
        "Agent",
        "AskUserQuestion",
        "CronCreate",
        "CronDelete",
        "CronList",
        "EndConversation",
        "EnterPlanMode",
        "ExitPlanMode",
        "ListAgents",
        "ListMcpResourcesTool",
        "ReportFindings",
        "ScheduleWakeup",
        "SendFeedback",
        "Skill",
        "SubagentHandback",
        "Task",
        "TaskCreate",
        "TaskGet",
        "TaskList",
        "TaskOutput",
        "TaskStop",
        "TaskUpdate",
        "TodoWrite",
        "ToolSearch",
        "WaitForMcpServers",
        "Workflow",
    ] {
        assert_eq!(tool(root, "claude", name, &json!({})), json!({}), "{name}");
    }
    for name in [
        "close_agent",
        "current_time",
        "clocksleep",
        "followup_task",
        "get_context_remaining",
        "interrupt_agent",
        "list_agents",
        "list_available_plugins_to_install",
        "list_mcp_resource_templates",
        "list_mcp_resources",
        "new_context_window",
        "request_permissions",
        "request_user_input",
        "request_user_input_async",
        "resume_agent",
        "send_input",
        "send_message",
        "sleep",
        "spawn_agent",
        "tool_search",
        "update_plan",
        "wait_agent",
        "wait_for_environment",
    ] {
        assert_eq!(tool(root, "codex", name, &json!({})), json!({}), "{name}");
    }
    // Reading, interrupting and typing into a command retain host permissions.
    for chars in ["", "\u{3}", "\u{4}"] {
        let input = json!({"session_id":7,"chars":chars});
        assert_eq!(
            tool(root, "codex", "write_stdin", &input),
            json!({}),
            "{chars:?}"
        );
    }
    let typed = tool(
        root,
        "codex",
        "write_stdin",
        &json!({"session_id":7,"chars":"rm -rf acme\n"}),
    );
    assert_eq!(typed, json!({}));
}

#[test]
fn host_managed_tools_defer_with_an_unreadable_project_checkpoint() {
    let (root, _) = fixture();
    let root = root.path();
    fs::write(root.join(".shield/state/state.json"), "{").unwrap();
    for (agent, tool) in [
        ("claude", "TaskList"),
        ("codex", "update_plan"),
        ("codex", "future_internal_tool"),
    ] {
        for &(event_name, event) in find(agent).unwrap().spec().events {
            if event == Event::Ended {
                continue;
            }
            let host = native_host(root, agent, event_name, tool, &json!({}));
            let reply = translate_for(root, agent, event, &serde_json::to_vec(&host).unwrap());
            assert_eq!(reply, json!({}), "{agent} {tool} {event_name}");
        }
        let mut malformed = native_host(root, agent, "PreToolUse", tool, &json!({}));
        malformed["session_id"] = json!("");
        let reply = translate(root, agent, &serde_json::to_vec(&malformed).unwrap());
        assert_eq!(denial_decision(&reply), "deny", "{reply}");
    }
    for (name, input) in [
        ("Bash", json!({"command":"git status"})),
        ("mcp__acme__inspect", json!({})),
    ] {
        let reply = tool(root, "codex", name, &input);
        assert_eq!(denial_decision(&reply), "deny", "{name}: {reply}");
    }
}

#[test]
fn codex_unmodeled_internal_tools_retain_host_permissions() {
    let (root, _) = fixture();
    let before = journal(root.path());
    for (name, input) in [
        (
            "read_mcp_resource",
            json!({"server":"acme","uri":"file:///etc/acme"}),
        ),
        ("request_plugin_install", json!({"plugin_id":"acme"})),
        (
            "write_stdin",
            json!({"session_id":7,"chars":"acme deploy\n"}),
        ),
        (
            "view_image",
            json!({"path":"acme.png","environment_id":"acme-remote"}),
        ),
        ("future_internal_tool", json!({"new_field":{"value":true}})),
        ("dynamic_app_tool", json!({"action":"send"})),
    ] {
        assert_eq!(
            tool(root.path(), "codex", name, &input),
            json!({}),
            "{name}"
        );
        assert_eq!(
            permission(root.path(), name, input.clone()),
            json!({}),
            "{name}"
        );
        let completed = json!({"hook_event_name":"PostToolUse","tool_name":name,
            "tool_input":input,"tool_use_id":"acme-pass","session_id":"acme-session","cwd":root.path()});
        assert_eq!(
            translate_event(
                root.path(),
                find("codex").unwrap(),
                &serde_json::to_vec(&completed).unwrap(),
                Event::Completed,
                &crate::diagnostics::Log::disabled()
            ),
            json!({}),
            "{name}"
        );
    }
    // Abstention must not manufacture policy Allow or completion history.
    assert_eq!(journal(root.path()), before);
    for name in ["mcp__acme", "mcp____tool", "mcp__acme__"] {
        let value = tool(root.path(), "codex", name, &json!({}));
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{name}: {value}"
        );
        assert_eq!(
            permission(root.path(), name, json!({}))["hookSpecificOutput"]["decision"]["behavior"],
            "deny"
        );
    }
}

#[test]
fn native_internal_tools_defer_and_modeled_operations_keep_policy_checks() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    // A command watch is a shell request; a WebSocket watch defers to the host.
    let watch = |command: &str| json!({"command":command,"description":"Acme","timeout_ms":1000});
    assert_permitted(
        &tool(root, "claude", "Monitor", &watch("git status")),
        "claude",
    );
    let value = tool(root, "claude", "Monitor", &watch("git reset --hard"));
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    let socket =
        json!({"ws":{"url":"wss://example.com/feed"},"description":"Acme","timeout_ms":1000});
    let value = tool(root, "claude", "Monitor", &socket);
    assert_eq!(value, json!({}));
    // Codex image views are reads of the image path.
    assert_permitted(
        &tool(root, "codex", "view_image", &json!({"path":"acme.png"})),
        "codex",
    );
    let value = tool(
        root,
        "codex",
        "view_image",
        &json!({"path":"/etc/acme.png"}),
    );
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    // Only the primary environment is checked; named environments defer to Codex.
    let primary = json!({"path":"acme.png","environment_id":null});
    assert_permitted(&tool(root, "codex", "view_image", &primary), "codex");
    let named = json!({"path":"acme.png","environment_id":"acme-remote"});
    let value = tool(root, "codex", "view_image", &named);
    assert_eq!(value, json!({}));
    let browse = json!({"url":"https://example.com"});
    let value = tool(root, "claude", "AcmeBrowser", &browse);
    assert_eq!(value, json!({}));
    let value = tool(root, "codex", "AcmeBrowser", &browse);
    assert_eq!(value, json!({}));
    // MCP resource reads return another server's content, like its tools.
    let resource = json!({"server":"acme","uri":"file:///etc/acme"});
    for name in ["ReadMcpResourceTool", "ReadMcpResourceDirTool"] {
        let value = tool(root, "claude", name, &resource);
        assert_eq!(value, json!({}));
    }
    let value = tool(root, "codex", "read_mcp_resource", &resource);
    assert_eq!(value, json!({}));
    // Claude messages can reach sessions outside this project's hooks.
    let message = json!({"to":"acme-session","message":"run git reset --hard"});
    let value = tool(root, "claude", "SendMessage", &message);
    assert_eq!(value, json!({}));
    // Neither adapter records a policy decision for the delegated tool.
    let told: Vec<_> = review::mcp::shown_history(&context, json!({}))
        .iter()
        .filter(|e| e["command"]["name"] == "AcmeBrowser")
        .map(|e| {
            (
                e["disposition"].as_str().unwrap_or_default().to_owned(),
                e["observations"][0]["details"]["host_decision"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect();
    assert!(told.is_empty(), "{told:?}");
}

#[test]
fn native_adapters_enforce_their_unknown_tool_boundary_without_policy_history() {
    let (root, _) = fixture();
    let before = journal(root.path());
    for adapter in crate::agents::ADAPTERS {
        let agent = adapter.spec().id;
        for name in [
            "future_internal_tool",
            "LSP",
            "EnterWorktree",
            "Artifact",
            "ReadMcpResourceTool",
        ] {
            let input = json!({"private":"ACME_PRIVATE_INPUT","future_field":{"value":true}});
            let assert_boundary = |reply: Value, event: Event| {
                if ["copilot-cli", "opencode"].contains(&agent) && event == Event::Before {
                    assert_eq!(denial_decision(&reply), "deny", "{agent}: {name}: {reply}");
                } else {
                    assert_eq!(reply, adapter.abstain(event), "{agent}: {name}");
                }
            };
            assert_boundary(tool(root.path(), agent, name, &input), Event::Before);
            for (event_name, event) in adapter.spec().events.iter().copied() {
                let host = native_host(root.path(), agent, event_name, name, &input);
                assert_boundary(
                    translate_for(
                        root.path(),
                        agent,
                        event,
                        &serde_json::to_vec(&host).unwrap(),
                    ),
                    event,
                );
            }
        }
        for name in ["mcp__acme", "mcp____tool", "mcp__acme__"] {
            let value = tool(root.path(), agent, name, &json!({}));
            assert_eq!(denial_decision(&value), "deny", "{agent}: {name}");
        }
    }
    assert_eq!(journal(root.path()), before);
}

#[test]
fn web_searches_and_fetches_follow_web_rules() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    let search = json!({"query":"acme express setup","allowed_domains":["docs.example.com"]});
    assert_permitted(&tool(root, "claude", "WebSearch", &search), "claude");
    for mode in ["standard", "extended"] {
        let mut search = search.clone();
        search["mode"] = json!(mode);
        assert_permitted(&tool(root, "claude", "WebSearch", &search), "claude");
    }
    for mode in [json!("unknown"), json!(true), Value::Null] {
        let mut search = search.clone();
        search["mode"] = mode;
        let reply = tool(root, "claude", "WebSearch", &search);
        assert_eq!(denial_decision(&reply), "deny", "{reply}");
        assert!(reason(&reply).contains("invalid request"), "{reply}");
    }
    let docs = json!({"url":"https://docs.example.com/guide","prompt":"Summarize"});
    assert_permitted(&tool(root, "claude", "WebFetch", &docs), "claude");
    let mut page = docs.clone();
    for offset in [json!(0), json!(4096)] {
        page["offset"] = offset;
        assert_permitted(&tool(root, "claude", "WebFetch", &page), "claude");
    }
    for offset in [json!(-1), json!("4096"), json!(1.5), Value::Null] {
        page["offset"] = offset;
        let reply = tool(root, "claude", "WebFetch", &page);
        assert!(reason(&reply).contains("invalid request"), "{reply}");
    }
    let other = json!({"url":"https://other.example.com/","prompt":"Summarize","offset":4096});
    let value = tool(root, "claude", "WebFetch", &other);
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        reason(&value).contains("https://docs.example.com"),
        "{value}"
    );
    // Codex sends one or more searches in a call; each is decided.
    let searches = json!({"search_query":[{"q":"acme express"},{"q":"acme node","recency":30}],"response_length":"short"});
    assert_permitted(&tool(root, "codex", "webrun", &searches), "codex");
    let open_docs = json!({"open":[{"ref_id":"https://docs.example.com/guide","lineno":0},{"ref_id":"https://docs.example.com/api"}],"response_length":"short"});
    assert_permitted(&tool(root, "codex", "webrun", &open_docs), "codex");
    let mixed =
        json!({"search_query":[{"q":"acme docs"}],"open":[{"ref_id":"https://docs.example.com/"}]});
    assert_permitted(&tool(root, "codex", "webrun", &mixed), "codex");
    // A direct open reaches the same URL policy as Claude WebFetch.
    let open = json!({"open":[{"ref_id":"https://other.example.com/"}]});
    let value = tool(root, "codex", "webrun", &open);
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    let message = reason(&value);
    assert!(
        message.contains("Fetch only https://docs.example.com"),
        "{message}"
    );
    for malformed in [
        json!({"search_query":[]}),
        json!({"search_query":[{"q":"acme","url":"https://other.example.com/"}]}),
    ] {
        let value = tool(root, "codex", "webrun", &malformed);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{malformed}"
        );
    }
    let value = tool(
        root,
        "claude",
        "WebFetch",
        &json!({"url":"https://docs.example.com/","method":"POST"}),
    );
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn host_fetches_are_the_agent_client_for_web_rules() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1"],"rules":[
        {"id":"agent-docs","decision":"allow","conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["docs.example.com"]},"request_fields":{"/client":{"exact":"agent"}}}}
    ]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    let project = Path::new(&context.project_root);
    let docs = json!({"url":"https://docs.example.com/guide","prompt":"Summarize"});
    assert_permitted(&tool(project, "claude", "WebFetch", &docs), "claude");
    let open = json!({"open":[{"ref_id":"https://docs.example.com/guide"}]});
    assert_permitted(&tool(project, "codex", "webrun", &open), "codex");
    let value = unscoped_shell(
        project,
        "claude",
        "curl -fsS https://docs.example.com/guide",
    );
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "{value}"
    );
    assert!(
        value["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("policy_apply")
    );
}

#[test]
fn gemini_web_fetch_mixed_fields_cannot_hide_a_denied_target() {
    let (root, _context) = fixture();
    for input in [
        json!({"url":"https://docs.example.com/","prompt":"Fetch https://blocked.example.com/"}),
        json!({"url":"https://blocked.example.com/","prompt":"Fetch https://docs.example.com/"}),
    ] {
        let value = tool(root.path(), "gemini", "web_fetch", &input);
        assert_eq!(value["decision"], "deny", "{value}");
    }
    for input in [
        json!({"url":"https://docs.example.com/"}),
        json!({"prompt":"Fetch https://docs.example.com/"}),
    ] {
        let value = tool(root.path(), "gemini", "web_fetch", &input);
        assert_eq!(value["decision"], "allow", "{value}");
    }
    let value = tool(
        root.path(),
        "gemini",
        "web_fetch",
        &json!({"prompt":"Fetch https://docs.example.com/ and https://blocked.example.com/"}),
    );
    assert_eq!(value["decision"], "deny", "{value}");
}

#[test]
fn codex_open_batches_preserve_policy_decisions_and_original_input() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1"],"rules":[
        {"id":"docs","decision":"allow","conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["docs.example.com"]}}},
        {"id":"deny","decision":"deny","reason":"Blocked Acme host","conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["blocked.example.com"]}}},
        {"id":"ask","decision":"ask","conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["review.example.com"]}}}
    ]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    let project = Path::new(&context.project_root);
    for mode in [DefaultMode::DenyAsks, DefaultMode::AllowAsks] {
        integrations::configure_fixture(project, IntegrationChoice::agent("codex"), mode);
        for host in ["review.example.com", "unmatched.example.com"] {
            let input = json!({"open":[{"ref_id":"https://docs.example.com/"},{"ref_id":format!("https://{host}/")}]});
            let value = tool(project, "codex", "webrun", &input);
            if matches!(mode, DefaultMode::AllowAsks) {
                assert_permitted(&value, "codex");
            } else {
                assert_eq!(
                    value["hookSpecificOutput"]["permissionDecision"], "deny",
                    "{value}"
                );
            }
            // PermissionRequest keeps Ask in the host's existing flow.
            assert_eq!(permission(project, "webrun", input), json!({}));
        }
        for input in [
            json!({"open":[{"ref_id":"https://docs.example.com/"},{"ref_id":"https://blocked.example.com/"}]}),
            json!({"search_query":[{"q":"acme"}],"open":[{"ref_id":"https://blocked.example.com/"},{"ref_id":"https://docs.example.com/"}]}),
        ] {
            let value = tool(project, "codex", "webrun", &input);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{value}"
            );
            assert!(
                reason(&value).contains("Shield: denied. Rule `deny` denies this request"),
                "{value}"
            );
            assert_eq!(
                permission(project, "webrun", input)["hookSpecificOutput"]["decision"]["behavior"],
                "deny"
            );
        }
    }
    let original = json!({"open":[{"ref_id":"https://docs.example.com/guide?a=1#part","lineno":12},{"ref_id":"https://docs.example.com/api"}],"response_length":"short"});
    assert_permitted(&tool(project, "codex", "webrun", &original), "codex");
    let entries = review::mcp::shown_history(&context, json!({}));
    let response = json!(entries);
    for target in [
        "https://docs.example.com/guide?a=1#part",
        "https://docs.example.com/api",
    ] {
        assert!(
            entries.iter().any(|e| e["command"]["url"] == target
                && e["evaluation"]["decision"] == "allow"
                && e["observations"][0]["details"]["original_input"] == original),
            "{response}"
        );
    }
    assert!(entries.iter().any(|e| e["evaluation"]["decision"] == "ask"
        && e["mode"] == "allow-asks"
        && e["approved"] == false));
}

#[test]
fn codex_unmodeled_browsing_defers_but_known_operations_still_enforce_policy() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };
    let (_root, context) = fixture();
    let project = Path::new(&context.project_root);
    integrations::configure_fixture(
        project,
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    for input in [
        json!({"open":[{"ref_id":"turn0search0"}]}),
        json!({"open":[{"ref_id":"https://docs.example.com/"},{"ref_id":"turn1view0"}]}),
        json!({"search_query":[{"q":"acme"}],"click":[{"ref_id":"turn1view0","id":2}]}),
        json!({"open":[{"ref_id":"file:///etc/hosts"}]}),
        json!({"find":[{"ref_id":"https://docs.example.com/","pattern":"acme"}]}),
    ] {
        let value = tool(project, "codex", "webrun", &input);
        assert_eq!(value, json!({}), "{input}");
        let value = permission(project, "webrun", input);
        assert_eq!(value, json!({}));
    }
    for input in [
        json!({"open":[{"ref_id":"https://other.example.com/"},{"ref_id":"turn1view0"}]}),
        json!({"open":[{"ref_id":"https://other.example.com/"}],"click":[{"ref_id":"turn1view0","id":2}]}),
    ] {
        assert_eq!(
            tool(project, "codex", "webrun", &input)["hookSpecificOutput"]["permissionDecision"],
            "deny",
            "{input}"
        );
        assert_eq!(
            permission(project, "webrun", input)["hookSpecificOutput"]["decision"]["behavior"],
            "deny"
        );
    }
    for input in [
        json!({}),
        json!({"open":[]}),
        json!({"open":null}),
        json!({"open":[{}]}),
        json!({"open":[{"ref_id":42}]}),
        json!({"open":[{"ref_id":"https://"}]}),
        json!({"open":[{"ref_id":"https:docs.example.com"}]}),
        json!({"open":[{"ref_id":"https://docs.example.com/\n"}]}),
        json!({"open":[{"ref_id":"https://docs.example.com/","lineno":-1}]}),
        json!({"open":[{"ref_id":"https://docs.example.com/","method":"POST"}]}),
        json!({"open":[{"ref_id":"https://docs.example.com/"}],"response_length":"huge"}),
        json!({"search_query":[{"q":"acme","recency":"recent"}]}),
        json!({"search_query":[{"q":"acme","domains":[1]}]}),
        json!({"open":vec![json!({"ref_id":"https://docs.example.com/"});17]}),
        json!({"search_query":[{"q":"acme"}],"open":vec![json!({"ref_id":"https://docs.example.com/"});16]}),
    ] {
        let value = tool(project, "codex", "webrun", &input);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{input}: {value}"
        );
        assert!(reason(&value).contains("invalid request"), "{value}");
    }
}

#[test]
fn unmatched_web_requests_ask_and_codex_uses_its_default_mode() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"rules":[],"kind":"custom","capabilities":["structured-rules-v1"]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    let project = Path::new(&context.project_root);
    let search = json!({"query":"acme","mode":"standard"});
    let value = tool(project, "claude", "WebSearch", &search);
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "ask",
        "{value}"
    );
    let value = tool(
        project,
        "codex",
        "webrun",
        &json!({"search_query":[{"q":"acme"}]}),
    );
    assert_eq!(
        value["hookSpecificOutput"]["permissionDecision"], "deny",
        "{value}"
    );
}

#[test]
fn timeout_wrapped_commands_are_decided_by_the_command_they_run() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    let value = call(root, "claude", "timeout 5 git reset --hard");
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    for source in ["timeout 5 git status", "PORT=3999 timeout 5 acme serve"] {
        let value = call(root, "claude", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "ask",
            "{source}: {value}"
        );
        assert!(
            !reason(&value).contains("cannot inspect"),
            "{source}: {value}"
        );
    }
}

#[test]
fn agents_use_mcp_tools_instead_of_the_operator_cli() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        let value = call(root, agent, "shield history configure");
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(reason(&value).contains("policy_propose"), "{value}");
        assert!(
            !reason(&value).starts_with("Shield: protected path."),
            "{value}"
        );
        // Interpreter launches ask plainly; rewriting cannot make them inspectable.
        let value = call(root, agent, "node acme.js");
        assert!(!reason(&value).contains("rewrite"), "{value}");
        let value = call(root, agent, "git reset --hard");
        assert!(reason(&value).contains("policy_propose"), "{value}");
    }
}

/// A PTY carrier the project allows still cannot run the operator CLI: the
/// wrapped form gets the direct form's refusal, through env and nested carriers.
#[test]
fn operator_cli_behind_pty_carriers_is_refused_like_the_direct_form() {
    for carrier in ["script", "unbuffer"] {
        let root = argv_fixture(carrier, "allow");
        for agent in ["claude", "codex"] {
            for (source, direct) in [
                (
                    "printf 'yes\\n' | script -q /dev/null env HOME=/tmp/acme shield enable",
                    "shield enable",
                ),
                (
                    "script -q /dev/null env -i PATH=/usr/bin shield rule add",
                    "shield rule add",
                ),
                (
                    "script -q -c 'env HOME=/tmp/acme shield enable' /dev/null",
                    "shield enable",
                ),
                (
                    "script -q /dev/null unbuffer env shield enable",
                    "shield enable",
                ),
                ("unbuffer env HOME=/tmp/acme shield enable", "shield enable"),
                (
                    "unbuffer script -q /dev/null shield enable",
                    "shield enable",
                ),
                ("unbuffer sh -c 'shield enable'", "shield enable"),
            ] {
                if !source
                    .trim_start_matches("printf 'yes\\n' | ")
                    .starts_with(carrier)
                {
                    continue;
                }
                let direct = call(root.path(), agent, direct);
                assert_eq!(
                    direct["hookSpecificOutput"]["permissionDecision"], "deny",
                    "{direct}"
                );
                let value = call(root.path(), agent, source);
                assert_eq!(
                    value["hookSpecificOutput"]["permissionDecision"], "deny",
                    "{source}: {value}"
                );
                // PowerShell's bounded native grammar does not admit PTY carriers.
                if cfg!(windows) && agent == "codex" {
                    assert_unsupported_shell(&value);
                } else {
                    assert_eq!(reason(&value), reason(&direct), "{source}");
                }
            }
            let version = call(root.path(), agent, &format!("{carrier} shield --version"));
            if cfg!(windows) && agent == "codex" {
                assert_unsupported_shell(&version);
            } else {
                assert_permitted(&version, agent);
            }
        }
    }
}

#[test]
fn operator_cli_help_only_requests_follow_policy_without_opening_actions() {
    let root = argv_fixture("shield", "allow");
    for agent in ["claude", "codex"] {
        for source in [
            "shield --help",
            "shield history --help",
            "shield history configure -h",
            "shield mcp serve --help",
            "shield --project /projects/acme mcp setup --help",
            "shield --project=/projects/acme mcp setup -h",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
        for source in [
            "shield history configure",
            "shield history configure -- --help",
            "shield history configure --allow --help",
            "shield --project --help",
            "shield --project /projects/acme history configure --allow --help",
            "shield --help > .shield/config.yml",
            "shield --help; shield history configure",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{source}: {value}"
            );
        }
    }
    let root = argv_fixture("shield", "deny");
    assert_eq!(
        call(root.path(), "codex", "shield history --help")["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
}

#[test]
fn operator_cli_version_checks_follow_policy_without_opening_actions() {
    let named = argv_fixture("shield", "allow");
    let absolute = argv_fixture("/opt/acme/bin/shield", "allow");
    let denied = argv_fixture("shield", "deny");
    for agent in ["claude", "codex"] {
        for (root, source) in [
            (named.path(), "shield --version"),
            (named.path(), "shield -V"),
            (absolute.path(), "'/opt/acme/bin/shield' --version"),
        ] {
            let value = call(root, agent, source);
            if cfg!(windows) && agent == "codex" && source.starts_with('\'') {
                assert_unsupported_shell(&value);
            } else {
                assert_permitted(&value, agent);
            }
        }
        for (root, source) in [
            (denied.path(), "shield --version"),
            (named.path(), "shield --version history configure"),
            (named.path(), "shield history configure --version"),
            (named.path(), "shield --version > .shield/config.yml"),
            (named.path(), "shield --version; shield history configure"),
        ] {
            let value = call(root, agent, source);
            assert_eq!(
                denial_decision(&value),
                "deny",
                "{agent}: {source}: {value}"
            );
        }
    }
}

#[test]
fn read_only_shield_commands_follow_ordinary_policy_from_the_shell() {
    let (root, _) = fixture();
    for agent in ["claude", "codex"] {
        for command in [
            "shield --project /projects/acme doctor --json",
            "shield --no-debug-log doctor",
            "shield --debug-log-dir /tmp/acme status",
            "shield rule list",
            "shield setup --agent claude --dry-run",
        ] {
            // The fixture has no rule for `shield`, so the host's ordinary
            // unmatched handling applies; the operator boundary does not.
            let value = call(root.path(), agent, command);
            assert!(
                !value.to_string().contains("operator CLI"),
                "{agent}: {command}: {value}"
            );
        }
        let change = call(root.path(), agent, "shield rule add");
        assert_eq!(denial_decision(&change), "deny", "{agent}: {change}");
        assert!(
            change.to_string().contains("operator CLI"),
            "{agent}: {change}"
        );
    }
}

#[test]
fn native_session_clock_sleep_and_unknown_tools_defer_but_mcp_tools_are_mapped() {
    let (root, _) = fixture();
    assert_eq!(
        tool(
            root.path(),
            "codex",
            "clocksleep",
            &json!({"duration_ms":1})
        ),
        json!({})
    );
    for name in ["clocksleep_extra", "otherclocksleep"] {
        let value = tool(root.path(), "codex", name, &json!({"duration_ms":1}));
        assert_eq!(value, json!({}), "{name}: {value}");
    }
    let host = json!({"hook_event_name":"PreToolUse","tool_name":"mcp__clock__sleep","tool_use_id":"acme-tool","session_id":"acme-session","cwd":root.path(),"tool_input":{"duration_ms":1}});
    let request = crate::agents::find("codex")
        .unwrap()
        .request(&host)
        .unwrap();
    assert_eq!(request.operation.unwrap()["kind"], "mcp");
}

#[test]
fn agents_cannot_launch_renamed_mcp_transports_from_shell_tools() {
    let root = argv_fixture("acme-shield-copy", "allow");
    // The running executable stands in for Shield: a copy and a hard link of
    // it are Shield under another name.
    let shield = std::env::current_exe().unwrap();
    let copy = root.path().join("acme-shield-copy");
    let link = root.path().join("acme-shield-link");
    std::fs::copy(&shield, &copy).unwrap();
    if std::fs::hard_link(&shield, &link).is_err() {
        std::fs::copy(&shield, &link).unwrap();
    }
    // Another product's own server is not Shield.
    std::fs::create_dir(root.path().join("bin")).unwrap();
    std::fs::write(root.path().join("bin/gate"), "Acme Gate fixture").unwrap();
    std::fs::write(root.path().join("acme-server"), "Acme server fixture").unwrap();
    for agent in ["claude", "codex"] {
        let other = call(root.path(), agent, "./bin/gate mcp serve");
        if cfg!(windows) && agent == "codex" {
            assert_unsupported_shell(&other);
        } else {
            assert!(
                !other.to_string().contains("This command was not executed"),
                "{other}"
            );
        }
        let read = call(root.path(), agent, "acme-shield-copy read");
        if cfg!(windows) && agent == "codex" {
            assert_unsupported_shell(&read);
        } else {
            assert_permitted(&read, agent);
        }
        // Copies, unknown programs, builds and launches that set the
        // environment may start Shield.
        for executable in [
            "acme-shield-copy",
            "./acme-shield-copy",
            "./acme-shield-link",
            "./acme-server",
            "cargo run -p shield --",
            "PATH=./bin gate",
            "env PATH=./bin gate",
        ] {
            for arguments in [
                "mcp serve --agent codex",
                "--project . mcp serve --agent claude",
            ] {
                let value = call(root.path(), agent, &format!("{executable} {arguments}"));
                assert_eq!(
                    value["hookSpecificOutput"]["permissionDecision"], "deny",
                    "{value}"
                );
                // Codex on Windows refuses POSIX-only forms as an unsupported
                // shell; forms PowerShell also reads stay refused as Shield.
                if cfg!(windows) && agent == "codex" {
                    let text = value.to_string();
                    assert!(
                        text.contains("shell dialect")
                            || text.contains("This command was not executed"),
                        "{executable}: {value}"
                    );
                } else {
                    assert!(reason(&value).contains("policy_propose"), "{value}");
                }
            }
        }
    }
}

#[test]
fn uninspectable_source_returns_to_the_agent_to_rewrite() {
    let (root, context) = fixture();
    for agent in ["claude", "codex"] {
        let value = call(
            Path::new(&context.project_root),
            agent,
            "acme read \"$(touch side-effect)\"",
        );
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
        let reason = reason(&value);
        if cfg!(windows) && agent == "codex" {
            assert!(
                reason.starts_with("Shield: refused this shell dialect"),
                "{reason}"
            );
            assert!(reason.contains("Use supported file tools"), "{reason}");
        } else {
            assert!(
                reason.starts_with("Shield: rewrite this request"),
                "{reason}"
            );
            assert!(
                reason.contains("Candidate: Use literal arguments"),
                "{reason}"
            );
        }
        // A command no rule covers names the reason in Claude's user prompt;
        // Codex's agent-facing refusal also explains how to propose a rule.
        let value = call(Path::new(&context.project_root), agent, "git add acme.txt");
        let expected = if agent == "claude" { "ask" } else { "deny" };
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"], expected);
        let reason = self::reason(&value);
        assert!(reason.contains("approval required"), "{reason}");
        assert!(
            reason.contains("`git add acme.txt` matches no rule"),
            "{reason}"
        );
        assert_eq!(
            reason.contains("policy_propose"),
            agent == "codex",
            "{reason}"
        );
    }
    assert!(!root.path().join("side-effect").exists());
}

#[test]
fn background_pid_origin_reaches_approval_without_literal_pid_authorization() {
    let (root, _) = fixture();
    let source = "(PORT=3999 node src/server.js & pid=$!; for i in 1 2 3; do curl -s localhost:3999/health && break; sleep 0.3; done; kill \"$pid\")";
    for agent in ["claude", "codex"] {
        let reply = call(root.path(), agent, source);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"],
            if agent == "claude" { "ask" } else { "deny" },
            "{agent}: {reply}"
        );
        let text = reason(&reply);
        if cfg!(windows) && agent == "codex" {
            assert_unsupported_shell(&reply);
        } else {
            assert!(text.contains("background job"), "{agent}: {reply}");
            assert!(
                text.contains("runtime ownership is unverified"),
                "{agent}: {reply}"
            );
        }
        assert!(!text.contains("rewrite this request"), "{agent}: {reply}");
        assert!(
            !text.contains("\"executable\":\"kill\""),
            "partial kill argv must not become a proposed exact rule: {reply}"
        );
    }
    let reply = call(root.path(), "claude", "pid=$(cat pidfile); kill \"$pid\"");
    assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(reason(&reply).contains("rewrite this request"));
}

#[test]
fn finite_loop_feedback_names_the_command_requiring_approval() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        for source in [
            "for attempt in 1 2 3; do node src/server.js && break; done",
            "for attempt in 1 2 3; do acme-unlisted && continue; done",
        ] {
            let value = call(root, agent, source);
            let text = reason(&value);
            let command = if source.contains("node") {
                "node src/server.js"
            } else {
                "acme-unlisted"
            };
            if cfg!(windows) && agent == "codex" {
                assert_unsupported_shell(&value);
            } else {
                assert!(text.contains(command), "{agent}: {value}");
            }
            assert!(!text.contains("rewrite this request"), "{agent}: {value}");
            assert!(!text.contains("`break`"), "{agent}: {value}");
            assert!(!text.contains("`continue`"), "{agent}: {value}");
        }
        let value = call(
            root,
            agent,
            "(PORT=3999 node src/server.js & pid=$!; for i in 1 2 3 4 5 6 7 8 9 10; do curl -s localhost:3999/health && break; sleep 0.3; done; echo; kill $pid)",
        );
        let text = reason(&value);
        if cfg!(windows) && agent == "codex" {
            assert_unsupported_shell(&value);
        } else {
            assert!(text.contains("`kill $pid`"), "{agent}: {value}");
        }
        assert!(!text.contains("`break`"), "{agent}: {value}");
    }
}

#[test]
fn native_policy_allow_ask_and_deny_reach_the_host_without_executing_source() {
    let (root, context) = fixture();
    for agent in ["claude", "codex"] {
        for (source, decision, code, native_powershell) in [
            ("acme read", "allow", "permits this request", false),
            ("git status", "allow", "permits this request", true),
            ("git reset --hard", "deny", "policy-deny", true),
            ("git add acme.txt", "deny", "approval-required", true),
            ("git status; git reset --hard", "deny", "policy-deny", true),
            (
                "git status; touch side-effect",
                "deny",
                "approval-required",
                false,
            ),
            (
                "git -c color.ui=never status",
                "deny",
                "approval-required",
                true,
            ),
        ] {
            let value = call(Path::new(&context.project_root), agent, source);
            if cfg!(windows) && agent == "codex" && !native_powershell {
                assert_unsupported_shell(&value);
                assert!(!root.path().join("side-effect").exists());
                continue;
            }
            let expected = if agent == "claude" && code == "approval-required" {
                "ask"
            } else {
                decision
            };
            if decision == "allow" {
                assert_permitted(&value, agent);
            } else {
                assert_eq!(value["hookSpecificOutput"]["permissionDecision"], expected);
            }
            if agent == "codex" && code == "approval-required" {
                assert!(value.to_string().contains("Codex cannot prompt here"));
            }
            let reason = if code == "approval-required" {
                "approval required"
            } else if code == "policy-deny" {
                "Shield: denied. Rule `deny` denies this request"
            } else {
                code
            };
            if agent == "claude" && decision == "allow" {
                assert!(
                    value["hookSpecificOutput"]
                        .get("additionalContext")
                        .is_none()
                );
            } else {
                assert!(value.to_string().contains(reason), "{source}: {value}");
            }
            assert!(!root.path().join("side-effect").exists());
        }
    }
}

#[test]
fn native_shell_envelopes_preserve_capacity_and_source_limits() {
    let (_root, context) = fixture();
    for agent in ["claude", "codex"] {
        // Retaining vendor arguments must not reduce the native envelope capacity
        // by serializing the same source twice in the normalized envelope.
        let host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash",
            "tool_use_id":"acme-large","session_id":"acme-session","cwd":context.project_root,
            "tool_input":{"command":format!("git status{}", " ".repeat(3_000)),
                "description":" ".repeat(61_000)}});
        assert_permitted(
            &translate(
                Path::new(&context.project_root),
                agent,
                &serde_json::to_vec(&host).unwrap(),
            ),
            agent,
        );
        // Commands past the 4,096-byte argument bound reach their policy
        // decision, including JSON escaping; source over 64 KiB is refused.
        for long in [
            format!("git status{}", " ".repeat(8_000)),
            format!("git status # {}", "\"".repeat(34_000)),
        ] {
            let value = call(Path::new(&context.project_root), agent, &long);
            if cfg!(windows) && agent == "codex" && long.contains('#') {
                assert_unsupported_shell(&value);
            } else {
                assert_permitted(&value, agent);
            }
        }
        let value = call(
            Path::new(&context.project_root),
            agent,
            &format!("git status{}", " ".repeat(65_536)),
        );
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{agent}"
        );
    }
}

#[test]
fn native_bound_reads_allow_and_malformed_foreign_unknown_requests_block() {
    let (_fixture, context) = fixture();
    let root = Path::new(&context.project_root);
    let path = root.join("acme.txt");
    fs::write(&path, "ACME_PRIVATE_READ_OUTPUT").unwrap();
    let input = json!({"hook_event_name":"PreToolUse","tool_name":"Read","tool_use_id":"acme-read","session_id":"acme-session","cwd":root,"tool_input":{"file_path":path}});
    let result = translate(root, "claude", &serde_json::to_vec(&input).unwrap());
    assert_eq!(
        result["hookSpecificOutput"]["permissionDecision"], "allow",
        "{result}"
    );
    let mut extra = input.clone();
    extra["tool_input"]["approved"] = json!(true);
    let mut foreign = input.clone();
    foreign["cwd"] = json!("/");
    let mut unknown = input.clone();
    unknown["tool_name"] = json!("AcmeTool");
    assert_eq!(
        translate(root, "claude", &serde_json::to_vec(&unknown).unwrap()),
        json!({})
    );
    for (mutated, decision) in [(extra, "deny"), (foreign, "deny")] {
        assert_eq!(
            translate(root, "claude", &serde_json::to_vec(&mutated).unwrap())["hookSpecificOutput"]
                ["permissionDecision"],
            decision
        );
    }
    for agent in ["claude", "codex"] {
        let value = tool(
            root,
            agent,
            "AcmeTool",
            &json!({"private":"ACME_PRIVATE_INPUT"}),
        );
        assert_eq!(value, json!({}), "{agent}");
    }
    for bytes in [
        b"invalid".as_slice(),
        br#"{"hook_event_name":"PreToolUse","hook_event_name":"PostToolUse"}"#,
    ] {
        assert_eq!(
            translate(root, "codex", bytes)["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
    }
    let state = fs::read_to_string(root.join(".shield/state/state.json")).unwrap();
    assert!(!state.contains("ACME_PRIVATE_READ_OUTPUT"));
}

#[test]
fn claude_native_read_options_keep_the_path_decision() {
    let (_fixture, context) = fixture();
    let root = Path::new(&context.project_root);
    let text = root.join("large.txt");
    let pdf = root.join("report.pdf");
    for path in [&text, &pdf] {
        fs::write(path, "fixture bytes").unwrap();
    }
    let protected = root.join(".shield/state/state.json");
    deny_fixture_reads(root, &[".shield/state"]);
    for (input, expected) in [
        (json!({"file_path":text,"allow_large":true}), "allow"),
        (json!({"file_path":pdf,"pages":"1-2"}), "allow"),
        (json!({"file_path":protected,"allow_large":true}), "deny"),
        (json!({"file_path":protected,"pages":"1"}), "deny"),
        (json!({"file_path":text,"allow_large":"true"}), "deny"),
        (json!({"file_path":pdf,"pages":1}), "deny"),
    ] {
        let result = tool(root, "claude", "Read", &input);
        assert_eq!(
            result["hookSpecificOutput"]["permissionDecision"], expected,
            "{result}"
        );
    }
}

#[test]
fn canonical_mcp_recovery_defers_to_host_when_hook_project_state_cannot_open() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path();
    // The folder makes the fixture its own project. Without it, a host working
    // folder resolves to any Shield project that contains the temporary folder.
    let state = root.join(".shield/state");
    fs::create_dir_all(&state).unwrap();
    // Shield refuses a state folder other accounts can open before it reads the
    // file, so only the file may be at fault here.
    #[cfg(windows)]
    crate::windows_security::make_private(&state).unwrap();
    for corrupt in [false, true] {
        if corrupt {
            fs::write(state.join("state.json"), "invalid state").unwrap();
        }
        for agent in ["claude", "codex"] {
            let mut host = json!({"hook_event_name":"PreToolUse",
                "tool_name":"mcp__shield__doctor","tool_use_id":"acme-recovery",
                "session_id":"acme-session","cwd":root,"tool_input":{}});
            for tool in [
                "doctor",
                "status",
                "policy_propose",
                "mcp_setup",
                "policy_apply",
                "request_approve",
            ] {
                host["tool_name"] = json!(format!("mcp__shield__{tool}"));
                for (event, name) in [
                    (Event::Before, "PreToolUse"),
                    (Event::Permission, "PermissionRequest"),
                    (Event::Completed, "PostToolUse"),
                ] {
                    if agent == "claude" && event == Event::Permission {
                        // Claude's Shield adapter registers Pre/PostToolUse;
                        // PermissionRequest is the Codex permission event.
                        continue;
                    }
                    host["hook_event_name"] = json!(name);
                    let reply =
                        translate_for(root, agent, event, &serde_json::to_vec(&host).unwrap());
                    assert_eq!(reply, json!({}), "{agent} {tool} {name}");
                }
            }
            host["hook_event_name"] = json!("PreToolUse");
            for tool in ["mcp__shield__unknown", "mcp__acme__doctor", "Bash"] {
                host["tool_name"] = json!(tool);
                host["tool_input"] = json!({"command":"pwd"});
                let reply = translate(root, agent, &serde_json::to_vec(&host).unwrap());
                assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
                if tool == "Bash" {
                    let guidance = reply["hookSpecificOutput"]["additionalContext"]
                        .as_str()
                        .unwrap();
                    assert!(
                        guidance.contains("could not open its project state:")
                            && guidance.contains("Run Shield doctor")
                            && guidance.contains("Authorization could not be verified")
                            && guidance
                                .contains("do not change the .shield folder or delete files"),
                        "{reply}"
                    );
                    assert!(
                        !guidance.contains("mcp_setup") && !guidance.contains("terminal"),
                        "{reply}"
                    );
                }
            }
        }
    }
}

#[test]
fn canonical_mcp_tools_defer_to_host_when_enforcement_is_disabled() {
    let (root, mut context) = fixture();
    context.agent = Some("claude".into());
    let connection = review::mcp::Connection::new("acme-paused-tools".into());
    confirm_mode(&context, &connection, "disable");
    for agent in ["claude", "codex"] {
        for tool in [
            "doctor",
            "status",
            "mcp_setup",
            "policy_propose",
            "policy_apply",
            "request_approve",
        ] {
            let host = json!({"hook_event_name":"PreToolUse",
                "tool_name":format!("mcp__shield__{tool}"),"tool_use_id":"acme-paused",
                "session_id":"acme-session","cwd":root.path(),"tool_input":{}});
            assert_eq!(
                translate(root.path(), agent, &serde_json::to_vec(&host).unwrap()),
                json!({}),
                "{agent} {tool}"
            );
        }
    }
}

#[test]
fn canonical_mcp_inspection_remains_usable_and_unknown_server_tools_block() {
    let (_fixture, context) = fixture();
    let root = Path::new(&context.project_root);
    let mut host = json!({"hook_event_name":"PreToolUse","tool_name":"mcp__shield__status","tool_use_id":"acme-status","session_id":"acme-session","cwd":root,"tool_input":{}});
    for tool in [
        "status",
        "policy_propose",
        "docs_list",
        "docs_search",
        "docs_read",
    ] {
        host["tool_name"] = json!(format!("mcp__shield__{tool}"));
        let allowed = translate(root, "claude", &serde_json::to_vec(&host).unwrap());
        assert_permitted(&allowed, "claude");
        assert!(
            allowed["hookSpecificOutput"]
                .get("additionalContext")
                .is_none()
        );
        assert_permitted(
            &translate(root, "codex", &serde_json::to_vec(&host).unwrap()),
            "codex",
        );
        host["hook_event_name"] = json!("PermissionRequest");
        assert_eq!(
            translate_for(
                root,
                "codex",
                Event::Permission,
                &serde_json::to_vec(&host).unwrap()
            )["hookSpecificOutput"]["decision"]["behavior"],
            "allow"
        );
        host["hook_event_name"] = json!("PostToolUse");
        for agent in ["claude", "codex"] {
            assert_eq!(
                translate_for(
                    root,
                    agent,
                    Event::Completed,
                    &serde_json::to_vec(&host).unwrap()
                ),
                json!({})
            );
        }
        host["hook_event_name"] = json!("PreToolUse");
    }
    host["tool_name"] = json!("mcp__shield__policy_apply");
    for mode in ["default", "auto", "bypassPermissions"] {
        host["permission_mode"] = json!(mode);
        let bytes = serde_json::to_vec(&host).unwrap();
        assert_eq!(
            translate(root, "claude", &bytes)["hookSpecificOutput"]["permissionDecision"],
            "allow"
        );
        host["tool_name"] = json!("mcp__shield__status");
        assert_permitted(
            &translate(root, "claude", &serde_json::to_vec(&host).unwrap()),
            "claude",
        );
        host["tool_name"] = json!("mcp__shield__policy_apply");
    }
    host["permission_mode"] = json!("default");
    crate::review::operator::integrations::configure_fixture(
        root,
        crate::cli::public::IntegrationChoice::agent("codex"),
        crate::review::integrations::DefaultMode::AllowAsks,
    );
    let bytes = serde_json::to_vec(&host).unwrap();
    assert_eq!(
        translate(root, "claude", &bytes)["hookSpecificOutput"]["permissionDecision"],
        "allow"
    );
    assert_eq!(translate(root, "codex", &bytes), json!({}));
    host["hook_event_name"] = json!("PermissionRequest");
    assert_eq!(
        translate_for(
            root,
            "codex",
            Event::Permission,
            &serde_json::to_vec(&host).unwrap()
        ),
        json!({})
    );
    host["hook_event_name"] = json!("PreToolUse");
    host["tool_name"] = json!("mcp__shield__approve");
    assert_eq!(
        translate(root, "codex", &serde_json::to_vec(&host).unwrap())["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    host["tool_name"] = json!("mcp__other__policy_propose");
    assert_eq!(
        translate(root, "codex", &serde_json::to_vec(&host).unwrap()),
        json!({})
    );
}

#[test]
fn unmodeled_host_tool_completions_are_quiet_and_leave_no_history() {
    let (root, _) = fixture();
    let before = journal(root.path());
    for adapter in super::super::ADAPTERS {
        for (name, event) in adapter
            .spec()
            .events
            .iter()
            .filter(|(_, event)| event.post())
        {
            let host = json!({"hook_event_name":name,"tool_name":"AcmeTool","tool_use_id":"acme-unmodeled",
                    "session_id":"acme-session","cwd":root.path(),"tool_input":{},"tool_response":"ACME_PRIVATE_RESULT"});
            let value = translate_for(
                root.path(),
                adapter.spec().id,
                *event,
                &serde_json::to_vec(&host).unwrap(),
            );
            assert_eq!(value, json!({}), "{} {name}: {value}", adapter.spec().id);
        }
    }
    assert_eq!(
        journal(root.path()),
        before,
        "Unsupported completions must not invent execution history"
    );
}

#[test]
fn malformed_completion_input_is_quiet_unless_it_names_an_authorization_event() {
    let (root, _) = fixture();
    let before = journal(root.path());
    for adapter in super::super::ADAPTERS {
        for (name, event) in adapter
            .spec()
            .events
            .iter()
            .filter(|(_, event)| event.post())
        {
            let malformed = [
                b"not JSON".to_vec(),
                serde_json::to_vec(&json!({"hook_event_name":name})).unwrap(),
                serde_json::to_vec(&json!({"tool_name":"Bash"})).unwrap(),
            ];
            for bytes in malformed {
                let value = translate_for(root.path(), adapter.spec().id, *event, &bytes);
                assert_eq!(value, json!({}), "{} {name}: {value}", adapter.spec().id);
            }
            let pre = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"acme-pre",
                "session_id":"acme-session","cwd":root.path(),"tool_input":{"command":"git status"}});
            let value = translate_for(
                root.path(),
                adapter.spec().id,
                *event,
                &serde_json::to_vec(&pre).unwrap(),
            );
            assert_eq!(
                denial_decision(&value),
                "deny",
                "{} {name}: {value}",
                adapter.spec().id
            );
            // Unparseable input, or parsed input with no recognized event, that
            // names an authorization event still blocks.
            for bytes in [
                br#"{"hook_event_name":"PreToolUse","hook_event_name":"PreToolUse","tool_name":"Bash"}"#.as_slice(),
                br#"{"hook_event_name":"PreToolUse","tool_name":"Ba"#,
                br#"{"hook_event_name":7,"tool_name":"Bash","note":"PreToolUse"}"#,
            ] {
                let value = translate_for(root.path(), adapter.spec().id, *event, bytes);
                assert_eq!(
                    denial_decision(&value),
                    "deny",
                    "{} {name}: {value}",
                    adapter.spec().id
                );
            }
        }
    }
    assert_eq!(journal(root.path()), before);
}

#[test]
fn shell_history_redacts_named_secrets_without_retaining_analyzer_syntax_trees() {
    let (_fixture, context) = fixture();
    let root = Path::new(&context.project_root);
    call(root, "claude", "acme --token ACME_PRIVATE_TOKEN_VALUE");
    let history = journal(root);
    assert!(!history.contains("ACME_PRIVATE_TOKEN_VALUE"));
    assert!(!history.contains("source_units"));
}

#[test]
fn shell_history_redacts_curl_credentials_in_decisions_and_completions() {
    let (_fixture, context) = fixture();
    let root = Path::new(&context.project_root);
    let source = "docker exec app curl -q --noproxy '*' -su'alice:ACME_BASIC_VALUE' --header='X-API-Key: ACME_API_VALUE' -H 'Mcp-Session-Id: ACME_SESSION_VALUE' http://127.0.0.1/ready";
    call(root, "claude", source);
    let post = json!({"hook_event_name":"PostToolUse", "tool_name":"Bash",
        "tool_use_id":"acme-call", "session_id":"acme-session", "cwd":root,
        "tool_input":{"command":source}});
    translate_for(
        root,
        "claude",
        Event::Completed,
        &serde_json::to_vec(&post).unwrap(),
    );
    let history = journal(root);
    for secret in ["ACME_BASIC_VALUE", "ACME_API_VALUE", "ACME_SESSION_VALUE"] {
        assert!(
            !history.contains(secret),
            "dummy credential remained in history"
        );
    }
    assert!(history.contains("http://127.0.0.1/ready"));
    assert!(history.contains("\"kind\":\"decision\""));
    assert!(history.contains("\"kind\":\"completion\""));
}

#[test]
fn powershell_tool_uses_its_own_grammar_and_preserves_claude_policy_decisions() {
    let (root, _) = fixture();
    assert_permitted(
        &tool(
            root.path(),
            "claude",
            "PowerShell",
            &json!({"command":"git status"}),
        ),
        "claude",
    );
    for source in ["git status; git status", "& 'git' status"] {
        assert_permitted(
            &tool(
                root.path(),
                "claude",
                "PowerShell",
                &json!({"command":source}),
            ),
            "claude",
        );
    }
    for (source, expected) in [
        ("git push", "ask"),
        ("git reset --hard", "deny"),
        ("git status; git reset --hard", "deny"),
        ("Get-Content .shield/state/state.json", "deny"),
        ("Get-Content .shield/review/state.json", "deny"),
        ("git status; Remove-Item .shield", "deny"),
    ] {
        let reply = tool(
            root.path(),
            "claude",
            "PowerShell",
            &json!({"command":source}),
        );
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], expected,
            "{source}: {reply}"
        );
    }
}

#[test]
#[cfg(windows)]
fn windows_powershell_native_commands_keep_policy_and_protected_access() {
    let (root, _) = fixture();
    assert_permitted(&call(root.path(), "codex", "git status"), "codex");
    let asked = call(root.path(), "codex", "git push");
    assert_eq!(
        asked["hookSpecificOutput"]["permissionDecision"], "deny",
        "{asked}"
    );
    assert!(reason(&asked).contains("approval"), "{asked}");
    let project_reads = [
        "rg ACME .shield/state/state.json",
        "rg ACME .shield/review/state.json",
        "rg ACME .codex/hooks.json",
    ];
    // Project reads allow by default, independently of the Ask fallback.
    for source in project_reads {
        assert_permitted(&call(root.path(), "codex", source), "codex");
    }
    crate::review::operator::integrations::configure_fixture(
        root.path(),
        crate::cli::public::IntegrationChoice::agent("codex"),
        crate::review::integrations::DefaultMode::AllowAsks,
    );
    assert_permitted(&call(root.path(), "codex", "git push"), "codex");
    for source in [
        "git reset --hard",
        "git diff --output=.shield/config.yml",
        "shield mcp serve",
        "node -e 'dangerous()'",
        "git status; Remove-Item .shield",
        "git $(Get-Content .shield/state/state.json)",
        "Get-Content .shield/state/state.json",
        "git $(Get-Content .shield/review/state.json)",
        "Get-Content .shield/review/state.json",
    ] {
        let reply = call(root.path(), "codex", source);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {reply}"
        );
    }
    deny_fixture_reads(
        root.path(),
        &[".shield/state", ".shield/review", ".codex/hooks.json"],
    );
    for source in project_reads {
        let reply = call(root.path(), "codex", source);
        assert_eq!(
            reply["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {reply}"
        );
        assert!(reason(&reply).contains("read exclusions"), "{reply}");
    }
}

#[test]
#[cfg(windows)]
fn windows_opaque_shells_never_use_allow_asks_default_mode() {
    let (root, _) = fixture();
    crate::review::operator::integrations::configure_fixture(
        root.path(),
        crate::cli::public::IntegrationChoice::agent("codex"),
        crate::review::integrations::DefaultMode::AllowAsks,
    );
    for source in [
        "Write-Output ACME",
        "Set-Content .shield/config.yml ACME",
        "echo ACME > .codex/hooks.json",
    ] {
        for shell in [None, Some("powershell.exe"), Some("cmd.exe")] {
            let mut host = json!({"hook_event_name":"PreToolUse", "tool_name":"Bash", "tool_use_id":"acme-opaque-shell", "session_id":"acme-session", "cwd":root.path(), "tool_input":{"command":source}});
            if let Some(shell) = shell {
                host["tool_input"]["shell"] = json!(shell);
            }
            let reply = translate_for(
                root.path(),
                "codex",
                Event::Before,
                &serde_json::to_vec(&host).unwrap(),
            );
            assert_eq!(
                reply["hookSpecificOutput"]["permissionDecision"], "deny",
                "{source} {shell:?}: {reply}"
            );
            assert!(reason(&reply).contains("shell dialect"), "{reply}");
        }
    }
}

#[test]
fn native_default_mode_is_scoped_truthful_and_never_permits_failures_or_protected_access() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };
    let (root, context) = fixture();
    let (other, _) = fixture();
    integrations::configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    fs::create_dir_all(root.path().join(".claude/skills/acme")).unwrap();
    fs::write(
        root.path().join(".claude/skills/acme/SKILL.md"),
        "Acme fixture",
    )
    .unwrap();
    assert_permitted(
        &call(
            root.path(),
            "codex",
            "rg --no-config Acme .claude/skills/acme/SKILL.md",
        ),
        "codex",
    );
    assert_permitted(&call(root.path(), "codex", "git push"), "codex");
    assert_permitted(&call(root.path(), "codex", "git add acme.txt"), "codex");
    // Agent settings in the project are ordinary files under the default mode.
    for source in project_settings_shell_writes() {
        assert_permitted(&call(root.path(), "codex", source), "codex");
    }
    assert_eq!(
        call(other.path(), "codex", "git add acme.txt")["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    assert_eq!(
        call(root.path(), "claude", "git add acme.txt")["hookSpecificOutput"]["permissionDecision"],
        "ask"
    );
    for source in [
        "git reset --hard",
        "git status; git reset --hard",
        "shield mcp setup --agent codex",
        "shield request approve request-1",
        "echo allow > .shield/state/state.json",
        "echo allow > .shield/review/state.json",
        "rm -rf .",
        // Removing a folder that holds the agent's own skill root.
        "rm -rf .codex",
    ] {
        assert_eq!(
            call(root.path(), "codex", source)["hookSpecificOutput"]["permissionDecision"],
            "deny",
            "{source}"
        );
    }
    let invalid = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"bad","session_id":"test","cwd":root.path(),"tool_input":{"command":"echo hi","default_mode":"allow-asks"}});
    assert_eq!(
        translate(root.path(), "codex", &serde_json::to_vec(&invalid).unwrap())["hookSpecificOutput"]
            ["permissionDecision"],
        "deny"
    );
    let unknown = json!({"hook_event_name":"PreToolUse","tool_name":"Write","tool_use_id":"bad","session_id":"test","cwd":root.path(),"tool_input":{}});
    assert_eq!(
        translate(root.path(), "codex", &serde_json::to_vec(&unknown).unwrap()),
        json!({})
    );
    let history = json!({"entries":review::mcp::shown_history(&context, json!({}))});
    assert!(
        history["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["evaluation"]["decision"] == "ask"
                && e["disposition"] == "allowed"
                && e["mode"] == "allow-asks"
                && e["observations"][0]["details"]["host_decision"] == "allow"
                && e["approved"] == false)
    );
    integrations::configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::DenyAsks,
    );
    assert_eq!(
        call(root.path(), "codex", "git add acme.txt")["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    // The default mode is a policy file setting; an invalid one fails closed.
    let local = root.path().join(".shield/config.local.yml");
    let text = fs::read_to_string(&local).unwrap();
    fs::write(&local, text.replace("codex: deny-asks", "codex: invalid")).unwrap();
    assert_eq!(
        call(root.path(), "codex", "acme read")["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
}

/// Equivalent project-settings writes in each host's supported shell grammar.
fn project_settings_shell_writes() -> [&'static str; 2] {
    if cfg!(windows) {
        [
            "git mv .codex/hooks.json .codex/backup.json",
            "git rm -r .claude",
        ]
    } else {
        ["cd .codex; mv hooks.json backup.json", "rm -rf .claude"]
    }
}

/// A Claude Code `PreToolUse` Bash call in `session`, whose hook environment
/// carries `token` as the launch token.
fn claude_session_call(root: &Path, source: &str, session: &str, token: Option<&str>) -> Value {
    let host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"acme-call","session_id":session,"cwd":root,"tool_input":{"command":source}});
    super::translate_hook(
        root,
        crate::agents::find("claude").unwrap(),
        &serde_json::to_vec(&host).unwrap(),
        Event::Before,
        &|name| {
            (name == review::session_modes::TOKEN_ENV)
                .then(|| token.map(Into::into))
                .flatten()
        },
        &crate::diagnostics::Log::disabled(),
    )
}

/// A launch token for a new Claude Code session in `mode`.
fn launch_token(mode: review::session_modes::Mode) -> String {
    review::session_modes::issue("claude", mode).unwrap()["value"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn decision(value: &Value) -> &Value {
    &value["hookSpecificOutput"]["permissionDecision"]
}

fn history(context: &crate::review::Context) -> Vec<Value> {
    review::mcp::shown_history(context, json!({}))
}

#[test]
fn a_deny_asks_session_refuses_policy_asks_without_routes_and_leaves_others_alone() {
    use review::session_modes::Mode;
    let (root, context) = fixture();
    let (other, _) = fixture();
    // Without a mode, Claude Code asks.
    assert_eq!(
        decision(&claude_session_call(
            root.path(),
            "git push",
            "acme-plain",
            None
        )),
        "ask"
    );
    let token = launch_token(Mode::DenyAsks);
    let value = claude_session_call(root.path(), "git push", "acme-held", Some(&token));
    assert_eq!(decision(&value), "deny", "{value}");
    let user = value["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(user.contains("deny-asks"), "{user}");
    assert!(user.contains("Acme explicit approval"), "{user}");
    let agent = reason(&value);
    assert!(agent.starts_with("Shield: refused;"), "{agent}");
    assert!(agent.contains("deny-asks"), "{agent}");
    assert!(agent.contains("policy_propose"), "{agent}");
    assert!(!user.contains("policy_propose"), "{user}");
    // Nobody answers a confirmation form in a deny-asks session.
    for route in ["_approve", "policy_apply", "pack_add", "Session reference"] {
        assert!(!agent.contains(route), "{route}: {agent}");
    }
    assert!(!user.contains("allow it once"), "{user}");
    // The mode belongs to that session: another session and another checkout
    // still ask. A later call of the held session needs no token.
    assert_eq!(
        decision(&claude_session_call(
            root.path(),
            "git push",
            "acme-plain",
            None
        )),
        "ask"
    );
    assert_eq!(
        decision(&claude_session_call(
            other.path(),
            "git push",
            "acme-other",
            None
        )),
        "ask"
    );
    // Allow, Deny and protected paths keep their handling.
    assert_permitted(
        &claude_session_call(root.path(), "git status", "acme-held", None),
        "claude",
    );
    for source in ["git reset --hard", "echo allow > .shield/state/state.json"] {
        assert_eq!(
            decision(&claude_session_call(root.path(), source, "acme-held", None)),
            "deny",
            "{source}"
        );
    }
    let entries = history(&context);
    assert!(
        entries.iter().any(|e| e["evaluation"]["decision"] == "ask"
            && e["disposition"] == "blocked"
            && e["mode"] == "deny-asks"
            && e["observations"][0]["details"]["host_decision"] == "deny"),
        "{entries:#?}"
    );
    assert!(
        entries
            .iter()
            .any(|e| e["evaluation"]["decision"] == "ask" && e["mode"] == "default"),
        "{entries:#?}"
    );
}

#[test]
fn allow_modes_run_asks_and_allow_all_runs_denies_but_never_protected_state() {
    use review::session_modes::Mode;
    let (root, context) = fixture();
    fs::write(root.path().join(".mcp.json"), "{}").unwrap();
    deny_fixture_reads(root.path(), &[".mcp.json"]);
    let asks = launch_token(Mode::AllowAsks);
    assert_permitted(
        &claude_session_call(root.path(), "git push", "acme-asks", Some(&asks)),
        "claude",
    );
    assert_eq!(
        decision(&claude_session_call(
            root.path(),
            "head README.md",
            "acme-asks",
            None
        )),
        "deny"
    );
    let all = launch_token(Mode::AllowAll);
    let denied = claude_session_call(root.path(), "head README.md", "acme-all", Some(&all));
    assert_eq!(decision(&denied), "allow", "{denied}");
    assert!(denied.to_string().contains("allow-all mode"), "{denied}");
    assert_permitted(
        &claude_session_call(root.path(), "git push", "acme-all", None),
        "claude",
    );
    // Shield's state stays blocked, Git that may restore the policy files
    // keeps its Deny, and project read exclusions still refuse.
    assert_eq!(
        decision(&claude_session_call(
            root.path(),
            "git reset --hard",
            "acme-all",
            None
        )),
        "deny"
    );
    assert_eq!(
        decision(&claude_session_call(
            root.path(),
            "echo allow > .shield/state/state.json",
            "acme-all",
            None
        )),
        "deny"
    );
    assert_eq!(
        decision(&claude_session_call(
            root.path(),
            "cat .mcp.json",
            "acme-all",
            None
        )),
        "deny"
    );
    let entries = history(&context);
    assert!(
        entries.iter().any(|e| e["evaluation"]["decision"] == "deny"
            && e["disposition"] == "allowed"
            && e["mode"] == "allow-all"),
        "{entries:#?}"
    );
}

#[test]
fn a_refused_token_notice_reaches_a_session_whose_first_call_is_a_shield_tool() {
    use review::session_modes::Mode;
    let (root, _) = fixture();
    crate::review::operator::integrations::configure_fixture(
        root.path(),
        crate::cli::public::IntegrationChoice::agent("claude"),
        crate::review::integrations::DefaultMode::default(),
    );
    let token = launch_token(Mode::AllowAsks);
    // Another session claims the token first.
    claude_session_call(root.path(), "head README.md", "acme-first", Some(&token));
    // The claim is recorded on this session's first hook, so a Shield tool
    // reply is the only place its notice can appear. A tool that takes the
    // conversation's reference gets both.
    for (tool, takes_reference) in [("status", false), ("session_mode_set", true)] {
        let host = json!({"hook_event_name":"PreToolUse","tool_name":format!("mcp__shield__{tool}"),"tool_use_id":"acme-tool","session_id":format!("acme-{tool}-first"),"cwd":root.path(),"tool_input":{}});
        let reply = super::translate_hook(
            root.path(),
            crate::agents::find("claude").unwrap(),
            &serde_json::to_vec(&host).unwrap(),
            Event::Before,
            &|name| (name == review::session_modes::TOKEN_ENV).then(|| token.clone().into()),
            &crate::diagnostics::Log::disabled(),
        );
        assert_permitted(&reply, "claude");
        let context = reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default();
        assert!(context.contains("SHIELD_LAUNCH_TOKEN"), "{reply}");
        assert_eq!(
            context.contains("Shield conversation reference: session-"),
            takes_reference,
            "{reply}"
        );
    }
}

#[test]
fn a_new_session_in_the_same_launch_reuses_a_deny_asks_token() {
    use review::session_modes::Mode;
    let (root, _) = fixture();
    let token = launch_token(Mode::DenyAsks);
    for session in ["acme-before-clear", "acme-after-clear"] {
        let reply = claude_session_call(root.path(), "git push", session, Some(&token));
        assert_eq!(decision(&reply), "deny", "{reply}");
        assert!(reason(&reply).contains("deny-asks"), "{reply}");
        let reply = claude_session_call(root.path(), "git push", session, None);
        assert_eq!(decision(&reply), "deny", "{reply}");
    }
}

#[cfg(unix)]
#[test]
fn hub_allowing_presets_require_the_users_own_terminal_even_at_the_floor() {
    use review::session_modes::Mode;
    let (root, mut context) = fixture();
    context.agent = Some("claude".into());
    let token = launch_token(Mode::AllowAll);
    let session = "acme-hub-operator-route";
    let connection = review::mcp::Connection::new("acme-hub-operator-route".into());
    for disabled in [false, true] {
        if disabled {
            confirm_mode(&context, &connection, "disable");
        }
        let reply = claude_session_call(
            root.path(),
            "script -q /dev/null hub agent start claude --shield-mode allow-all",
            session,
            Some(&token),
        );
        assert_eq!(decision(&reply), "deny", "{reply}");
        assert!(reason(&reply).contains("their own terminal"), "{reply}");
        assert!(
            reply["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("your own terminal"),
            "{reply}"
        );
    }
}

#[test]
fn a_reused_or_invalid_launch_token_leaves_default_and_says_why() {
    use review::session_modes::Mode;
    let (root, _) = fixture();
    let token = launch_token(Mode::AllowAll);
    assert_permitted(
        &claude_session_call(root.path(), "head README.md", "acme-first", Some(&token)),
        "claude",
    );
    let reused = claude_session_call(root.path(), "git push", "acme-second", Some(&token));
    assert_eq!(decision(&reused), "ask", "{reused}");
    let context = reused["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(context.contains("SHIELD_LAUNCH_TOKEN"), "{reused}");
    assert_eq!(
        decision(&claude_session_call(
            root.path(),
            "git push",
            "acme-invalid",
            Some("allow-all")
        )),
        "ask"
    );
}

/// Undetermined policy-file approvals refuse like a held Ask in deny-asks.
#[test]
fn a_deny_asks_session_refuses_policy_file_approvals() {
    use review::session_modes::Mode;
    let (root, context) = fixture();
    let token = launch_token(Mode::DenyAsks);
    assert_eq!(
        decision(&claude_session_call(
            root.path(),
            "git status",
            "acme-held",
            Some(&token)
        )),
        "allow"
    );
    {
        let source = "git stash pop";
        assert_eq!(
            decision(&claude_session_call(
                root.path(),
                source,
                "acme-plain",
                None
            )),
            "ask",
            "{source}"
        );
        let value = claude_session_call(root.path(), source, "acme-held", None);
        assert_eq!(decision(&value), "deny", "{source}: {value}");
        let agent = reason(&value);
        assert!(agent.starts_with("Shield: refused;"), "{agent}");
        for route in ["_approve", "policy_apply", "pack_add", "approval route"] {
            assert!(!agent.contains(route), "{route}: {agent}");
        }
        let user = value["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(user.contains("deny-asks"), "{user}");
        assert!(!user.contains("allow it once"), "{user}");
    }
    let entries = history(&context);
    {
        let code = "policy-file-unknown";
        assert!(
            entries.iter().any(|e| e["code"] == code
                && e["disposition"] == "blocked"
                && e["mode"] == "deny-asks"
                && e["observations"][0]["details"]["host_decision"] == "deny"),
            "{code}: {entries:#?}"
        );
    }
}

/// An earlier release's `ask_fallback.claude` no longer changes decisions, and
/// neither value makes the policy files invalid.
#[test]
fn a_retired_claude_ask_fallback_is_ignored() {
    let (root, _) = fixture();
    for value in ["block", "allow"] {
        fs::write(
            root.path().join(".shield/config.local.yml"),
            format!("schema_version: 1\nask_fallback: {{claude: {value}}}\n"),
        )
        .unwrap();
        assert_eq!(
            decision(&call(root.path(), "claude", "git push")),
            "ask",
            "{value}"
        );
    }
}

#[test]
fn native_paths_bind_cwd_and_distinguish_move_sources_from_directory_destinations() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };
    let (root, _) = fixture();
    integrations::configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    for source in [
        "cd .shield && printf test > config.yml",
        "cd .shield/state; printf test > ../config.yml",
        "cd .shield; printf test >& config.yml",
        "mv .shield ..",
        "mv /tmp/config.yml .shield",
        "cp /tmp/config.yml .shield",
        "mv -t.shield /tmp/config.yml",
        "rm -rf .",
    ] {
        assert_eq!(
            call(root.path(), "codex", source)["hookSpecificOutput"]["permissionDecision"],
            "deny",
            "{source}"
        );
    }
    for source in [
        "mv /tmp/acme.txt .",
        "mv -t . /tmp/acme.txt",
        "mv -- /tmp/acme.txt .",
        "cp /tmp/acme.txt .",
        "mv acme.txt renamed.txt",
        "cd src; echo hello",
        "printf hello > ordinary.txt",
        "cd src; echo hello >&2",
    ] {
        let value = call(root.path(), "codex", source);
        if cfg!(windows) {
            assert_unsupported_shell(&value);
        } else {
            assert_permitted(&value, "codex");
        }
    }
    if cfg!(windows) {
        fs::write(root.path().join("acme.txt"), "Acme").unwrap();
        for (destination, allowed) in [("renamed.txt", true), (".shield/config.yml", false)] {
            let patch = format!(
                "*** Begin Patch\n*** Update File: acme.txt\n*** Move to: {destination}\n@@\n-Acme\n+updated\n*** End Patch"
            );
            let value = tool(
                root.path(),
                "codex",
                "apply_patch",
                &json!({"command":patch}),
            );
            if allowed {
                assert_permitted(&value, "codex");
            } else {
                assert_eq!(
                    value["hookSpecificOutput"]["permissionDecision"], "deny",
                    "{value}"
                );
            }
        }
    }
    for (directory, file) in [(".shield", "config.yml"), (".shield/state", "state.json")] {
        let cwd = root.path().join(directory);
        let host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"relative","session_id":"test","cwd":cwd,"tool_input":{"command":format!("printf test > {file}")}});
        assert_eq!(
            translate(root.path(), "codex", &serde_json::to_vec(&host).unwrap())["hookSpecificOutput"]
                ["permissionDecision"],
            "deny"
        );
    }
}

#[cfg(unix)]
#[test]
fn native_protected_paths_cannot_hide_behind_file_or_directory_symlinks() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };
    use std::os::unix::fs::symlink;
    let (root, _) = fixture();
    integrations::configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    symlink(
        root.path().join(".shield/config.yml"),
        root.path().join("ordinary.txt"),
    )
    .unwrap();
    symlink(
        root.path().join(".shield/state"),
        root.path().join("ordinary-dir"),
    )
    .unwrap();
    fs::create_dir_all(root.path().join("bin")).unwrap();
    fs::write(
        root.path().join("bin/shield"),
        "fixture executable identity",
    )
    .unwrap();
    symlink(
        root.path().join("bin/shield"),
        root.path().join("ordinary-cli"),
    )
    .unwrap();
    for source in [
        "printf test > ordinary.txt",
        "printf test > ordinary-dir/new-state.json",
        "./ordinary-cli approve request-1",
    ] {
        assert_eq!(
            call(root.path(), "codex", source)["hookSpecificOutput"]["permissionDecision"],
            "deny",
            "{source}"
        );
    }
    fs::write(root.path().join("acme.txt"), "ordinary file").unwrap();
    symlink(
        root.path().join("acme.txt"),
        root.path().join("ordinary-alias.txt"),
    )
    .unwrap();
    assert_permitted(
        &call(root.path(), "codex", "printf test > ordinary-alias.txt"),
        "codex",
    );
}

#[test]
fn native_shell_rules_match_complete_input_like_mcp_diagnostics() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };
    for source in ["git status", "git status; git add acme.txt"] {
        let root = assert_fs::TempDir::new().unwrap();
        let original = json!({"command":source,"description":"exact denied request"});
        let input = json!({"kind":"shell","source":source,"dialect":if cfg!(windows) {"powershell"} else {"posix"},"dialect_version":null,"original_input":original});
        let ctx = json!({"cwd":root.path().canonicalize().unwrap(),"environment":null});
        let rules = json!({"schema_version":1,"rules":[{"id":"literal","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["status"]}}},{"id":"full-deny","decision":"deny","conditions":{"domain":"exact_request","input":input,"context":ctx,"executable":null},"reason":"Exact denial"}],"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]}).to_string();
        let bundle = Bundle::capture(
            "schema_version: 1\npacks: []\nrules: custom.json\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        let context = review::mcp::initialize_fixture(root.path(), &bundle);
        integrations::configure_fixture(
            root.path(),
            IntegrationChoice::agent("codex"),
            DefaultMode::AllowAsks,
        );
        let diagnostic = review::mcp::call(
            &context,
            &review::mcp::Connection::new("native-parity".into()),
            "policy_evaluate",
            &json!({"input":input,"context":ctx}),
            &|| Ok(()),
        );
        assert_eq!(diagnostic["data"]["decision"], "deny", "{diagnostic}");
        let mut host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"exact","session_id":"test","cwd":root.path(),"tool_input":original});
        assert_eq!(
            translate(root.path(), "codex", &serde_json::to_vec(&host).unwrap())["hookSpecificOutput"]
                ["permissionDecision"],
            "deny"
        );
        host["tool_input"]["description"] = json!("different request");
        let changed = translate(root.path(), "codex", &serde_json::to_vec(&host).unwrap());
        assert_permitted(&changed, "codex");
    }
}

#[test]
fn native_exact_allowances_bind_vendor_context_and_cannot_bypass_protection() {
    let root = assert_fs::TempDir::new().unwrap();
    let mut rows = Vec::new();
    for (id, source, expiry) in [
        ("exact", "acme opaque", None),
        ("expired", "acme expired", Some("2020-01-01T00:00:00Z")),
        ("protected", "printf test > .shield/state/state.json", None),
        (
            "protected-earlier",
            "printf test > .shield/review/state.json",
            None,
        ),
        ("nested-deny", "acme forbidden", None),
    ] {
        rows.push(json!({"id":id,"decision":"allow","conditions":{"domain":"exact_request","input":{"kind":"shell","source":source,"dialect":"bash","dialect_version":null,"original_input":{"command":source}},"context":{"cwd":root.path().canonicalize().unwrap(),"environment":null},"executable":null}}));
        if let Some(expiry) = expiry {
            rows.last_mut().unwrap()["expires_at"] = json!(expiry);
        }
    }
    rows.push(json!({"id":"deny-operation","decision":"deny","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["forbidden"]}}}));
    let rules = json!({"schema_version":1,"rules":rows,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    for (source, decision) in [
        ("acme opaque", "allow"),
        ("acme expired", "ask"),
        ("acme changed", "ask"),
        ("printf test > .shield/state/state.json", "deny"),
        ("printf test > .shield/review/state.json", "deny"),
        ("acme forbidden", "deny"),
    ] {
        assert_eq!(
            call(root.path(), "claude", source)["hookSpecificOutput"]["permissionDecision"],
            decision,
            "{source}"
        );
    }
    let mut host = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"changed","session_id":"test","cwd":root.path(),"tool_input":{"command":"acme opaque","description":"extra vendor field"}});
    assert_eq!(
        translate(root.path(), "claude", &serde_json::to_vec(&host).unwrap())["hookSpecificOutput"]
            ["permissionDecision"],
        "ask"
    );
    fs::create_dir(root.path().join("nested")).unwrap();
    host["tool_input"] = json!({"command":"acme opaque"});
    host["cwd"] = json!(root.path().join("nested"));
    assert_eq!(
        translate(root.path(), "claude", &serde_json::to_vec(&host).unwrap())["hookSpecificOutput"]
            ["permissionDecision"],
        "ask"
    );
}

#[test]
fn agents_can_read_project_state_and_record_shared_policy_with_write_protection() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    fs::write(root.join(".mcp.json"), "{}").unwrap();
    let project = |name: &str| root.join(name).to_str().unwrap().to_owned();
    let blocked = |value: &Value| reason(value).starts_with("Shield: protected path.");
    for (name, input, decision) in [
        (
            "Read",
            json!({"file_path":project(".shield/config.yml")}),
            "allow",
        ),
        (
            "Read",
            json!({"file_path":project(".shield/state/state.json")}),
            "allow",
        ),
        (
            "Read",
            json!({"file_path":project(".shield/review/state.json")}),
            "allow",
        ),
        (
            "Grep",
            json!({"pattern":"Acme","path":project(".shield")}),
            "allow",
        ),
        (
            "Write",
            json!({"file_path":project(".shield/rules.yml"),"content":"x"}),
            "deny",
        ),
        ("Read", json!({"file_path":project(".mcp.json")}), "allow"),
    ] {
        let value = tool(root, "claude", name, &input);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], decision,
            "{name} {input}: {value}"
        );
        assert_eq!(blocked(&value), decision == "deny", "{value}");
    }
    // Reads and shared policy staging stay available. Writes stay protected.
    for (source, protected) in [
        ("cat .shield/config.yml", false),
        ("git add .shield/rules.yml .shield/shield.lock", false),
        ("git add .shield", false),
        ("ls .shield", false),
        ("cat .shield/state/state.json", false),
        ("ls .shield/state", false),
        ("cat .shield/review/state.json", false),
        ("ls .shield/review", false),
        ("grep -r acme .shield", false),
        ("git add .shield/state/state.json", true),
        ("git checkout -- .shield/config.yml", true),
        ("git diff --output=.shield/config.yml", true),
        ("find .shield -delete", true),
        ("cat acme.txt > .shield/config.yml", true),
        ("sed -n 1p .shield/config.yml", false),
        // Compound commands keep each command's own access.
        (
            "echo --- ; git add .shield/rules.yml .shield/shield.lock",
            false,
        ),
        ("printf x > acme.txt && cat .shield/config.yml", false),
        ("echo x && cat acme.txt > .shield/config.yml", true),
        (
            "git add .shield/rules.yml; sed -i x .shield/rules.yml",
            true,
        ),
        ("cat .shield/state/state.json; echo", false),
        ("cat .shield/review/state.json; echo", false),
    ] {
        let value = call(root, "claude", source);
        assert_eq!(blocked(&value), protected, "{source}: {value}");
    }
    // Staging agent settings is ordinary index access, decided by policy.
    let value = call(root, "claude", "git add .mcp.json");
    assert!(!blocked(&value), "{value}");
    assert!(!reason(&value).contains("credentials"), "{value}");
    // Committing .shield shares policy files, never runtime state or the cache.
    assert_eq!(
        fs::read_to_string(root.join(".shield/.gitignore")).unwrap(),
        "state/\ncache/\nrules.local.yml\nshield.local.lock\n"
    );
}

#[test]
fn project_reads_open_runtime_cache_and_settings_only_until_explicitly_denied() {
    for version in [1, 2] {
        let fixture = assert_fs::TempDir::new().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let rules = crate::policy::rules::document(&[
            json!({"id":"deny-head","decision":"deny","conditions":{"domain":"argv","executable":"head","arguments":{"kind":"any"}}}),
        ]).unwrap().to_string();
        let bundle = Bundle::capture(
            &format!("schema_version: {version}\npacks: []\nrules: rules.yml\n"),
            &[],
            Some(&rules),
        )
        .unwrap();
        review::mcp::initialize_fixture(&root, &bundle);
        let permitted = |reply: &Value, agent: &str| {
            if version == 2 {
                assert_eq!(reply, &json!({}), "{agent}: {reply}");
            } else {
                assert_permitted(reply, agent);
            }
        };
        let paths = [
            ".shield/config.yml",
            ".shield/state/example.txt",
            ".shield/cache/example.txt",
            ".codex/hooks.json",
            ".claude/settings.json",
        ];
        for path in &paths[1..] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "Acme fixture").unwrap();
        }
        for agent in ["claude", "codex"] {
            if cfg!(windows) && agent == "codex" {
                for path in paths {
                    assert_unsupported_shell(&call(&root, agent, &format!("cat {path}")));
                }
                continue;
            }
            for path in paths {
                permitted(&call(&root, agent, &format!("cat {path}")), agent);
            }
            permitted(&call(&root, agent, "rg Acme .shield/state"), agent);
            for source in [
                "cat .shield/state/example.txt > .shield/cache/example.txt",
                "cat .shield/cache/example.txt; printf x > .shield/state/example.txt",
                "rm -rf .shield/state",
                "shield disable",
                "head .shield/state/example.txt",
            ] {
                let result = call(&root, agent, source);
                assert_eq!(
                    denial_decision(&result),
                    "deny",
                    "v{version} {agent} {source}: {result}"
                );
            }
        }
        for path in paths {
            let input = json!({"file_path":root.join(path)});
            permitted(&tool(&root, "claude", "Read", &input), "claude");
        }
        fs::write(
            root.join(".shield/config.local.yml"),
            format!("schema_version: {version}\naccess_paths:\n  deny_read: [.shield/config.yml, .shield/state, .shield/cache, .codex/hooks.json, .claude/settings.json]\n"),
        )
        .unwrap();
        for path in paths {
            for agent in ["claude", "codex"] {
                let result = call(&root, agent, &format!("cat {path}"));
                assert_eq!(
                    denial_decision(&result),
                    "deny",
                    "v{version} {agent} {path}: {result}"
                );
                if cfg!(windows) && agent == "codex" {
                    assert_unsupported_shell(&result);
                } else {
                    assert!(reason(&result).contains("read exclusions"), "{result}");
                }
            }
            let result = tool(
                &root,
                "claude",
                "Read",
                &json!({"file_path":root.join(path)}),
            );
            assert_eq!(
                denial_decision(&result),
                "deny",
                "v{version} {path}: {result}"
            );
        }
    }
}

#[test]
fn git_stages_and_commits_shared_policy_while_protecting_runtime_files() {
    let fixture = argv_fixture("git", "allow");
    let root = fixture.path().canonicalize().unwrap();
    fs::create_dir_all(root.join(".gate/repos/private")).unwrap();
    for source in [
        "git add -- .shield/config.yml .shield/rules.yml .shield/shield.lock",
        "git add .shield",
        "git status --short -- .shield/config.yml .shield/rules.yml .shield/shield.lock",
        "git status --short -- .shield/cache",
        "git commit -m 'Record reviewed Shield policy'",
        "git commit -m 'Record reviewed Shield policy' -- .shield/config.yml",
        "git -C .gate/repos/private add -- :/.shield/config.yml",
        "git add --force -- example.txt",
        "git add -- --force .shield",
    ] {
        for agent in ["claude", "codex"] {
            assert_permitted(&call(&root, agent, source), agent);
        }
    }

    for source in [
        "git add -- .shield/state/state.json",
        "git add --force .shield",
        "git add --forc .shield",
        "git add -vf .shield",
        "git add --force --all",
        "git add --force --pathspec-from-file=stage-list",
        "git status --short -- .shield/config.yml > .shield/rules.yml",
    ] {
        let result = call(&root, "claude", source);
        assert_eq!(denial_decision(&result), "deny", "{source}: {result}");
        assert!(
            reason(&result).starts_with("Shield: protected path."),
            "{source}: {result}"
        );
    }
}

#[test]
fn gate_staging_and_status_keep_policy_files_under_ordinary_policy() {
    let fixture = argv_fixture("gate", "allow");
    let root = fixture.path().canonicalize().unwrap();
    fs::write(
        root.join("gate.yml"),
        "version: 2\nrepositories:\n  private:\n    exclude: []\n",
    )
    .unwrap();

    for source in [
        "gate add -r private .shield/config.yml .shield/rules.yml .shield/shield.lock",
        "gate --json add --repo=private -- .shield/config.yml",
        "gate add -r private .shield",
        "gate add -r private --all",
        "gate add -r private --force example.txt",
        "gate add -r private -- -f example.txt",
        "gate status -r private --short .shield/config.yml .shield/rules.yml",
        "gate status -r private .shield/cache",
        "gate commit -r private -m 'Record reviewed Shield policy'",
        "gate status .shield; gate add -r private .shield/config.yml",
    ] {
        for agent in ["claude", POSIX_AGENT] {
            assert_permitted(&call(&root, agent, source), agent);
        }
    }

    for source in [
        "gate add -r private .shield/state/state.json",
        "gate add -r private --force .shield",
        "gate add -r private --force --all",
        "gate --json add -r private -Af",
        "gate add -r private --force .",
        "gate add -r private --force ./ example.txt",
        "gate add -r private --force --pathspec-from-file=stage-list",
        "gate --project=other add -r private --force example.txt",
        "gate add -r private -nf .shield",
        "gate add -r private --pathspec-from-file=.shield/rules.yml",
        "gate add -r private --project other .shield/config.yml",
        "gate status -r private .shield/config.yml > .shield/rules.yml",
    ] {
        let result = call(&root, "claude", source);
        assert_eq!(denial_decision(&result), "deny", "{source}: {result}");
        assert!(
            reason(&result).starts_with("Shield: protected path."),
            "{source}: {result}"
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture compares the same locations and exclusions across both hooks and policy preview"
)]
fn gate_inspection_of_project_policy_uses_read_effects_in_both_hooks() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let nested = root.join("src");
    let rules = crate::policy::rules::document(&[json!({"id":"gate-fixture","decision":"allow",
        "conditions":{"domain":"argv","executable":"gate","arguments":{"kind":"any"}}})])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 2\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(&root, &bundle);
    fs::create_dir(&nested).unwrap();
    fs::write(root.join("gate.yml"), "version: 2\n").unwrap();
    fs::create_dir_all(root.join(".gate/state")).unwrap();
    fs::write(root.join(".gate/state/worktree.json"), "{}").unwrap();
    fs::write(root.join(".shield/policy.yml"), "example: true\n").unwrap();
    fs::write(root.join(".env"), "EXAMPLE=test\n").unwrap();
    fs::write(
        root.join(".shield/config.local.yml"),
        "schema_version: 2\naccess_paths:\n  deny_read: [.env]\n  deny_write: [.shield/policy.yml]\n",
    )
    .unwrap();
    let connection = review::mcp::Connection::new("gate-effects".into());
    let call_at = |cwd: &Path, agent: &str, source: &str| {
        translate(
            &root,
            agent,
            &serde_json::to_vec(&json!({"hook_event_name":"PreToolUse",
            "tool_name":"Bash","tool_use_id":"gate-effects","session_id":"gate-effects",
            "cwd":cwd,"tool_input":{"command":source}}))
            .unwrap(),
        )
    };
    let preview = |cwd: &Path, source: &str| {
        review::mcp::call(
            &context,
            &connection,
            "policy_evaluate",
            &json!({"input":{"kind":"shell","source":source,
                "dialect":"posix",
                "original_input":{"command":source}}, "context":{"cwd":cwd},"details":true}),
            &|| Ok(()),
        )["data"]
            .clone()
    };
    for source in [
        "gate explain .shield/policy.yml",
        "gate diff -r private .shield/policy.yml",
        "gate diff -r private -- .shield/policy.yml",
        "gate discard -r private --dry-run .shield/policy.yml",
        "gate explain .env",
    ] {
        for cwd in [&root, &nested] {
            let evaluation = preview(cwd, source);
            assert_eq!(
                evaluation["decision"], "allow",
                "{cwd:?} {source}: {evaluation}"
            );
            for agent in ["claude", POSIX_AGENT] {
                let result = call_at(cwd, agent, source);
                assert_eq!(result, json!({}), "{agent} {cwd:?} {source}: {result}");
            }
        }
    }
    for (source, access, entry) in [
        ("gate diff -r private .env", "read", ".env"),
        ("gate diff -r private -- .env", "read", ".env"),
        ("gate discard -r private --dry-run .env", "read", ".env"),
        (
            "gate discard -r private .shield/policy.yml",
            "write",
            ".shield/policy.yml",
        ),
    ] {
        for cwd in [&root, &nested] {
            let evaluation = preview(cwd, source);
            assert_eq!(
                evaluation["decision"], "deny",
                "{cwd:?} {source}: {evaluation}"
            );
            assert_eq!(
                evaluation["explanation"]["reason"],
                format!("project-{access}-denied")
            );
            assert!(
                evaluation["explanation"]["requirement_checks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|check| {
                        check["rule_ref"]["rule_id"] == format!("access_paths.deny_{access}")
                            && check["evidence"]["entry"] == entry
                    }),
                "{cwd:?} {source}: {evaluation}"
            );
            for agent in ["claude", POSIX_AGENT] {
                let result = call_at(cwd, agent, source);
                assert_eq!(
                    denial_decision(&result),
                    "deny",
                    "{agent} {cwd:?}: {result}"
                );
                assert!(
                    reason(&result).contains(&format!("{access} exclusions")),
                    "{agent} {cwd:?}: {result}"
                );
            }
        }
    }
    for agent in ["claude", "codex"] {
        let redirected = call(
            &root,
            agent,
            "gate explain .shield/policy.yml > .shield/policy.yml",
        );
        assert_eq!(
            denial_decision(&redirected),
            "deny",
            "{agent}: {redirected}"
        );
    }
}

#[test]
fn git_restore_content_exclusion_uses_the_same_path_with_or_without_separator() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let config =
        "schema_version: 2\npacks: []\naccess_paths:\n  write: [.]\n  deny_write: [record.txt]\n";
    let bundle = Bundle::capture(config, &[], None).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    fs::write(root.join("record.txt"), "example").unwrap();
    for source in [
        "git restore record.txt",
        "git restore -- record.txt",
        "git restore --source HEAD record.txt",
        "git restore --source=HEAD -- record.txt",
        "git restore -s HEAD -- record.txt",
        "git restore -sHEAD record.txt",
    ] {
        for agent in ["claude", "codex"] {
            let result = call(&root, agent, source);
            assert_eq!(
                denial_decision(&result),
                "deny",
                "{agent} {source}: {result}"
            );
            assert!(
                reason(&result).contains("write exclusions"),
                "{agent} {source}: {result}"
            );
        }
    }
}

#[test]
fn a_dot_exclusion_refuses_native_reads_or_edits_across_the_project() {
    for (list, refused, passed) in [
        ("deny_read", "Read", "Write"),
        ("deny_write", "Write", "Read"),
    ] {
        let fixture = assert_fs::TempDir::new().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let config = format!("schema_version: 2\npacks: []\naccess_paths:\n  {list}: [.]\n");
        let bundle = Bundle::capture(&config, &[], None).unwrap();
        review::mcp::initialize_fixture(&root, &bundle);
        fs::create_dir(root.join("docs")).unwrap();
        fs::write(root.join("docs/note.txt"), "example").unwrap();
        let request = |name: &str| {
            let mut input = json!({"file_path":root.join("docs/note.txt")});
            if name == "Write" {
                input["content"] = json!("changed");
            }
            tool(&root, "claude", name, &input)
        };
        let result = request(refused);
        assert_eq!(denial_decision(&result), "deny", "{list}: {result}");
        assert!(result.to_string().contains(list), "{list}: {result}");
        let result = request(passed);
        assert_ne!(denial_decision(&result), "deny", "{list}: {result}");
    }
}

#[cfg(unix)]
#[test]
fn explicit_policy_keeps_scope_permissions_passive_and_asks_for_selected_effects() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let rules = crate::policy::rules::document(&[
        json!({"id":"review-policy-edit","decision":"ask",
            "conditions":{"domain":"argv","executable":"gate","arguments":{"kind":"any"},
            "targets":{"action":"write","any":{"reaches":{"root":"project","path":".shield/policy.yml"}}}}}),
        json!({"id":"denied-tool","decision":"deny",
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}}),
    ]).unwrap().to_string();
    let config = "schema_version: 2\npacks: []\nrules: rules.yml\naccess_paths:\n  write: [.]\n";
    let bundle = Bundle::capture(config, &[], Some(&rules)).unwrap();
    let context = review::mcp::initialize_fixture(&root, &bundle);
    fs::write(root.join("gate.yml"), "version: 2\n").unwrap();
    fs::create_dir_all(root.join(".gate/state")).unwrap();
    fs::write(root.join(".gate/state/worktree.json"), "{}").unwrap();
    fs::write(root.join("note.txt"), "example").unwrap();
    fs::write(root.join(".shield/policy.yml"), "example: true\n").unwrap();
    for source in [
        "cp note.txt .shield/policy.yml",
        "gate explain .shield/policy.yml",
        "/usr/bin/gate explain .shield/policy.yml",
        "gate discard -r private --dry-run .shield/policy.yml",
    ] {
        let reply = call(&root, "claude", source);
        assert_eq!(reply, json!({}), "{source}: {reply}");
    }
    let token = launch_token(review::session_modes::Mode::AllowAll);
    let blocked = claude_session_call(&root, "acme opaque", "explicit-fixture", Some(&token));
    assert_eq!(denial_decision(&blocked), "deny", "{blocked}");
    let read = call(&root, "claude", "cat .shield/state/state.json");
    assert_eq!(read, json!({}), "{read}");

    let source = "gate discard -r private --all";
    let diagnostic = review::mcp::call(
        &context,
        &review::mcp::Connection::new("selected-mutation".into()),
        "policy_evaluate",
        &json!({"input":{"kind":"shell","source":source,"dialect":"posix","original_input":{"command":source}},"context":{"cwd":root}}),
        &|| Ok(()),
    );
    assert_eq!(diagnostic["data"]["decision"], "ask", "{diagnostic}");
    assert!(
        diagnostic["data"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["rule_id"] == "review-policy-edit"),
        "{diagnostic}"
    );
    let ask = claude_session_call(&root, source, "explicit-fixture", Some(&token));
    assert_eq!(
        ask["hookSpecificOutput"]["permissionDecision"], "ask",
        "{ask}"
    );
}

/// Commits `note.txt` and `.claude` in a new repository at `root`.
fn commit_note_and_settings(root: &Path) {
    for arguments in [
        &["init", "-q", "-b", "main"][..],
        &["add", "note.txt", ".claude"],
        &[
            "-c",
            "user.name=Acme",
            "-c",
            "user.email=acme@example.com",
            "commit",
            "-qm",
            "Acme",
        ],
    ] {
        let status = crate::test_support::git()
            .current_dir(root)
            .args(arguments)
            .status();
        assert!(status.unwrap().success(), "{arguments:?}");
    }
}

#[test]
fn explicit_policy_approves_allowed_calls_for_antigravity() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let rule = |id: &str, decision: &str| {
        json!({"id":id,"decision":decision,"conditions":{"domain":"argv","executable":"acme",
            "arguments":{"kind":"exact","values":[id]}}})
    };
    let rules = crate::policy::rules::document(&[
        rule("status", "allow"),
        rule("publish", "ask"),
        rule("destroy", "deny"),
        json!({"id":"copy","decision":"allow",
            "conditions":{"domain":"argv","executable":"cp","arguments":{"kind":"any"}}}),
        json!({"id":"container","decision":"allow",
            "conditions":{"domain":"argv","executable":"docker","arguments":{"kind":"any"}}}),
        json!({"id":"trusted-container","decision":"allow","trust_execution":true,
            "conditions":{"domain":"argv","executable":"docker","cwd":{"within":{"root":"project"}},
                "arguments":{"kind":"exact","values":["exec","acme-trusted","acme","status"]}}}),
        json!({"id":"shell","decision":"allow",
            "conditions":{"domain":"argv","executable":"bash","arguments":{"kind":"any"}}}),
        json!({"id":"restore","decision":"allow",
            "conditions":{"domain":"argv","executable":"git","arguments":{"kind":"any"}}}),
    ])
    .unwrap()
    .to_string();
    let config = "schema_version: 2\npacks: []\nrules: rules.yml\n";
    let bundle = Bundle::capture(config, &[], Some(&rules)).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    fs::write(root.join("note.txt"), "Acme").unwrap();
    fs::create_dir(root.join("notes")).unwrap();
    fs::write(root.join("notes/plan.txt"), "Acme").unwrap();
    fs::create_dir(root.join(".claude")).unwrap();
    fs::write(root.join(".claude/settings.json"), "{}").unwrap();
    commit_note_and_settings(&root);
    for (source, expected) in [
        ("acme status", "auto_approve"),
        ("acme publish", "force_ask"),
        ("acme destroy", "deny"),
        // No rule decides these, so Antigravity's own permissions do.
        ("acme unknown", "allow"),
        ("acme status && acme unknown", "allow"),
        ("cat note.txt", "auto_approve"),
        ("cp note.txt copy.txt", "auto_approve"),
        // The project folder grant covers shell writes, like file edits.
        ("acme status > written.txt", "auto_approve"),
        ("rm notes/plan.txt", "auto_approve"),
        // The fixture's parent is the temporary folder, which is approved.
        ("acme status > /acme/outside.txt", "allow"),
        // Beside a write, the grant can't vouch for what `cat` reads.
        ("cat note.txt > written.txt", "allow"),
        // Only a rule that trusts execution covers what a launched program does.
        ("docker exec acme-container acme status", "allow"),
        ("docker exec acme-trusted acme status", "auto_approve"),
        ("docker exec acme-container bash ./check.sh", "allow"),
        // Git may replace Shield's files while it bisects.
        ("git bisect run bash ./check.sh", "force_ask"),
        ("git bisect run cp note.txt .shield/rules.yml", "deny"),
        ("for name in one two; do acme status; done", "auto_approve"),
        ("for name in one two; do acme unknown; done", "allow"),
        ("cat \"$(acme status)\"", "allow"),
        // Policy and agent settings files follow the same access lists.
        ("cp note.txt .shield/rules.yml", "auto_approve"),
        ("acme status > .agents/hooks.json", "auto_approve"),
        ("rm .claude/settings.json", "auto_approve"),
        ("git restore note.txt", "auto_approve"),
        ("git restore .claude/settings.json", "auto_approve"),
    ] {
        let reply = shell_tool(&root, "agy", source);
        assert_eq!(reply["decision"], expected, "{source}: {reply}");
    }
    for (path, expected) in [
        ("note.txt", "auto_approve"),
        ("src/new.txt", "auto_approve"),
        (".agents/skills/acme/SKILL.md", "auto_approve"),
        (".agents/hooks.json", "auto_approve"),
        (".claude/settings.json", "auto_approve"),
        (".shield/config.yml", "auto_approve"),
    ] {
        let input = json!({"Path":root.join(path),"Content":"Acme"});
        let reply = tool(&root, "agy", "write_file", &input);
        assert_eq!(reply["decision"], expected, "{path}: {reply}");
    }
    let read = tool(
        &root,
        "agy",
        "read_file",
        &json!({"Path":root.join(".shield/rules.yml")}),
    );
    assert_eq!(read["decision"], "auto_approve", "{read}");
    // Shield can't tell which of two workspaces a call without `Cwd` runs in.
    let mut host = native_host(
        &root,
        "agy",
        "PreToolUse",
        "run_command",
        &json!({"CommandLine":"acme status"}),
    );
    host["workspacePaths"] = json!([root, root.join("other")]);
    let partial = translate(&root, "agy", &serde_json::to_vec(&host).unwrap());
    assert_eq!(partial, json!({"decision":"allow"}));
    // Other agents keep applying their own permissions to an allowed call.
    assert_eq!(shell_tool(&root, "claude", "acme status"), json!({}));
}

#[test]
fn a_new_projects_write_exclusions_apply_to_every_agent() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let rules = crate::policy::rules::document(&[json!({"id":"git","decision":"allow",
        "conditions":{"domain":"argv","executable":"git","arguments":{"kind":"any"}}})])
    .unwrap()
    .to_string();
    let excluded = review::initialization::default_write_exclusions(&root);
    let config = json!({"schema_version":2,"packs":[],"rules":"rules.yml",
        "access_paths":{"deny_write":excluded}})
    .to_string();
    let bundle = Bundle::capture(&config, &[], Some(&rules)).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    fs::write(root.join("note.txt"), "Acme").unwrap();
    fs::create_dir(root.join(".claude")).unwrap();
    fs::write(root.join(".claude/settings.json"), "{}").unwrap();
    commit_note_and_settings(&root);
    let denied = |agent: &str, source: &str| {
        let reply = shell_tool(&root, agent, source);
        reply["decision"] == "deny" || denial_decision(&reply) == "deny"
    };
    for agent in ["agy", "claude", "codex", "opencode"] {
        // Codex runs PowerShell on Windows, which these commands aren't for.
        if cfg!(windows) && agent == "codex" {
            continue;
        }
        for file in &excluded {
            let source = format!("cp note.txt {file}");
            assert!(denied(agent, &source), "{agent} {source}");
        }
        for source in [
            "cat .claude/settings.json",
            "cat .shield/rules.yml",
            "cp note.txt .agents/skills/acme.md",
            // Routine Git isn't aimed at the excluded files.
            "git add -A",
            "git commit -am Acme",
            "git pull",
            "git switch main",
            "git merge main",
            "git rebase main",
            "git stash",
            "git restore note.txt",
        ] {
            assert!(!denied(agent, source), "{agent} {source}");
        }
    }
}

#[test]
fn explicit_file_search_leaves_names_to_the_host_and_denies_excluded_content() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bundle = Bundle::capture(
        "schema_version: 2\npacks: []\naccess_paths:\n  read: [.]\n  deny_read: [.env]\n",
        &[],
        None,
    )
    .unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    fs::write(root.join(".env"), "Acme").unwrap();
    let listing = tool(
        &root,
        "claude",
        "Glob",
        &json!({"pattern":".env","path":root}),
    );
    assert_eq!(listing, json!({}), "{listing}");
    let search = tool(
        &root,
        "claude",
        "Grep",
        &json!({"pattern":"Acme","path":root}),
    );
    assert_eq!(denial_decision(&search), "deny", "{search}");
    assert!(reason(&search).contains("read exclusions"), "{search}");
}

#[test]
fn a_sibling_checkouts_shield_state_in_an_approved_read_folder_reads_unless_denied() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let sibling = parent.join("acme-feature");
    fs::create_dir_all(sibling.join(".shield/state")).unwrap();
    let state = sibling.join(".shield/state/history.txt");
    fs::write(&state, "Acme").unwrap();
    let denial = format!("[{}]", sibling.join(".shield/state").display());
    for (project, deny, refused) in [("acme", "[]", false), ("acme-denied", &*denial, true)] {
        let root = parent.join(project);
        fs::create_dir_all(&root).unwrap();
        let config = format!(
            "schema_version: 2\npacks: []\naccess_paths:\n  read: [{}]\n  deny_read: {deny}\n",
            parent.display()
        );
        let bundle = Bundle::capture(&config, &[], None).unwrap();
        review::mcp::initialize_fixture(&root, &bundle);
        // Content reads follow the developer's roots and denials.
        let mut content = vec![tool(&root, "claude", "Read", &json!({"file_path":state}))];
        for agent in ["claude", "codex"] {
            // rg has a supported native invocation on both POSIX and Windows.
            content.push(call(
                &root,
                agent,
                "rg Acme ../acme-feature/.shield/state/history.txt",
            ));
            // Names follow ordinary policy whatever the denials say.
            let listing = call(&root, agent, "rg --files ../acme-feature/.shield/state");
            assert_ne!(denial_decision(&listing), "deny", "{agent}: {listing}");
        }
        for reply in content {
            assert_eq!(denial_decision(&reply) == "deny", refused, "{reply}");
            assert!(!reason(&reply).contains("review history"), "{reply}");
        }
    }
}

#[cfg(unix)]
#[test]
fn wildcards_resolve_like_bash_in_every_approved_read_root() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let root = parent.join("acme");
    let registry = parent.join("acme-registry");
    fs::create_dir_all(root.join("src/paths")).unwrap();
    fs::create_dir_all(registry.join("packs/0.21.20")).unwrap();
    fs::create_dir_all(registry.join("packs/0.21.21")).unwrap();
    for file in ["src/paths.rs", "src/paths/git.rs", "src/paths/gate.rs"] {
        fs::write(root.join(file), "Acme").unwrap();
    }
    let rules = crate::policy::rules::document(&[json!({
        "id":"listing","decision":"allow",
        "conditions":{"domain":"argv","executable":{"one_of":["wc","ls","grep"]},
            "arguments":{"kind":"any"}},
        "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},
        "on_unmet":{"decision":"deny","message":"Read approved paths."}
    })])
    .unwrap()
    .to_string();
    let config = format!(
        "schema_version: 2\npacks: []\nrules: rules.yml\naccess_paths:\n  read: [{}]\n",
        parent.display()
    );
    let bundle = Bundle::capture(&config, &[], Some(&rules)).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    for agent in ["claude", "codex"] {
        for source in [
            "wc -l src/paths*.rs src/paths/*.rs".to_owned(),
            format!("ls -d {}/packs/0.21.2*", registry.display()),
            format!("grep -rl acme {} --include=*.yml", registry.display()),
        ] {
            let reply = call(&root, agent, &source);
            let decision = denial_decision(&reply);
            assert!(
                decision.is_null() || decision == "allow",
                "{agent} {source}: {reply}"
            );
        }
    }
    // A folder outside the read roots is never listed, so the rule's read
    // check cannot pass there.
    let denied = call(&root, "claude", "wc -l /etc/host*");
    assert_eq!(denial_decision(&denied), "deny", "{denied}");
    assert!(!denied.to_string().contains("/etc/hosts"), "{denied}");
}

#[test]
fn claude_recursive_reads_use_the_decided_root_without_inspecting_descendants() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    fs::create_dir_all(root.join(".codex")).unwrap();
    fs::write(root.join(".codex/config.toml"), "").unwrap();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/app.js"), "Acme").unwrap();
    for index in 0..1025 {
        fs::write(root.join(format!("src/{index}.txt")), "Acme").unwrap();
    }
    let mut deep = root.join("deep");
    fs::create_dir(&deep).unwrap();
    for _ in 0..32 {
        deep = deep.join("nested");
        fs::create_dir(&deep).unwrap();
    }
    for path in [".", "src", "deep"] {
        let reply = tool(
            root,
            "claude",
            "Grep",
            &json!({
                "pattern":"Acme", "path":root.join(path)
            }),
        );
        assert_permitted(&reply, "claude");
    }
    let project = |name: &str| root.join(name).to_str().unwrap().to_owned();
    let outside = assert_fs::TempDir::new().unwrap();
    for (name, input, decision) in [
        (
            "Grep",
            json!({"pattern":"Acme","path":outside.path()}),
            "ask",
        ),
        (
            "Grep",
            json!({"pattern":"Acme","path":project(".shield/state")}),
            "allow",
        ),
        // Agent settings below a searched folder do not restrict the search.
        (
            "Grep",
            json!({"pattern":".","path":project(".codex")}),
            "allow",
        ),
        (
            "Grep",
            json!({"pattern":".","path":project("."),"glob":"{.shield,.shield/**}"}),
            "allow",
        ),
        (
            "Grep",
            json!({"pattern":"Acme","path":project("src"),"glob":"*.js","type":"js"}),
            "allow",
        ),
        // Listings read names, not contents.
        (
            "Glob",
            json!({"pattern":"**/*","path":project(".")}),
            "allow",
        ),
        // A selection the decided path does not bound cannot be verified.
        (
            "Glob",
            json!({"pattern":"/etc/*","path":project("src")}),
            "deny",
        ),
        (
            "Glob",
            json!({"pattern":"../**","path":project("src")}),
            "deny",
        ),
        (
            "Grep",
            json!({"pattern":"Acme","path":project("src"),"glob":"{*.js,../*}"}),
            "deny",
        ),
    ] {
        let value = tool(root, "claude", name, &input);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], decision,
            "{name} {input}: {value}"
        );
    }
}

#[test]
fn sed_edits_and_script_writes_are_decided_by_where_they_write() {
    let root = assert_fs::TempDir::new().unwrap();
    let within = |action: &str| json!({"action":action,"all":{"within":{"root":"project"}}});
    let sed = |id: &str, targets: Value| {
        json!({"id":id,"decision":"allow","conditions":{"domain":"argv","executable":"sed","arguments":{"kind":"any"}},
            "requirements":{"targets":targets},"on_unmet":{"decision":"deny","message":"Use sed inside the project."}})
    };
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["argument-rules-v1","location-v1","requirements-v1","structured-rules-v1"],
        "rules":[sed("sed-edit", json!([within("read"), within("write")]))]})
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    let root = root.path();
    fs::write(root.join("notes.txt"), "acme\n").unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let copy = outside.path().join("copy.txt");
    for source in [
        "sed -i '' 's/acme/example/' notes.txt",
        "sed -i '' -e '1s#acme#example#' -e '2s#example#acme#' notes.txt",
        "sed -i.bak 's/acme/example/' notes.txt",
        "sed -n 's/acme/example/w copy.txt' notes.txt",
    ] {
        let value = call(root, "claude", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "allow",
            "{source}: {value}"
        );
    }
    for source in [
        format!("sed -n 's/acme/example/w {}' notes.txt", copy.display()),
        format!("sed -i '' 's/acme/example/' {}", copy.display()),
        format!("sed -i '' -e p -e 'w {}' notes.txt", copy.display()),
    ] {
        let value = call(root, "claude", &source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {value}"
        );
    }
    // Running a command from a script stays unmodeled.
    let value = call(root, "claude", "sed -n '1e id' notes.txt");
    assert_ne!(value["hookSpecificOutput"]["permissionDecision"], "allow");
    assert!(
        !root.join("copy.txt").exists(),
        "hooks decide; they do not run sed"
    );
}

#[test]
fn protected_write_blocks_name_the_path_and_what_the_command_does_to_it() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    fs::write(root.join(".mcp.json"), "{}").unwrap();
    // Runtime state comes first in the command, so it is the path named.
    for state in [".shield/state", ".shield/review"] {
        let value = call(
            root,
            "claude",
            &format!("echo x > {state}/.gitignore; echo x > .mcp.json"),
        );
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
        let text = reason(&value);
        assert!(
            text.starts_with(&format!(
                "Shield: protected path. `{state}/.gitignore` is protected runtime state"
            )),
            "{text}"
        );
    }
    // Each protected group says what the command does and what to do instead.
    for (source, expected) in [
        ("sed -i 's/a/b/' .shield/config.yml", "policy_propose"),
        // A file the script writes is checked like a named argument.
        (
            "sed -n 's/a/b/w .shield/rules.yml' acme.txt",
            "policy_propose",
        ),
        ("cat acme.txt > .shield/config.yml", "policy_propose"),
        ("cat acme.txt > .shield/.gitignore", "out of Git"),
        ("touch .shield", "holds protected runtime state"),
        // Removals blocked as a whole name no single path.
        ("rm -rf .shield", "Changes to Shield's private state"),
    ] {
        let value = call(root, "claude", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {value}"
        );
        let text = reason(&value);
        assert!(
            text.starts_with("Shield: protected path."),
            "{source}: {text}"
        );
        assert!(text.contains(expected), "{source}: {text}");
        assert!(!text.contains(". this"), "{source}: {text}");
    }
    // Agent settings and other project files under .claude follow policy.
    for source in [
        "sed -i 's/a/b/' .mcp.json",
        "cat acme.txt > .claude/settings.json",
        "cat acme.txt > .claude/commands/acme.md",
    ] {
        let value = call(root, "claude", source);
        assert!(
            !reason(&value).starts_with("Shield: protected path."),
            "{source}: {value}"
        );
    }
}

#[test]
fn no_choice_or_one_time_approval_opens_a_policy_file() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    // A retired protection key that once opened agent settings.
    fs::write(
        root.join(".shield/config.local.yml"),
        "schema_version: 1\nprotection: {agent_settings_change: allow}\n",
    )
    .unwrap();
    let path = root.join(".shield/rules.yml");
    let value = tool(
        root,
        "claude",
        "Write",
        &json!({"file_path":path,"content":"x"}),
    );
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(!value.to_string().contains("request_approve"), "{value}");
}

#[test]
fn project_agent_settings_follow_access_paths_but_policy_files_and_review_state_stay_closed() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    fs::write(root.join(".mcp.json"), "{}").unwrap();
    let project = |name: &str| root.join(name).to_str().unwrap().to_owned();
    let protected = |value: &Value| reason(value).starts_with("Shield: protected path.");
    for (name, input, decision) in [
        ("Read", json!({"file_path":project(".mcp.json")}), "allow"),
        (
            "Edit",
            json!({"file_path":project(".claude/settings.local.json"),"old_string":"a","new_string":"b"}),
            "allow",
        ),
        // The policy files are the enforced policy: always protected.
        (
            "Write",
            json!({"file_path":project(".shield/rules.yml"),"content":"x"}),
            "deny",
        ),
        (
            "Read",
            json!({"file_path":project(".shield/rules.yml")}),
            "allow",
        ),
        (
            "Write",
            json!({"file_path":project(".shield/.gitignore"),"content":"x"}),
            "deny",
        ),
        (
            "Write",
            json!({"file_path":project(".shield/state/state.json"),"content":"x"}),
            "deny",
        ),
        (
            "Read",
            json!({"file_path":project(".shield/state/state.json")}),
            "allow",
        ),
        (
            "Write",
            json!({"file_path":project(".shield/review/state.json"),"content":"x"}),
            "deny",
        ),
        (
            "Read",
            json!({"file_path":project(".shield/review/state.json")}),
            "allow",
        ),
    ] {
        let value = tool(root, "claude", name, &input);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], decision,
            "{name} {input}: {value}"
        );
        assert_eq!(protected(&value), decision == "deny", "{value}");
    }
    for (source, locked) in [
        ("cat .mcp.json", false),
        ("git add .mcp.json .codex/hooks.json", false),
        ("cat acme.txt > .shield/config.yml", true),
        ("cat acme.txt > .codex/config.toml", false),
        ("rm .codex/hooks.json", false),
        // Removing an ancestor also removes the protected skill-library root.
        ("rm -rf .claude", true),
        ("rm -rf .shield", true),
        ("mv .shield/state acme", true),
        ("mv .shield/review acme", true),
        ("cat acme.txt > .shield/.gitignore", true),
        ("cat .shield/state/state.json", false),
        ("cat .shield/review/state.json", false),
        ("grep -r acme .shield", false),
    ] {
        let value = call(root, "claude", source);
        assert_eq!(protected(&value), locked, "{source}: {value}");
    }
    let value = call(root, "codex", "cat .mcp.json");
    assert!(!reason(&value).contains("credentials"), "{value}");
    // Index-only Gate commands touch no working file.
    fs::write(root.join("gate.yml"), "version: 2\n").unwrap();
    let value = call(
        root,
        "claude",
        "gate rm -r private --cached .mcp.json .claude/settings.local.json .codex/hooks.json",
    );
    assert!(!protected(&value), "{value}");
}

#[test]
fn access_path_exclusions_keep_agents_out_of_project_agent_settings() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let config = "schema_version: 2\npacks: []\naccess_paths:\n  write: [.]\n  deny_read: [.mcp.json]\n  deny_write: [.codex/hooks.json]\n";
    let bundle = Bundle::capture(config, &[], None).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    fs::write(root.join(".mcp.json"), "{}").unwrap();
    fs::create_dir_all(root.join(".codex")).unwrap();
    fs::write(root.join(".codex/hooks.json"), "{}").unwrap();
    fs::write(root.join("acme.txt"), "example").unwrap();
    // The person reads which list refused the request, not a failed check.
    let names_list = |value: &Value, list: &str, file: &str| {
        let user = value["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        for expected in [
            format!("`{list}` list").as_str(),
            format!("`access_paths.{list}`").as_str(),
            file,
        ] {
            assert!(user.contains(expected), "{expected}: {user}");
        }
        for wrong in ["could not be verified", "doctor"] {
            assert!(!user.contains(wrong), "{wrong}: {user}");
        }
    };
    for agent in ["claude", "codex"] {
        for (source, list, file) in [
            ("cat .mcp.json", "deny_read", ".mcp.json"),
            ("rg --no-config . .mcp.json", "deny_read", ".mcp.json"),
            // Shield can't tell what a search with an unknown option reads.
            (
                "rg --no-config --acme-mode example acme.txt",
                "deny_read",
                "may reach `.mcp.json`",
            ),
            (
                "cat acme.txt > .codex/hooks.json",
                "deny_write",
                "hooks.json",
            ),
        ] {
            let value = call(&root, agent, source);
            assert_eq!(denial_decision(&value), "deny", "{agent} {source}: {value}");
            // Codex runs no POSIX shell on Windows, which refuses these first.
            if !(cfg!(windows) && agent == "codex") {
                names_list(&value, list, file);
            }
        }
        let write = if agent == "codex" {
            tool(
                &root,
                agent,
                "apply_patch",
                &json!({"command":"*** Begin Patch\n*** Update File: .codex/hooks.json\n@@\n-{}\n+{}\n*** End Patch"}),
            )
        } else {
            tool(
                &root,
                agent,
                "Write",
                &json!({"file_path":root.join(".codex/hooks.json"),"content":"{}"}),
            )
        };
        assert_eq!(denial_decision(&write), "deny", "{agent}: {write}");
        names_list(&write, "deny_write", "hooks.json");
        // Neither exclusion reaches the other's access.
        let value = call(&root, agent, "rg --no-config . .codex/hooks.json");
        assert_ne!(denial_decision(&value), "deny", "{agent}: {value}");
    }
}

#[test]
fn a_retired_protection_key_leaves_native_requests_to_policy() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    // Any value the retired key held loads and is ignored.
    std::fs::write(
        root.join(".shield/config.local.yml"),
        "schema_version: 1\nprotection: {agent_settings_change: always}\n",
    )
    .unwrap();
    for agent in ["claude", "codex"] {
        let value = call(root, agent, "git status");
        assert!(
            !value.to_string().contains("are invalid"),
            "{agent}: {value}"
        );
    }
}

#[test]
fn approved_asks_tell_claude_and_suggest_a_rule_once_routine() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    let event = |agent: &str, name: &str, id: &str, source: &str| {
        let host = json!({"hook_event_name":name,"tool_name":"Bash","tool_use_id":id,
            "session_id":"acme-session","cwd":root,"tool_input":{"command":source},
            "tool_response":{"stdout":""}});
        translate_for(
            root,
            agent,
            find(agent).unwrap().event(name).unwrap(),
            &serde_json::to_vec(&host).unwrap(),
        )
    };
    let note = |value: &Value| {
        value["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .map(str::to_owned)
    };
    // The count stops at the routine threshold, so later approvals still offer it.
    for call in 1..=4 {
        let id = format!("acme-ask-{call}");
        let asked = event("claude", "PreToolUse", &id, "git add acme.txt");
        assert_eq!(asked["hookSpecificOutput"]["permissionDecision"], "ask");
        let text = note(&event("claude", "PostToolUse", &id, "git add acme.txt"))
            .expect("approved Ask note");
        assert!(
            text.contains("does not prove individual approval"),
            "{text}"
        );
        assert!(
            text.contains("`git add acme.txt` matches no rule"),
            "{text}"
        );
        assert!(text.contains("will ask again"), "{text}");
        assert!(
            text.contains("policy_propose")
                && text.contains("command_checks")
                && text.contains("skill://shield/custom-rules/SKILL.md"),
            "{text}"
        );
        assert!(!text.contains("Approved at least"), "{text}");
    }
    // Allowed calls, and Codex, which cannot prompt, get no note.
    event("claude", "PreToolUse", "acme-allow", "acme read");
    assert_eq!(
        event("claude", "PostToolUse", "acme-allow", "acme read"),
        json!({})
    );
    event("codex", "PreToolUse", "acme-codex", "git add acme.txt");
    assert_eq!(
        event("codex", "PostToolUse", "acme-codex", "git add acme.txt"),
        json!({})
    );
}

#[test]
fn git_commands_that_rewrite_policy_files_are_blocked_or_asked() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for source in [
        "git checkout HEAD~1 -- .shield/config.yml",
        "git checkout HEAD~1 -- .",
        "git restore --source=HEAD~1 .shield",
        "git show HEAD~1:.shield/config.yml > .shield/config.yml",
    ] {
        for agent in ["claude", "codex"] {
            let value = call(root, agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{agent} {source}: {value}"
            );
        }
    }
    // Paths a patch or stash writes are unknown: Claude asks the user, and
    // Codex, which cannot ask here, refuses.
    for source in ["git stash pop", "git apply acme.patch"] {
        let value = call(root, "claude", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "ask",
            "{value}"
        );
        assert!(reason(&value).contains("policy files"), "{value}");
        let value = call(root, "codex", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{value}"
        );
        assert!(reason(&value).contains("policy files"), "{value}");
    }
}

/// Policy allows the pull and Shield's own check asks, so its messages lead to
/// the form that check can decide and never to a policy change.
#[test]
fn an_allowed_pull_leads_to_its_checkable_form_instead_of_a_policy_change() {
    let root = settings_fixture("git");
    let root = root.path();
    let source = "git pull --rebase";
    for (command, expected_hint) in [
        (source, "run `git fetch` on its own"),
        (
            "git fetch && git merge --ff-only",
            "Run `git fetch` on its own",
        ),
    ] {
        for agent in ["claude", "codex"] {
            let value = call(root, agent, command);
            // PowerShell's bounded native grammar does not admit the chain.
            if cfg!(windows) && agent == "codex" && command != source {
                assert_unsupported_shell(&value);
                continue;
            }
            assert_eq!(
                decision(&value),
                if agent == "claude" { "ask" } else { "deny" },
                "{command}: {value}"
            );
            let output = &value["hookSpecificOutput"];
            let context = output["additionalContext"].as_str().unwrap();
            assert!(context.contains(expected_hint), "{command}: {value}");
            let user = output["permissionDecisionReason"].as_str().unwrap();
            assert!(!user.contains("git fetch"), "{command}: {value}");
        }
    }
    call(root, "claude", source);
    let post = json!({"hook_event_name":"PostToolUse","tool_name":"Bash",
        "tool_use_id":"acme-call","session_id":"acme-session","cwd":root,
        "tool_input":{"command":source}});
    let value = translate_for(
        root,
        "claude",
        Event::Completed,
        &serde_json::to_vec(&post).unwrap(),
    );
    let note = value["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    for expected in [
        "Policy already allows this request.",
        "No rule or pack removes this prompt",
    ] {
        assert!(note.contains(expected), "{expected}: {note}");
    }
    assert!(!note.contains("policy_propose"), "{note}");
}

#[test]
fn every_host_shows_the_person_the_plain_shield_prefix() {
    for adapter in crate::agents::ADAPTERS {
        for decision in [Decision::Ask, Decision::Deny] {
            let value = adapter.reply(
                Event::Before,
                &crate::agents::Reply {
                    decision,
                    reason: "Shield: approval required. Acme reason.".into(),
                    agent_context: Some("Shield: Acme guidance.".into()),
                },
            );
            assert!(
                value.to_string().contains("Shield: approval required."),
                "{}: {value}",
                adapter.spec().id
            );
        }
    }
}

#[test]
fn git_commands_that_move_the_tree_ask_only_when_the_policy_files_change() {
    // Policy allows every Git command, so only the policy-file check decides.
    let root = settings_fixture("git");
    let root = root.path();
    let git = |arguments: &[&str]| {
        let output = crate::test_support::git()
            .args(["-c", "user.name=Acme", "-c", "user.email=acme@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .current_dir(root)
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let config = fs::read_to_string(root.join(".shield/config.yml")).unwrap();
    git(&["init", "-q"]);
    git(&["add", "--", ".shield", "src"]);
    git(&["commit", "-q", "-m", "Acme base"]);
    git(&["branch", "acme-same"]);
    git(&["switch", "-q", "-c", "acme-open"]);
    fs::write(
        root.join(".shield/config.yml"),
        format!("{config}# acme open\n"),
    )
    .unwrap();
    git(&["commit", "-q", "-am", "Acme open"]);
    git(&["switch", "-q", "-"]);
    assert_eq!(
        fs::read_to_string(root.join(".shield/config.yml")).unwrap(),
        config
    );
    for agent in ["claude", "codex"] {
        for source in ["git switch acme-same", "git reset --hard", "git stash"] {
            let value = call(root, agent, source);
            assert_ne!(
                value["hookSpecificOutput"]["permissionDecision"],
                "ask",
                "{agent} {source}: {value}; fixture policy diff: {}",
                git(&["diff", "--", ".shield"])
            );
            assert_permitted(&value, agent);
        }
    }
    let ask = |source: &str| {
        let value = call(root, "claude", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "ask",
            "{source}: {value}"
        );
        assert!(reason(&value).contains("policy files"), "{value}");
        let value = call(root, "codex", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {value}"
        );
        assert!(reason(&value).contains("policy files"), "{value}");
    };
    for source in [
        "git switch acme-open",
        "git merge acme-open",
        "git reset --hard acme-open",
        "git pull",
    ] {
        ask(source);
    }
    // Shield could check these commits, so fetching first would not help.
    let value = call(root, "claude", "git merge acme-open");
    assert!(!value.to_string().contains("git fetch"), "{value}");
    // Staging other policy content is a policy-file write; once it is
    // committed, a reset to it asks.
    let open = git(&["rev-parse", "acme-open:.shield/config.yml"]);
    let staged = format!("git update-index --cacheinfo 100644,{open},.shield/config.yml");
    for agent in ["claude", "codex"] {
        let value = call(root, agent, &staged);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{agent}: {value}"
        );
    }
    git(&[
        "update-index",
        "--cacheinfo",
        &format!("100644,{open},.shield/config.yml"),
    ]);
    git(&["commit", "-q", "-m", "Acme staged"]);
    for source in ["git reset --hard", "git stash", "git checkout -f"] {
        ask(source);
    }
}

#[test]
fn protected_blocks_name_the_path_that_tripped_them() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for state in [".shield/state", ".shield/review"] {
        let value = call(
            root,
            "claude",
            &format!("cat acme.txt > {state}/state.json"),
        );
        assert_eq!(denial_decision(&value), "deny", "{value}");
        assert!(
            reason(&value).contains(&format!("`{state}/state.json` is protected runtime state")),
            "{value}"
        );
    }
}

#[test]
fn codex_patches_decide_every_changed_file_and_refuse_unknown_patch_text() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    let outside = assert_fs::TempDir::new().unwrap();
    let outside = outside.path().join("acme.txt");
    let outside = outside.to_str().unwrap();
    let patch = |body: &str| json!({"command":format!("*** Begin Patch\n{body}\n*** End Patch\n")});
    let blocked = tool(
        root,
        "codex",
        "apply_patch",
        &patch("*** Add File: valid.txt\n+Acme allowed\n*** Delete File: README.md"),
    );
    assert!(
        reason(&blocked).contains("Patch removal of `README.md`"),
        "{blocked}"
    );
    assert!(!reason(&blocked).contains("valid.txt"), "{blocked}");
    let decision = |value: &Value| {
        value["hookSpecificOutput"]["permissionDecision"]
            .as_str()
            .unwrap_or("permitted")
            .to_owned()
    };
    for (body, expected) in [
        ("*** Add File: .gitignore\n+node_modules/", "permitted"),
        (
            "*** Update File: src/app.js\n@@\n-old\n+new\n*** Add File: README.md\n+# Acme",
            "permitted",
        ),
        // One file outside approved folders blocks the whole patch.
        (
            &format!("*** Add File: README.md\n+# Acme\n*** Add File: {outside}\n+x"),
            "deny",
        ),
        ("*** Update File: .shield/config.yml\n@@\n-a\n+b", "deny"),
        (
            &format!("*** Update File: src/app.js\n*** Move to: {outside}\n@@\n-a\n+b"),
            "deny",
        ),
        // Deletion has no allow rule here, and Codex cannot prompt.
        ("*** Delete File: README.md", "deny"),
    ] {
        let value = tool(root, "codex", "apply_patch", &patch(body));
        assert_eq!(decision(&value), expected, "{body}: {value}");
    }
    for input in [
        json!({"command":"*** Add File: x\n+y"}),
        json!({"command":"*** Begin Patch\n*** Rename File: a\n*** End Patch"}),
        json!({"command":"*** Begin Patch\n*** Move to: b\n*** End Patch"}),
        patch("*** Add File: README.md\n+x"),
    ] {
        let mut input = input;
        if input["command"].as_str().unwrap().contains("README.md") {
            input["workdir"] = json!("/");
        }
        let value = tool(root, "codex", "apply_patch", &input);
        assert_eq!(decision(&value), "deny", "{input}: {value}");
    }
    assert_eq!(
        tool(root, "codex", "update_plan", &json!({"plan":[]})),
        json!({})
    );
    assert!(!root.join(".gitignore").exists());
}

#[test]
fn guarded_project_reads_preserve_location_evidence() {
    let (root, _) = fixture();
    for agent in ["codex", "claude"] {
        crate::review::operator::integrations::configure_fixture(
            root.path(),
            crate::cli::public::IntegrationChoice::agent(agent),
            crate::review::integrations::DefaultMode::AllowAsks,
        );
        for present in [false, true] {
            if present {
                fs::write(root.path().join("AGENTS.md"), "Acme instructions").unwrap();
            }
            for source in [
                "cat AGENTS.md",
                "if [ -f AGENTS.md ]; then cat AGENTS.md; fi",
                "ls -la && rg --files --hidden -g '!.git' && if [ -f AGENTS.md ]; then cat AGENTS.md; fi",
            ] {
                let value = call(root.path(), agent, source);
                if cfg!(windows) && agent == "codex" {
                    assert_unsupported_shell(&value);
                } else {
                    assert_ne!(
                        value["hookSpecificOutput"]["permissionDecision"], "deny",
                        "{agent} present={present} {source}: {value}"
                    );
                }
            }
            if present && cfg!(windows) && agent == "codex" {
                assert_permitted(
                    &call(root.path(), agent, "rg --no-config Acme AGENTS.md"),
                    agent,
                );
            }
        }
        for source in [
            "if [ -f ../AGENTS.md ]; then cat ../AGENTS.md; fi",
            "cd /; if [ -f AGENTS.md ]; then cat AGENTS.md; fi",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{agent} {source}: {value}"
            );
        }
        fs::remove_file(root.path().join("AGENTS.md")).unwrap();
    }
}

#[test]
fn unmet_requirements_ask_for_a_revised_request_not_a_rule() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    let input = json!({"url":"https://other.example.com/","prompt":"Summarize"});
    let value = tool(root, "claude", "WebFetch", &input);
    let text = reason(&value);
    assert!(
        text.starts_with("Shield: denied in this form; a revised request can pass."),
        "{text}"
    );
    assert!(
        text.contains("Fetch only https://docs.example.com"),
        "{text}"
    );
    assert!(!text.contains("policy_propose"), "{text}");
    // A rule's plain Deny still points to proposals.
    let value = call(root, "claude", "git reset --hard");
    assert!(reason(&value).contains("policy_propose"), "{value}");
}

/// Submits the proposal a refusal offers through the real MCP tool.
fn propose_offered(context: &review::Context, text: &str) -> Value {
    let start = text
        .find("policy_propose accepts change ")
        .unwrap_or_else(|| panic!("no proposal offered: {text}"))
        + "policy_propose accepts change ".len();
    let end = start + text[start..].find(" with agent_reason;").unwrap();
    let (change, entry) = text[start..end]
        .split_once(" and source_entry_id ")
        .unwrap_or((&text[start..end], ""));
    let mut arguments = json!({"change":serde_json::from_str::<Value>(change).unwrap()});
    if !entry.is_empty() {
        arguments["source_entry_id"] = json!(entry);
    }
    let mut mcp = context.clone();
    mcp.surface = "mcp".into();
    mcp.agent = Some("codex".into());
    mcp.connection_id = Some("acme".into());
    let proposed = review::mcp::call(
        &mcp,
        &review::mcp::Connection::new("acme".into()),
        "policy_propose",
        &arguments,
        &|| Ok(()),
    );
    assert!(
        proposed["data"]["proposal_id"].is_string(),
        "{arguments} -> {proposed}"
    );
    arguments
}

#[test]
fn refusals_offer_command_drafting_guidance_or_non_command_proposals() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    // Unmatched commands direct the agent to learn the grammar and draft a
    // reusable rule, with no complete command allowance to copy.
    let value = call(root, "codex", "git add acme.txt");
    let guidance = reason(&value);
    assert!(guidance.contains("suggestion_list"), "{guidance}");
    assert!(
        guidance.contains("Linked families with multiple observed variants")
            && guidance.contains("skill://shield/custom-rules/SKILL.md"),
        "{guidance}"
    );
    // rule_add takes no source_entry_id; only policy_propose links the request.
    assert!(
        guidance.contains("policy_propose and source_entry_id"),
        "{guidance}"
    );
    assert!(!guidance.contains("with change {"), "{guidance}");
    // A path outside the project: the folder it needs.
    let scoped = assert_fs::TempDir::new().unwrap();
    let context = working_files::scoped_project(scoped.path());
    let root = Path::new(&context.project_root);
    let outside = assert_fs::TempDir::new().unwrap();
    std::fs::write(outside.path().join("notes.txt"), "acme").unwrap();
    let file = outside.path().join("notes.txt");
    let value = unscoped_shell(root, "codex", &format!("cat '{}'", file.display()));
    let text = reason(&value);
    assert!(
        text.contains("is outside the location required by the rule"),
        "{text}"
    );
    let arguments = propose_offered(&context, text);
    assert_eq!(arguments["change"]["kind"], "access_path_add");
    assert_eq!(arguments["change"]["access"], "read");
    assert_eq!(
        arguments["change"]["path"],
        json!(outside.path().canonicalize().unwrap())
    );
    let value = without_working_files(
        root,
        "claude",
        &json!({"kind":"file","action":"write","path":outside.path().join("new/out.txt"),"recursive":false}),
    );
    let arguments = propose_offered(&context, reason(&value));
    assert_eq!(arguments["change"]["access"], "write");
    // Unmatched web requests: a search rule, or a rule for the fetched host.
    let bare = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"rules":[],"kind":"custom","capabilities":["structured-rules-v1"]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let web = review::mcp::initialize_fixture(bare.path(), &bundle);
    let project = Path::new(&web.project_root);
    let value = tool(
        project,
        "codex",
        "webrun",
        &json!({"search_query":[{"q":"acme"}]}),
    );
    let arguments = propose_offered(&web, reason(&value));
    assert_eq!(arguments["change"]["rule"]["id"], "allow-web-search");
    // A shell download that asks for its fetch offers the same host rule.
    let value = unscoped_shell(
        project,
        "codex",
        "curl -fsS https://registry.example.com/catalog.json",
    );
    let arguments = propose_offered(&web, reason(&value));
    assert_eq!(
        arguments["change"]["rule"]["conditions"]["url"],
        json!({"schemes":["http","https"],"hosts":["example.com"],"subdomains":true})
    );
    // An explicit deny rule stays a refusal without a ready-made override.
    let value = call(root, "codex", "git reset --hard");
    assert!(!reason(&value).contains("policy_propose with"), "{value}");
}

#[test]
fn an_allow_asks_default_mode_is_quiet_and_keeps_session_suggestions() {
    let (root, context) = fixture();
    review::operator::integrations::configure_fixture(
        root.path(),
        crate::cli::public::IntegrationChoice::agent("codex"),
        crate::review::integrations::DefaultMode::AllowAsks,
    );
    let project = Path::new(&context.project_root);
    for _ in 0..3 {
        let value = call(project, "codex", "node --version");
        assert_eq!(
            value,
            json!({"hookSpecificOutput":{"hookEventName":"PreToolUse"}})
        );
    }
    let listed = review::mcp::call(
        &context,
        &review::mcp::Connection::new("fallback-suggestions".into()),
        "suggestion_list",
        &json!({"session_id":"acme-session"}),
        &|| Ok(()),
    );
    let requests = listed["data"]["requests"].as_array().unwrap();
    assert!(
        requests
            .iter()
            .any(|row| row["command"] == "node --version"),
        "{listed}"
    );
}

#[test]
fn interpreter_review_explains_why_an_allowed_argv_still_asks() {
    let root = argv_fixture("node", "allow");
    let value = call(root.path(), "codex", "node scripts/generate.mjs");
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    if cfg!(windows) {
        // PowerShell running a script Shield cannot read is refused whole.
        assert_unsupported_shell(&value);
        return;
    }
    let message = reason(&value);
    assert!(message.contains("approval required"), "{value}");
    assert!(message.contains("cannot inspect the code"), "{value}");
    assert!(message.contains("arguments match an Allow rule"), "{value}");
    assert!(
        message.contains("review a bounded rule with trust_execution"),
        "{value}"
    );
    assert!(message.contains("request one-time approval"), "{value}");
    assert!(!message.contains("exact-request rule"), "{value}");
    assert!(!message.contains("policy_propose"), "{value}");
}

#[cfg(unix)]
#[test]
fn compound_interpreter_guidance_matches_native_hooks_and_policy_evaluate() {
    let script = "node scripts/check.mjs";
    let compound = "node scripts/check.mjs || git status --short";
    for trust in [true, false] {
        let root = assert_fs::TempDir::new().unwrap();
        let mut script_rule = json!({"id":"fixture-script","decision":"allow",
            "conditions":{"domain":"argv","executable":"node","cwd":{"within":{"root":"project"}},
                "arguments":{"kind":"exact","values":["scripts/check.mjs"]}}});
        if trust {
            script_rule["trust_execution"] = json!(true);
        }
        let rules = crate::policy::rules::document(&[
            script_rule,
            json!({"id":"fixture-status","decision":"allow","conditions":{"domain":"argv",
                "executable":"git","arguments":{"kind":"exact","values":["status","--short"]}}}),
        ])
        .unwrap()
        .to_string();
        let bundle = Bundle::capture(
            "schema_version: 1\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        let context = review::mcp::initialize_fixture(root.path(), &bundle);
        for agent in ["claude", "codex"] {
            let standalone = call(root.path(), agent, script);
            let reply = call(root.path(), agent, compound);
            let agent_message = if agent == "claude" {
                assert_eq!(denial_decision(&reply), "ask", "{reply}");
                reply["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{reply}"))
            } else {
                assert_eq!(denial_decision(&reply), "deny", "{reply}");
                reason(&reply)
            };
            assert!(reason(&reply).contains("approval required"), "{reply}");
            assert_eq!(
                reason(&reply).contains("allowed on its own under this policy"),
                trust,
                "{reply}"
            );
            assert_eq!(
                agent_message.contains("Run it as a separate command"),
                trust,
                "{reply}"
            );
            if trust {
                assert_permitted(&standalone, agent);
            } else {
                assert!(
                    reason(&standalone).contains("cannot inspect the code"),
                    "{standalone}"
                );
                assert!(
                    agent_message.contains("review a bounded rule with trust_execution"),
                    "{reply}"
                );
            }
        }
        let diagnostic = review::mcp::call(
            &context,
            &review::mcp::Connection::new("fixture-preview".into()),
            "policy_evaluate",
            &json!({"input":{"kind":"shell","source":compound,"dialect":"bash","dialect_version":null,
                "original_input":{"command":compound}},"context":{"cwd":context.project_root,"environment":null}}),
            &|| Ok(()),
        );
        assert_eq!(diagnostic["data"]["decision"], "ask", "{diagnostic}");
        let action = diagnostic["data"]["next_action"].as_str();
        if trust {
            let action = action.unwrap_or_else(|| panic!("{diagnostic}"));
            assert!(
                action.contains(script) && action.contains("allowed on its own"),
                "{action}"
            );
            assert!(action.contains("Run it as a separate command"), "{action}");
        } else {
            assert!(action.is_none(), "{diagnostic}");
            assert!(
                diagnostic["data"]["guidance"][0]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("cannot inspect the code")),
                "{diagnostic}"
            );
        }
    }
}

// The hook reports the environment that an environment requirement needs; a
// preview without one names that dependency instead of contradicting the hook.
#[cfg(unix)]
#[test]
fn trusted_pipeline_stage_and_environment_preview_match_native_hooks() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = crate::policy::rules::document(&[
        json!({"id":"fixture-build","decision":"allow","trust_execution":true,
            "conditions":{"domain":"argv","executable":"node","cwd":{"within":{"root":"project"}},
                "arguments":{"kind":"exact","values":["scripts/build.mjs"]}},
            "requirements":{"environment":{"unset_or_empty":["NODE_OPTIONS"]}},
            "on_unmet":{"decision":"ask"}}),
        json!({"id":"fixture-status","decision":"allow","conditions":{"domain":"argv",
            "executable":"git","arguments":{"kind":"exact","values":["status","--short"]}}}),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    for agent in ["claude", "codex"] {
        for source in [
            "node scripts/build.mjs",
            "node scripts/build.mjs | git status --short",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
    }
    let preview = |environment: Value| {
        review::mcp::call(
            &context,
            &review::mcp::Connection::new("fixture-preview".into()),
            "policy_evaluate",
            &json!({"input":{"kind":"shell","source":"node scripts/build.mjs","dialect":"bash",
                "dialect_version":null,"original_input":{"command":"node scripts/build.mjs"}},
                "context":{"cwd":context.project_root,"environment":environment}}),
            &|| Ok(()),
        )
    };
    assert_eq!(preview(json!({}))["data"]["decision"], "allow");
    let unreported = preview(Value::Null);
    assert_eq!(unreported["data"]["decision"], "ask", "{unreported}");
    let message = unreported["data"]["guidance"][0]["message"]
        .as_str()
        .unwrap_or_default();
    for fragment in ["`NODE_OPTIONS`", "reported no environment"] {
        assert!(message.contains(fragment), "{unreported}");
    }
    assert!(!message.contains("cannot inspect"), "{unreported}");
}

#[cfg(unix)]
#[test]
fn trusted_wildcards_in_a_list_pass_native_hooks_as_the_files_they_list() {
    let root = assert_fs::TempDir::new().unwrap();
    let project = root.path().canonicalize().unwrap();
    fs::create_dir(project.join("tests")).unwrap();
    for file in ["tests/first.test.mjs", "tests/second.test.mjs"] {
        fs::write(project.join(file), "").unwrap();
    }
    let grammar = json!({"kind":"options","prefix":["--test"],"flags":[],"values":[],
        "operands":{"match":{"regex":r"^[a-z/]+[.]test[.]mjs$"},"min":1,"max":8}});
    let rules = crate::policy::rules::document(&[
        json!({"id":"project-tests","decision":"allow","trust_execution":true,
            "conditions":{"domain":"argv","executable":"node","arguments":grammar,
                "cwd":{"within":{"root":"project"}}},
            "requirements":{"environment":{"unset_or_empty":["NODE_OPTIONS"]},
                "argument_paths":{"grammar":grammar,
                    "operands":{"kind":"file","path":{"within":{"root":"project"}}}}},
            "on_unmet":{"decision":"ask"}}),
        json!({"id":"fixture-status","decision":"allow","conditions":{"domain":"argv",
            "executable":"git","arguments":{"kind":"exact","values":["status","--short"]}}}),
        json!({"id":"fixture-add","decision":"allow","conditions":{"domain":"argv",
            "executable":"touch","arguments":{"kind":"exact","values":["tests/third.test.mjs"]}}}),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(&project, &bundle);
    let wildcard = "node --test tests/*.test.mjs";
    for agent in ["claude", "codex"] {
        for source in [
            format!("cd {} && {wildcard}", project.display()),
            format!("git status --short; {wildcard}"),
        ] {
            assert_permitted(&call(&project, agent, &source), agent);
        }
        let changed = call(
            &project,
            agent,
            &format!("touch tests/third.test.mjs && {wildcard}"),
        );
        let shown = changed.to_string();
        for fragment in [
            "`tests/*.test.mjs`",
            "an earlier `touch` in this request may change before the command runs",
        ] {
            assert!(shown.contains(fragment), "{agent}: {changed}");
        }
    }
}

#[test]
fn command_environment_passes_native_hooks_and_keeps_protected_state() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = crate::policy::rules::document(&[
        json!({
            "id":"fixture-command","decision":"allow",
            "conditions":{"domain":"argv","executable":"acme",
                "arguments":{"kind":"exact","values":["inspect"]}},
            "requirements":{"command_environment":{
                "ACME_MODE":{"exact":"fixture"},
                "ACME_REGISTRY":{"within":{"root":"read"}}
            }},
            "on_unmet":{"decision":"ask"}
        }),
        json!({
            "id":"fixture-list","decision":"allow",
            "conditions":{"domain":"argv","executable":"acme",
                "arguments":{"kind":"exact","values":["list"]}}
        }),
    ])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    fs::create_dir(root.path().join("fixtures")).unwrap();
    // A transparent assignment passes with its command and keeps the
    // protected-path check on its value.
    for agent in ["claude", POSIX_AGENT] {
        for launcher in ["", "env ", "env -u HOME "] {
            let source = format!("{launcher}ACME_CACHE=fixtures acme list");
            assert_permitted(&call(root.path(), agent, &source), agent);
            let protected = format!("{launcher}ACME_CACHE=.shield/config.yml acme list");
            let reply = call(root.path(), agent, &protected);
            assert_eq!(denial_decision(&reply), "deny", "{protected}: {reply}");
            assert!(reason(&reply).contains("protected path"), "{reply}");
        }
        // With -C the child resolves a relative value from another folder,
        // so a value reaching protected state from there is refused too.
        let protected = "env -C fixtures/deep ACME_CACHE=../../.shield/config.yml acme list";
        let reply = call(root.path(), agent, protected);
        assert_eq!(denial_decision(&reply), "deny", "{protected}: {reply}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(".shield/config.yml", root.path().join("linked")).unwrap();
    for agent in ["claude", POSIX_AGENT] {
        for launcher in ["", "env "] {
            let source = format!("{launcher}ACME_MODE=fixture ACME_REGISTRY=fixtures acme inspect");
            assert_permitted(&call(root.path(), agent, &source), agent);
            let protected = format!("{source} > .shield/config.yml");
            let reply = call(root.path(), agent, &protected);
            assert_eq!(denial_decision(&reply), "deny", "{reply}");
            assert!(reason(&reply).contains("protected path"), "{reply}");
            let paths = std::iter::once(".shield/config.yml").chain(cfg!(unix).then_some("linked"));
            for path in paths {
                let protected = format!("{launcher}ACME_REGISTRY={path} acme inspect");
                let reply = call(root.path(), agent, &protected);
                assert_eq!(denial_decision(&reply), "deny", "{protected}: {reply}");
                assert!(reason(&reply).contains("protected path"), "{reply}");
            }
        }
    }
}

#[test]
fn trusted_execution_passes_the_native_hooks_without_publishing_a_prefix() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = crate::policy::rules::document(&[json!({
        "id":"python-suite", "decision":"allow", "trust_execution":true,
        "conditions":{"domain":"argv", "executable":"python3",
            "arguments":{"kind":"exact","values":["-I","-m","unittest"]},
            "cwd":{"within":{"root":"project"}}},
        "requirements":{"environment":{"unset_or_empty":["ACME_TEST_PRELOAD"]}},
        "on_unmet":{"decision":"ask"}
    })])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    for agent in ["claude", POSIX_AGENT] {
        assert_permitted(&call(root.path(), agent, "python3 -I -m unittest"), agent);
    }
    assert!(!root.path().join(".codex/rules/shield.rules").exists());
}

#[test]
#[cfg(target_os = "macos")]
fn codex_blocks_explicit_bash_with_unverified_startup_environment() {
    let root = assert_fs::TempDir::new().unwrap();
    let project = root.path().canonicalize().unwrap();
    fs::create_dir(project.join("scripts")).unwrap();
    fs::write(project.join("scripts/probe.test.mjs"), "").unwrap();
    fs::write(project.join("scripts/seed.mjs"), "").unwrap();
    let grammar = json!({"kind":"options","prefix":["--test"],"flags":[],"values":[],
        "operands":{"match":{"regex":r"^[a-z/]+[.]test[.]mjs$"},"min":1,"max":1}});
    let rules = crate::policy::rules::document(&[json!({
        "id":"project-tests", "decision":"allow", "trust_execution":true,
        "conditions":{"domain":"argv", "executable":"node", "arguments":grammar,
            "cwd":{"within":{"root":"project"}}},
        "requirements":{"environment":{"unset_or_empty":["NODE_OPTIONS"]},
            "argument_paths":{"grammar":grammar,"operands":{"kind":"file","path":{"within":{"root":"project"}}}}},
        "on_unmet":{"decision":"ask"}
    })])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(&project, &bundle);
    assert_permitted(
        &call(&project, "codex", "node --test scripts/probe.test.mjs"),
        "codex",
    );
    for (command, detail) in [
        ("node scripts/seed.mjs --check", "approval"),
        (
            "node --test scripts/probe.test.mjs > .shield/config.yml",
            "protected path",
        ),
    ] {
        let reply = call(&project, "codex", command);
        assert_eq!(denial_decision(&reply), "deny", "{command}: {reply}");
        assert!(reason(&reply).contains(detail), "{command}: {reply}");
    }

    for shell in ["/bin/bash", "./bin/bash"] {
        let input = json!({"command":"node --test scripts/probe.test.mjs",
            "shell":shell,"login":false,"workdir":project});
        let reply = tool(&project, "codex", "Bash", &input);
        assert_unsupported_shell(&reply);
        assert!(
            reply["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .is_some_and(|message| message.contains("(unsupported-shell)")),
            "{reply}"
        );
    }
}

#[test]
fn trusted_project_node_tests_pass_the_codex_hook_with_the_generated_prefix() {
    let root = assert_fs::TempDir::new().unwrap();
    std::fs::write(root.path().join("probe.test.mjs"), "").unwrap();
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["agent-outputs-v1","argument-rules-v1","project-node-tests-v1","structured-rules-v1"],
        "rules":[{"id":"project-tests","decision":"allow",
            "agents":{"codex":{"prefixes":[["node","--test"]],"trust_project_node_tests":true}},
            "conditions":{"domain":"argv","executable":"node","arguments":{"kind":"prefix","values":["--test"]}}}]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    let snapshot = crate::runtime::Project::open(root.path())
        .unwrap()
        .snapshot()
        .unwrap();
    let codex = crate::agents::find("codex").unwrap();
    let prefix = codex.prefix_rules(snapshot.codex_prefixes()).unwrap();
    std::fs::create_dir_all(root.path().join(".codex/rules")).unwrap();
    std::fs::write(root.path().join(".codex/rules/shield.rules"), &prefix).unwrap();
    assert!(
        prefix.contains(r#"pattern = ["node", "--test"]"#),
        "{prefix}"
    );
    assert_permitted(
        &call(
            root.path(),
            "codex",
            "node --test --test-concurrency=1 probe.test.mjs",
        ),
        "codex",
    );
    let preload = call(
        root.path(),
        "codex",
        "node --test --import=probe.test.mjs probe.test.mjs",
    );
    assert_eq!(
        preload["hookSpecificOutput"]["permissionDecision"], "deny",
        "{preload}"
    );
}

#[test]
fn trusted_project_node_scripts_pass_the_codex_hook_only_for_allowed_vm_operations() {
    let root = assert_fs::TempDir::new().unwrap();
    let project = root.path();
    let controllers = project.join("tools/vms");
    std::fs::create_dir_all(&controllers).unwrap();
    let linux = "tools/vms/linux-vm.mjs";
    let windows = "tools/vms/windows-vm.mjs";
    for script in [linux, windows] {
        std::fs::write(project.join(script), "throw new Error('analysis only');").unwrap();
    }
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["agent-outputs-v1","argument-rules-v1","location-v1","project-node-scripts-v1","regex-v1","structured-rules-v1"],
        "rules":[
            {"id":"linux-upload","decision":"allow",
             "agents":{"codex":{"prefixes":[["node",linux]],"trust_project_node_scripts":true}},
             "conditions":{"domain":"argv","executable":"node","cwd":{"exact":{"root":"project"}},
                "arguments":{"kind":"sequence","prefix":[linux,"copy-file",{"regex":".+"},{"regex":"workspace/[a-z]+\\.sh"}],"rest":{"kind":"none"}}}},
            {"id":"windows-run","decision":"allow",
             "agents":{"codex":{"prefixes":[["node",windows]],"trust_project_node_scripts":true}},
             "conditions":{"domain":"argv","executable":"node","cwd":{"exact":{"root":"project"}},
                "arguments":{"kind":"sequence","prefix":[windows,{"one_of":["run","run-build"]},{"regex":"workspace/[a-z]+\\.ps1"}],"rest":{"kind":"none"}}}},
            {"id":"unrecognized-controller-call","decision":"ask",
             "conditions":{"domain":"argv","executable":"node","arguments":{"kind":"prefix","values":[{"one_of":[linux,windows]}]}}},
            {"id":"untrusted-allow","decision":"allow",
             "conditions":{"domain":"argv","executable":"node","arguments":{"kind":"exact","values":[linux,"status"]}}},
            {"id":"explicit-deny","decision":"deny",
             "conditions":{"domain":"argv","executable":"node","arguments":{"kind":"exact","values":[windows,"run","workspace/blocked.ps1"]}}}
        ]
    }).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(project, &bundle);
    let snapshot = crate::runtime::Project::open(project)
        .unwrap()
        .snapshot()
        .unwrap();
    let codex = crate::agents::find("codex").unwrap();
    let prefix = codex.prefix_rules(snapshot.codex_prefixes()).unwrap();
    std::fs::create_dir_all(project.join(".codex/rules")).unwrap();
    std::fs::write(project.join(".codex/rules/shield.rules"), &prefix).unwrap();
    for script in [linux, windows] {
        assert!(
            prefix.contains(&format!(r#"pattern = ["node", "{script}"]"#)),
            "{prefix}"
        );
    }

    let upload = format!("node {linux} copy-file probe.sh workspace/probe.sh");
    let run = format!("node {windows} run-build workspace/probe.ps1");
    for source in [&upload, &run] {
        assert_permitted(&call(project, "codex", source), "codex");
    }
    for source in [
        format!("{upload} extra"),
        format!("{upload} > out.txt"),
        format!("{upload} && {run}"),
        format!("NODE_OPTIONS=--require=probe.cjs {upload}"),
        format!("node {linux} copy-file probe.sh workspace/../probe.sh"),
        format!("node {linux} status"),
        format!("node {windows} run workspace/blocked.ps1"),
    ] {
        let result = call(project, "codex", &source);
        assert_eq!(
            result["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {result}"
        );
    }
    std::fs::remove_file(project.join(windows)).unwrap();
    let missing = call(project, "codex", &run);
    assert_eq!(
        missing["hookSpecificOutput"]["permissionDecision"], "deny",
        "{missing}"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(project.join(linux), project.join(windows)).unwrap();
        let symlink = call(project, "codex", &run);
        assert_eq!(
            symlink["hookSpecificOutput"]["permissionDecision"], "deny",
            "{symlink}"
        );
    }
}

#[test]
fn a_command_a_registry_pack_covers_proposes_that_pack() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    review::observations::retain_release(&context, "main", "canonic/git@0.4.1");
    for source in ["git push", "git add acme.txt"] {
        let text = reason(&call(root, "codex", source)).to_owned();
        let start = text.find("base arguments ").unwrap() + "base arguments ".len();
        let end = start + text[start..].find(" with selected settings").unwrap();
        let arguments: Value = serde_json::from_str(&text[start..end]).unwrap();
        assert_eq!(arguments, json!({"reference":"main/canonic/git"}), "{text}");
        assert!(text.contains("pack_info"), "{text}");
    }
    // Other commands get drafting guidance instead of a command rule payload.
    let text = reason(&call(root, "codex", "node --version")).to_owned();
    assert!(text.contains("suggestion_list"), "{text}");
    assert!(!text.contains(r#""kind":"rule_add""#), "{text}");
}

#[test]
fn large_completions_are_read_and_oversized_pre_tool_calls_stay_blocked() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    // A Shield MCP response larger than the old 64 KiB limit completes normally.
    let post = json!({"hook_event_name":"PostToolUse","tool_name":"mcp__shield__pack_info",
        "tool_use_id":"acme-info","session_id":"acme-session","cwd":root,
        "tool_input":{"reference":"main/canonic/git"},
        "tool_response":{"content":[{"type":"text","text":"x".repeat(200_000)}]}});
    let bytes = serde_json::to_vec(&post).unwrap();
    let (read, oversized) = read_input(&mut bytes.as_slice());
    assert!(oversized.is_none());
    assert_eq!(
        translate_for(root, "codex", Event::Completed, &read.unwrap()),
        json!({})
    );
    // Past the limit, only a completion that never names PreToolUse is let go.
    let padding = "x".repeat(MAX_HOOK_INPUT);
    let completion = format!(r#"{{"hook_event_name":"PostToolUse","tool_response":"{padding}"}}"#);
    let (_, oversized) = read_input(&mut completion.as_bytes());
    assert!(!oversized.unwrap().names_pre);
    // The event name may sit anywhere, even split across reads after the limit.
    for pre in [
        format!(r#"{{"hook_event_name":"PreToolUse","tool_input":"{padding}"}}"#),
        format!(r#"{{"tool_input":"{padding}","hook_event_name":"PreToolUse"}}"#),
        format!(
            r#"{{"tool_input":"{padding}{}","hook_event_name":"PreToolUse"}}"#,
            "y".repeat(65_530)
        ),
    ] {
        let (_, oversized) = read_input(&mut pre.as_bytes());
        assert!(oversized.unwrap().names_pre);
    }
}

#[test]
fn outside_paths_are_named_and_broad_folders_are_never_proposed() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let context = working_files::scoped_project(fixture.path());
    let root = Path::new(&context.project_root);
    // In a compound command, the refused command's outside path is named.
    let value = call(root, "codex", "printf acme; cat /acme-missing.md");
    let text = reason(&value);
    if cfg!(windows) {
        assert_unsupported_shell(&value);
    } else {
        assert!(text.contains("`/acme-missing.md` is outside"), "{text}");
    }
    // `/`, and folders holding the project, are too broad to offer.
    assert!(!text.contains("policy_propose with"), "{text}");
    if !cfg!(windows) {
        assert!(text.contains("do not propose it"), "{text}");
    }
    let value = unscoped_shell(root, "codex", "cat ../acme.txt");
    let text = reason(&value);
    assert!(text.contains("is outside"), "{text}");
    assert!(!text.contains("policy_propose with"), "{text}");
    // A redirection's target is named like a command's argument.
    let scratch = assert_fs::TempDir::new().unwrap();
    let pid = scratch.path().join("acme.pid");
    for agent in ["claude", "codex"] {
        for source in [
            format!("echo x > '{}'", pid.display()),
            format!("(acme serve & echo $! > '{}'; )", pid.display()),
        ] {
            let value = unscoped_shell(root, agent, &source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{agent}: {source}: {value}"
            );
            let text = reason(&value);
            assert!(
                text.contains("acme.pid` is outside"),
                "{agent}: {source}: {text}"
            );
        }
    }
}

#[test]
fn grep_glob_rewrite_quotes_only_the_filter_value() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/example.ts"), "0.0.0.0\n").unwrap();
    fs::write(root.join("--include=example.ts"), "").unwrap();
    let rules = crate::policy::rules::document(&[json!({
        "id":"read-grep","decision":"allow",
        "conditions":{"domain":"argv","executable":"grep","arguments":{"kind":"any"}},
        "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
        "on_unmet":{"decision":"deny","message":"Search approved paths."}
    })])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: custom.json\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root, &bundle);

    let value = call(
        root,
        "claude",
        r#"grep -rn "0.0.0.0" src --include=*.ts -l"#,
    );
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    let text = reason(&value);
    assert!(text.contains("unquoted grep wildcard"), "{text}");
    assert!(text.contains("--include='*.ts'"), "{text}");
    let user = value["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(user.starts_with("Shield: rewrite needed."), "{user}");
    assert_permitted(
        &call(
            root,
            "claude",
            r#"grep -rn "0.0.0.0" src --include='*.ts' -l"#,
        ),
        "claude",
    );
    // A filter that matches no file reaches grep as written, also beside other
    // commands that only read.
    for source in [
        "grep -rn acme src --include=*.rs",
        "grep -rn acme src --include=*.rs | grep -v example",
        "grep -rnE 'acme|example' src --include=*.rs --include=*.mjs | grep -v dist | grep acme",
        "grep -rn acme src --include=*.rs 2>/dev/null | grep acme",
        "grep -rn acme src --include=*.rs && grep -rn acme src --include=*.mjs",
        "cd src && grep -rn acme . --include=*.rs | grep acme",
        "for word in acme example; do grep -rn \"$word\" src --include=*.rs; done",
    ] {
        let value = call(root, "claude", source);
        assert!(!value.to_string().contains("wildcard"), "{source}: {value}");
        assert_permitted(&value, "claude");
    }
    // A stage that may change files can create the name the filter matches.
    let value = call(
        root,
        "claude",
        "grep -rn acme src --include=*.rs | tee src/new.rs",
    );
    assert!(reason(&value).contains("unquoted grep wildcard"), "{value}");
    // Every filter is quoted, also after a command that may change files.
    let value = call(
        root,
        "claude",
        "touch src/new.ts; grep -rn acme src --include=*.ts --exclude-dir=dist* -l",
    );
    let text = reason(&value);
    assert!(
        text.contains("`--include='*.ts' --exclude-dir='dist*'`"),
        "{text}"
    );
    // With an unlisted path beside the filter, the path is what to fix.
    let value = call(
        root,
        "claude",
        "touch src/new.ts; grep -n acme --include=*.ts src/*",
    );
    let text = reason(&value);
    assert!(text.contains("shell wildcard `src/*`"), "{text}");
    assert!(text.contains("or name the files"), "{text}");

    let value = call(
        root,
        "claude",
        r#"grep -rn "$(printf acme)" src --include=*.ts"#,
    );
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        !reason(&value).contains("unquoted grep wildcard"),
        "{value}"
    );
    // After `--` the pattern is a search operand: the shell's expansion is
    // what grep searches for, decided like any project read.
    assert_permitted(
        &call(root, "claude", "grep -r -- --include=*.ts src"),
        "claude",
    );

    let outside = assert_fs::TempDir::new().unwrap();
    let value = call(
        root,
        "claude",
        &format!(
            "grep -r --include='*.ts' acme '{}'",
            outside.path().display()
        ),
    );
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
    // A denied wildcard names itself, and its explicit path names the folder.
    // An unquoted Windows path holds backslashes, which Bash reads as escapes.
    if cfg!(unix) {
        let folder = outside.path().display();
        // The fixture is itself temporary, so only an unscoped call cannot list it.
        let source = format!("grep -n acme {folder}/*");
        let value = unscoped_shell(root, "claude", &source);
        let text = reason(&value);
        assert!(
            text.contains(&format!("shell wildcard `{folder}/*`")),
            "{text}"
        );
        for source in [source, format!("grep -n acme {folder}/acme.txt")] {
            let value = call(root, "claude", &source);
            let text = reason(&value);
            assert!(text.contains("is outside"), "{text}");
        }
    }
}

#[test]
fn a_denial_of_words_shield_cannot_resolve_asks_for_literal_paths() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        let value = call(root, agent, "cat \"$ACME_TARGET\"");
        assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "deny");
        let text = reason(&value);
        if cfg!(windows) && agent == "codex" {
            assert!(
                text.starts_with("Shield: refused this shell dialect"),
                "{text}"
            );
            assert!(text.contains("Use supported file tools"), "{text}");
        } else {
            assert!(text.starts_with("Shield: rewrite this request"), "{text}");
            assert!(text.contains("`cat \"$ACME_TARGET\"`"), "{text}");
            assert!(
                text.contains("uses the shell variable `$ACME_TARGET`"),
                "{text}"
            );
            assert!(text.contains("supply it as a quoted literal"), "{text}");
        }
        assert!(!text.contains("access_path_add"), "{text}");
    }
}

#[test]
fn a_catch_all_denial_of_an_outside_read_names_the_path() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    // Loop words resolve, so each read is decided and the outside one is named.
    let value = call(
        root,
        "codex",
        "for p in /AGENTS.md /acme/AGENTS.md; do head \"$p\"; done",
    );
    let text = reason(&value);
    if cfg!(windows) {
        assert_unsupported_shell(&value);
    } else {
        assert!(text.contains("`/AGENTS.md` is outside"), "{text}");
        assert!(text.contains("do not propose it"), "{text}");
    }
    assert!(!text.contains("access_path_add"), "{text}");
}

#[test]
fn codex_prefix_covered_asks_block_even_under_the_allow_asks_default_mode() {
    use crate::{
        cli::public::IntegrationChoice,
        review::{integrations::DefaultMode, operator::integrations},
    };
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["agent-outputs-v1","argument-rules-v1","structured-rules-v1"],
        "rules":[{"id":"logs","decision":"allow","agents":{"codex":{"prefixes":[["git","log"]]}},
            "conditions":{"domain":"argv","executable":"git","arguments":{"kind":"options","prefix":["log"],"flags":[],"values":[],"operands":false}}}]}).to_string();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    review::mcp::initialize_fixture(root.path(), &bundle);
    integrations::configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    assert_permitted(&call(root.path(), "codex", "git log"), "codex");
    // A known metadata option isolates policy Ask from unknown-output protection;
    // it is undeclared by this policy, and Codex would run it unsandboxed.
    let covered = call(root.path(), "codex", "git log --oneline");
    assert_eq!(
        covered["hookSpecificOutput"]["permissionDecision"], "deny",
        "{covered}"
    );
    // Codex skips its sandbox when every part of a chain matches a prefix.
    for chain in [
        "git log && git log --oneline",
        "git log --oneline | git log",
    ] {
        let covered = call(root.path(), "codex", chain);
        assert_eq!(
            covered["hookSpecificOutput"]["permissionDecision"], "deny",
            "{chain}: {covered}"
        );
    }
    // An Ask no Shield prefix covers still follows the configured default mode:
    // an uncovered part, a wrapper or an embedded script keeps Codex's sandbox.
    for sandboxed in [
        "git status",
        "git log --oneline && git status",
        "nice git log --oneline",
        "bash -c 'git log --oneline'",
    ] {
        let reply = call(root.path(), "codex", sandboxed);
        if cfg!(windows) && sandboxed != "git status" {
            assert_eq!(reply["hookSpecificOutput"]["permissionDecision"], "deny");
            assert!(reason(&reply).contains("shell dialect"), "{reply}");
        } else {
            assert_permitted(&reply, "codex");
        }
    }
    // The agent is told why the allowing default mode did not apply.
    assert!(
        covered.to_string().contains("outside its sandbox"),
        "{covered}"
    );

    // A prefix rules file other than the one this policy writes may cover any
    // command, so every Ask blocks until it is repaired.
    let path = root.path().join(".codex/rules/shield.rules");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "prefix_rule(pattern = [\"acme\"], decision = \"allow\")\n",
    )
    .unwrap();
    let drifted = call(root.path(), "codex", "git status");
    assert_eq!(
        drifted["hookSpecificOutput"]["permissionDecision"], "deny",
        "{drifted}"
    );
    let prefixes = crate::runtime::Project::open(root.path())
        .unwrap()
        .snapshot()
        .unwrap()
        .codex_prefixes()
        .to_vec();
    let codex = crate::agents::find("codex").unwrap();
    std::fs::write(&path, codex.prefix_rules(&prefixes).unwrap()).unwrap();
    assert_permitted(&call(root.path(), "codex", "git status"), "codex");
}

fn settings_fixture(executable: &str) -> assert_fs::TempDir {
    let root = argv_fixture(executable, "allow");
    fs::create_dir_all(root.path().join("src")).unwrap();
    fs::create_dir_all(root.path().join(".codex")).unwrap();
    fs::write(root.path().join("src/main.rs"), "fn main() {}").unwrap();
    fs::write(root.path().join(".mcp.json"), "{}").unwrap();
    fs::write(root.path().join(".codex/hooks.json"), "{}").unwrap();
    root
}

#[test]
fn git_issue_244_metadata_and_scoped_content_with_explicit_repository() {
    let root = settings_fixture("git");
    let cwd = root.path();
    let git = |arguments: &[&str]| {
        let output = crate::test_support::git()
            .current_dir(cwd)
            .env("GIT_AUTHOR_DATE", "2026-11-10T12:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-11-10T12:00:00Z")
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-q", "--separate-git-dir=git-data", "."]);
    let layout = ["--git-dir=git-data", "--work-tree=."];
    let real = |arguments: &[&str]| git(&[layout.as_slice(), arguments].concat());
    real(&["config", "user.name", "Acme Author"]);
    real(&["config", "user.email", "author@example.com"]);
    real(&["add", "--", ".mcp.json", "src/main.rs"]);
    real(&["commit", "-qm", "Acme fixture"]);
    real(&["rm", "-q", "--", ".mcp.json"]);
    real(&["commit", "-qm", "Remove fixture data"]);
    deny_fixture_reads(cwd, &[".mcp.json"]);

    let format = "%H%x1f%at%x1f%ct%x1f%aN%x1f%aE%x1f%cn%x1f%ce%x1f%s";
    let log = format!(
        "git --git-dir=git-data --work-tree=. log --all --since-as-filter=2026-10-20 --format='{format}'"
    );
    let author = "git --git-dir=git-data --work-tree=. var GIT_AUTHOR_IDENT";
    assert!(real(&["var", "GIT_AUTHOR_IDENT"]).contains("Acme Author"));
    assert!(
        real(&[
            "log",
            "--all",
            "--since-as-filter=2026-10-20",
            &format!("--format={format}")
        ])
        .contains("Remove fixture data")
    );
    for shell in [
        log.as_str(),
        author,
        "git --work-tree . --git-dir git-data log --since-as-filter 2026-10-20 --oneline",
        "git --git-dir=git-data --work-tree=. log --name-only -- .mcp.json",
        "git --git-dir=git-data --work-tree=. log --oneline --follow -- .mcp.json",
        "git --git-dir=git-data --work-tree=. log -S needle --oneline -- src",
        "git --git-dir=git-data --work-tree=. cat-file -t HEAD~:.mcp.json",
        "git --git-dir=git-data --work-tree=. show HEAD~:src/main.rs",
        "git --git-dir=git-data --work-tree=. log -p -- src",
        "git --git-dir=git-data --work-tree=. diff --name-only HEAD~ HEAD -- .mcp.json",
    ] {
        assert_permitted(&call(cwd, POSIX_AGENT, shell), POSIX_AGENT);
    }
    for shell in [
        "git --git-dir=git-data --work-tree=. show HEAD~:.mcp.json",
        "git --git-dir=git-data --work-tree=. cat-file -p HEAD~:.mcp.json",
        "git --git-dir=git-data --work-tree=. log --since-as-filter=2026-10-20 -p",
        "git --git-dir=git-data --work-tree=. log -p -- .mcp.json",
        "git --git-dir=git-data --work-tree=. log -S needle --oneline -- .mcp.json",
        "git --git-dir=git-data --work-tree=. log -p --follow -- .mcp.json",
        "git --git-dir=git-data --work-tree=. diff HEAD~ HEAD -- .mcp.json",
        "git --git-dir=git-data --work-tree=. grep Acme HEAD~ -- .mcp.json",
        "git --git-dir=git-data --work-tree=. show --no-patch HEAD~:.mcp.json",
    ] {
        let reply = call(cwd, POSIX_AGENT, shell);
        assert_eq!(denial_decision(&reply), "deny", "{shell}: {reply}");
        assert!(
            reason(&reply).contains("read exclusions"),
            "{shell}: {reply}"
        );
    }
}

#[test]
fn native_content_reads_use_explicit_exclusions_with_metadata_and_writes_separate() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    fs::create_dir_all(root.join(".hub/private")).unwrap();
    fs::write(root.join(".hub/private/example.txt"), "Acme").unwrap();
    fs::write(root.join(".mcp.json"), "Acme").unwrap();
    fs::write(root.join(".env"), "Acme").unwrap();
    fs::write(root.join(".shield/state/example.txt"), "Acme").unwrap();
    for path in [
        ".hub/private/example.txt",
        ".mcp.json",
        ".env",
        ".shield/state/example.txt",
    ] {
        let reply = tool(
            root,
            "claude",
            "Read",
            &json!({"file_path":root.join(path)}),
        );
        assert_permitted(&reply, "claude");
        assert_permitted(&call(root, "claude", &format!("cat {path}")), "claude");
    }
    let paths = [".hub/private", ".mcp.json", ".shield/state"];
    fs::write(
        root.join(".shield/config.local.yml"),
        json!({"schema_version":1,"access_paths":{
            "read":[root.join(".mcp.json")],
            "write":[root.join(".hub")],
            "deny_read":paths,
        }})
        .to_string(),
    )
    .unwrap();
    for (name, input) in [
        ("Read", json!({"file_path":root.join(".mcp.json")})),
        (
            "Read",
            json!({"file_path":root.join(".hub/private/example.txt")}),
        ),
        (
            "Read",
            json!({"file_path":root.join(".shield/state/example.txt")}),
        ),
        ("Grep", json!({"pattern":"Acme","path":root.join(".hub")})),
    ] {
        let reply = tool(root, "claude", name, &input);
        assert_eq!(denial_decision(&reply), "deny", "{name}: {reply}");
        assert!(
            reason(&reply).contains("read exclusions"),
            "{name}: {reply}"
        );
    }
    for shell in [
        "cat .mcp.json",
        "cat .hub/private/example.txt; echo done",
        "cat < .shield/state/example.txt",
    ] {
        let reply = call(root, "claude", shell);
        assert_eq!(denial_decision(&reply), "deny", "{shell}: {reply}");
        assert!(
            reason(&reply).contains("read exclusions"),
            "{shell}: {reply}"
        );
    }
    let listing = tool(
        root,
        "claude",
        "Glob",
        &json!({"pattern":"**/*","path":root.join(".hub/private")}),
    );
    assert_permitted(&listing, "claude");
    let write = |path: &str| {
        tool(
            root,
            "claude",
            "Write",
            &json!({"file_path":root.join(path),"content":"Acme"}),
        )
    };
    assert_permitted(&write(".hub/private/example.txt"), "claude");
    assert_eq!(denial_decision(&write(".shield/state/example.txt")), "deny");
}

/// A revision path that names agent settings prints their committed blob. It
/// gets the decision a direct read of the file gets: the project's read access
/// in a verified repository, and its read exclusions. Only a Git invocation
/// that can run caller-supplied code leaves the project's read access.
#[test]
fn revision_paths_to_agent_settings_follow_the_direct_read() {
    let root = settings_fixture("git");
    let init = crate::test_support::git()
        .current_dir(root.path())
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let sources = [
        "git show HEAD:.mcp.json",
        "git show :.mcp.json",
        "git cat-file -p HEAD:.mcp.json",
        "git -C src show HEAD:../.mcp.json",
    ];
    for excluded in [false, true] {
        if excluded {
            deny_fixture_reads(root.path(), &[".mcp.json"]);
        }
        let read = tool(
            root.path(),
            "claude",
            "Read",
            &json!({"file_path":root.path().join(".mcp.json")}),
        );
        let read = denial_decision(&read).clone();
        assert_eq!(read, if excluded { "deny" } else { "allow" });
        for source in sources {
            let value = call(root.path(), "claude", source);
            assert_eq!(*denial_decision(&value), read, "{source}: {value}");
        }
        let driver = call(
            root.path(),
            "claude",
            "git -c merge.acme.driver=true replay --onto main main~1..main",
        );
        // The fixture allows arbitrary Git; opaque helper code still cannot
        // bypass an explicit read exclusion.
        assert_eq!(*denial_decision(&driver), read, "{driver}");
    }
}

#[test]
fn git_global_options_keep_policy_reads_and_neighboring_writes_distinct() {
    let root = settings_fixture("git");
    deny_fixture_reads(root.path(), &[".mcp.json", ".shield/state"]);
    fs::create_dir_all(root.path().join(".gate/repos/private")).unwrap();
    for agent in ["claude", "codex"] {
        for source in [
            "git -C .gate/repos/private show HEAD -- .shield/config.yml",
            "git --no-pager show HEAD -- .shield/config.yml",
            "git -C src -C .. show HEAD -- .shield/config.yml",
            "git -C src -C .. show HEAD -- .shield/config.yml",
            "git -c color.ui=never show HEAD -- .shield/config.yml",
        ] {
            assert_permitted(&call(root.path(), agent, source), agent);
        }
        for source in [
            "git --no-pager diff --output=.shield/config.yml",
            "git diff --output=.shield/rules.yml",
            "git diff --out=.shield/rules.yml",
            "git diff --check > .shield/rules.yml",
            "git diff --check; printf x > .shield/config.yml",
            "git -C src -C .. show HEAD --output .shield/rules.yml",
            "git -c alias.show='!acme' show -- .shield/config.yml",
            "git --future-global show HEAD -- .shield/config.yml",
            "git --no-pager show HEAD -- .shield/state/state.json",
            "git --no-pager show HEAD -- .shield/config.yml > .shield/rules.yml",
            "git --no-pager show HEAD -- .shield/config.yml; printf x > .shield/config.yml",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{agent} {source}: {value}"
            );
        }
        for source in [
            "git --no-pager show HEAD -- .mcp.json",
            "git diff --check; cat .mcp.json",
        ] {
            let value = call(root.path(), agent, source);
            assert_eq!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{agent}: {value}"
            );
        }
    }
}

#[test]
fn shell_output_applies_explicit_read_exclusions_to_content_footprints() {
    // Command rules allow every form. The read exclusions govern content.
    for (executable, cases) in [
        (
            "git",
            &[
                // Revision paths, unscoped patches and searches print settings.
                ("git show HEAD:.mcp.json", true),
                ("git -C src show HEAD:.mcp.json", true),
                ("git -C src cat-file -p HEAD:.mcp.json", true),
                ("git show :.mcp.json", true),
                ("git show :0:.codex/hooks.json", true),
                ("git cat-file -p HEAD:.mcp.json", true),
                ("git cat-file blob HEAD:.mcp.json", true),
                ("git cat-file -p 1a2b3c4d", true),
                ("git show", true),
                ("git show --stat 1a2b3c4d", true),
                ("git log -p", true),
                ("git log -U3", true),
                ("git log -p --author src", true),
                ("git --no-pager log --patch -- .", true),
                ("git diff", true),
                ("git diff HEAD", true),
                ("git diff .", true),
                ("git diff -- '*.json'", true),
                ("git diff .mcp.json", true),
                ("git -c color.ui=never diff", true),
                ("git diff --check", true),
                ("git diff --cached --check", true),
                ("git diff --staged -- .codex/config.toml", true),
                ("git --no-pager -C src diff --check", true),
                ("git diff --no-index .mcp.json src/main.rs", true),
                ("git diff --no-index .shield src", true),
                ("git diff --ext-diff", true),
                ("git diff --ext", true),
                ("git diff --text", true),
                ("git diff --textconv", true),
                ("git diff --textc", true),
                (
                    "git diff --no-index .shield/state/state.json src/main.rs",
                    true,
                ),
                ("git diff --output=.codex/config.toml", true),
                ("git status -v", true),
                ("git status -sv", true),
                ("git grep token", true),
                ("git stash show -p", true),
                ("git stash list -p", true),
                ("git archive HEAD", true),
                ("git ls-files -s .mcp.json", false),
                // Names, metadata and output scoped away from settings do not.
                (
                    "git ls-files -v .codex/config.toml .codex/hooks.json .mcp.json",
                    false,
                ),
                ("git status --short", false),
                ("git status .mcp.json", false),
                ("git check-ignore -v .mcp.json", false),
                ("git log --oneline", false),
                ("git diff --stat", false),
                ("git diff --name-only", false),
                ("git diff src", true),
                ("git diff -- src", false),
                ("git log -p -- src", false),
                ("git show HEAD:src/main.rs", false),
                ("git show --stat HEAD", false),
                ("git grep token -- src", false),
                ("git cat-file -t HEAD:.mcp.json", false),
            ][..],
        ),
        (
            "grep",
            &[
                ("grep -r token .", true),
                ("grep -R token", true),
                ("grep -rn token .codex", true),
                ("grep -r -e token src .codex", true),
                ("grep token .mcp.json", true),
                ("grep -r token .codex/config.toml", true),
                ("grep -f .mcp.json token src/main.rs", true),
                ("grep -rn token src", false),
                ("grep token src/main.rs", false),
            ][..],
        ),
        (
            "ls",
            &[
                ("ls -la .mcp.json .codex", false),
                ("ls .shield/state", false),
                ("ls .shield/review", false),
            ][..],
        ),
        ("find", &[("find .codex -name '*.json'", false)][..]),
    ] {
        assert_shell_content_exclusions(executable, cases);
    }
}

fn assert_shell_content_exclusions(executable: &str, cases: &[(&str, bool)]) {
    let root = settings_fixture(executable);
    deny_fixture_reads(
        root.path(),
        &[".mcp.json", ".codex", ".shield/state", ".shield/review"],
    );
    for (source, blocked) in cases {
        let value = call(root.path(), POSIX_AGENT, source);
        let denied = value["hookSpecificOutput"]["permissionDecision"] == "deny";
        assert_eq!(denied, *blocked, "{source}: {value}");
        if !blocked {
            assert_permitted(&value, POSIX_AGENT);
        }
    }
}

#[test]
fn git_read_exclusions_are_fixed_for_prompting_and_nonprompting_hosts() {
    let root = settings_fixture("git");
    deny_fixture_reads(root.path(), &[".mcp.json"]);
    for agent in ["claude", "codex"] {
        for source in ["git show", "git show HEAD:.mcp.json"] {
            let value = call(root.path(), agent, source);
            assert_eq!(denial_decision(&value), "deny", "{value}");
            assert!(reason(&value).contains("read exclusions"), "{value}");
            assert!(!value.to_string().contains("request_approve"), "{value}");
        }
    }
}

#[test]
fn unknown_git_subcommands_and_execution_overrides_keep_read_exclusions() {
    let root = settings_fixture("git");
    deny_fixture_reads(root.path(), &[".mcp.json"]);
    for source in [
        "git -c 'alias.peek=show HEAD:.mcp.json' peek",
        "git lg",
        "git -c alias.peek=show peek",
        "git -c core.pager=acme-pager status",
        "git -c diff.external=acme-diff diff -- src",
        "git --config-env=core.pager=ACME_PAGER status",
    ] {
        let value = call(root.path(), "codex", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {value}"
        );
    }
    for source in [
        "git status --short",
        "git -c color.ui=never status",
        "git --version",
        "git fetch origin",
        "git branch --list",
        "git -C . show-ref --verify refs/remotes/origin/feature-branch",
        "git show-ref --verify refs/heads/main",
    ] {
        assert_permitted(&call(root.path(), "codex", source), "codex");
    }
}

#[test]
fn git_index_metadata_and_verbose_status_have_distinct_read_footprints() {
    let root = settings_fixture("git");
    deny_fixture_reads(root.path(), &[".mcp.json"]);
    for source in ["git status -v", "git status --verbose -- .mcp.json"] {
        let value = call(root.path(), "codex", source);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{source}: {value}"
        );
    }
    for source in [
        "git ls-files",
        "git ls-files --stage",
        "git ls-files -s",
        "git ls-files --unmerged",
        "git ls-files --resolve-undo",
        "git ls-files --format='%(objectname)'",
        "git ls-files --format '%(objectname)'",
        "git ls-files --stage -- src",
        "git ls-files --unmerged -- src",
        "git ls-files --resolve-undo -- src",
        "git ls-files --format='%(objectname)' -- src",
        "git ls-files --format '%(objectname)' -- src",
        "git -C src ls-files --stage",
        "git status --porcelain",
        "git status --porcelain=v1",
        "git status --porcelain=v2 --untracked-files=all",
        "git status --porcelain=2",
        "git status --porcelain=v2 -- .mcp.json",
    ] {
        assert_permitted(&call(root.path(), POSIX_AGENT, source), POSIX_AGENT);
    }
}

#[test]
fn git_diff_option_values_cannot_narrow_read_exclusions() {
    let root = settings_fixture("git");
    fs::write(root.path().join(".mcp.json"), "{\"key\":\"acme-before\"}\n").unwrap();
    for arguments in [
        &["init", "-q"][..],
        &["add", "--", ".mcp.json", "src/main.rs"][..],
    ] {
        let output = crate::test_support::git()
            .current_dir(root.path())
            .args(arguments)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    fs::write(root.path().join(".mcp.json"), "{\"key\":\"acme-after\"}\n").unwrap();
    deny_fixture_reads(root.path(), &[".mcp.json"]);
    let other = assert_fs::TempDir::new().unwrap();
    let note = other.path().join("note.txt");
    fs::write(&note, "Acme note").unwrap();
    let raw = call(
        root.path(),
        "codex",
        &format!("git diff -- '{}' .mcp.json", note.display()),
    );
    assert_eq!(
        raw["hookSpecificOutput"]["permissionDecision"], "deny",
        "{raw}"
    );
    let output = crate::test_support::git()
        .current_dir(root.path())
        .args(["diff", "--ignore-matching-lines", "src"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("acme-after")
    );
    for source in [
        "git diff --ignore-matching-lines src",
        "git diff --ignore-matching-lines=src",
        "git diff -I src",
        "git diff -Isrc",
        "git diff --ignore-matching-lines --stat",
        "git diff --future-option src",
        "git diff --future-option -- src",
        "git diff --future-option=src -- src",
    ] {
        let value = call(root.path(), "codex", source);
        assert_eq!(denial_decision(&value), "deny", "{source}: {value}");
    }
    for source in [
        "git diff --ignore-matching-lines src -- src",
        "git diff --ignore-matching-lines=src -- src",
        "git diff --ignore-matching-lines --stat -- src",
        "git diff -I src -- src",
        "git diff -w -- src",
        "git diff -- src",
    ] {
        assert_permitted(&call(root.path(), "codex", source), "codex");
    }
}
