//! Rendered text for people: words, addresses, fallbacks and next steps.

use super::workspace::closure_status;
use super::*;
use crate::workspaces::Error;

#[test]
fn routine_closure_status_has_no_error_reason() {
    let mut close = json!({"state":"awaiting_session_exit","delete_checkout":false,"message":"Finish the response and end the session"});
    let mut output = String::new();
    closure_status(&mut output, &close);
    assert!(output.contains("awaiting session exit"));
    assert!(!output.contains("reason"));
    close["code"] = json!("cleanup_incomplete");
    close["message"] = json!("Owned cleanup is unverified");
    output.clear();
    closure_status(&mut output, &close);
    assert!(output.contains("reason"));
    assert!(output.contains("Owned cleanup is unverified"));
}

/// A `workspace remove` command with these options.
fn remove(
    workspace: &str,
    removal: crate::interface::cli::RemovalOptions,
    confirm: Option<&str>,
) -> Command {
    Command::Workspace {
        command: crate::interface::cli::WorkspaceCommand::Remove {
            workspace: vec![workspace.into()],
            workspaces: Vec::new(),
            removal,
            dry_run: false,
            confirm: confirm.map(str::to_owned),
            request_id: None,
            no_wait: false,
            allow_self_stop: false,
        },
    }
}

#[test]
fn removal_output_shows_kept_branches_without_partial_retention() {
    let command = remove(
        "workspace-id",
        crate::interface::cli::RemovalOptions {
            forget: true,
            ..Default::default()
        },
        None,
    );
    let plan = json!({"confirmation_required":true,"address":"acme#feature","workspace_id":"workspace-id","digest":"digest",
        "targets":{"branches":[{"branch":"feature","repository":"/acme","retained_reason":"branch_unmerged"},
            {"branch":"topic","repository":"/acme"},{"branch":"topic","repository":"/other"}],
            "history":{"delete":true}}, "retained":[], "stops_running_work":true, "stops":["e1","e2"]});
    let (preview, code) = render(&command, &plan, Style::plain(false));
    assert_eq!(code, 0);
    assert!(
        preview.starts_with("remove workspace  acme#feature"),
        "{preview}"
    );
    assert!(
        preview.contains("1 branch protected by branch checks (feature)"),
        "{preview}"
    );
    assert!(preview.contains("2 owned branches (topic)"), "{preview}");
    assert!(preview.contains("workspace record and history"));
    assert!(preview.contains("confirming stops the workspace's services and commands first"));
    assert!(!preview.contains("working directory"), "{preview}");
    let mut used = plan.clone();
    used["checkout_users"] = json!({"count":3,"recovery":"Move these sessions first.",
        "processes":[{"pid":41,"name":"claude"},{"pid":42,"name":"zsh"}]});
    let (preview, _) = render(&command, &used, Style::plain(false));
    assert!(
        preview.contains("claude (pid 41), zsh (pid 42) and 1 more. Move these sessions first."),
        "{preview}"
    );
    let kept = json!({"workspace":{"address":"acme#feature"},"operation":{"phase":"succeeded",
        "cleanup":{"kind":"cleanup","results":{"branch/0":{"deleted":0,"absent":0,"kept":"branch_unmerged: not merged"}}}}});
    let (text, code) = render(&command, &kept, Style::plain(false));
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("branch/0 kept"), "{text}");
    let partial = json!({"workspace":{"address":"acme#feature","id":"workspace-id"},"operation":{"phase":"succeeded", "detail":"cleanup_partial",
        "cleanup":{"kind":"cleanup","results":{"checkout":{"deleted":0,"absent":0,"failed":["checkout_dirty"]}}}}});
    let (text, code) = render(&command, &partial, Style::plain(false));
    assert_eq!(code, 1);
    assert!(text.contains("checkout_dirty"));
    assert!(
        text.contains("some resources were kept; inspect the results and repeat hub workspace remove -w workspace-id"),
        "{text}"
    );
    // A Claude profile record left behind is reported, but the removal succeeded.
    let profile = json!({"workspace":{"address":"acme#feature"},"operation":{"phase":"succeeded",
        "cleanup":{"kind":"cleanup","results":{"checkout":{"deleted":1,"absent":0}}}},
        "claude_profile_error":{"code":"agent_claude_profile_unavailable","message":"Claude Code is saving your profile"}});
    let (text, code) = render(&command, &profile, Style::plain(false));
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("Claude record kept"), "{text}");
    assert!(
        text.contains("Claude Code is saving your profile"),
        "{text}"
    );
}

#[test]
fn closure_status_names_every_resource_the_close_deletes() {
    let close = json!({"state":"awaiting_session_exit",
        "resources":{"checkout":"delete","branches":"retain","data":"delete"}});
    let mut output = String::new();
    closure_status(&mut output, &close);
    assert!(output.contains("(delete checkout and data)"), "{output}");
    let legacy = json!({"state":"removing","delete_checkout":true});
    output.clear();
    closure_status(&mut output, &legacy);
    assert!(output.contains("(delete checkout)"), "{output}");
}
use clap::Parser;
use serde_json::json;

#[cfg(unix)]
#[test]
fn shared_terminal_prompts_preserve_confirmation_and_cancellation() {
    if let Ok(mode) = std::env::var("HUB_PROMPT_PROBE") {
        let style = Style::plain(false);
        let default = std::path::Path::new("/acme/default");
        let confirmed = || {
            let remove = ["hub", "workspace", "remove", "a", "b"];
            let remove = crate::interface::cli::Cli::parse_from(remove).command;
            confirm(&remove, &json!({"batch":true,"count":2})).unwrap()
        };
        match mode.as_str() {
            "path-default" => assert_eq!(
                ask_path(Some(default), style).unwrap().as_deref(),
                Some(default)
            ),
            "path-cancel" | "path-interrupt" => {
                assert_eq!(ask_path(Some(default), style).unwrap(), None);
            }
            "delete-chosen" => assert!(confirmed()),
            "delete-default" | "delete-escape" | "delete-interrupt" => assert!(!confirmed()),
            "unsupported" | "tiny-initial" => assert!(ask_path(Some(default), style).is_err()),
            _ => panic!("unknown owned fixture"),
        }
        return;
    }
    let output = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/prompts.py"
        ))
        .arg(std::env::current_exe().unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn shared_terminal_suspension_retains_the_draft_and_restores_modes() {
    if std::env::var_os("HUB_PROMPT_SUSPEND_PROBE").is_some() {
        let path = ask_path(None, Style::plain(false)).unwrap().unwrap();
        assert_eq!(path.file_name().unwrap(), "kept");
        return;
    }
    let output = std::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/prompt_suspend.py"
        ))
        .arg(std::env::current_exe().unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn create_command() -> Command {
    crate::interface::cli::Cli::parse_from(["hub", "workspace", "create", "feature"]).command
}

#[test]
fn creation_handoff_quotes_the_actual_address_and_project_and_requires_success() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().canonicalize().unwrap().join("acme's project");
    std::fs::create_dir(&project).unwrap();
    let cli = crate::interface::cli::Cli::parse_from([
        "hub",
        "--project",
        project.to_str().unwrap(),
        "workspace",
        "create",
        "feature",
    ]);
    let mut data = json!({"operation":{"phase":"succeeded"},"workspace":{"id":"workspace","address":"acme#feature","checkout":{"path":"/acme/feature"}}});
    let (text, code) = render_result(&cli, &cli.command, &data, Style::plain(false));
    assert_eq!(code, 0);
    let quoted = project.to_str().unwrap().replace('\'', "'\\''");
    assert!(
        text.contains(&format!(
            "hub --project '{quoted}' -w 'acme#feature' -- claude"
        )),
        "{text}"
    );
    assert!(text.contains(" -w 'acme#feature' -- codex"), "{text}");
    data["operation"]["phase"] = "effect_pending".into();
    assert!(
        !render_result(&cli, &cli.command, &data, Style::plain(false))
            .0
            .contains("-- claude")
    );
    data["operation"]["phase"] = "succeeded".into();
    let discovered =
        crate::interface::cli::Cli::parse_from(["hub", "workspace", "create", "feature"]);
    assert!(
        render_result(&discovered, &discovered.command, &data, Style::plain(false))
            .0
            .contains("  Claude   hub -w 'acme#feature' -- claude"),
    );
    let launched = crate::interface::cli::Cli::parse_from([
        "hub",
        "workspace",
        "create",
        "feature",
        "--",
        "claude",
    ]);
    assert!(
        !render_result(&launched, &launched.command, &data, Style::plain(false))
            .0
            .contains("Start a new agent")
    );
}

fn status_command() -> Command {
    Command::Workspace {
        command: crate::interface::cli::WorkspaceCommand::Show {
            workspace: Vec::new(),
            workspaces: Vec::new(),
        },
    }
}

#[test]
fn project_status_separates_directory_hosting_and_names_the_selected_workspace() {
    let data = json!({
        "project":{"root":"/acme","selected_by":"workspace_link"},
        "manager":{"state":"absent"},
        "caller":{"cwd":"/acme-feature/src","evidence":"hinted","hosting":[],"directory_workspaces":[]},
        "workspace":{"id":"ws","address":"acme#feature","selected_by":"directory","state":"stopped",
            "checkout":"/acme-feature","processes":[{"id":"e1"}],
            "task":{"goal":"Ship the API","summary":{"done":1,"total":3},
                "notes":[{"text":"Waiting on review"}]},
            "agents":{"items":[{"agent":"codex","title":"Review"}],"total":3,"omitted":2}},
        "agent_configuration":{"project":{"unfinished_publication":{"operation":"op1"}}}
    });
    let (text, code) = render(&Command::Status, &data, Style::plain(false));
    assert_eq!(code, 0);
    for expected in [
        "/acme  manager: absent",
        "  selected workspace link",
        "  hosting  hinted (no hosting execution found)",
        "acme#feature  runtime: stopped",
        "  via      current directory",
        "  goal     Ship the API",
        "  work     1 / 3 steps done",
        "  note     Waiting on review",
        "  processes 1 executions",
        "  agents   codex (Review), 2 more",
        "publication op1 is unfinished; run hub setup to finish it",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let mut outside = data;
    outside["workspace"] = Value::Null;
    let (text, _) = render(&Command::Status, &outside, Style::plain(false));
    assert!(text.contains("No workspace selected"), "{text}");
    outside["workspace"] = json!({"id":"ws","selected_by":"hosting","state":"running",
        "task":{"error":{"code":"corrupt_state","message":"task unreadable"}},
        "agents":{"error":{"code":"corrupt_state","message":"task unreadable"}}});
    let (text, _) = render(&Command::Status, &outside, Style::plain(false));
    for expected in [
        "  via      hosting execution",
        "  task     unknown (task unreadable)",
        "  agents   unknown (task unreadable)",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
}

#[test]
fn docs_output_lists_matches_and_page_lines_with_continuations() {
    let docs = |command: &[&str]| {
        crate::interface::cli::Cli::parse_from(
            std::iter::once("hub").chain(command.iter().copied()),
        )
        .command
    };
    let list = json!({"documents":[{"path":"workspaces.md","title":"Workspaces","total_lines":40}],"total":2,"next_cursor":"opaque"});
    let (text, _) = render(&docs(&["docs", "list"]), &list, Style::plain(false));
    assert_eq!(
        text,
        "workspaces.md  Workspaces (40 lines)\nNext: hub docs list --limit 50 --cursor='opaque'\n"
    );
    let search = json!({"matches":[{"path":"workspaces.md","line":7,"text":"  hub workspace show  "}],"total":1,"next_cursor":null});
    let (text, _) = render(
        &docs(&["docs", "search", "show"]),
        &search,
        Style::plain(false),
    );
    assert_eq!(text, "workspaces.md:7:   hub workspace show  \n");
    let read = json!({"path":"workspaces.md","content":"# Workspaces\n","next_cursor":"opaque"});
    let (text, _) = render(
        &docs(&["docs", "read", "workspaces.md"]),
        &read,
        Style::plain(false),
    );
    assert_eq!(
        text,
        "# Workspaces\nNext: hub docs read --limit 100 --cursor='opaque' -- 'workspaces.md'\n"
    );
    let (text, _) = render(
        &docs(&["docs", "search", "x"]),
        &json!({"matches":[],"total":0}),
        Style::plain(false),
    );
    assert_eq!(text, "Nothing found.\n");
}

fn process(command: ProcessCommand) -> Command {
    Command::Process { command }
}

fn gateway_command(command: GatewayCommand) -> Command {
    process(ProcessCommand::Gateway { command })
}

#[test]
fn explicit_stop_reports_pending_and_blocked_cleanup() {
    let stop = crate::interface::cli::Cli::parse_from([
        "hub",
        "process",
        "stop",
        "--execution",
        "execution",
    ])
    .command;
    for (outcome, expected, code) in [
        ("stopped", "Stopped execution", 0),
        ("pending", "Stop requested for execution", 0),
        ("recovery_required", "Cleanup is blocked for execution", 1),
    ] {
        assert_eq!(
            render(
                &stop,
                &json!({"execution_id":"execution","stop_outcome":outcome}),
                Style::plain(false)
            ),
            (expected.into(), code)
        );
    }
    assert!(crate::interface::cli::Cli::try_parse_from(["hub", "recover"]).is_err());
}

#[test]
fn blocked_cleanup_lists_each_process_with_its_terminal_and_each_next_action_once() {
    let requested =
        "The next hub command forces verified processes that are still running to stop.";
    let process = |pid: u32, command: &str| {
        json!({"identity":{"pid":pid,"birth_seconds":1,"birth_micros":2},
            "process":{"pid":pid,"parent_pid":1,"command":command,"terminal":"ttys004"},
            "status":"termination_requested","next_action":requested})
    };
    let data = json!({"workspace":{"address":"acme#feature"},
        "operation":{"phase":"recovery_required","detail":"process_cleanup_pending"},
        "recovery":{"targets":[{"target":"shell","processes":[process(40,"zsh"),process(41,"claude")]}]}});
    let (text, _) = render(&create_command(), &data, Style::plain(false));
    assert!(
        text.contains("pid 40 zsh on ttys004 termination_requested"),
        "{text}"
    );
    assert!(
        text.contains("pid 41 claude on ttys004 termination_requested"),
        "{text}"
    );
    assert_eq!(text.matches(requested).count(), 1, "{text}");
    assert_eq!(text.matches("<defunct>").count(), 1, "{text}");
    assert!(!text.contains("birth_seconds"), "{text}");
}

#[test]
fn manager_status_and_drain_name_the_processes_an_execution_waits_for() {
    let waiting = json!({"total":1,"items":[{"execution_id":"e1","kind":"shell","phase":"running",
        "workspace":"acme#feature","checkout_missing":true,"processes_total":2,"processes":[
            {"pid":40,"parent_pid":1,"command":"zsh","terminal":"ttys004"},
            {"pid":41,"parent_pid":40,"command":"claude","terminal":"ttys004"}],
        "next_action":"End these processes: exit zsh on ttys004 or run kill -HUP 40"}]});
    let status = Command::Manager {
        command: ManagerCommand::Status,
    };
    let (text, _) = render(
        &status,
        &json!({"outdated":true,"draining":true,"binary_version":"0.1.0","protocol":3,
            "recovery_command":null,"waiting":waiting}),
        Style::plain(false),
    );
    for expected in [
        "older Hub build (0.1.0, IPC protocol 3) is draining",
        "execution e1 (shell)  acme#feature  checkout missing",
        "pid 40 zsh on ttys004",
        "pid 41 claude on ttys004 (child of pid 40)",
        "next: End these processes: exit zsh on ttys004 or run kill -HUP 40",
        "it exits once its work ends",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    let drain = Command::Manager {
        command: ManagerCommand::Drain,
    };
    let (text, _) = render(
        &drain,
        &json!({"drained":false,"draining":true,"blockers":null,"waiting":waiting}),
        Style::plain(false),
    );
    assert!(text.contains("manager is still draining"), "{text}");
    assert!(text.contains("pid 40 zsh on ttys004"), "{text}");
    assert!(text.contains("run kill -HUP 40"), "{text}");
}

#[test]
fn status_names_each_execution_owner_and_instance_wait() {
    let mut data = running();
    data["executions"] = json!([
        {"id":"foreground","phase":"waiting","detached":false,"roots":{"test":"test-generation"},"failure":"dependency_failed"},
        {"id":"background","phase":"running","detached":true,"roots":{"web":"web-generation"}}
    ]);
    data["instances"] = json!([{"target":"web","id":"web-generation","phase":"ready","owners":["foreground","background"]}]);
    let (status, code) = render(&status_command(), &data, Style::plain(false));
    assert_eq!(code, 0);
    for expected in [
        "foreground  waiting  foreground  test",
        "background  running  detached  web",
        "dependency_failed",
        "web  web-generation  ready  owners: foreground, background",
    ] {
        assert!(status.contains(expected), "{status}");
    }
    let operation =
        crate::interface::cli::Cli::parse_from(["hub", "operation", "show", "startup"]).command;
    let (waiting, _) = render(
        &operation,
        &json!({"execution":{"id":"foreground","workspace_id":"workspace","phase":"waiting","detached":false},"startup_operation_id":"startup","operation":{"phase":"effect_pending"},"instances":[{"id":"web-generation","target":"web","phase":"preparing","reused":false,"waiting_for":[{"target":"build","condition":"completed","generation_id":"build-generation"}]}]}),
        Style::plain(false),
    );
    assert!(waiting.contains("foreground"));
    assert!(waiting.contains("build completed (build-generation)"));
    assert!(!waiting.contains("shared"));
}

#[test]
fn administrative_successes_and_raw_logs_keep_their_own_verbs() {
    for (arguments, verb) in [
        (
            vec!["hub", "workspace", "attach", "feature", "/acme"],
            "attached",
        ),
        (
            vec!["hub", "workspace", "remove", "-w", "feature"],
            "removed",
        ),
        (
            vec![
                "hub",
                "operation",
                "cancel",
                "operation",
                "--generation",
                "generation",
            ],
            "requested cancellation of",
        ),
    ] {
        let command = crate::interface::cli::Cli::parse_from(arguments).command;
        let (text, code) = render(
            &command,
            &json!({"workspace":{"address":"acme#feature"},"operation":{"phase":"succeeded"}}),
            Style::plain(false),
        );
        assert_eq!(code, 0);
        assert!(text.contains(verb), "{text}");
    }
    let logs =
        crate::interface::cli::Cli::parse_from(["hub", "process", "logs", "--service", "web"])
            .command;
    assert_eq!(
        render(&logs, &json!({"text":"exact\noutput"}), Style::plain(false)),
        ("exact\noutput".into(), 0)
    );
    let status = Command::Manager {
        command: ManagerCommand::Status,
    };
    assert_eq!(
        render(&status, &json!({}), Style::plain(false)),
        ("ok manager running".into(), 0)
    );
    let busy = json!({"blockers":{"items_total":3,"items":[
        {"kind":"execution","id":"e1","workspace_id":"t1","phase":"running"},
        {"kind":"generation","id":"g1","workspace_id":"t1","state":"running"}
    ]}});
    let (text, _) = render(&status, &busy, Style::plain(false));
    assert!(
        text.contains("execution e1  workspace t1  running"),
        "{text}"
    );
    assert!(text.contains("generation g1  workspace t1"), "{text}");
    assert!(text.contains("1 more not shown"), "{text}");
    for (current, label) in [(true, "handover"), (false, "last handover")] {
        let (text, _) = render(
            &status,
            &json!({"handover":{"phase":"deferred","current":current,
                "error":{"message":"administrative work has not settled"}}}),
            Style::plain(false),
        );
        assert!(text.contains(label) && text.contains("deferred"), "{text}");
        assert!(
            text.contains("administrative work has not settled"),
            "{text}"
        );
    }
    assert!(
        render(
            &status,
            &json!({"blockers":{"items_total":0,"items":[]}}),
            Style::plain(false)
        )
        .0
        .ends_with("no blockers")
    );
    assert!(
        error(
            &Error::new("recovery_required", "inspect first"),
            Style::plain(false)
        )
        .contains("the next hub command retries")
    );
    assert!(
        error(
            &Error::new("git_repository", "no repository"),
            Style::plain(false)
        )
        .contains("hub workspace attach")
    );
}

#[test]
fn execution_inspection_separates_successful_startup_from_running_or_failed_work() {
    let command = Command::Operation {
        command: crate::interface::cli::OperationCommand::Show {
            ids: vec!["startup".into()],
        },
    };
    let mut value = json!({"execution":{"id":"execution","workspace_id":"workspace","phase":"running","detached":true,"failure":null},"startup_operation_id":"startup","operation":{"phase":"succeeded"},"instances":[{"id":"generation","target":"api","phase":"ready","reused":true,"waiting_for":[]}]});
    let (text, code) = render(&command, &value, Style::plain(false));
    assert_eq!(code, 0);
    assert!(text.contains("Execution execution  running"));
    assert!(text.contains("startup  startup  succeeded"));
    assert!(text.contains("api  generation  ready  shared"));
    value["execution"]["phase"] = json!("failed");
    value["execution"]["failure"] = json!("dependency_failed");
    let (text, code) = render(&command, &value, Style::plain(false));
    assert_eq!(code, 1);
    assert!(text.contains("dependency_failed"));
    assert!(text.contains("startup  startup  succeeded"));
}

fn running() -> Value {
    json!({
        "address": "acme#feature", "state": "running", "generation_id": "g1",
        "checkout": {"path": "/work/acme-feature"}, "git_receipt": {"branch": "feature"},
        "checkout_observation": "verified", "data_path": "/state/workspaces/s/data",
        "runtime": {
            "services": {"api": {"phase": "ready"}, "build": {"phase": "completed"}},
            "ports": {"API_PORT": {"service": "api", "port": 52011}},
            "failure": null
        },
        "urls": {"api": "http://api.s1.localhost:7300/"},
        "commands": {"active": [{"id": "c"}]},
        "configuration_changed": true
    })
}

#[test]
fn status_reads_as_labeled_words_with_endpoints_and_next_steps() {
    let (text, code) = render(&status_command(), &running(), Style::plain(true));
    assert_eq!(code, 0);
    assert!(
        text.starts_with("acme#feature  runtime: running\n"),
        "{text}"
    );
    assert!(text.contains("  checkout /work/acme-feature  · branch feature  verified"));
    assert!(
        text.contains(
            "    api      ready  API_PORT 127.0.0.1:52011  → http://api.s1.localhost:7300/"
        )
    );
    assert!(text.contains("    build    completed"));
    assert!(text.contains("  commands 1 active"));
    assert!(text.contains(
        "! the project configuration changed; stop its owners and explicitly run the target to apply it"
    ));
    assert!(!text.contains('\x1b'), "plain output has no escape codes");
    assert!(!text.contains("agent configuration"), "{text}");
}

#[test]
fn status_names_an_unfinished_publication_and_skipped_agents() {
    let mut data = running();
    data["agent_configuration"] = json!({
        "project": {"configured": true,
            "unfinished_publication": {"operation": "abcd", "action": "discard"},
            "agents_skipped": [{"agent": "gemini", "reason": "acme on gemini: tool approvals"}]},
        "user": {"configured": true,
            "unfinished_publication": {"operation": "ef01", "action": "finish"},
            "agents_skipped": []},
    });
    // Agent configuration belongs to project status, not workspace show.
    let (shown, _) = render(&status_command(), &data, Style::plain(true));
    assert!(!shown.contains("agent configuration"), "{shown}");
    data = json!({"project":{"root":"/acme","selected_by":"current_directory"},
        "manager":{"state":"absent"},"caller":{"evidence":"unknown","hosting":[]},
        "workspace":null,"agent_configuration":data["agent_configuration"].clone()});
    let (text, _) = render(&Command::Status, &data, Style::plain(true));
    assert!(
        text.contains("! project agent configuration: publication abcd is unfinished; run hub setup to review discarding it"),
        "{text}"
    );
    assert!(
        text.contains("! user agent configuration: publication ef01 is unfinished; run hub setup --scope user to finish it"),
        "{text}"
    );
    assert!(
        text.contains("  skipped  gemini (project): acme on gemini: tool approvals"),
        "{text}"
    );
}

#[test]
fn forgetting_names_the_workspace_and_any_records_left_behind() {
    let forget = remove(
        "1e56c71d730563500c8eb3cfb6835f35",
        crate::interface::cli::RemovalOptions {
            forget: true,
            ..Default::default()
        },
        Some("digest"),
    );
    let removed = |kept: bool| {
        json!({"workspace":{"address":"acme#trial"},
            "operation":{"phase":"succeeded","cleanup":{"kind":"cleanup","results":{}}},
            "forgotten":{"forgotten": true, "address": "acme#trial",
                "data_root": "/state/workspaces/d", "data_root_kept": kept}})
    };
    let (text, code) = render(&forget, &removed(false), Style::plain(true));
    assert_eq!(code, 0);
    assert!(text.ends_with("✓ forgot acme#trial"), "{text}");
    let (text, _) = render(&forget, &removed(true), Style::plain(true));
    assert!(
        text.ends_with("! Hub's records were kept at /state/workspaces/d"),
        "{text}"
    );
}

#[test]
fn status_marks_services_running_under_the_write_guard() {
    let mut data = running();
    data["runtime"]["services"]["api"]["report"] = json!({"sandbox": "write_guard"});
    let (text, _) = render(&status_command(), &data, Style::plain(true));
    assert!(
        text.contains("    api      ready  write guard  API_PORT 127.0.0.1:52011"),
        "{text}"
    );
    assert!(text.contains("    build    completed\n"));
}

#[test]
fn ascii_profile_replaces_every_symbol() {
    let style = Style::plain(false);
    let (text, _) = render(&status_command(), &running(), style);
    assert!(text.contains("| branch feature") && text.contains("-> http://"));
    let (failed, code) = render(
        &create_command(),
        &json!({"operation": {"phase": "failed", "detail": "dependency_failed"},
            "workspace": {"address": "acme#feature"}}),
        style,
    );
    assert_eq!(code, 1);
    assert!(
        failed.starts_with("x acme#feature failed (dependency_failed)"),
        "{failed}"
    );
    assert!(
        failed.contains("-> hub workspace show -w acme#feature"),
        "{failed}"
    );
    assert!(failed.is_ascii());
}

#[test]
fn stopped_runtime_preserves_step_progress_in_list_and_status() {
    let workspace = json!({"address":"acme#feature","state":"stopped",
        "checkout":{"path":"/work/a"},
        "work":{"done":1,"total":3,"pending_checks":0,"notes":0}});
    let (status, code) = render(&status_command(), &workspace, Style::plain(false));
    assert_eq!(code, 0);
    assert!(status.starts_with("acme#feature  runtime: stopped\n"));
    assert!(
        status.contains("  work     1 / 3 steps done · 0 pending checks · 0 notes"),
        "{status}"
    );
    let (listed, _) = render(
        &Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::List {
                page: crate::features::pagination::Arguments::default(),
                removed: false,
                filters: crate::features::task::filter::Filters::default(),
                details: false,
            },
        },
        &json!({"workspaces":[workspace]}),
        Style::plain(false),
    );
    assert!(listed.contains("RUNTIME") && listed.contains("PROGRESS"));
    assert!(!listed.contains("STATUS"), "{listed}");
    assert_eq!(
        listed
            .lines()
            .nth(3)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["acme#feature", "1/3", "stopped", "/work/a"]
    );
}

#[test]
fn workspace_list_names_tasks_without_steps_instead_of_inventing_progress() {
    let workspaces = [json!({"address":"acme#feature","state":"stopped",
        "checkout":{"path":"/work/a"},"work":{"done":0,"total":0}})];
    let (listed, _) = render(
        &Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::List {
                page: crate::features::pagination::Arguments::default(),
                removed: false,
                filters: crate::features::task::filter::Filters::default(),
                details: false,
            },
        },
        &json!({"workspaces":workspaces}),
        Style::plain(false),
    );
    assert_eq!(
        listed
            .lines()
            .nth(3)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["acme#feature", "no", "steps", "stopped", "/work/a"]
    );
    assert!(!listed.contains("0/0") && !listed.contains("100%"));
}

#[test]
fn list_is_a_table_with_a_summary_and_retired_workspaces() {
    let data = json!({
        "workspaces": [
            {"address": "acme#feature", "state": "running", "checkout": {"path": "/work/a"}},
            {"address": "acme#fix", "state": "stopped", "checkout": {"path": "/work/b"}},
            {"address": "acme#done", "state": "stopped", "checkout": {"path": "/work/c"},
                "removing": {"step": "Removing the checkout"}}
        ],
        "tombstones": [{"address": "acme#old", "id": "0123", "removal": {"checkout": "retained"}}]
    });
    let (text, _) = render(
        &Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::List {
                page: crate::features::pagination::Arguments::default(),
                removed: true,
                filters: crate::features::task::filter::Filters::default(),
                details: false,
            },
        },
        &data,
        Style::plain(true),
    );
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(
        lines[0],
        "Workspaces    runtime: 1 removing · 1 running · 1 stopped"
    );
    assert!(
        lines[2].contains("WORKSPACE")
            && lines[2].contains("RUNTIME")
            && lines[2].contains("CHECKOUT")
    );
    assert_eq!(
        lines[3].split_whitespace().collect::<Vec<_>>(),
        ["acme#feature", "unknown", "running", "/work/a"]
    );
    assert_eq!(
        lines[4].split_whitespace().collect::<Vec<_>>(),
        ["acme#fix", "unknown", "stopped", "/work/b"]
    );
    assert_eq!(
        lines[5].split_whitespace().collect::<Vec<_>>(),
        ["acme#done", "unknown", "removing", "/work/c"]
    );
    assert_eq!(lines[7], "Removed workspaces    1");
    assert_eq!(lines[9], "  WORKSPACE   ID     CHECKOUT");
    assert_eq!(lines[10], "  acme#old    0123   retained");
    assert_eq!(
        lines[11],
        "  Delete what a removed workspace kept: hub workspace remove -w ID"
    );
    let (retired, _) = render(
        &Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::List {
                page: crate::features::pagination::Arguments::default(),
                removed: true,
                filters: crate::features::task::filter::Filters::default(),
                details: false,
            },
        },
        &json!({"workspaces": [], "tombstones": data["tombstones"]}),
        Style::plain(true),
    );
    assert!(retired.starts_with("Workspaces    0 registered\n"));
    assert!(retired.contains("Removed workspaces    1"));
    assert!(retired.contains("acme#old    0123   retained"));
    let (current, _) = render(
        &Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::List {
                page: crate::features::pagination::Arguments::default(),
                removed: false,
                filters: crate::features::task::filter::Filters::default(),
                details: false,
            },
        },
        &data,
        Style::plain(true),
    );
    assert!(!current.contains("acme#old"));
    let (empty, _) = render(
        &Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::List {
                page: crate::features::pagination::Arguments::default(),
                removed: false,
                filters: crate::features::task::filter::Filters::default(),
                details: false,
            },
        },
        &json!({"workspaces": [], "tombstones": []}),
        Style::plain(true),
    );
    assert_eq!(
        empty,
        "No workspaces.\n→ create one with hub workspace create NAME"
    );
}

#[test]
fn creation_reports_the_root_outcome_in_every_operation_phase() {
    for phase in [
        "succeeded",
        "failed",
        "recovery_required",
        "effect_pending",
        "cancelled",
    ] {
        let data = json!({
            "workspace":{"address":"acme#feature","checkout":{"path":"/acme-feature"}},
            "operation":{"phase":phase,"detail":"git_prepare","message":"Checkout preparation failed"},
            "root_workspace":{"workspace_id":"root-id","outcome":"created"}
        });
        let (output, code) = render(&create_command(), &data, Style::plain(false));
        assert!(output.contains("root workspace"), "{phase}: {output}");
        assert!(output.contains("created (root-id)"), "{phase}: {output}");
        assert_eq!(output.matches("created (root-id)").count(), 1);
        assert_eq!(
            code,
            u8::from(matches!(phase, "failed" | "recovery_required"))
        );
    }
}

#[test]
fn creation_counts_and_lists_a_path_several_patterns_match_once() {
    let row = |pattern: &str, path: Option<&str>, outcome: &str| json!({"pattern": pattern, "path": path, "outcome": outcome, "message": "boom"});
    let data = json!({
        "operation": {"phase": "succeeded"},
        "workspace": {"address": "acme#feature", "copies": [
            row("deps/*", Some("deps/left"), "copied"),
            row("deps/*", Some("deps/right"), "failed"),
            row("deps/left", Some("deps/left"), "copied"),
            row("deps/right", Some("deps/right"), "failed"),
            row("missing/*", None, "missing"),
        ]}
    });
    let (output, _) = render(&create_command(), &data, Style::plain(false));
    assert!(output.contains("1 of 3 paths"), "{output}");
    assert_eq!(
        output.matches("deps/right: failed: boom").count(),
        1,
        "{output}"
    );
    assert!(output.contains("missing/*: missing"), "{output}");
}

#[test]
fn operations_lead_with_one_result_line() {
    let start = create_command();
    let workspace = json!({"address": "acme#feature", "runtime": running()["runtime"], "urls": running()["urls"]});
    let (done, code) = render(
        &start,
        &json!({"operation": {"phase": "succeeded"}, "workspace": workspace}),
        Style::plain(true),
    );
    assert_eq!(code, 0);
    assert!(
        done.starts_with("✓ created acme#feature\n    api      ready"),
        "{done}"
    );
    let (pending, _) = render(
        &start,
        &json!({"operation": {"phase": "effect_pending"}, "detached": true, "workspace": workspace}),
        Style::plain(true),
    );
    assert_eq!(
        pending,
        "→ stopped waiting; still effect pending acme#feature\n→ hub workspace show -w acme#feature"
    );
    let remove = remove(
        "acme#feature",
        crate::interface::cli::RemovalOptions::default(),
        Some("d"),
    );
    let (removed, _) = render(
        &remove,
        &json!({"operation": {"phase": "succeeded"},
            "workspace": {"address": "acme#feature", "removal": {"checkout": "deleted"}}}),
        Style::plain(true),
    );
    assert_eq!(removed, "✓ removed checkout of acme#feature");
    let (cancelled, code) = render(
        &remove,
        &json!({"cancelled_by_user": true}),
        Style::plain(true),
    );
    assert_eq!((cancelled.as_str(), code), ("Nothing was deleted.", 0));
    let (cancelled, _) = render(
        &start,
        &json!({"cancelled_by_user": true}),
        Style::plain(true),
    );
    assert_eq!(cancelled, "Nothing was changed.");
}

#[test]
fn inventories_show_what_is_deleted_and_kept() {
    let reset = Command::Workspace {
        command: crate::interface::cli::WorkspaceCommand::DataReset {
            workspace: vec!["acme#feature".into()],
            workspaces: Vec::new(),
            confirm: None,
            request_id: None,
            no_wait: false,
        },
    };
    let data = json!({
        "confirmation_required": true, "address": "acme#feature", "digest": "abc",
        "targets": {
            "data": {"entries": 1}, "config": {"entries": 0}, "cache": {"entries": 3},
            "temporary": {"generations": 2, "entries": 5},
            "volumes": [{"name": "acme_state", "state": "present"}]
        },
        "retained": ["checkout", "branches"]
    });
    let (text, _) = render(&reset, &data, Style::plain(true));
    assert!(text.starts_with("data reset  acme#feature\n"));
    for expected in [
        "workspace data (9 entries), 1 owned volume",
        "  keeps    checkout, branches",
    ] {
        assert!(text.contains(expected), "{expected:?} missing in {text}");
    }
}

#[test]
fn errors_name_the_next_step_and_keep_the_code() {
    assert_eq!(
        error(
            &Error::new("runtime_active", "stop the workspace first"),
            Style::plain(true)
        ),
        "hub: stop the workspace first\n→ stop it with hub process stop, or exit its shell or exec\n  runtime_active"
    );
    assert_eq!(
        error(
            &Error::new("unknown_code", "something else"),
            Style::plain(false)
        ),
        "hub: something else\n  unknown_code"
    );
    assert_eq!(
        error(
            &Error::new("workspace_selection", "choose a workspace"),
            Style::plain(false)
        ),
        "hub: choose a workspace\n-> name a workspace; hub workspace list shows them\n  workspace_selection"
    );
    // A refusal that lists the matching IDs needs no further hint.
    let mut ambiguous = Error::new("workspace_selection", "several match: a, b");
    ambiguous.context.insert("matches".into(), json!([]));
    assert_eq!(
        error(&ambiguous, Style::plain(false)),
        "hub: several match: a, b\n  workspace_selection"
    );
}

#[test]
fn progress_reports_each_service_once_per_reportable_phase() {
    let mut progress = Progress::new(Style::plain(true));
    let at = |api: &str, web: &str| json!({"workspace": {"runtime": {"services": {"api": {"phase": api}, "web": {"phase": web}}}}});
    assert_eq!(
        progress.update(&at("launching", "pending")),
        Vec::<String>::new()
    );
    assert_eq!(progress.update(&at("ready", "pending")), ["  ready    api"]);
    assert_eq!(
        progress.update(&at("ready", "launching")),
        Vec::<String>::new()
    );
    assert_eq!(progress.update(&at("ready", "failed")), ["  failed   web"]);
}

#[test]
fn progress_reports_each_copy_once_as_it_starts() {
    let mut progress = Progress::new(Style::plain(true));
    let copying = |done: u64, path: &str| {
        json!({"operation": {"phase": "effect_pending"},
            "copying": {"done": done, "total": 2, "path": path}})
    };
    assert_eq!(
        progress.update(&copying(0, "apps/web/node_modules")),
        ["  copying  apps/web/node_modules (1 of 2)"]
    );
    assert_eq!(
        progress.update(&copying(0, "apps/web/node_modules")),
        Vec::<String>::new()
    );
    assert_eq!(
        progress.update(&copying(1, "vendor")),
        ["  copying  vendor (2 of 2)"]
    );
    assert_eq!(
        progress.update(&json!({"operation": {"phase": "succeeded"}})),
        Vec::<String>::new()
    );
}

#[test]
fn progress_reports_each_removal_step_once() {
    let mut progress = Progress::new(Style::plain(true));
    let removing = |results: Value| {
        json!({"operation": {"phase": "effect_pending", "cleanup": {
            "kind": "cleanup", "delete_checkout": true, "results": results}}})
    };
    let deleted = json!({"deleted": 1, "absent": 0});
    assert_eq!(
        progress.update(&removing(json!({}))),
        ["  Removing the checkout"]
    );
    assert_eq!(progress.update(&removing(json!({}))), Vec::<String>::new());
    assert_eq!(
        progress.update(&removing(json!({"checkout": deleted}))),
        ["  Finishing the removal"]
    );
}

#[test]
fn drain_progress_renders_optional_blocker_details() {
    let mut progress = Progress::new(Style::plain(false));
    let mut cleanup = json!({"manager_drain":"cleanup","elapsed_seconds":5});
    assert_eq!(
        progress.update(&cleanup),
        ["Manager still draining after 5s"]
    );

    cleanup["blockers_total"] = json!(1);
    cleanup["cleanup_error"] = json!("compose_engine_changed");
    assert_eq!(
        progress.update(&cleanup),
        ["Manager still draining after 5s (1 blocker). Cleanup reports compose_engine_changed"]
    );

    cleanup["blockers_total"] = json!(2);
    cleanup["cleanup_error"] = json!("compose_timeout\n");
    assert_eq!(
        progress.update(&cleanup),
        ["Manager still draining after 5s (2 blockers). Cleanup reports compose_timeout\\n"]
    );
}

#[test]
fn operation_show_reports_compose_cleanup_and_retry_activity() {
    let command = Command::Operation {
        command: crate::interface::cli::OperationCommand::Show {
            ids: vec!["cleanup".into()],
        },
    };
    let mut data = json!({
        "operation":{"phase":"recovery_required"},
        "workspace":{"address":"acme#feature"},
        "recovery":{"status":"blocked","targets":[
            {"cleanup_error":{"message":"Docker engine changed"},
             "next_action":"Restore the recorded engine."},
            {"error":{"message":"Earlier recovery error"}}
        ]},
        "cleanup_attempt":{"id":"attempt-1","stage":"checking_receipts"},
        "next_retry_at":crate::workspaces::model::now().saturating_add(90)
    });
    let (output, code) = render(&command, &data, Style::plain(false));
    assert_eq!(code, 1);
    for text in [
        "Docker engine changed",
        "Restore the recorded engine.",
        "Earlier recovery error",
        "checking receipts (attempt attempt-1)",
        "next retry",
    ] {
        assert!(output.contains(text), "{output}");
    }
    data["cleanup_attempt"] = Value::Null;
    data["cleanup_worker"] = json!("runtime_worker");
    data["operation"]["phase"] = json!("succeeded");
    let (output, code) = render(&command, &data, Style::plain(false));
    assert_eq!(code, 0);
    assert!(output.contains("runtime worker active"), "{output}");
    assert!(output.contains("Docker engine changed"), "{output}");
}

#[test]
fn urls_doctor_gateway_and_recovery_use_words() {
    let (urls, _) = render(
        &process(ProcessCommand::Url {
            workspace: None,
            page: crate::features::pagination::Arguments::default(),
        }),
        &json!({"address": "acme#feature", "state": "running", "next_cursor": null, "items": [
            {"kind": "port", "name": "WEB_PORT", "endpoint": "127.0.0.1:5000"},
            {"kind": "route", "name": "web", "route": {"gateway_url": "http://web.s1.localhost:7300/", "direct_url": "http://127.0.0.1:5000/"}}]}),
        Style::plain(true),
    );
    assert!(urls.contains("  web      http://web.s1.localhost:7300/"));
    assert!(urls.contains("  WEB_PORT 127.0.0.1:5000"));
    let (doctor, _) = render(
        &Command::Doctor { execution: None },
        &json!({"hub_version": "0.1.0", "native_runtime": {"supported": true},
            "project": {"root": "/acme", "discovery": {"ok": true}, "initialized": false, "manager": {"running": false}},
            "git": {"installed": true, "version": "git version 2.56.0"},
            "agent_hosts": [{"id": "claude", "detected": false}, {"id": "codex", "detected": true}],
            "configuration": {"present": false}, "docker": {"required": false}}),
        Style::plain(true),
    );
    assert!(doctor.contains("  git      ✓ git version 2.56.0"));
    assert!(doctor.contains("  agents   ✓ codex"), "{doctor}");
    assert!(
        doctor.contains("  config   - no hub.yml or .config/hub.yml here"),
        "{doctor}"
    );
    let (gateway, _) = render(
        &gateway_command(GatewayCommand::Status),
        &json!({"listening": "127.0.0.1:7300", "routes": 2, "published": 1, "error": null}),
        Style::plain(true),
    );
    assert_eq!(
        gateway,
        "✓ gateway on 127.0.0.1:7300  2 routes, 1 published"
    );
}

#[test]
fn retired_workspace_status_identifies_the_resources_it_keeps() {
    let (output, code) = render(
        &status_command(),
        &json!({"address":"acme#feature","id":"workspace-id","state":"removed",
            "checkout":"/work/feature","data_path":"/state/workspaces/id/data",
            "removal":{"checkout":"retained"}}),
        Style::plain(false),
    );
    assert_eq!(code, 0);
    assert!(output.starts_with("acme#feature  removed\n"));
    assert!(output.contains("checkout /work/feature (retained)"));
    assert!(output.contains("data     /state/workspaces/id/data"));
    assert!(output.contains("id       workspace-id"));
    assert!(!output.contains("services"));
}

#[test]
fn manager_stop_and_gateway_refusals_describe_retention_and_availability() {
    let stop = Command::Manager {
        command: ManagerCommand::Stop,
    };
    let (stopped, _) = render(
        &stop,
        &json!({"retained_workspaces":2}),
        Style::plain(false),
    );
    assert_eq!(stopped, "ok manager stopped; 2 workspaces kept");
    let (absent, _) = render(
        &stop,
        &json!({"shutdown":true,"running":false}),
        Style::plain(false),
    );
    assert_eq!(absent, "ok manager stopped");
    let (disabled, _) = render(
        &gateway_command(GatewayCommand::Disable),
        &json!({}),
        Style::plain(false),
    );
    assert_eq!(disabled, "ok gateway disabled");
    let (refused, _) = render(
        &gateway_command(GatewayCommand::Status),
        &json!({"listening":null,"error":{"port":4780,"code":"address_in_use"}}),
        Style::plain(false),
    );
    assert_eq!(
        refused,
        "- gateway off\nx port 4780 refused: address_in_use"
    );
}

#[test]
fn doctor_distinguishes_invalid_configuration_from_unavailable_prerequisites() {
    let mut data = json!({"hub_version":"test","native_runtime":{"supported":false,"reason":"unsupported host"},
        "project":{"root":"/acme","discovery":{"ok":true},"initialized":true,"manager":{"running":true}},"git":{"installed":false},
        "agent_hosts":[{"id":"claude","detected":false}],
        "configuration":{"present":true,"valid":true,"services":2,"commands":3,
            "location":{"file":".config/hub.yml","shadowed":[]}},
        "docker":{"required":true,"ok":true}});
    let (valid, _) = render(
        &Command::Doctor { execution: None },
        &data,
        Style::plain(false),
    );
    for expected in [
        "runtime  x unsupported host",
        "project  ok /acme",
        "manager  ok running",
        "git      x not found",
        "agents   - none detected",
        "config   ok .config/hub.yml: 2 services, 3 commands",
        "docker   ok ready",
    ] {
        assert!(valid.contains(expected), "{valid}");
    }
    data["configuration"]["location"] = json!({"file":"hub.yml","shadowed":[".config/hub.yml"]});
    let (shadowed, _) = render(
        &Command::Doctor { execution: None },
        &data,
        Style::plain(false),
    );
    assert!(
        shadowed.contains("config   ok hub.yml: 2 services, 3 commands; .config/hub.yml not used"),
        "{shadowed}"
    );
    data["configuration"] =
        json!({"present":true,"valid":false,"error":"unknown command dependency"});
    data["docker"]["ok"] = json!(false);
    let (invalid, _) = render(
        &Command::Doctor { execution: None },
        &data,
        Style::plain(false),
    );
    assert!(invalid.contains("config   x unknown command dependency"));
    assert!(invalid.contains("docker   x required by hub.yml but not ready"));
}

#[test]
fn a_blocked_creation_names_its_retry_and_other_failures_point_to_status() {
    let workspace = json!({"name":"feature","runtime":{"services":{"web":{"phase":"failed"}}}});
    let (failed, code) = render(
        &create_command(),
        &json!({"workspace":workspace,"operation":{"phase":"failed","detail":"cleanup_unverified"}}),
        Style::plain(false),
    );
    assert_eq!(code, 1);
    assert!(
        failed.starts_with("x feature failed (cleanup_unverified)"),
        "{failed}"
    );
    assert!(failed.contains("web      failed"));
    assert!(
        failed.ends_with("-> hub workspace show -w feature"),
        "{failed}"
    );
    let retry = "hub workspace prepare feature --operation o1 --generation g1 --request-id r1";
    let (blocked, code) = render(
        &create_command(),
        &json!({"workspace":{"name":"feature","retry_command":retry},
            "operation":{"phase":"recovery_required","detail":"gate_failed"}}),
        Style::plain(false),
    );
    assert_eq!(code, 1);
    assert!(blocked.ends_with(&format!("-> {retry}")), "{blocked}");
    assert!(!blocked.contains("hub recover"), "{blocked}");
    let (cancelled, code) = render(
        &create_command(),
        &json!({"workspace":{"id":"workspace-id"},"operation":{"phase":"cancelled"}}),
        Style::plain(false),
    );
    assert_eq!((cancelled.as_str(), code), ("! cancelled workspace-id", 0));
}

#[test]
fn stopped_workspace_urls_offer_explicit_targets_and_checkout_deletion_keeps_the_branch() {
    let (urls, _) = render(
        &process(ProcessCommand::Url {
            workspace: None,
            page: crate::features::pagination::Arguments::default(),
        }),
        &json!({"address":"acme#feature","state":"stopped","next_cursor":null,"items":[{"kind":"route","name":"web","route":{"direct_url":"http://127.0.0.1:5000/"}}]}),
        Style::plain(false),
    );
    assert!(urls.contains("web      http://127.0.0.1:5000/"));
    assert!(urls.ends_with(
        "-> run an explicitly configured target with hub process run TARGET -w acme#feature"
    ));
    let remove = remove(
        "acme#feature",
        crate::interface::cli::RemovalOptions {
            keep: vec![
                crate::interface::cli::Keep::Branches,
                crate::interface::cli::Keep::Data,
            ],
            ..Default::default()
        },
        None,
    );
    let (inventory, _) = render(
        &remove,
        &json!({"confirmation_required":true,"address":"acme#feature","workspace_id":"0123","digest":"digest",
            "targets":{"checkout":{"path":"/work/feature","retained_branch":"feature"}},"retained":["branch","data"]}),
        Style::plain(false),
    );
    assert!(
        inventory.starts_with("remove workspace  acme#feature"),
        "{inventory}"
    );
    assert!(inventory.contains("keeps    branch, data"));
}

#[test]
fn removal_joins_an_unfinished_one_and_reports_a_folder_left_behind() {
    let remove = remove(
        "acme#feature",
        crate::interface::cli::RemovalOptions::default(),
        None,
    );
    let (inventory, _) = render(
        &remove,
        &json!({"confirmation_required":true,"address":"acme#feature","digest":"digest",
            "pending_operation":"op1","targets":{"checkout":{"path":"/work/feature"}}}),
        Style::plain(false),
    );
    assert!(
        inventory.contains("removal op1 was already confirmed; confirming again continues it"),
        "{inventory}"
    );
    let (done, code) = render(
        &remove,
        &json!({"workspace":{"address":"acme#feature"},"operation":{"phase":"succeeded",
            "cleanup":{"results":{"checkout":{"deleted":1,"absent":0,
                "remaining":{"path":"/work/feature","entries":2,"names":["node_modules","target"]}}}}}}),
        Style::plain(false),
    );
    assert_eq!(code, 0);
    assert!(
        done.contains("/work/feature (2 entries, such as node_modules, target)"),
        "{done}"
    );
}

#[test]
fn terminal_colors_preserve_workspace_identity_and_state_words() {
    let style = Style {
        profile: Some(canonic_tui_kit::theme::Presentation::default()),
        unicode: true,
    };
    let (ready, _) = render(&status_command(), &running(), style);
    assert!(ready.starts_with("\x1b[1macme#feature\x1b[0m  runtime: \x1b[32mrunning\x1b[0m"));
    assert!(ready.contains("\x1b[36mhttp://api.s1.localhost:7300/\x1b[0m"));
    assert!(ready.contains("\x1b[2mgeneration g1\x1b[0m"));
    let rgb = Style {
        profile: Some(canonic_tui_kit::theme::Presentation {
            colors: canonic_tui_kit::theme::ColorMode::TrueColor,
            ..canonic_tui_kit::theme::Presentation::default()
        }),
        ..style
    };
    let (truecolor, _) = render(&status_command(), &running(), rgb);
    assert!(truecolor.contains("\x1b[38;2;148;223;166mrunning\x1b[0m"));
    let mut failed = running();
    failed["state"] = json!("degraded");
    failed["runtime"]["failure"] = json!("web: service_exited");
    let (degraded, _) = render(&status_command(), &failed, style);
    assert!(degraded.contains("\x1b[33mdegraded\x1b[0m"));
    assert!(degraded.contains("\x1b[31mweb: service_exited\x1b[0m"));
}

#[test]
fn paged_lists_print_records_in_words_and_logs_keep_continuations_off_stdout() {
    let parse =
        |arguments: &[&str]| crate::interface::cli::Cli::parse_from(arguments.iter().copied());
    let processes = parse(&["hub", "process", "list"]);
    let (text, _) = render_result(
        &processes,
        &processes.command,
        &json!({"next_cursor":"abc","items":[
            {"kind":"execution","id":"e1","phase":"running","workspace_id":"w1"},
            {"kind":"instance","id":"i1","phase":"ready","target":"web","workspace_id":"w1"}]}),
        Style::plain(false),
    );
    assert!(!text.starts_with('{'), "{text}");
    assert!(
        text.contains("execution e1  running  workspace w1"),
        "{text}"
    );
    assert!(
        text.contains("instance i1  ready  web  workspace w1"),
        "{text}"
    );
    assert!(text.contains("\nNext: "), "{text}");
    let url = parse(&["hub", "process", "url"]);
    let (text, _) = render_result(
        &url,
        &url.command,
        &json!({"address":"acme#feature","state":"running","next_cursor":null,"items":[
            {"kind":"route","name":"web","route":{"direct_url":"http://127.0.0.1:5000/"}}]}),
        Style::plain(false),
    );
    assert!(text.contains("web      http://127.0.0.1:5000/"), "{text}");
    let logs = parse(&["hub", "process", "logs", "--service", "web"]);
    let data = json!({"bytes":crate::workspaces::base64::encode(b"ready\n"),"running":true,"next_cursor":"abc"});
    let (text, _) = render_result(&logs, &logs.command, &data, Style::plain(false));
    assert_eq!(text, "ready\n");
    assert!(log_continuation(&logs.command, &data).is_some_and(|hint| hint.starts_with("Next: ")));
    assert!(log_continuation(&url.command, &data).is_none());
}
