use super::*;
use crate::integrations::agent_config::layout::{Root, Scope};
use crate::integrations::agent_config::sources::Snapshot;
use crate::integrations::agent_config::{publication, resolve};
use crate::interface::mcp::approvals::{Action, Approvals};
use crate::interface::mcp::catalog;
use crate::interface::output::shell_quote;
use canonic_mcp_kit::{Inbound, RequestContext, Session, stdio::Outcome};
use serde_json::json;
use std::{collections::BTreeMap, fmt::Write, fs, sync::Arc};

/// What applied setup reports about the workspace, which needs a Unix host.
const REGISTRATION: &str = if cfg!(unix) {
    "registered"
} else {
    "unsupported"
};

fn codex_only() -> Vec<String> {
    vec!["codex".into()]
}

fn no_agents() -> Vec<String> {
    Vec::new()
}

fn trace_hooks(host: &str) -> Value {
    let events = [
        "Interrupt",
        "PostToolUse",
        "SessionEnd",
        "SessionStart",
        "Stop",
        "SubagentStart",
        "SubagentStop",
        "UserPromptSubmit",
    ];
    let group = json!([{"hooks":[{
        "type":"command", "command":format!("hub __trace-hook {host}"), "timeout":5
    }]}]);
    events
        .into_iter()
        .chain(
            ["PostToolUseFailure", "PostModelSwitch"]
                .into_iter()
                .filter(|_| host == "claude"),
        )
        .map(|event| (event.to_owned(), group.clone()))
        .collect()
}

/// A project set up for Claude Code and Codex whose owned entries a generator
/// then removed.
struct Project {
    temp: tempfile::TempDir,
    cli: Cli,
    environment: Environment,
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        fs::create_dir_all(path.join(".hub/mcp")).unwrap();
        fs::create_dir(path.join("locks")).unwrap();
        fs::write(path.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        fs::write(
            path.join(".hub/mcp/acme.yml"),
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
        )
        .unwrap();
        let environment = Environment {
            lock_dir: path.join("locks"),
            agent_homes: BTreeMap::new(),
            auth_settings: None,
            installed_hub: None,
        };
        let project = Self {
            temp,
            cli: Cli {
                root: path,
                root_explicit: true,
                ..crate::interface::mcp::tests::cli()
            },
            environment,
        };
        project
            .plan(&["claude", "codex"])
            .apply(&project.environment)
            .unwrap();
        fs::write(project.cli.root.join(".mcp.json"), "{}\n").unwrap();
        fs::write(
            project.cli.root.join(".codex/config.toml"),
            "model = \"acme\"\n",
        )
        .unwrap();
        project
    }

    fn root(&self) -> Root {
        Root::new(self.cli.root.clone(), Scope::Project)
    }

    fn plan(&self, agents: &[&str]) -> publication::Plan {
        let mut snapshot = Snapshot::capture(&self.root()).unwrap();
        snapshot.agents = agents.iter().map(|agent| (*agent).to_owned()).collect();
        let effective = resolve::resolve(snapshot).unwrap();
        publication::plan(
            &effective,
            &publication::projection::Selection::default(),
            true,
            &self.environment,
        )
        .unwrap()
    }

    fn step(&self, arguments: &Value) -> Step {
        setup_with(
            &self.cli,
            &args(arguments),
            self.environment.clone(),
            codex_only,
            false,
        )
    }

    fn pending(&self) -> Setup {
        let Step::Ask { message, setup } = self.step(&json!({"adopt":true})) else {
            panic!("must ask")
        };
        assert!(
            message.contains("acme") && message.contains("codex"),
            "{message}"
        );
        assert!(message.len() < 2000, "setup must summarize the outcome");
        *setup
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.temp.path().join(file)).unwrap()
    }
}

#[test]
fn setup_requires_host_confirmation_and_preserves_the_exact_review() {
    let p = Project::new();
    let before = p.read(".codex/config.toml");
    let Step::Done(preview) = p.step(&json!({"adopt":true,"dry_run":true,"details":true})) else {
        panic!("preview")
    };
    assert_eq!(preview["data"]["applied"], false);
    assert_eq!(preview["data"]["changed"], true);
    assert_eq!(preview["data"]["setup_scope"], "project");
    assert_eq!(preview["data"]["project_configuration"]["state"], "missing");
    assert_eq!(preview["data"]["onboarding"]["configuration"], "create");
    assert_eq!(preview["data"]["agent_choice"], "recorded");
    assert!(preview["data"]["configuration"]["servers"].is_array());
    let human = commands::human(&preview["data"]);
    assert!(human.contains("state: missing"), "{human}");
    assert!(human.contains("destination: .mcp.json"), "{human}");
    for tool in ["tool: init", "workspace_list", "workspace_attach"] {
        assert!(!human.contains(tool), "{human}");
    }
    assert_eq!(
        p.pending().decide(Decision::Declined)["data"]["cancelled_by_user"],
        true
    );
    let unavailable = p.pending().decide(Decision::Unavailable);
    assert_eq!(unavailable["error"]["code"], "confirmation_unavailable");
    assert_eq!(p.read(".codex/config.toml"), before);
    assert_eq!(p.read(".mcp.json"), "{}\n");
    let accepted = p.pending().decide(Decision::Accepted);
    assert_eq!(accepted["ok"], true, "{accepted}");
    assert_eq!(accepted["data"]["changed"], true);
    assert_eq!(accepted["data"]["onboarding"]["configuration"], "present");
    assert!(p.temp.path().join("hub.yml").exists());
    assert!(p.read(".codex/config.toml").contains("acme-mcp"));
    assert!(p.read(".codex/config.toml").contains("model = \"acme\""));
    assert!(p.read(".mcp.json").contains("acme-mcp"));
    let Step::Done(noop) = p.step(&json!({"adopt":true})) else {
        panic!("unchanged must not ask again")
    };
    assert_eq!(noop["ok"], true);
    assert_eq!(noop["data"]["applied"], true);
    assert_eq!(noop["data"]["changed"], false);
    let result = envelopes::result(noop);
    let content = serde_json::to_value(&result.content[0]).unwrap();
    let text = content["text"].as_str().unwrap();
    assert!(text.contains("Already configured"), "{text}");
    assert!(!text.contains("Changed entries take effect"), "{text}");
}

#[test]
fn setup_reviews_claude_connection_approvals_before_writing_them() {
    let p = Fresh::new();
    let options = SetupArgs {
        agents: vec!["claude".into()],
        ..Default::default()
    };
    let prepare = || setup_with(&p.cli, &options, p.environment.clone(), no_agents, false);
    let settings = p.root.path.join(".claude/settings.local.json");
    let Step::Ask { message, setup } = prepare() else {
        panic!("Claude connection approvals need a decision");
    };
    assert!(
        message.contains("Approve 2 published MCP servers for Claude Code"),
        "{message}"
    );
    assert!(!settings.exists());
    assert_eq!(
        setup.decide(Decision::Declined)["data"]["cancelled_by_user"],
        true
    );
    assert!(!settings.exists());

    let Step::Ask { setup, .. } = prepare() else {
        panic!("declined setup must ask again");
    };
    let result = setup.decide(Decision::Accepted);
    assert_eq!(result["ok"], true, "{result}");
    let settings: Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
    let mut expected = json!({"enabledMcpjsonServers":["acme","hub"]});
    if cfg!(target_os = "macos") {
        expected["hooks"] = trace_hooks("claude");
    }
    assert_eq!(settings, expected);
    let Step::Done(repeat) = prepare() else {
        panic!("unchanged setup must not ask again");
    };
    assert_eq!(repeat["data"]["changes"], json!([]));

    // A missing key in a surviving document needs a decision, not adoption.
    let file = p.root.path.join(".claude/settings.local.json");
    let mut edited = expected;
    edited["enabledMcpjsonServers"] = json!([]);
    fs::write(&file, edited.to_string()).unwrap();
    let Step::Ask { message, setup } = prepare() else {
        panic!("missing approvals need review");
    };
    assert!(
        message.contains("Restore 2 missing Hub entries"),
        "{message}"
    );
    assert!(message.contains("disabledMcpjsonServers"));
    assert_eq!(
        setup.decide(Decision::Declined)["data"]["cancelled_by_user"],
        true
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), edited.to_string());
    let Step::Ask { setup, .. } = prepare() else {
        panic!("review again")
    };
    let restored = setup.decide(Decision::Accepted);
    assert_eq!(restored["ok"], true);
    assert!(!restored["data"]["changes"].to_string().contains("Cancel"));
    let Step::Done(repeat) = prepare() else {
        panic!("repair must converge")
    };
    assert_eq!(repeat["data"]["changed"], false);
}

#[test]
fn setup_initializes_and_registers_only_the_selected_project() {
    let p = Project::new();
    let server_directory = tempfile::tempdir().unwrap();
    let server = crate::interface::mcp::Server::new(&Cli {
        root: server_directory.path().canonicalize().unwrap(),
        root_explicit: true,
        ..crate::interface::mcp::tests::cli()
    });
    let cli = server.cli(&json!({"project":p.cli.root}));
    let Step::Ask { setup, message } = setup_with(
        &cli,
        &args(&json!({"adopt":true})),
        p.environment.clone(),
        codex_only,
        false,
    ) else {
        panic!("one setup decision");
    };
    assert!(message.contains("Create hub.yml"), "{message}");
    let accepted = setup.decide(Decision::Accepted);
    assert_eq!(accepted["ok"], true, "{accepted}");
    assert_eq!(accepted["data"]["onboarding"]["workspace"], REGISTRATION);
    assert!(p.cli.root.join("hub.yml").is_file());
    assert!(!server_directory.path().join("hub.yml").exists());
    assert!(!server_directory.path().join(".hub").exists());
}

#[test]
fn local_initialization_suggests_checking_the_selected_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let config = root.join("runtime.yml");
    let server = crate::interface::mcp::Server::new(&crate::interface::mcp::tests::cli());
    for local in [false, true] {
        let arguments = json!({"project":root,"config":config,"local":local});
        let mut cli = server.cli(&arguments);
        cli.command = crate::interface::mcp::commands::command("init", &arguments).unwrap();
        let result = crate::envelope(&cli);
        assert_eq!(result["ok"], true, "{result}");
        if local {
            let next = &result["data"]["next"];
            assert_eq!(
                *next,
                json!({"tool":"config_check","arguments":{"project":root,"config":config}})
            );
            let name = next["tool"].as_str().unwrap();
            canonic_mcp_kit::schema::validate(
                &catalog::catalog().unwrap().get(name).unwrap().input_schema,
                &next["arguments"],
            )
            .unwrap();
            let mut check = server.cli(&next["arguments"]);
            check.command =
                crate::interface::mcp::commands::command(name, &next["arguments"]).unwrap();
            let checked = crate::envelope(&check);
            assert_eq!(checked["ok"], true, "{checked}");
        }
    }
}

#[test]
fn setup_refuses_an_unavailable_selected_configuration_before_effects() {
    let mut p = Project::new();
    p.cli.config = Some(p.cli.root.join("missing.yml"));
    let Step::Done(refused) = p.step(&json!({"adopt":true,"dry_run":true})) else {
        panic!("refusal");
    };
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("--config")
    );
    assert!(!p.cli.root.join("hub.yml").exists());
    assert_eq!(p.read(".mcp.json"), "{}\n");
}

#[test]
fn setup_validates_existing_project_configuration_and_preserves_invalid_bytes() {
    let p = Project::new();
    fs::create_dir(p.cli.root.join(".config")).unwrap();
    let path = p.cli.root.join(".config/hub.yml");
    fs::write(&path, "invalid configuration").unwrap();
    let Step::Done(refused) = p.step(&json!({"adopt":true})) else {
        panic!("invalid configuration");
    };
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(fs::read_to_string(path).unwrap(), "invalid configuration");
    assert!(!p.cli.root.join("hub.yml").exists());
    assert_eq!(p.read(".mcp.json"), "{}\n");
}

#[test]
fn setup_project_readiness_respects_an_explicit_runtime_configuration() {
    let mut p = Project::new();
    let selected = p.cli.root.join("runtime.yml");
    fs::write(&selected, "version: 2\nservices: {}\ncommands: {}\n").unwrap();
    p.cli.config = Some(selected);
    let Step::Done(preview) = p.step(&json!({"adopt":true,"dry_run":true,"details":true})) else {
        panic!("preview");
    };
    assert_eq!(preview["data"]["project_configuration"]["state"], "present");
    assert_eq!(
        preview["data"]["project_configuration"]["location"]["file"],
        "runtime.yml"
    );
    assert_eq!(
        preview["data"]["project_configuration"]["location"]["explicit"],
        true
    );
}

#[test]
fn source_or_destination_changes_while_awaiting_acceptance_refuse_all_writes() {
    for source in [true, false] {
        let p = Project::new();
        let pending = p.pending();
        let file = if source {
            ".hub/mcp/acme.yml"
        } else {
            ".codex/config.toml"
        };
        let changed = format!("{}\n# changed during review\n", p.read(file));
        fs::write(p.temp.path().join(file), &changed).unwrap();
        let accepted = pending.decide(Decision::Accepted);
        assert_eq!(accepted["error"]["code"], "candidate_stale", "{accepted}");
        assert_eq!(p.read(file), changed);
        assert_eq!(p.read(".mcp.json"), "{}\n");
        assert!(!p.cli.root.join("hub.yml").exists());
        assert!(!p.cli.root.join(".hub/local/state").exists());
    }
}

#[test]
fn setup_changes_the_agent_choice_only_after_the_exact_host_review_is_accepted() {
    let p = Project::new();
    fs::remove_dir_all(p.temp.path().join(".hub/local/agent-config")).unwrap();
    let pending = || {
        let Step::Ask { setup, .. } = p.step(&json!({"agents":["codex"]})) else {
            panic!("setup confirmation")
        };
        setup
    };
    let choice = || {
        commands::choose(&p.root(), None, None, codex_only)
            .unwrap()
            .choice
    };
    let Step::Done(preview) = p.step(&json!({"agents":["codex"],"dry_run":true,"details":true}))
    else {
        panic!("preview")
    };
    assert_eq!(preview["data"]["agent_choice"], "selected", "{preview}");
    pending().decide(Decision::Declined);
    let unavailable = pending().decide(Decision::Unavailable);
    assert_eq!(unavailable["error"]["code"], "confirmation_unavailable");
    // Nothing recorded: setup would take the installed agents.
    assert_eq!(choice(), commands::Choice::Installed);
    let stale = pending();
    fs::write(
        p.temp.path().join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: changed-mcp\n",
    )
    .unwrap();
    assert_eq!(
        stale.decide(Decision::Accepted)["error"]["code"],
        "candidate_stale"
    );
    assert_eq!(choice(), commands::Choice::Installed);
    let result = pending().decide(Decision::Accepted);
    assert_eq!(result["ok"], true, "{result}");
    let chosen = commands::choose(&p.root(), None, None, no_agents).unwrap();
    assert_eq!(chosen.choice, commands::Choice::Recorded);
    assert_eq!(chosen.effective.agents.chosen, ["codex"]);
    assert!(p.read(".codex/config.toml").contains("changed-mcp"));
    assert!(!p.read(".mcp.json").contains("changed-mcp"));
    for (arguments, code) in [
        (
            json!({"agents":["unknown"]}),
            "agent_setup_invalid_selection",
        ),
        (
            json!({"agents":["codex"],"remove":true}),
            "agent_setup_invalid_selection",
        ),
    ] {
        let Step::Done(error) = p.step(&arguments) else {
            panic!("must refuse")
        };
        assert_eq!(error["error"]["code"], code, "{error}");
    }
}

/// An interrupted publication whose entry the developer edited no longer
/// blocks setup: the review names the changed entry, accepting it discards
/// the publication, and the next call reviews the publication again.
#[test]
fn setup_offers_to_discard_an_interrupted_publication_with_an_edited_entry() {
    let p = Project::new();
    let plan = p.plan(&["claude", "codex"]);
    plan.interrupt();
    fs::write(
        p.temp.path().join(".mcp.json"),
        "{\"mcpServers\":{\"acme\":{\"command\":\"edited-by-hand\"}}}\n",
    )
    .unwrap();
    let Step::Done(report) = p.step(&json!({"dry_run":true})) else {
        panic!("dry run")
    };
    assert_eq!(
        report["data"]["changes"],
        json!(["Keep independently edited entries and retire the unfinished publication"])
    );
    assert!(report["data"].get("unfinished_publication").is_none());
    let Step::Done(details) = p.step(&json!({"dry_run":true,"details":true})) else {
        panic!("detailed preview")
    };
    assert_eq!(
        details["data"]["unfinished_publication"]["action"],
        "discard"
    );
    let Step::Ask { message, setup } = p.step(&json!({})) else {
        panic!("must ask to discard")
    };
    assert!(message.contains("Keep 1 edited entry"), "{message}");
    assert!(message.len() < 1000, "{message}");
    assert!(!message.contains("edited-by-hand"));
    assert_eq!(
        setup.decide(Decision::Declined)["data"]["cancelled_by_user"],
        true
    );
    let Step::Ask { setup, .. } = p.step(&json!({})) else {
        panic!("declining leaves the publication unfinished")
    };
    let discarded = setup.decide(Decision::Accepted);
    assert_eq!(discarded["ok"], true, "{discarded}");
    assert_eq!(
        discarded["data"]["unfinished_publication"]["state"],
        "discarded"
    );
    assert!(p.read(".mcp.json").contains("edited-by-hand"));
    // The ordinary review follows the ownership rules: the edit is preserved.
    let Step::Done(conflict) = p.step(&json!({})) else {
        panic!("the edited entry is a conflict")
    };
    assert_eq!(
        conflict["error"]["code"], "ownership_conflict",
        "{conflict}"
    );
    assert!(p.read(".mcp.json").contains("edited-by-hand"));
}

#[test]
fn setup_explains_malformed_settings_that_block_connection_approval_recovery() {
    let p = Fresh::new();
    let mut snapshot = Snapshot::capture(&p.root).unwrap();
    snapshot.agents = vec!["claude".into()];
    let effective = resolve::resolve(snapshot).unwrap();
    let plan = publication::plan(
        &effective,
        &publication::projection::Selection::default(),
        false,
        &p.environment,
    )
    .unwrap();
    plan.interrupt();
    let settings = p.root.path.join(".claude/settings.json");
    fs::create_dir(settings.parent().unwrap()).unwrap();
    let malformed = r#"{"disabledMcpjsonServers":"fixture-private-value"}"#;
    fs::write(&settings, malformed).unwrap();
    let step = |arguments: &Value| {
        setup_with(
            &p.cli,
            &args(arguments),
            p.environment.clone(),
            no_agents,
            false,
        )
    };
    let diagnostic = ".claude/settings.json: disabledMcpjsonServers must be a list of strings; fix the file, then review again";
    let Step::Done(detailed) = step(&json!({"dry_run":true,"details":true})) else {
        panic!("expected a detailed preview");
    };
    let pending = &detailed["data"]["unfinished_publication"];
    assert_eq!(pending["action"], "discard");
    assert_eq!(pending["diagnostics"], json!([diagnostic]));
    assert!(!detailed.to_string().contains("fixture-private-value"));
    let Step::Done(compact) = step(&json!({"dry_run":true})) else {
        panic!("expected a compact preview");
    };
    assert_eq!(compact["data"]["recovery_diagnostics"], json!([diagnostic]));
    let Step::Ask { message, setup } = step(&json!({})) else {
        panic!("discard still needs confirmation");
    };
    assert!(message.contains(diagnostic), "{message}");
    assert!(!message.contains("fixture-private-value"));
    let discarded = setup.decide(Decision::Accepted);
    assert_eq!(
        discarded["data"]["unfinished_publication"]["state"],
        "discarded"
    );
    assert!(!p.root.path.join(".claude/settings.local.json").exists());
    assert!(!p.root.path.join(".mcp.json").exists());
    assert_eq!(fs::read_to_string(settings).unwrap(), malformed);
}

#[test]
fn setup_finishes_accepted_intent_before_reviewing_new_onboarding() {
    let p = Project::new();
    p.plan(&["claude", "codex"]).interrupt();
    let runtime = p.temp.path().join("hub.yml");
    fs::write(&runtime, "version: [\n").unwrap();
    let Step::Done(report) = p.step(&json!({"dry_run":true})) else {
        panic!("preview");
    };
    assert_eq!(
        report["data"]["changes"],
        json!(["Finish the interrupted setup"])
    );
    assert_eq!(p.read(".mcp.json"), "{}\n");
    let Step::Done(invalid) = p.step(&json!({})) else {
        panic!("invalid runtime configuration must block new onboarding");
    };
    assert_eq!(invalid["ok"], false, "{invalid}");
    assert!(invalid.to_string().contains("hub.yml"), "{invalid}");
    assert!(p.read(".mcp.json").contains("acme-mcp"));
    assert!(p.read(".codex/config.toml").contains("acme-mcp"));
    fs::remove_file(runtime).unwrap();
    let Step::Ask { setup, .. } = p.step(&json!({})) else {
        panic!("new Hub integration and onboarding need a decision");
    };
    assert!(p.read(".mcp.json").contains("acme-mcp"));
    assert!(p.read(".codex/config.toml").contains("acme-mcp"));
    let result = setup.decide(Decision::Accepted);
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["data"]["onboarding"]["workspace"], REGISTRATION);
}

fn context(extra: Value) -> Arc<RequestContext> {
    let Value::Object(extra) = extra else {
        panic!("request parameters must be an object")
    };
    let mut session = Session::try_new(
        Arc::new(catalog::catalog().unwrap()),
        crate::interface::mcp::options("", crate::features::agents::ProjectSelection::Explicit)
            .unwrap()
            .session,
    )
    .unwrap();
    let mut params = json!({"name":"setup","arguments":{"adopt":true},"_meta":{
        canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
        canonic_mcp_kit::modern::CAPABILITIES_KEY:{"elicitation":{"form":{}}}
    }});
    params.as_object_mut().unwrap().extend(extra);
    assert!(matches!(
        session
            .receive_value(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params})),
        Inbound::Tool { .. }
    ));
    session.request_context(&json!(1)).unwrap()
}

fn setup_call(arguments: &Value) -> canonic_mcp_kit::ToolCall {
    canonic_mcp_kit::ToolCall::from_params(&json!({"name":"setup","arguments":arguments})).unwrap()
}

#[test]
fn modern_setup_retains_the_plan_until_a_matching_single_use_user_answer() {
    let p = Project::new();
    let store = Approvals::default();
    let arguments = json!({"adopt":true});
    let Outcome::PendingInput(interim) = store.ask(
        &context(json!({})),
        "setup",
        &setup_call(&arguments),
        "Publish?",
        Action::Setup(Box::new(p.pending())),
    ) else {
        panic!("must show form")
    };
    assert_eq!(p.read(".mcp.json"), "{}\n");
    let answer = context(
        json!({"requestState":interim.result().as_value()["requestState"],"inputResponses":{"confirmation":{"action":"accept"}}}),
    );
    interim.mark_delivered();
    let approved = store.retry(&answer, "setup", &arguments).unwrap().unwrap();
    let result = approved
        .action
        .decide(&approved.name, &approved.arguments, approved.decision);
    assert_eq!(result["ok"], true, "{result}");
    assert!(p.read(".mcp.json").contains("acme-mcp"));
    assert!(store.retry(&answer, "setup", &arguments).is_err());
}

#[test]
fn unavailable_modern_confirmation_requires_a_capable_host() {
    let p = Project::new();
    let arguments = json!({"agents":["codex"],"adopt":true});
    let Step::Ask { setup, message } = p.step(&arguments) else {
        panic!("must ask before publication")
    };
    let mut no_form = (*context(json!({}))).clone();
    no_form.capabilities = json!({});
    let Outcome::Tool(tool) = Approvals::default().ask(
        &no_form,
        "setup",
        &setup_call(&arguments),
        &message,
        Action::Setup(setup),
    ) else {
        panic!("must refuse without host confirmation")
    };
    let envelope = tool.structured_content.unwrap();
    assert_eq!(envelope["error"]["code"], "confirmation_unavailable");
    let message = envelope["error"]["context"]["message"].as_str().unwrap();
    assert!(message.contains("MCP confirmation prompts"), "{message}");
    let root = shell_quote(&p.cli.root.to_string_lossy());
    assert!(
        message.contains(&format!(
            "`hub --project {root} setup --agent codex --adopt`"
        )),
        "{message}"
    );
    assert_eq!(p.read(".mcp.json"), "{}\n");
    assert_eq!(p.read(".codex/config.toml"), "model = \"acme\"\n");
}

#[test]
fn modern_setup_reports_an_oversized_review_without_publishing() {
    let p = Project::new();
    let Outcome::Tool(tool) = Approvals::default().ask(
        &context(json!({})),
        "setup",
        &setup_call(&json!({"adopt":true})),
        &"x".repeat(1024 * 1024),
        Action::Setup(Box::new(p.pending())),
    ) else {
        panic!("oversized review must return a tool error");
    };
    let envelope = tool.structured_content.unwrap();
    assert_eq!(
        envelope["error"]["code"], "confirmation_review_too_large",
        "{envelope}"
    );
    let root = shell_quote(&p.cli.root.to_string_lossy());
    let message = envelope["error"]["context"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!(
            "`hub --project {root} setup --agent claude --agent codex --adopt`"
        )),
        "{message}"
    );
    assert_eq!(p.read(".mcp.json"), "{}\n");
    assert_eq!(p.read(".codex/config.toml"), "model = \"acme\"\n");
}

#[test]
fn guided_choices_prepare_a_selected_plan_without_publishing_before_confirmation() {
    let project = Project::new();
    let original = json!({"select":true,"adopt":true});
    let selection = crate::interface::mcp::selections::prepare(&project.cli, "setup", &original)
        .unwrap()
        .unwrap();
    let answer = selection
        .question
        .answer(&json!({"action":"accept","content":{"agents":["codex"]}}))
        .unwrap();
    let arguments = selection
        .answer(canonic_mcp_kit::elicitation::Answer::Response(answer))
        .unwrap();
    let before = project.read(".codex/config.toml");
    let Step::Ask { message, setup } = project.step(&arguments) else {
        panic!("separate final confirmation")
    };
    assert_eq!(project.read(".codex/config.toml"), before);
    let store = Approvals::default();
    let Outcome::PendingInput(interim) = store.ask(
        &context(json!({})),
        "setup",
        &setup_call(&original),
        &message,
        Action::Setup(setup),
    ) else {
        panic!("confirmation")
    };
    let state = interim.result().as_value()["requestState"]
        .as_str()
        .unwrap();
    let response = context(
        json!({"requestState":state,"inputResponses":{"confirmation":{"action":"accept"}}}),
    );
    interim.mark_delivered();
    let approved = store.retry(&response, "setup", &original).unwrap().unwrap();
    assert_eq!(
        approved
            .action
            .decide("setup", &original, approved.decision)["ok"],
        true
    );
    assert!(
        project
            .read(".codex/config.toml")
            .contains("mcp_servers.acme")
    );
}

#[test]
fn unavailable_confirmation_leaves_user_scope_untouched() {
    let p = Project::new();
    let root = Root::new(p.cli.root.clone(), Scope::User);
    let mut snapshot = Snapshot::capture(&root).unwrap();
    snapshot.agents = vec!["codex".into()];
    let effective = resolve::resolve(snapshot).unwrap();
    let plan = publication::plan_repair_hooks(
        &effective,
        &publication::projection::Selection::default(),
        false,
        &p.environment,
    )
    .unwrap();
    let publication = Publication::from_plan(plan);
    assert!(publication.changes());
    let Step::Ask { setup, .. } = Setup::ask(
        Pending::Publish(Box::new(publication)),
        p.environment.clone(),
        &p.cli,
        &args(&json!({"scope":"user","repair_hooks":true})),
    ) else {
        panic!("setup must ask");
    };
    let unavailable = setup.decide(Decision::Unavailable);
    assert_eq!(unavailable["error"]["code"], "confirmation_unavailable");
    assert!(
        unavailable["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("`hub setup --scope user --agent codex --repair-hooks`")
    );
    assert!(!root.path.join(".hub/agent-config").exists());
    assert_eq!(p.read(".codex/config.toml"), "model = \"acme\"\n");
}

/// A checkout as cloned: one shared server and no publication records.
struct Fresh {
    temp: tempfile::TempDir,
    cli: Cli,
    root: Root,
    environment: Environment,
}

impl Fresh {
    fn new() -> Self {
        let fresh = Self::without_marker();
        fs::write(
            fresh.root.path.join(".hub/config.yml"),
            "schema_version: 1\n",
        )
        .unwrap();
        fresh
    }

    /// A checkout with a shared server definition but no `.hub/config.yml`.
    fn without_marker() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        fs::create_dir_all(path.join(".hub/mcp")).unwrap();
        fs::create_dir(path.join("locks")).unwrap();
        fs::write(
            path.join(".hub/mcp/acme.yml"),
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
        )
        .unwrap();
        Self {
            environment: Environment {
                lock_dir: path.join("locks"),
                agent_homes: BTreeMap::new(),
                auth_settings: None,
                installed_hub: None,
            },
            root: Root::new(path.clone(), Scope::Project),
            cli: Cli {
                root: path,
                root_explicit: true,
                ..crate::interface::mcp::tests::cli()
            },
            temp,
        }
    }

    fn setup(&self, installed: commands::Installed) -> agent_config::Result<Publication> {
        match commands::prepare(
            &self.cli,
            &SetupArgs::default(),
            &self.environment,
            installed,
            None,
        )? {
            Prepared::Publish(publication) => Ok(*publication),
            _ => panic!("no unfinished publication exists"),
        }
    }

    /// Each reviewed row as (action, destination, alias).
    fn rows(&self, installed: commands::Installed) -> Vec<(String, String, String)> {
        let review = self.setup(installed).unwrap().review();
        review["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let text = |key: &str| row[key].as_str().unwrap().to_owned();
                (text("action"), text("destination"), text("alias"))
            })
            .collect()
    }
}

fn row(action: &str, destination: &str, alias: &str) -> (String, String, String) {
    (action.into(), destination.into(), alias.into())
}

fn codex_trace_rows(action: &str) -> Vec<(String, String, String)> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let hooks = trace_hooks("codex");
    hooks
        .as_object()
        .unwrap()
        .values()
        .map(|groups| row(action, ".codex/hooks.json", &groups[0].to_string()))
        .collect()
}

#[test]
fn a_checkout_without_records_sets_up_installed_agents_and_records_them() {
    let c = Fresh::new();
    // A review takes the installed agents and records nothing.
    let mut expected = vec![
        row("add", ".codex/config.toml", "acme"),
        row("add", ".codex/config.toml", "hub"),
    ];
    expected.extend(codex_trace_rows("add"));
    assert_eq!(c.rows(codex_only), expected);
    assert!(!c.temp.path().join(".hub/local").exists());
    assert_eq!(
        commands::choose(&c.root, None, None, codex_only)
            .unwrap()
            .choice,
        commands::Choice::Installed
    );

    // Applying records the choice, and later setups reuse it even when no
    // agent is found.
    c.setup(codex_only).unwrap().apply(&c.environment).unwrap();
    if cfg!(target_os = "macos") {
        let hooks: Value =
            serde_json::from_slice(&fs::read(c.root.path.join(".codex/hooks.json")).unwrap())
                .unwrap();
        assert_eq!(hooks, json!({"hooks":trace_hooks("codex")}));
    }
    assert_eq!(
        publication::state::receipts(&c.root).unwrap().1.agents,
        ["codex"]
    );
    fs::write(
        c.temp.path().join(".hub/mcp/acme-docs.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-docs\n",
    )
    .unwrap();
    let commands::Chosen {
        effective, choice, ..
    } = commands::choose(&c.root, None, None, no_agents).unwrap();
    assert_eq!(choice, commands::Choice::Recorded);
    assert_eq!(effective.agents.chosen, ["codex"]);
    let mut expected = vec![
        row("unchanged", ".codex/config.toml", "acme"),
        row("add", ".codex/config.toml", "acme-docs"),
        row("unchanged", ".codex/config.toml", "hub"),
    ];
    expected.extend(codex_trace_rows("unchanged"));
    assert_eq!(c.rows(no_agents), expected);

    // `hub setup --remove` records an empty choice: setup does not take
    // the installed agents again.
    publication::removal(&effective, &c.environment)
        .unwrap()
        .apply(&c.environment)
        .unwrap();
    let Prepared::Report(report) = commands::prepare(
        &c.cli,
        &SetupArgs::default(),
        &c.environment,
        codex_only,
        None,
    )
    .unwrap() else {
        panic!("saved empty selection must not publish detected agents");
    };
    assert_eq!(report["state"], "disabled");
    assert_eq!(report["agents"], json!([]));
    assert_eq!(report["changed"], false);
}

#[test]
#[cfg_attr(
    not(unix),
    ignore = "only Unix hosts have managed workspaces to approve"
)]
fn setup_reviews_future_workspace_publication_when_recording_an_existing_agent_choice() {
    let c = Fresh::new();
    c.setup(codex_only).unwrap().apply(&c.environment).unwrap();
    fs::remove_dir_all(c.root.path.join(".hub/local/agent-config")).unwrap();
    let destination = c.root.path.join(".codex/config.toml");
    let before = fs::read(&destination).unwrap();
    let Step::Ask { setup, .. } = setup_with(
        &c.cli,
        &SetupArgs {
            agents: vec!["codex".into()],
            ..Default::default()
        },
        c.environment.clone(),
        codex_only,
        true,
    ) else {
        panic!("guided selection requires a separate decision even for an ownership-only change");
    };
    assert!(publication::state::receipts(&c.root).unwrap().0.is_none());
    assert_eq!(
        setup.decide(Decision::Declined)["data"]["cancelled_by_user"],
        true
    );
    let Step::Ask { setup, message } = setup_with(
        &c.cli,
        &SetupArgs::default(),
        c.environment.clone(),
        codex_only,
        false,
    ) else {
        panic!("first approval for future managed workspaces needs a decision");
    };
    assert!(message.contains("future managed workspaces"), "{message}");
    let result = setup.decide(Decision::Accepted);
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        publication::state::receipts(&c.root).unwrap().1.agents,
        ["codex"]
    );
    assert_eq!(fs::read(&destination).unwrap(), before);
}

#[test]
fn setup_summarizes_a_large_catalog_in_a_small_host_form() {
    let p = Project::new();
    let mut definition = String::from(
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  tools:\n",
    );
    for index in 0..1000 {
        writeln!(definition, "    acme_tool_{index}: allow").unwrap();
    }
    fs::write(p.temp.path().join(".hub/mcp/acme.yml"), definition).unwrap();
    record_tool_catalog(
        &p.root(),
        (0..1000).map(|index| format!("acme_tool_{index}")),
    );
    let Step::Ask { message, .. } = p.step(&json!({"adopt":true})) else {
        panic!("new approvals need a decision");
    };
    assert!(message.len() < 2000, "{} bytes", message.len());
    let approval_line = "  Approve 1 published MCP server for Claude Code";
    assert!(
        message.lines().any(|line| line == approval_line),
        "{message}"
    );
    assert!(
        message
            .lines()
            .filter(|line| *line != approval_line)
            .count()
            <= 10,
        "{message}"
    );
    assert!(message.contains("2 integrations"), "{message}");
    assert!(message.contains("approval settings"), "{message}");
    assert!(!message.contains("acme_tool_"));
    assert_eq!(p.read(".mcp.json"), "{}\n");
}

#[test]
fn setup_applies_prompt_only_owned_updates_without_another_decision() {
    let p = Project::new();
    assert_eq!(p.pending().decide(Decision::Accepted)["ok"], true);
    fs::write(p.temp.path().join(".hub/mcp/acme.yml"), "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  tools:\n    acme_details: ask\n").unwrap();
    let Step::Done(result) = p.step(&json!({})) else {
        panic!("an owned prompt-only update needs no decision");
    };
    assert_eq!(result["ok"], true, "{result}");
    assert!(p.read(".codex/config.toml").contains("acme_details"));
}

#[test]
fn setup_still_asks_before_connection_changes_or_approval_increases() {
    for fields in [
        "connection:\n  transport: stdio\n  command: changed-mcp\n",
        "connection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  tools:\n    acme_read: allow\n",
    ] {
        let p = Project::new();
        assert_eq!(p.pending().decide(Decision::Accepted)["ok"], true);
        let before = p.read(".codex/config.toml");
        fs::write(
            p.temp.path().join(".hub/mcp/acme.yml"),
            format!("schema_version: 1\n{fields}"),
        )
        .unwrap();
        if fields.contains("acme_read: allow") {
            record_tool_catalog(&p.root(), ["acme_read".to_owned()]);
        }
        let Step::Ask { setup, .. } = p.step(&json!({})) else {
            panic!("meaningful changes need a decision");
        };
        setup.decide(Decision::Declined);
        assert_eq!(p.read(".codex/config.toml"), before);
    }
}

fn record_tool_catalog(root: &Root, names: impl IntoIterator<Item = String>) {
    let effective = resolve::resolve(Snapshot::capture(root).unwrap()).unwrap();
    let tools: Vec<_> = names
        .into_iter()
        .map(|name| json!({"name":name,"inputSchema":{"type":"object"}}))
        .collect();
    crate::integrations::agent_config::catalog::save(
        root,
        &effective.servers["acme"],
        &serde_json::to_vec(&json!([{"tools":tools}])).unwrap(),
    )
    .unwrap();
}

#[test]
fn setup_asks_when_an_owned_agy_hook_command_changes() {
    let p = Project::new();
    let source = p.cli.root.join(".hub/mcp/acme.yml");
    let definition = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\nhooks:\n  - events: [pre_tool_use]\n    command: inspect-first\n";
    fs::write(&source, definition).unwrap();
    let Step::Ask { setup, .. } = p.step(&json!({"agents":["agy"],"adopt":true})) else {
        panic!("initial hook setup");
    };
    let result = setup.decide(Decision::Accepted);
    assert_eq!(result["ok"], true, "{result}");
    fs::write(
        source,
        definition.replace("inspect-first", "inspect-second"),
    )
    .unwrap();
    let Step::Ask { message, .. } = p.step(&json!({})) else {
        panic!("changed hook command needs a decision");
    };
    assert!(message.contains("hooks"), "{message}");
}

#[test]
fn setup_creates_a_missing_marker_as_part_of_the_reviewed_publication() {
    let c = Fresh::without_marker();
    let publication = c.setup(codex_only).unwrap();
    let review = publication.review();
    assert_eq!(
        review["creates"]["files"],
        json!([".hub/config.yml", ".hub/.gitignore"]),
        "{review}"
    );
    assert_eq!(review["agent_choice"], "installed");
    // Nothing is written before the review is applied.
    assert!(!c.root.path.join(".hub/config.yml").exists());
    assert!(!c.root.path.join(".codex/config.toml").exists());
    publication.apply(&c.environment).unwrap();
    assert!(
        fs::read_to_string(c.root.path.join(".hub/config.yml"))
            .unwrap()
            .starts_with("schema_version: 1\n")
    );
    assert!(
        fs::read_to_string(c.root.path.join(".hub/.gitignore"))
            .unwrap()
            .contains("/local/")
    );
    assert!(
        fs::read_to_string(c.root.path.join(".codex/config.toml"))
            .unwrap()
            .contains("acme-mcp")
    );
    assert_eq!(
        publication::state::receipts(&c.root).unwrap().1.agents,
        ["codex"]
    );
    // Removal never creates a marker.
    let bare = Fresh::without_marker();
    let error = commands::prepare(
        &bare.cli,
        &SetupArgs {
            remove: true,
            ..SetupArgs::default()
        },
        &bare.environment,
        codex_only,
        None,
    )
    .err()
    .unwrap();
    assert_eq!(error.code(), "selection_empty");
    assert!(!bare.root.path.join(".hub/config.yml").exists());
}

#[test]
fn setup_refuses_where_installed_agents_cannot_choose() {
    // Records that own Claude and Codex entries but hold no choice refuse
    // instead of withdrawing the Claude entries Codex alone would not want.
    let p = Project::new();
    let root = p.root();
    let (_, mut receipts) = publication::state::receipts(&root).unwrap();
    assert!(
        receipts
            .entries
            .values()
            .any(|entry| entry.surfaces.iter().any(|s| s == "claude"))
    );
    receipts.agents.clear();
    publication::state::save_receipts(&root, &receipts).unwrap();
    let Step::Done(error) = p.step(&json!({})) else {
        panic!("must refuse")
    };
    assert_eq!(error["error"]["code"], "selection_empty");
    assert!(error.to_string().contains("hub setup"), "{error}");
    assert_eq!(publication::state::receipts(&root).unwrap().1, receipts);

    // With no records and nothing installed, setup says so.
    let error = Fresh::new().setup(no_agents).err().unwrap();
    assert_eq!(error.code(), "selection_empty");
    assert!(
        error.to_string().contains("found none installed"),
        "{error}"
    );
}

fn claude_codex_gemini() -> Vec<String> {
    vec!["claude".into(), "codex".into(), "gemini".into()]
}

fn gemini_only() -> Vec<String> {
    vec!["gemini".into()]
}

fn unqualified_hosts() -> Vec<String> {
    vec![
        "gemini".into(),
        "opencode".into(),
        "augment-cli".into(),
        "cline-cli".into(),
    ]
}

#[test]
fn installation_hints_skip_hosts_that_need_a_version_or_scope_choice() {
    let fresh = Fresh::new();
    let (offered, marked) = commands::offered(&fresh.root, unqualified_hosts).unwrap();
    assert!(offered.iter().any(|id| id == "opencode"));
    assert!(offered.iter().any(|id| id == "augment-cli"));
    assert_eq!(marked, ["gemini"]);

    let review = fresh.setup(unqualified_hosts).unwrap().review();
    assert_eq!(review["agents"], json!(["gemini"]));
    let skips = review["agents_skipped"].as_array().unwrap();
    for (id, reason) in [
        ("opencode", "select opencode explicitly"),
        ("augment-cli", "Auggie 1.x prerelease"),
        ("cline-cli", "configure this host manually"),
    ] {
        let skip = skips.iter().find(|row| row["agent"] == id).unwrap();
        assert!(skip["reason"].as_str().unwrap().contains(reason), "{skip}");
    }

    let chosen = commands::choose(
        &fresh.root,
        None,
        Some(&["opencode".into()]),
        unqualified_hosts,
    )
    .unwrap();
    assert_eq!(chosen.effective.snapshot.agents, ["opencode"]);
    assert_eq!(chosen.skipped, Vec::new());
}

#[test]
fn publication_adds_servers_beside_an_opencode_2_map() {
    let fresh = Fresh::new();
    let path = fresh.root.path.join("opencode.json");
    let v2 = r#"{"mcp":{"servers":{"example":{"type":"local","command":["other"]}}}}"#;
    fs::write(&path, v2).unwrap();
    let args = SetupArgs {
        agents: vec!["opencode".into()],
        ..SetupArgs::default()
    };
    let Prepared::Publish(publication) =
        commands::prepare(&fresh.cli, &args, &fresh.environment, no_agents, None).unwrap()
    else {
        panic!("expected publish");
    };
    publication.apply(&fresh.environment).unwrap();
    let file: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(
        file["mcp"]["servers"]["example"]["command"],
        json!(["other"])
    );
    assert!(file["mcp"].as_object().unwrap().len() > 1, "{file}");
}

#[test]
fn installed_agents_leave_out_those_that_cannot_take_the_definitions() {
    // Hub approves the server's tools, which Gemini cannot represent.
    let c = Fresh::new();
    fs::write(
        c.temp.path().join(".hub/config.yml"),
        "schema_version: 1\npermissions:\n  authority: hub\n",
    )
    .unwrap();
    fs::write(
        c.temp.path().join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\npermissions:\n  tools:\n    acme_read: allow\n",
    )
    .unwrap();
    record_tool_catalog(&c.root, ["acme_read".to_owned()]);
    let publication = c.setup(claude_codex_gemini).unwrap();
    let review = publication.review();
    assert_eq!(review["agents"], json!(["claude", "codex"]), "{review}");
    assert_eq!(review["agent_choice"], "installed");
    assert_eq!(review["agents_skipped"][0]["agent"], "gemini");
    let notes = review["notes"].to_string();
    assert!(notes.contains("Skipped installed agent gemini"), "{notes}");

    // Applying records only the agents that took the configuration.
    publication.apply(&c.environment).unwrap();
    assert_eq!(
        publication::state::receipts(&c.root).unwrap().1.agents,
        ["claude", "codex"]
    );

    // When no installed agent can take it, setup says why.
    let error = Fresh::new();
    fs::copy(
        c.temp.path().join(".hub/config.yml"),
        error.temp.path().join(".hub/config.yml"),
    )
    .unwrap();
    fs::copy(
        c.temp.path().join(".hub/mcp/acme.yml"),
        error.temp.path().join(".hub/mcp/acme.yml"),
    )
    .unwrap();
    let error = error.setup(gemini_only).err().unwrap();
    assert_eq!(error.code(), "capability_unavailable");
    assert!(error.to_string().contains("acme on gemini"), "{error}");
}

#[test]
fn interactive_setup_reuses_saved_agents_until_select() {
    use std::cell::RefCell;

    let c = Fresh::new();
    let initial = SetupArgs {
        agents: vec!["codex".into()],
        ..SetupArgs::default()
    };
    let Prepared::Publish(publication) =
        commands::prepare(&c.cli, &initial, &c.environment, no_agents, None).unwrap()
    else {
        panic!("expected publish");
    };
    publication.apply(&c.environment).unwrap();

    let select = SetupArgs {
        select: true,
        ..SetupArgs::default()
    };
    let seen = RefCell::new(Vec::<Vec<String>>::new());
    let add_agy = |_root: &Root, marked: &[String]| {
        seen.borrow_mut().push(marked.to_vec());
        Ok(vec!["codex".into(), "agy".into()])
    };
    let Prepared::Publish(updated) =
        commands::prepare(&c.cli, &select, &c.environment, no_agents, Some(&add_agy)).unwrap()
    else {
        panic!("expected publish");
    };
    assert_eq!(seen.borrow().as_slice(), &[vec!["codex".to_owned()]]);
    assert_eq!(updated.review()["agents"], json!(["codex", "agy"]));
    updated.apply(&c.environment).unwrap();

    // Confirming the same selection in the picker reports no changes.
    let keep_same = |_root: &Root, marked: &[String]| Ok(marked.to_vec());
    let Prepared::Publish(unchanged) =
        commands::prepare(&c.cli, &select, &c.environment, no_agents, Some(&keep_same)).unwrap()
    else {
        panic!("expected publish");
    };
    assert_eq!(unchanged.review()["agents"], json!(["codex", "agy"]));
    assert!(!unchanged.changes());

    // `--dry-run`, `--agent`, `--server`, `--adopt`, and `--repair-hooks` do not open the picker.
    let never = |_root: &Root, _marked: &[String]| -> agent_config::Result<Vec<String>> {
        panic!("picker must not open for this setup invocation")
    };
    for args in [
        SetupArgs::default(),
        SetupArgs {
            dry_run: true,
            ..SetupArgs::default()
        },
        SetupArgs {
            agents: vec!["codex".into()],
            ..SetupArgs::default()
        },
        SetupArgs {
            servers: vec!["acme".into()],
            ..SetupArgs::default()
        },
        SetupArgs {
            adopt: true,
            ..SetupArgs::default()
        },
        SetupArgs {
            repair_hooks: true,
            ..SetupArgs::default()
        },
    ] {
        commands::prepare(&c.cli, &args, &c.environment, no_agents, Some(&never)).unwrap();
    }
}

#[test]
fn installed_agents_keep_hosts_when_an_implicit_native_oauth_server_is_skipped() {
    fn claude_and_agy() -> Vec<String> {
        vec!["claude".into(), "agy".into()]
    }

    let c = Fresh::new();
    fs::write(
        c.temp.path().join(".hub/mcp/slack.yml"),
        "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.slack.com/mcp\n  auth:\n    owner: native\n    method: oauth\n    client_id: acme-client\n    callback_url: http://localhost:3118/callback\n    callback_port: 3118\n",
    )
    .unwrap();
    let review = c.setup(claude_and_agy).unwrap().review();
    assert_eq!(review["agents"], json!(["claude", "agy"]), "{review}");
    assert_eq!(review["agents_skipped"], json!([]), "{review}");
    assert_eq!(
        review["servers_skipped"],
        json!([{
            "server": "slack",
            "agent": "agy",
            "reason": "NativeOAuth — no reviewed evidence for this host",
        }]),
        "{review}"
    );
}

#[test]
fn interactive_picker_confirming_installed_agents_preserves_agents_skipped_and_choice() {
    let c = Fresh::new();
    let keep = |_root: &Root, marked: &[String]| Ok(marked.to_vec());
    let Prepared::Publish(publication) = commands::prepare(
        &c.cli,
        &SetupArgs::default(),
        &c.environment,
        unqualified_hosts,
        Some(&keep),
    )
    .unwrap() else {
        panic!("expected publish");
    };
    let review = publication.review();
    assert_eq!(review["agent_choice"], "installed", "{review}");
    assert_eq!(review["agents"], json!(["gemini"]), "{review}");
    assert_eq!(
        review["agents_skipped"].as_array().unwrap().len(),
        3,
        "{review}"
    );
}

#[cfg(unix)]
#[test]
fn a_workspace_checkout_takes_its_projects_agents() {
    use crate::workspaces::project;
    let base = tempfile::tempdir().unwrap();
    let base_path = base.path().canonicalize().unwrap();
    let project_root = base_path.join("acme");
    let checkout = base_path.join("acme-feature");
    for folder in [&project_root, &checkout] {
        fs::create_dir_all(folder.join(".hub/mcp")).unwrap();
        fs::write(folder.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        fs::write(
            folder.join(".hub/mcp/acme.yml"),
            "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n",
        )
        .unwrap();
    }
    fs::create_dir(base_path.join("locks")).unwrap();
    // The project chose Claude; codex is the only agent installed.
    let project_config = Root::new(project_root.clone(), Scope::Project);
    let (_, mut receipts) = publication::state::receipts(&project_config).unwrap();
    receipts.agents = vec!["claude".into()];
    publication::state::save_receipts(&project_config, &receipts).unwrap();
    let location = project::locate(&project_root, true).unwrap();
    let engine = Arc::new(crate::workspaces::engine::Engine::open(&location.state).unwrap());
    let (operation, _) = engine
        .reserve(
            "feature".into(),
            &project_root,
            &checkout,
            &crate::workspaces::model::id().unwrap(),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    drop(engine);

    let root = Root::new(checkout.clone(), Scope::Project);
    let cli = Cli {
        root: checkout.clone(),
        root_explicit: true,
        ..crate::interface::mcp::tests::cli()
    };
    let environment = Environment {
        lock_dir: base_path.join("locks"),
        agent_homes: BTreeMap::new(),
        auth_settings: None,
        installed_hub: None,
    };
    let setup =
        || match commands::prepare(&cli, &SetupArgs::default(), &environment, codex_only, None)
            .unwrap()
        {
            Prepared::Publish(publication) => *publication,
            _ => panic!("publication review"),
        };
    let review = setup().review();
    assert_eq!(review["agents"], json!(["claude"]), "{review}");
    assert_eq!(review["agent_choice"], "project");
    assert!(
        review["notes"].to_string().contains("workspace's project"),
        "{review}"
    );

    // Applying records the choice in the checkout, which keeps it from then on.
    setup().apply(&environment).unwrap();
    assert_eq!(
        publication::state::receipts(&root).unwrap().1.agents,
        ["claude"]
    );
    assert_eq!(
        commands::choose(&root, None, None, codex_only)
            .unwrap()
            .choice,
        commands::Choice::Recorded
    );
}

#[test]
fn a_workspace_checkout_whose_project_is_missing_says_so() {
    use crate::workspaces::{project, storage};
    let base = tempfile::tempdir().unwrap();
    let base_path = base.path().canonicalize().unwrap();
    let project_root = base_path.join("acme");
    let checkout = base_path.join("acme-feature");
    fs::create_dir_all(&project_root).unwrap();
    fs::create_dir_all(checkout.join(".hub/mcp")).unwrap();
    fs::write(checkout.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let location = project::locate(&project_root, true).unwrap();
    let root_id = storage::test_root_id(&location.state).unwrap();
    project::link(&checkout, &location, &root_id, &"1".repeat(32)).unwrap();
    let root = Root::new(checkout, Scope::Project);

    // A project in a newer state format is there; the refusal keeps the
    // details that tell an MCP session to reconnect.
    let marker = location.state.join("format.json");
    let current = fs::read(&marker).unwrap();
    let mut format: Value = serde_json::from_slice(&current).unwrap();
    format["version"] = json!(storage::STATE_VERSION + 1);
    fs::write(&marker, serde_json::to_vec(&format).unwrap()).unwrap();
    let error = commands::choose(&root, None, None, codex_only)
        .err()
        .unwrap();
    let refusal = super::result(Err(error));
    assert_eq!(refusal["error"]["code"], "state_version", "{refusal}");
    assert_eq!(
        refusal["error"]["context"]["reason"], "newer_format",
        "{refusal}"
    );
    fs::write(&marker, current).unwrap();

    fs::rename(&project_root, base_path.join("moved")).unwrap();
    let error = commands::choose(&root, None, None, codex_only)
        .err()
        .unwrap();
    assert_eq!(error.code(), "project_missing");
    let expected = Path::new("..").join("acme");
    assert!(
        error
            .to_string()
            .contains(&format!("not found at {}", expected.display()))
            && error.to_string().contains("move it back")
            && error.to_string().contains("hub workspace attach"),
        "{error}"
    );
}

#[test]
fn scoped_setup_accepts_an_explicit_first_agent_for_the_selected_server() {
    let p = Fresh::new();
    fs::write(
        p.root.path.join(".hub/mcp/acme.yml"),
        "schema_version: 1\nagents: [cursor]\nconnection: {transport: stdio, command: acme-mcp}\n",
    )
    .unwrap();
    let options = SetupArgs {
        agents: vec!["cursor".into()],
        servers: vec!["acme".into()],
        dry_run: true,
        ..SetupArgs::default()
    };
    let Prepared::Publish(plan) =
        commands::prepare(&p.cli, &options, &p.environment, codex_only, None).unwrap()
    else {
        panic!("scoped plan");
    };
    assert_eq!(
        plan.review()["entries"][0]["destination"],
        ".cursor/mcp.json"
    );
}

#[test]
fn scoped_setup_uses_the_same_cli_and_mcp_plan_and_keeps_other_destinations() {
    let p = Project::new();
    p.pending().decide(Decision::Accepted);
    let claude = p.read(".mcp.json");
    fs::write(
        p.temp.path().join(".hub/mcp/acme.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: acme-new}\n",
    )
    .unwrap();
    fs::write(
        p.temp.path().join(".hub/mcp/other.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: other-mcp}\n",
    )
    .unwrap();

    let options = SetupArgs {
        agents: vec!["codex".into()],
        servers: vec!["acme".into()],
        dry_run: true,
        ..SetupArgs::default()
    };
    let Prepared::Publish(cli) =
        commands::prepare(&p.cli, &options, &p.environment, codex_only, None).unwrap()
    else {
        panic!("CLI scoped plan");
    };
    let Step::Done(mcp) =
        p.step(&json!({"agents":["codex"],"servers":["acme"],"dry_run":true,"details":true}))
    else {
        panic!("MCP preview");
    };
    for key in ["entries", "agents", "selected_servers", "selected_agents"] {
        assert_eq!(mcp["data"][key], cli.review()[key], "{key}");
    }
    let Step::Ask { setup, .. } = p.step(&json!({"agents":["codex"],"servers":["acme"]})) else {
        panic!("changed connection needs review");
    };
    assert_eq!(setup.decide(Decision::Accepted)["ok"], true);
    let codex = p.read(".codex/config.toml");
    assert!(
        codex.contains("acme-new") && !codex.contains("other-mcp"),
        "{codex}"
    );
    assert_eq!(p.read(".mcp.json"), claude);
    assert_eq!(
        publication::state::receipts(&p.root()).unwrap().1.agents,
        ["claude", "codex"]
    );
}

#[test]
fn guided_server_selection_is_revalidated_before_publication() {
    use canonic_mcp_kit::elicitation::Answer;
    let p = Project::new();
    let arguments = json!({"select":true,"select_servers":true});
    let selection = crate::interface::mcp::selections::prepare(&p.cli, "setup", &arguments)
        .unwrap()
        .unwrap();
    assert!(
        selection
            .question
            .answer(&json!({"action":"accept","content":{"agents":["gemini"],"servers":["acme"]}}))
            .is_err()
    );
    let response = selection
        .question
        .answer(&json!({"action":"accept","content":{"agents":["codex"],"servers":["acme"]}}))
        .unwrap();
    let selected = selection.answer(Answer::Response(response)).unwrap();
    crate::interface::mcp::selections::revalidate(&p.cli, "setup", &arguments, &selected).unwrap();
    fs::remove_file(p.temp.path().join(".hub/mcp/acme.yml")).unwrap();
    let changed =
        crate::interface::mcp::selections::revalidate(&p.cli, "setup", &arguments, &selected)
            .unwrap_err();
    assert_eq!(changed["error"]["code"], "selection_changed");
}

#[test]
fn catalog_inspection_pages_the_same_evidence_and_rejects_stale_cursors() {
    let p = Project::new();
    record_tool_catalog(&p.root(), ["one".into(), "two".into()]);
    let arguments = json!({"server":"acme","limit":1});
    let first = catalog_show(&p.cli, &arguments);
    let data = &first["data"];
    assert_eq!(data["items"], json!(["one"]));
    let cursor = data["next_cursor"].as_str().unwrap();
    let cli = agent_config::catalog::inspect(
        &p.cli,
        crate::integrations::agent_setup::Scope::Project,
        "acme",
        None,
        Some(cursor),
        Some(1),
    )
    .unwrap();
    assert_eq!(cli["items"], json!(["two"]));
    record_tool_catalog(&p.root(), ["new".into(), "two".into()]);
    let stale = catalog_show(&p.cli, &json!({"server":"acme","limit":1,"cursor":cursor}));
    assert_eq!(stale["ok"], false);
    assert!(stale.to_string().contains("invalid_cursor"));
}

#[test]
fn catalog_discovery_requires_confirmation_and_refuses_a_changed_target() {
    let p = Project::new();
    let path = p.temp.path().join(".hub/mcp/catalog-demo.yml");
    fs::write(
        &path,
        "schema_version: 1\nconnection: {transport: http, url: 'http://127.0.0.1:9/mcp'}\n",
    )
    .unwrap();
    let arguments = json!({"server":"catalog-demo"});
    let probe = CatalogProbe::prepare(&p.cli, &arguments).unwrap();
    assert!(probe.probe.message().contains("127.0.0.1:9/mcp"));
    let fallback = probe.decide(Decision::Unavailable);
    assert!(
        fallback.to_string().contains("catalog probe catalog-demo"),
        "{fallback}"
    );
    let declined = CatalogProbe::prepare(&p.cli, &arguments)
        .unwrap()
        .decide(Decision::Declined);
    assert_eq!(declined["error"]["code"], "approval_declined");
    let stale = CatalogProbe::prepare(&p.cli, &arguments).unwrap();
    fs::write(
        &path,
        "schema_version: 1\nconnection: {transport: http, url: 'http://127.0.0.1:9/changed'}\n",
    )
    .unwrap();
    assert_eq!(
        stale.decide(Decision::Accepted)["error"]["code"],
        "candidate_stale"
    );
    assert_eq!(
        catalog_show(&p.cli, &arguments)["data"]["evidence"],
        "missing"
    );
}

#[test]
fn workspace_catalog_probe_prepares_review_without_a_live_route() {
    let p = Project::new();
    for shared in [false, true] {
        fs::write(
            p.temp.path().join(".hub/mcp/catalog-demo.yml"),
            format!("schema_version: 1\nconnection:\n  transport: http\n  url: {{owner: hub, route: web, path: /mcp, catalog: {shared}}}\n"),
        )
        .unwrap();
        let probe = CatalogProbe::prepare(&p.cli, &json!({"server":"catalog-demo"})).unwrap();
        let message = probe.probe.message();
        assert!(
            message.contains("current workspace route web at /mcp"),
            "{message}"
        );
        assert!(
            message.contains(&p.cli.root.display().to_string()),
            "{message}"
        );
        assert_eq!(message.contains("catalog-demo.catalog.json"), shared);
        assert_eq!(message.contains("privately"), !shared);
        assert_eq!(
            probe.decide(Decision::Declined)["error"]["code"],
            "approval_declined"
        );
    }
}

#[test]
fn workspace_catalog_probe_reviews_the_root_checkout_fallback() {
    let p = Project::new();
    fs::write(
        p.cli.root.join(".hub/mcp/catalog-demo.yml"),
        "schema_version: 1\nconnection:\n  transport: http\n  url: {owner: hub, route: web, path: /mcp, fallback_url: 'http://127.0.0.1:9/fallback'}\n",
    )
    .unwrap();
    let arguments = json!({"server":"catalog-demo"});
    let probe = CatalogProbe::prepare(&p.cli, &arguments).unwrap();
    let message = probe.probe.message();
    assert!(message.contains(&format!(
        "Contact the root checkout fallback http://127.0.0.1:9/fallback for catalog-demo in {}?",
        p.cli.root.display(),
    )), "{message}");
    assert!(
        message.contains("The configured workspace route is web at /mcp."),
        "{message}"
    );
    assert_eq!(
        probe.decide(Decision::Declined)["error"]["code"],
        "approval_declined"
    );
    assert_eq!(
        catalog_show(&p.cli, &arguments)["data"]["evidence"],
        "missing"
    );
}

#[cfg(unix)]
#[test]
fn stdio_catalog_probe_starts_the_configured_launch_and_records_its_catalog() {
    let p = Project::new();
    let root = p.cli.root.display().to_string();
    let server = p.temp.path().join("acme-mcp.sh");
    // Answers as a stdio server only when started in the project with
    // `{project}` expanded, as agents start it.
    fs::write(
        &server,
        r#"[ "$(pwd -P)" = "$1" ] || exit 7
read line
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
read line
read line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"query","inputSchema":{"type":"object"}}]}}'
read line
"#,
    )
    .unwrap();
    fs::write(
        p.temp.path().join(".hub/mcp/catalog-demo.yml"),
        format!(
            "schema_version: 1\nconnection: {{transport: stdio, command: /bin/sh, args: ['{}', '{{project}}'], env: {{ACME_MODE: read-only}}}}\n",
            server.display()
        ),
    )
    .unwrap();
    let arguments = json!({"server":"catalog-demo"});
    let probe = CatalogProbe::prepare(&p.cli, &arguments).unwrap();
    let message = probe.probe.message();
    let quote = |text: &str| crate::interface::output::shell_quote(text);
    let launch = format!(
        "`/bin/sh {} {}` in {root} with ACME_MODE",
        quote(&server.display().to_string()),
        quote(&root)
    );
    assert!(message.contains(&launch), "{message}");
    assert!(!message.contains("read-only"), "{message}");
    let recorded = probe.decide(Decision::Accepted);
    assert_eq!(recorded["data"]["discovery"], "stdio", "{recorded}");
    assert_eq!(recorded["data"]["tools"], 1, "{recorded}");
    let shown = catalog_show(&p.cli, &arguments);
    assert_eq!(shown["data"]["evidence"], "recorded", "{shown}");
    assert_eq!(shown["data"]["items"], json!(["query"]));

    fs::write(
        p.temp.path().join(".hub/mcp/catalog-demo.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: acme-mcp, args: ['{agent}']}\n",
    )
    .unwrap();
    let Err(refused) = CatalogProbe::prepare(&p.cli, &arguments) else {
        panic!("a per-agent launch cannot stand for every agent");
    };
    assert!(
        refused.to_string().contains("--agent <name> (MCP: agent)"),
        "{refused}"
    );
}

fn write_agent_catalog_fixture(p: &Project) -> std::path::PathBuf {
    let fixture = p.cli.root.join("catalog-server.sh");
    fs::write(
        &fixture,
        r#"case "$1" in
  claude) schema='{"type":"object","properties":{"query":{"type":"string"}}}';;
  codex) schema='{"type":"object","properties":{"query":{"type":"number"}}}';;
  *) exit 7;;
esac
read line
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
read line
read line
printf '{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"search","inputSchema":%s},{"name":"%s_only","inputSchema":{"type":"object"}}]}}\n' "$schema" "$1"
read line
"#,
    )
    .unwrap();
    let definition = p.cli.root.join(".hub/mcp/agent-tools.yml");
    let source = format!(
        "schema_version: 1\nagents: [claude, codex]\nconnection: {{transport: stdio, command: /bin/sh, args: ['{}', '{{agent}}']}}\npermissions: {{agents: [claude, codex], tools: {{search: allow}}}}\n",
        fixture.display()
    );
    fs::write(definition, source).unwrap();
    fixture
}

#[cfg(unix)]
#[test]
fn agent_stdio_catalog_probe_keeps_each_agents_evidence_without_gating_setup() {
    let p = Project::new();
    let fixture = write_agent_catalog_fixture(&p);
    let args = |agent| json!({"server":"agent-tools","agent":agent,"limit":1});
    for (agent, diagnostic) in [
        ("unknown", "Unknown agent unknown"),
        ("gemini", "outside this server's configured agent targets"),
    ] {
        let Err(refused) = CatalogProbe::prepare(&p.cli, &args(agent)) else {
            panic!("{agent} must be refused before confirmation");
        };
        assert!(refused.to_string().contains(diagnostic), "{refused}");
    }
    let claude = args("claude");
    let codex = args("codex");
    let probe = || CatalogProbe::prepare(&p.cli, &claude).unwrap();
    let launch = format!("/bin/sh {} claude", fixture.display());
    assert!(probe().probe.message().contains(&launch));
    let unavailable = probe().decide(Decision::Unavailable);
    assert!(unavailable.to_string().contains("--agent claude"));
    assert_eq!(probe().decide(Decision::Declined)["ok"], false);
    assert_eq!(catalog_show(&p.cli, &claude)["data"]["evidence"], "missing");

    let record = |args| {
        let result = CatalogProbe::prepare(&p.cli, args)
            .unwrap()
            .decide(Decision::Accepted);
        assert_eq!(result["data"]["agent"], args["agent"], "{result}");
        assert_eq!(result["data"]["tools"], 2, "{result}");
    };
    record(&claude);
    let first = catalog_show(&p.cli, &claude);
    assert_eq!(first["data"]["items"], json!(["claude_only"]));
    // Only one agent has evidence; setup publishes both agents' allowances
    // as written, each with its own launch.
    let plan = p.plan(&["claude", "codex"]);
    assert!(plan.review().get("deferred_allowances").is_none());
    assert!(plan.requires_confirmation());
    plan.apply(&p.environment).unwrap();
    assert!(
        p.read(".claude/settings.local.json")
            .contains("mcp__agent-tools__search")
    );
    assert!(p.read(".codex/config.toml").contains("\"approve\""));
    assert!(p.read(".codex/config.toml").contains("codex"));

    record(&codex);
    let cursor = &first["data"]["next_cursor"];
    assert!(cursor.is_string(), "{first}");
    let crossed = catalog_show(
        &p.cli,
        &json!({"server":"agent-tools","agent":"codex","cursor":cursor}),
    );
    assert_eq!(crossed["ok"], false, "{crossed}");
    let codex_before = catalog_show(&p.cli, &codex);
    assert_eq!(codex_before["data"]["items"], json!(["codex_only"]));
    record(&claude);
    assert_eq!(catalog_show(&p.cli, &codex), codex_before);
    let plan = p.plan(&["claude", "codex"]);
    assert!(!plan.requires_confirmation());
    assert!(!plan.changes());

    // Evidence recorded for another launch is reported stale but never
    // blocks publication.
    let root = p.root();
    let catalog = |agent| {
        root.path
            .join(root.state())
            .join("tool-catalogs")
            .join(format!("agent-tools.{agent}.json"))
    };
    fs::copy(catalog("claude"), catalog("codex")).unwrap();
    assert_eq!(catalog_show(&p.cli, &codex)["data"]["evidence"], "stale");
    let plan = p.plan(&["claude", "codex"]);
    assert!(!plan.changes());
}

/// An imported capture for a templated launch is that agent's evidence alone:
/// importing for one agent never replaces the other agent's record.
#[test]
fn agent_stdio_catalog_import_keeps_each_agents_evidence() {
    use crate::integrations::{agent_config::catalog::record, agent_setup::Scope};
    let p = Project::new();
    write_agent_catalog_fixture(&p);
    let import = |agent: &str, tool: &str| {
        let capture = p.root().path.join(format!("{agent}-tools.json"));
        fs::write(
            &capture,
            json!([{"tools":[{"name":tool,"inputSchema":{"type":"object"}}]}]).to_string(),
        )
        .unwrap();
        let report = record(&p.cli, Scope::Project, "agent-tools", Some(agent), &capture).unwrap();
        assert_eq!(report["agent"], agent, "{report}");
    };
    let show = |agent| catalog_show(&p.cli, &json!({"server":"agent-tools","agent":agent}));

    import("claude", "claude_import");
    assert_eq!(show("claude")["data"]["items"], json!(["claude_import"]));
    assert_eq!(show("codex")["data"]["evidence"], "missing");
    import("codex", "codex_import");
    let codex = show("codex");
    assert_eq!(codex["data"]["items"], json!(["codex_import"]));
    import("claude", "claude_again");
    assert_eq!(show("claude")["data"]["items"], json!(["claude_again"]));
    assert_eq!(show("codex"), codex);
}

#[test]
fn plain_stdio_commands_use_the_reviewed_directory_even_inside_a_runtime_project() {
    use crate::integrations::agent_config::model::{Argument, Cwd, Stdio};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let directory = root.join("invocation");
    let cwd = directory.join("server");
    fs::create_dir_all(&cwd).unwrap();
    let launch = Stdio {
        command: "acme-mcp".into(),
        args: vec![Argument::Literal("{project}".into())],
        cwd: Cwd::Relative("server".into()),
        inherit_env: true,
        env: BTreeMap::new(),
    };
    for runtime_project in [false, true] {
        if runtime_project {
            fs::write(root.join("hub.yml"), "version: 2\n").unwrap();
        }
        let command =
            crate::integrations::workspace_mcp::stdio_command(&directory, &launch).unwrap();
        assert_eq!(command.get_current_dir(), Some(cwd.as_path()));
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [directory.as_os_str()]
        );
    }
}

#[test]
fn configuration_catalog_rejects_model_consent_and_empty_selections() {
    let catalog = catalog::catalog().unwrap();
    for removed in [
        "config_show",
        "config_sync",
        "config_setup",
        "recipe_check",
        "recipe_plan",
        "recipe_migrate",
        "schema_show",
    ] {
        assert!(catalog.get(removed).is_none(), "{removed}");
    }
    let setup = &catalog.get("setup").unwrap().input_schema;
    for arguments in [
        json!({"confirmed":true}),
        json!({"yes":true}),
        json!({"details":true}),
        json!({"agents":[]}),
        json!({"project":7}),
        json!({"servers":[]}),
    ] {
        assert!(canonic_mcp_kit::schema::validate(setup, &arguments).is_err());
    }
    canonic_mcp_kit::schema::validate(
        setup,
        &json!({"agents":["codex"],"servers":["acme"],"adopt":true,"repair_hooks":true}),
    )
    .unwrap();
    assert!(canonic_mcp_kit::schema::validate(setup, &json!({"dry_run":true})).is_err());
    canonic_mcp_kit::schema::validate(
        &catalog.get("setup_preview").unwrap().input_schema,
        &json!({"agents":["codex"],"adopt":true,"repair_hooks":true,"details":true}),
    )
    .unwrap();
    assert!(!catalog::read_only("setup"));
    assert!(!catalog::approved_by_default("setup"));
    for read in ["config_check", "config_plan", "config_schema"] {
        assert!(catalog.get(read).is_some(), "{read}");
        assert!(catalog::read_only(read), "{read}");
    }
}
