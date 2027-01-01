//! Pure agent contracts and adapter capability boundaries.

use super::{model::*, operations, state};
use crate::features::task::model::Document;
use crate::workspaces::model::{Binding, Origin, id};
use serde_json::json;

fn checkout() -> Binding {
    Binding {
        path: "/tmp/hub-checkout".into(),
        identity: crate::workspaces::model::Identity::default(),
    }
}

fn host() -> HostInfo {
    HostInfo {
        id: "host".into(),
        user_agent: "fixture".into(),
        capabilities: super::capabilities::unsupported(),
        details: json!({}),
    }
}

fn start(doc: &Document, input: &Input) -> (Document, Operation) {
    operations::admit(
        doc,
        "agent_start",
        input,
        &checkout(),
        "codex",
        &host(),
        &id().unwrap(),
        "context",
    )
    .unwrap()
}

#[test]
fn capability_matrix_never_claims_unaccepted_host_effects() {
    let codex = super::capabilities::capabilities("codex", true).unwrap();
    for name in ["start", "turn_start", "turn_message", "archive"] {
        assert_eq!(codex[name].status, "unverified", "{name}");
        assert!(super::capabilities::available(&codex, name).is_err());
    }
    assert_eq!(codex["inspect"].status, "available");
    assert_eq!(codex["terminal_message"].status, "available");
    let offline = super::capabilities::capabilities("codex", false).unwrap();
    assert_eq!(offline["inspect"].status, "unavailable");
    for kind in ["claude", "agy", "copilot-cli", "opencode", "gemini"] {
        let caps = super::capabilities::capabilities(kind, true).unwrap();
        assert_eq!(caps["terminal_launch"].status, "available");
        // Hub cannot tell when the other kinds wait for input.
        let message = if kind == "claude" {
            "available"
        } else {
            "unsupported"
        };
        assert_eq!(caps["terminal_message"].status, message, "{kind}");
        assert_eq!(
            caps.get("terminal_resume")
                .is_some_and(|capability| capability.status == "available"),
            kind == "claude",
            "{kind}"
        );
        assert!(
            caps.iter()
                .filter(|(name, _)| {
                    !matches!(
                        **name,
                        "terminal_launch" | "terminal_message" | "terminal_resume"
                    )
                })
                .all(|(_, capability)| capability.status == "unsupported"),
            "{kind}"
        );
        assert!(!super::read::can_start(&caps, false));
    }
    assert_eq!(super::adapter("gemini").unwrap().id(), "gemini");
    assert_eq!(super::adapter("agy").unwrap().id(), "agy");
    assert_eq!(super::adapter("copilot-cli").unwrap().id(), "copilot-cli");
    assert_eq!(super::adapter("opencode").unwrap().id(), "opencode");
    assert_eq!(super::adapter("qwen").unwrap().id(), "generic");
    assert_eq!(
        super::relay_kinds(),
        [
            "codex",
            "claude",
            "gemini",
            "agy",
            "copilot-cli",
            "opencode"
        ]
    );
    assert_eq!(
        super::adapter("acme-agent").err().unwrap().code,
        "agent_capability"
    );
}

#[test]
fn terminal_commands_never_contain_prompts_and_refuse_generic_models() {
    use super::capabilities::terminal_command;
    let root = std::path::Path::new("/tmp/acme/.hub/local/state");
    let checkout = std::path::Path::new("/tmp/acme-api");
    for (kind, program, model) in [
        ("claude", "claude", "opus"),
        ("gemini", "gemini", "gemini-2.5-pro"),
        ("agy", "agy", "gemini-4-neon-high"),
        ("copilot-cli", "copilot", "claude-sonnet-5.5"),
    ] {
        let command =
            terminal_command(kind, "acme#api", root, checkout, None, Some(model)).unwrap();
        assert!(
            command.ends_with(&format!("-- {program} --model '{model}'")),
            "{kind}: {command}"
        );
    }
    // OpenCode 2's interactive command has no model flag either.
    for kind in ["qwen", "opencode"] {
        let refused = terminal_command(kind, "acme#api", root, checkout, None, Some("x"));
        assert_eq!(refused.unwrap_err().code, "agent_capability", "{kind}");
    }
    assert!(
        terminal_command("opencode", "acme#api", root, checkout, None, None)
            .unwrap()
            .ends_with("-- opencode")
    );
    assert!(
        terminal_command("qwen", "acme#api", root, checkout, None, None)
            .unwrap()
            .ends_with("-w 'acme#api'")
    );
    for prompt in ["", "  ", &"x".repeat(128 * 1024 + 1)] {
        assert_eq!(
            super::capabilities::validate(None, Some(prompt))
                .unwrap_err()
                .code,
            "invocation"
        );
    }
}

/// The one project path the `-c projects={...}` override in `arguments`
/// trusts, read back as Codex parses it.
fn trusted_by(arguments: &[String]) -> String {
    let [flag, value] = arguments else {
        panic!("expected one override: {arguments:?}");
    };
    assert_eq!(flag, "-c");
    let parsed: toml_edit::DocumentMut = value.parse().unwrap();
    let projects = parsed["projects"].as_inline_table().unwrap();
    let [(path, entry)] = projects.iter().collect::<Vec<_>>()[..] else {
        panic!("expected one project: {value}");
    };
    assert_eq!(
        entry.as_inline_table().unwrap()["trust_level"].as_str(),
        Some("trusted")
    );
    path.to_owned()
}

#[test]
fn codex_launches_trust_a_workspace_checkout_the_user_or_hubs_record_vouches_for() {
    use super::codex::trust::{arguments as reviewed_arguments, grant};
    // The user's own trust decides here; Hub's record vouches for nothing.
    let arguments = |home: &std::path::Path, root: &std::path::Path, checkout: &std::path::Path| {
        reviewed_arguments(home, root, checkout, || false)
    };
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().join("acme");
    // Windows forbids double quotes in file names.
    let checkout = folder.path().join(if cfg!(windows) {
        "acme api 'b'"
    } else {
        r#"acme "api" 'b'"#
    });
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&checkout).unwrap();
    let home = folder.path().join("codex-home");
    std::fs::create_dir_all(&home).unwrap();
    let config = home.join("config.toml");
    let write = |text: &str| std::fs::write(&config, text).unwrap();
    let project = |path: &std::path::Path, level: &str| {
        let mut table = toml_edit::Table::new();
        table["trust_level"] = toml_edit::value(level);
        let mut projects = toml_edit::Table::new();
        projects.insert(&path.to_string_lossy(), toml_edit::Item::Table(table));
        let mut doc = toml_edit::DocumentMut::new();
        doc["model"] = toml_edit::value("example-model");
        doc["projects"] = toml_edit::Item::Table(projects);
        doc.to_string()
    };
    let resolved = checkout.canonicalize().unwrap();

    // Codex records the resolved folder; Hub may name the project through a link.
    let trusted = project(&root.canonicalize().unwrap(), "trusted");
    write(&trusted);
    let added = arguments(&home, &root, &checkout);
    assert_eq!(trusted_by(&added), resolved.to_string_lossy());
    assert_eq!(std::fs::read_to_string(&config).unwrap(), trusted);
    // The literal path form also matches.
    write(&project(&root, "trusted"));
    assert_eq!(
        trusted_by(&arguments(&home, &root, &checkout)),
        resolved.to_string_lossy()
    );

    // Untrusted, absent, missing, malformed or relative configuration adds nothing.
    for text in [
        project(&root, "untrusted"),
        project(&folder.path().join("other"), "trusted"),
        "projects = 1\n".into(),
        "[projects\n".into(),
    ] {
        write(&text);
        assert_eq!(
            arguments(&home, &root, &checkout),
            Vec::<String>::new(),
            "{text}"
        );
    }
    std::fs::remove_file(&config).unwrap();
    assert_eq!(arguments(&home, &root, &checkout), Vec::<String>::new());
    assert_eq!(
        arguments(std::path::Path::new("codex-home"), &root, &checkout),
        Vec::<String>::new()
    );

    // A checkout the user already decided on keeps that decision.
    let mut both: toml_edit::DocumentMut = project(&root, "trusted").parse().unwrap();
    let mut untrusted = toml_edit::Table::new();
    untrusted["trust_level"] = toml_edit::value("untrusted");
    both["projects"].as_table_mut().unwrap().insert(
        &resolved.to_string_lossy(),
        toml_edit::Item::Table(untrusted),
    );
    write(&both.to_string());
    assert_eq!(arguments(&home, &root, &checkout), Vec::<String>::new());
    assert_eq!(grant(&home, &root, &checkout, || true), None);

    // Hub's record vouches for its checkout without any trust entry, and the
    // root stays out of the launch; the user's refusal still wins.
    write("model = \"example-model\"\n");
    assert_eq!(grant(&home, &root, &checkout, || true), Some(false));
    assert_eq!(
        trusted_by(&reviewed_arguments(&home, &root, &checkout, || true)),
        resolved.to_string_lossy()
    );
    write(&project(&root, "trusted"));
    assert_eq!(grant(&home, &root, &checkout, || true), Some(true));
    write(&project(&root, "untrusted"));
    assert_eq!(grant(&home, &root, &checkout, || true), None);
    std::fs::remove_file(&config).unwrap();
    assert_eq!(grant(&home, &root, &checkout, || true), Some(false));
    write("[projects\n");
    assert_eq!(grant(&home, &root, &checkout, || true), None);
}

#[test]
fn codex_home_follows_codex_home_overrides() {
    use crate::integrations::agent_setup::codex_home;
    let home = std::path::Path::new("/home/acme");
    assert_eq!(
        codex_home(&std::collections::BTreeMap::new(), home),
        home.join(".codex")
    );
    let overridden = [("codex".to_owned(), "/srv/acme-codex".into())].into();
    assert_eq!(
        codex_home(&overridden, home),
        std::path::Path::new("/srv/acme-codex")
    );
}

#[cfg(unix)]
#[test]
fn local_terminal_invocations_use_catalog_executables_and_interactive_prompts() {
    use super::capabilities::{terminal_invocation, terminal_program};
    let prompt = "--help; literal prompt";
    let interactive = format!("--prompt-interactive={prompt}");
    let copilot_prompt = format!("--interactive={prompt}");
    let opencode_prompt = format!("--prompt={prompt}");
    let cases: &[(&str, &[&str], bool)] = &[
        ("claude", &["claude", "--", prompt], false),
        ("codex", &["codex", "--", prompt], false),
        ("copilot-cli", &["copilot", &copilot_prompt], false),
        (
            "gemini",
            &["gemini", "--screen-reader", &interactive],
            false,
        ),
        ("agy", &["agy", &interactive], false),
        ("qwen", &["qwen", &interactive], false),
        ("cline-cli", &["cline", "-i", "--", prompt], false),
        ("droid", &["droid", "--", prompt], false),
        ("kiro", &["kiro-cli", "chat", "--", prompt], false),
        ("kimi", &["kimi"], true),
        ("amp", &["amp"], true),
        ("opencode", &["opencode", &opencode_prompt], false),
        ("augment-cli", &["auggie"], true),
    ];
    let available = crate::integrations::hosts::ids()
        .filter(|kind| terminal_program(kind).is_some())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(available, cases.iter().map(|(kind, _, _)| *kind).collect());
    for &(kind, argv, manual) in cases {
        let invocation = terminal_invocation(kind, None, Some(prompt)).unwrap();
        assert_eq!(invocation.argv, argv, "{kind}");
        assert_eq!(
            invocation.pending_prompt,
            manual.then_some(prompt),
            "{kind}"
        );
        let empty = terminal_invocation(kind, None, None).unwrap();
        assert_eq!(empty.pending_prompt, None, "{kind}");
        assert!(empty.argv.len() <= 2, "{kind}: {:?}", empty.argv);
    }
    for (kind, expected_argv) in [
        (
            "gemini",
            vec!["gemini", "--screen-reader", "--model=gemini-2.5-pro"],
        ),
        ("agy", vec!["agy", "--model=gemini-4-neon-high"]),
        ("copilot-cli", vec!["copilot", "--model=claude-sonnet-5.5"]),
    ] {
        let model = expected_argv
            .last()
            .unwrap()
            .strip_prefix("--model=")
            .unwrap();
        let selected = terminal_invocation(kind, Some(model), None).unwrap();
        assert_eq!(selected.argv, expected_argv);
        assert!(super::adapter(kind).unwrap().supports_detached_terminal());
    }
    // A leading slash command reaches Claude Code as the interactive
    // session's typed first turn, so it runs the checkout's skill.
    let skill = "/acme-flow Resolve the issue";
    let invocation = terminal_invocation("claude", None, Some(skill)).unwrap();
    assert_eq!(invocation.argv, ["claude", "--", skill]);
    assert_eq!(invocation.pending_prompt, None);
    for kind in ["cursor", "copilot-vscode", "goose", "/bin/sh"] {
        assert_eq!(terminal_program(kind), None, "{kind}");
    }
    let selected = terminal_invocation("kiro", Some("example-model"), None).unwrap();
    assert_eq!(selected.argv, ["kiro-cli", "chat", "--model=example-model"]);
    for kind in ["amp", "opencode"] {
        let refused = terminal_invocation(kind, Some("example-model"), None);
        assert_eq!(refused.err().unwrap().code, "agent_capability", "{kind}");
    }
    assert!(
        super::adapter("opencode")
            .unwrap()
            .supports_detached_terminal()
    );
}

#[test]
fn admission_retry_and_cancellation_preserve_unknown_effects() {
    let doc = Document {
        workspace_id: id().unwrap(),
        ..Default::default()
    };
    let input = Input {
        workspace: doc.workspace_id.clone(),
        kind: Some("codex".into()),
        request_id: Some(id().unwrap()),
        ..Default::default()
    };
    let (mut next, operation) = start(&doc, &input);
    assert_eq!(
        doc.revision, next.revision,
        "agent work never revises the task"
    );
    assert_eq!(next.agents[&operation.agent_id].state, State::Starting);
    let host_mode = Input {
        shield_mode: Some("default".into()),
        ..input.clone()
    };
    assert_eq!(
        operations::existing(&next, "agent_start", &host_mode)
            .unwrap()
            .unwrap()
            .id,
        operation.id
    );
    let changed = Input {
        model: Some("other".into()),
        ..input.clone()
    };
    assert_eq!(
        operations::existing(&next, "agent_start", &changed)
            .unwrap_err()
            .code,
        "request_id"
    );
    next.agent_operations
        .get_mut(&operation.id)
        .unwrap()
        .sending = true;
    next = operations::cancel(&next, &operation.id, None, Origin::Cli).unwrap();
    assert_eq!(
        next.agent_operations[&operation.id].phase,
        Phase::OutcomeUnknown
    );
    assert_eq!(
        state::idle(&next, &operation.agent_id).unwrap_err().code,
        "agent_outcome_unknown"
    );
    // The in-flight call must settle before its unknown outcome is acknowledged.
    assert_eq!(
        operations::cancel(&next, &operation.id, Some("reviewed"), Origin::Cli)
            .unwrap_err()
            .code,
        "agent_busy"
    );
    next.agent_operations
        .get_mut(&operation.id)
        .unwrap()
        .sending = false;
    assert_eq!(
        operations::cancel(&next, &operation.id, None, Origin::Cli)
            .unwrap_err()
            .code,
        "invocation",
        "acknowledging an unknown outcome needs a reason"
    );
    let acknowledged = operations::cancel(
        &next,
        &operation.id,
        Some("reviewed in the host"),
        Origin::Mcp,
    )
    .unwrap();
    let ack = acknowledged.agent_operations[&operation.id]
        .acknowledged_unknown
        .as_ref()
        .unwrap();
    assert_eq!(ack.reason, "reviewed in the host");
    assert_eq!(ack.origin, Origin::Mcp);
    assert_eq!(
        acknowledged.agent_operations[&operation.id].phase,
        Phase::OutcomeUnknown,
        "acknowledgement keeps the original uncertain outcome"
    );
    // A start without a thread receipt leaves no agent once acknowledged.
    assert!(!acknowledged.agents.contains_key(&operation.agent_id));
    state::validate(&acknowledged).unwrap();
}

#[test]
fn outward_requests_check_state_sequence_and_task_status() {
    let doc = Document {
        workspace_id: id().unwrap(),
        ..Default::default()
    };
    let (mut doc, operation) = start(&doc, &Input::default());
    let agent = doc.agents.get_mut(&operation.agent_id).unwrap();
    agent.thread_id = "thread".into();
    agent.state = State::Active;
    agent.verification = Verification::Verified;
    doc.agent_operations.get_mut(&operation.id).unwrap().phase = Phase::Succeeded;
    let message = |sequence| Input {
        id: Some(operation.agent_id.clone()),
        prompt: Some("Continue".into()),
        if_operation_sequence: sequence,
        ..Default::default()
    };
    let admit = |doc: &Document, input: &Input| {
        operations::admit(
            doc,
            "agent_message",
            input,
            &checkout(),
            "codex",
            &host(),
            "manager",
            "context",
        )
    };
    let error = admit(&doc, &message(Some(3))).unwrap_err();
    assert_eq!(error.code, "agent_conflict");
    assert_eq!(error.context["operation_sequence"], 0);
    let (next, sent) = admit(&doc, &message(Some(0))).unwrap();
    assert_eq!(next.agents[&operation.agent_id].operation_sequence, 1);
    assert_eq!(sent.thread_id.as_deref(), Some("thread"));
    assert_eq!(
        admit(&next, &message(None)).unwrap_err().code,
        "agent_busy",
        "one outward request per agent"
    );
    let mut stopped = doc.clone();
    stopped.agents.get_mut(&operation.agent_id).unwrap().state = State::Stopped;
    assert_eq!(
        admit(&stopped, &message(None)).unwrap_err().code,
        "agent_stopped"
    );
    let mut moved = doc;
    moved
        .agents
        .get_mut(&operation.agent_id)
        .unwrap()
        .checkout
        .path = "/tmp/elsewhere".into();
    assert_eq!(
        admit(&moved, &message(None)).unwrap_err().code,
        "agent_unverified"
    );
}

#[test]
fn retention_releases_a_reservation_with_its_last_acknowledged_start() {
    let doc = Document {
        workspace_id: id().unwrap(),
        ..Default::default()
    };
    let (mut next, operation) = start(&doc, &Input::default());
    // The host started a thread but its workspace proof failed, so the
    // reservation kept no thread while the operation kept the receipt.
    let started = next.agent_operations.get_mut(&operation.id).unwrap();
    started.thread_id = Some("thread".into());
    started.phase = Phase::OutcomeUnknown;
    started.acknowledged_unknown = Some(Acknowledgement {
        reason: "reviewed".into(),
        origin: Origin::Cli,
        at: 1,
    });
    started.updated_at = 1;
    state::validate(&next).unwrap();
    for index in 0..32 {
        let mut settled = operation.clone();
        settled.id = id().unwrap();
        settled.request_id = id().unwrap();
        settled.agent_id = id().unwrap();
        settled.phase = Phase::Succeeded;
        settled.updated_at = 2 + index;
        next.agent_operations.insert(settled.id.clone(), settled);
    }
    operations::retain(&mut next);
    assert!(!next.agent_operations.contains_key(&operation.id));
    assert!(!next.agents.contains_key(&operation.agent_id));
    assert!(next.agent_expired.contains(&operation.request_id));
    state::validate(&next).unwrap();
    let retry = Input {
        request_id: Some(operation.request_id.clone()),
        ..Default::default()
    };
    assert_eq!(
        operations::existing(&next, "agent_start", &retry)
            .unwrap_err()
            .code,
        "agent_request_expired"
    );
}

#[test]
fn agent_help_describes_every_command_and_argument() {
    use clap::CommandFactory;
    fn help(command: &clap::Command) {
        assert!(
            command
                .get_about()
                .is_some_and(|about| !about.to_string().trim().is_empty()),
            "missing help for {}",
            command.get_name()
        );
        for argument in command
            .get_arguments()
            .filter(|argument| !argument.is_hide_set())
        {
            assert!(
                argument.get_help().is_some(),
                "missing help for {} {}",
                command.get_name(),
                argument.get_id()
            );
        }
        for child in command
            .get_subcommands()
            .filter(|child| !child.is_hide_set())
        {
            help(child);
        }
    }
    let command = crate::interface::cli::Cli::command();
    for name in ["task", "agent"] {
        help(command.find_subcommand(name).unwrap());
    }
}

#[test]
fn removed_conversation_and_preference_commands_are_rejected() {
    use clap::{CommandFactory, Parser};
    crate::interface::cli::Cli::command().debug_assert();
    for args in [
        vec!["hub", "conversation", "list"],
        vec!["hub", "conversation", "open", "--agent", "codex"],
        vec!["hub", "agent", "preference", "get"],
        vec!["hub", "agent", "show"],
        vec!["hub", "agent", "start"],
        vec!["hub", "agent", "message", "a"],
        vec!["hub", "agent", "start", "codex", "--mode", "resume"],
        vec!["hub", "agent", "inspect", "codex"],
        vec!["hub", "next"],
        vec!["hub", "content", "show"],
        vec!["hub", "roadmap", "next"],
    ] {
        assert!(
            crate::interface::cli::Cli::try_parse_from(&args).is_err(),
            "{args:?}"
        );
    }
}

#[test]
fn terminal_view_marks_observable_and_non_observable_agent_kinds() {
    use crate::execution::graph::{Execution, ExecutionPhase};
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    let root = Path::new("/tmp/acme/.hub/local/state");
    let state = crate::workspaces::model::Registry::default();
    for (kind, observable) in [
        ("claude", true),
        ("codex", true),
        ("agy", false),
        ("copilot-cli", false),
        ("opencode", false),
        ("gemini", false),
    ] {
        let execution = Execution {
            id: "exec-1".into(),
            operation_id: "op-1".into(),
            workspace_id: "ws-1".into(),
            manager_id: "mgr-1".into(),
            request_digest: "digest".into(),
            detached: false,
            phase: ExecutionPhase::Running,
            roots: BTreeMap::new(),
            nodes: BTreeSet::new(),
            service_references: BTreeSet::new(),
            references_released: false,
            reason: None,
            failure: None,
            configuration_digest: None,
            command_kind: None,
            timeout_ms: None,
            binding: None,
            agent_kind: Some(kind.into()),
            finished: None,
        };
        let view = super::read::terminal_view(root, &state, &execution);
        assert_eq!(view["turn_observable"], observable, "{kind}: {view}");
        assert!(view["attach_command"].is_string(), "{kind}: {view}");
        if observable {
            assert!(view.get("observation_hint").is_none(), "{kind}: {view}");
        } else {
            assert_eq!(
                view["observation_hint"],
                super::TERMINAL_OBSERVATION_HINT,
                "{kind}: {view}"
            );
        }
    }
}

#[test]
#[cfg(target_os = "macos")]
fn terminal_view_omits_attach_command_for_relayed_agent_run_turns() {
    use crate::execution::graph::ExecutionPhase;
    use crate::workspaces::client::agent_terminal::wait::tests::execution_fixture;

    let (_temp, root, id, _) = execution_fixture(true, ExecutionPhase::Running);
    let mut state = crate::workspaces::storage::Store::snapshot(&root).unwrap();
    // Without a cached node plan, the run's plan file decides.
    state.node_plans.clear();
    let execution = state.executions.executions.get(&id).unwrap();
    let view = super::read::terminal_view(&root, &state, execution);
    assert_eq!(view["turn_observable"], false, "{view}");
    assert!(view.get("attach_command").is_none(), "{view}");
    assert_eq!(view["observation_hint"], super::RELAY_OBSERVATION_HINT);
    let rendered = super::presentation::render(&json!({"agent": view}));
    assert!(!rendered.contains("  attach"), "{rendered}");
    assert!(rendered.contains("task_show"), "{rendered}");
}

#[test]
fn submissions_paste_text_and_refuse_key_presses() {
    assert_eq!(
        super::submission("Fix it\n\tnow").unwrap(),
        b"\x1b[200~Fix it\n\tnow\x1b[201~\r"
    );
    for refused in ["", "  \n", "1\r", "go\x1b[201~\r1", "\x03", "y\u{7f}"] {
        assert_eq!(super::submission(refused), None, "{refused:?}");
    }
}
