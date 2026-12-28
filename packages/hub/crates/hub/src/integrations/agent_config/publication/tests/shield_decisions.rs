//! Tool decisions handed to Shield when it is the permission authority.

use super::*;

const SHIELD: (&str, &str) = (
    ".hub/config.yml",
    "schema_version: 1\npermissions:\n  authority: shield\n",
);
const SOURCE: &str = ".hub/mcp/acme.yml";
const HANDED: &str = ".hub/local/agent-config/tool-decisions.json";

/// A stdio server's definition with `rest` after its connection.
fn definition(rest: &str) -> String {
    format!("schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-mcp\n{rest}")
}

/// Publish the project's pending change and say whether it needed
/// confirmation.
fn confirms(project: &Project) -> bool {
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.changes(), "{}", plan.review());
    let confirms = plan.requires_confirmation();
    plan.apply(&project.environment()).unwrap();
    confirms
}

#[test]
fn each_agent_receives_the_decisions_under_the_alias_it_knows_the_server_by() {
    let source = definition(
        "targets: {codex: {alias: acme-native}}\npermissions:\n  default: deny\n  tools:\n    search: allow\n    publish: ask\n",
    );
    let project = Project::new(&[SHIELD, (SOURCE, &source)]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    let applied = plan.apply(&project.environment()).unwrap();
    assert!(
        applied["permission_notices"]
            .to_string()
            .contains("acme: Allow handed to Shield for 1 named tool"),
        "{applied}"
    );

    let server = json!({"default": "deny", "tools": {"publish": "ask", "search": "allow"}});
    assert_eq!(
        project.json(HANDED),
        json!({"decisions": {"claude": {"acme": server}, "codex": {"acme-native": server}}})
    );
    // The agents' own settings hold no approval.
    assert!(!project.read(".codex/config.toml").contains("approval"));
    assert!(project.json(CLAUDE_LOCAL).get("permissions").is_none());

    // The decisions are Hub's entries: unchanged on repeat, and in sync.
    assert!(
        !project
            .plan(&Selection::default(), false)
            .unwrap()
            .changes()
    );
    let report = status(&project.root()).unwrap();
    let entries = report["owned_entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|entry| entry["destination"] == HANDED),
        "{report}"
    );
    assert!(
        entries.iter().all(|entry| entry["drift"] == "in_sync"),
        "{report}"
    );

    // A decision changed outside Hub is not one Hub reviewed.
    project.edit(
        HANDED,
        &project.read(HANDED).replace("\"ask\"", "\"allow\""),
    );
    let error = project.plan(&Selection::default(), false).err().unwrap();
    assert_eq!(error.code(), "ownership_conflict", "{error}");
}

#[test]
fn a_permissions_only_change_is_published_and_only_a_looser_decision_needs_confirmation() {
    let with = |tools: &str| definition(&format!("permissions:\n  tools:\n{tools}"));
    let project = Project::new(&[
        SHIELD,
        (
            SOURCE,
            &with("    search: allow\n    export: allow\n    remove: deny\n"),
        ),
    ])
    .choosing(&["claude"]);
    assert!(confirms(&project), "a new Allow");
    let handed = || project.json(HANDED)["decisions"]["claude"]["acme"].clone();
    assert_eq!(
        handed(),
        json!({"tools": {"export": "allow", "remove": "deny", "search": "allow"}})
    );

    for (tools, confirmation, why) in [
        (
            "    search: ask\n    remove: deny\n    purge: deny\n    publish: ask\n",
            false,
            "a stricter decision, a dropped Allow, a new Deny and a new Ask",
        ),
        (
            "    search: allow\n    remove: deny\n    purge: deny\n",
            true,
            "an Ask that becomes an Allow",
        ),
        (
            "    search: allow\n    remove: ask\n    purge: deny\n",
            true,
            "a Deny that becomes an Ask",
        ),
        (
            "    search: allow\n    remove: ask\n",
            true,
            "a dropped Deny",
        ),
    ] {
        project.edit(SOURCE, &with(tools));
        assert_eq!(confirms(&project), confirmation, "{why}");
    }
    assert_eq!(
        handed(),
        json!({"tools": {"remove": "ask", "search": "allow"}})
    );

    // A default of Ask is no decision; Allow and Deny cover every other tool.
    project.edit(
        SOURCE,
        &definition("permissions:\n  default: allow\n  tools:\n    remove: ask\n"),
    );
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    assert!(
        plan.review()["notes"]
            .to_string()
            .contains("acme: Hub allows tools by default for claude, with tool exceptions"),
        "{}",
        plan.review()
    );
    plan.apply(&project.environment()).unwrap();
    assert_eq!(
        handed(),
        json!({"default": "allow", "tools": {"remove": "ask"}})
    );

    // A tool without a decision of its own follows the default, so a named
    // decision is compared with it.
    project.edit(SOURCE, &definition("permissions:\n  default: deny\n"));
    assert!(
        !confirms(&project),
        "a stricter default that takes an Ask's place"
    );
    project.edit(
        SOURCE,
        &definition("permissions:\n  default: deny\n  tools:\n    search: ask\n"),
    );
    assert!(confirms(&project), "an Ask beneath a default of Deny");
    project.edit(
        SOURCE,
        &definition(
            "permissions:\n  default: allow\n  tools:\n    search: ask\n    remove: deny\n",
        ),
    );
    assert!(confirms(&project), "a default of Allow");
    project.edit(
        SOURCE,
        &definition("permissions:\n  default: allow\n  tools:\n    search: ask\n"),
    );
    assert!(
        confirms(&project),
        "a Deny dropped beneath a default of Allow"
    );
}

#[test]
fn decisions_follow_the_selected_agents_the_authority_and_the_servers_withdrawal() {
    let source = definition("permissions:\n  agents: [codex]\n  tools:\n    search: allow\n");
    let project = Project::new(&[SHIELD, (SOURCE, &source)]);
    project.sync().unwrap();
    // `permissions.agents` leaves Claude Code's own permissions in charge.
    assert_eq!(
        project.json(HANDED),
        json!({"decisions": {"codex": {"acme": {"tools": {"search": "allow"}}}}})
    );

    // Under Hub's authority the agent's settings hold the approval instead.
    project.edit(SHIELD.0, CONFIG.1);
    project.sync().unwrap();
    assert!(project.read(".codex/config.toml").contains("approval_mode"));
    assert!(!project.read(HANDED).contains("search"));

    project.edit(SHIELD.0, SHIELD.1);
    project.sync().unwrap();
    assert!(!project.read(".codex/config.toml").contains("approval"));
    assert!(project.read(HANDED).contains("search"));

    let effective = resolve::resolve(Snapshot::capture(&project.root()).unwrap()).unwrap();
    removal(&effective, &project.environment())
        .unwrap()
        .apply(&project.environment())
        .unwrap();
    assert!(!project.read(HANDED).contains("search"));
}

#[test]
fn a_decision_found_in_the_file_is_reviewed_and_withdrawn_as_hubs_own() {
    let project = Project::new(&[SHIELD, (SOURCE, &definition(""))]).choosing(&["claude"]);
    project.sync().unwrap();
    // The file holds a decision Hub has no record of, as after a lost record.
    project.edit(
        HANDED,
        r#"{"decisions":{"claude":{"acme":{"tools":{"search":"allow"}}}}}"#,
    );
    project.edit(
        SOURCE,
        &definition("permissions:\n  tools:\n    search: allow\n"),
    );
    assert!(
        confirms(&project),
        "an Allow Hub has no record of reviewing"
    );

    project.edit(SOURCE, &definition(""));
    project.sync().unwrap();
    assert!(!project.read(HANDED).contains("search"));
}

#[test]
fn the_review_names_an_agent_without_shields_hook_and_shield_keeps_its_own_decisions() {
    // Shield's definition as Hub publishes it. Codex answers a permission
    // prompt on its permission request, which this definition does not hook.
    let shield = definition(
        "hooks:\n  - agents: [claude]\n    events: [pre_tool_use]\n    command: '{command} hook --agent {agent}'\n  - agents: [codex]\n    events: [pre_tool_use]\n    command: '{command} hook --agent {agent}'\npermissions:\n  tools:\n    status: allow\n",
    );
    let acme = definition("permissions:\n  default: allow\n  tools:\n    search: allow\n");
    let project = Project::new(&[SHIELD, (".hub/mcp/shield.yml", &shield), (SOURCE, &acme)]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    let notice = "Shield has no hook that decides MCP calls in codex, so";
    assert!(
        plan.review()["permission_notices"]
            .to_string()
            .contains(notice),
        "{}",
        plan.review()
    );
    // The whole-server note promises nothing where the decisions do not apply.
    let whole_server = "acme: Hub allows all current and future tools for claude.";
    assert!(
        plan.review()["notes"].to_string().contains(whole_server),
        "{}",
        plan.review()
    );
    plan.apply(&project.environment()).unwrap();
    // Shield applies the decisions of its own definition itself.
    let server = json!({"default": "allow", "tools": {"search": "allow"}});
    assert_eq!(
        project.json(HANDED),
        json!({"decisions": {"claude": {"acme": server}, "codex": {"acme": server}}})
    );

    // The notice belongs to the review that hands the decisions.
    let repeat = project.plan(&Selection::default(), false).unwrap();
    assert!(!repeat.changes());
    assert!(
        !repeat.review()["permission_notices"]
            .to_string()
            .contains(notice)
    );

    // Where Shield installs its own hooks, Hub names only the agents whose
    // hook decides no MCP call.
    let direct = Project::new(&[SHIELD, (SOURCE, &acme)]).choosing(&["claude", "gemini"]);
    let review = direct
        .plan(&Selection::default(), false)
        .unwrap()
        .review()
        .clone();
    assert!(
        review["permission_notices"]
            .to_string()
            .contains("decides MCP calls in gemini, so"),
        "{review}"
    );
    assert!(
        review["notes"].to_string().contains(whole_server),
        "{review}"
    );

    // Shield's hook decides MCP calls in Copilot CLI too.
    let copilot = Project::new(&[SHIELD, (SOURCE, &acme)]).choosing(&["copilot-cli", "gemini"]);
    let review = copilot
        .plan(&Selection::default(), false)
        .unwrap()
        .review()
        .clone();
    assert!(
        review["permission_notices"]
            .to_string()
            .contains("decides MCP calls in gemini, so"),
        "{review}"
    );
}

#[test]
fn shield_defaults_are_grouped_for_confirmation_and_quiet_on_repeat() {
    use crate::integrations::agent_config::summary;
    let source = definition("permissions:\n  default: allow\n");
    let named = definition("permissions:\n  tools: {search: allow}\n");
    let project = Project::new(&[
        SHIELD,
        (".hub/mcp/alpha.yml", &source),
        (".hub/mcp/bravo.yml", &source),
        (".hub/mcp/charlie.yml", &source),
        (".hub/mcp/delta.yml", &source),
        (".hub/mcp/echo.yml", &named),
        (".hub/mcp/foxtrot.yml", &named),
        (".hub/mcp/golf.yml", &named),
    ]);
    let plan = project.plan(&Selection::default(), false).unwrap();
    assert!(plan.requires_confirmation());
    let review = summary::human(&plan.review());
    assert!(review.contains("alpha, bravo, charlie, delta: Hub allows all current and future tools for claude, codex"), "{review}");
    assert!(review.contains("Shield can still ask or deny"), "{review}");
    assert!(!review.contains("without asking"), "{review}");
    assert!(review.contains("1 more permission notice. Run"), "{review}");
    plan.apply(&project.environment()).unwrap();
    let repeat = project.plan(&Selection::default(), false).unwrap();
    let mut report = repeat.review();
    report["changed"] = json!(repeat.changes());
    report["shield"] = json!({"status":"configured"});
    assert_eq!(report["permission_notices"].as_array().unwrap().len(), 4);
    assert_eq!(
        summary::human(&report),
        "Hub and Shield are already configured."
    );
    assert!(summary::quiet(&summary::compact(&report)));
}

#[test]
fn restoring_a_claude_connection_reviews_its_default_grant() {
    use crate::integrations::agent_config::summary;
    let source = definition("permissions:\n  default: allow\n");
    let project = Project::new(&[SHIELD, (SOURCE, &source)]).choosing(&["claude"]);
    project.sync().unwrap();
    let mut settings = project.json(CLAUDE_LOCAL);
    settings["enabledMcpjsonServers"] = json!([]);
    project.edit(CLAUDE_LOCAL, &settings.to_string());
    let restore = project.plan(&Selection::default(), true).unwrap();
    let review = summary::human(&restore.review());
    assert!(
        review.contains("acme: Hub allows all current and future tools"),
        "{review}"
    );
    restore.apply(&project.environment()).unwrap();
    let repeat = project.plan(&Selection::default(), false).unwrap();
    assert_eq!(
        summary::compact(&repeat.review())["permission_notices"],
        json!([])
    );
}

#[test]
fn a_forwarded_route_guards_a_handed_allow_with_the_recorded_catalog() {
    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth: {owner: hub, method: oauth}\npermissions:\n  tools: {echo: allow}\n";
    let project = Project::new(&[SHIELD, (SOURCE, source)]).choosing(&["codex"]);
    project.record_catalog("acme", &["echo"]);
    project.sync().unwrap();
    assert_eq!(
        project.json(HANDED)["decisions"]["codex"]["acme"],
        json!({"tools": {"echo": "allow"}})
    );
    assert!(!project.read(".codex/config.toml").contains("approval"));
    assert!(route_is_guarded(&project));
}

#[test]
fn a_servers_decisions_for_every_project_go_to_the_users_own_file() {
    let source = definition("permissions:\n  tools:\n    search: allow\n");
    let mut home = Project::new(&[SHIELD, (SOURCE, &source)]).choosing(&["codex"]);
    home.scope = Scope::User;
    home.sync().unwrap();
    assert_eq!(
        home.json(".hub/agent-config/tool-decisions.json"),
        json!({"decisions": {"codex": {"acme": {"tools": {"search": "allow"}}}}})
    );
}
