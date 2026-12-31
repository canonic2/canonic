//! Tool selection, saved rules and catalog changes.
use super::*;

#[test]
fn reset_tool_permissions_restores_defaults_without_changing_saved_choices_on_preview() {
    for agent in ["hub", "claude", "codex"] {
        for saved in [vec![], vec!["app_uninstall".to_owned()]] {
            let (_temp, context) = fixture();
            let context = context.with_tools(vec![
                Tool::new("observe", "Inspect.", true),
                Tool::new("app_uninstall", "Remove an app.", false),
            ]);
            let host = ".hub";
            fs::create_dir_all(context.root.join(host)).unwrap();
            fs::write(
                context.root.join(host).join("config.yml"),
                "schema_version: 1\n",
            )
            .unwrap();
            // Establish owned permission settings before saving a revised set.
            prepare(&context, &options(&[agent]))
                .unwrap()
                .apply()
                .unwrap();
            let saved_options = Options {
                approved: Some(saved.clone()),
                ..options(&[agent])
            };
            prepare(&context, &saved_options).unwrap().apply().unwrap();
            let selected = options(&[agent]);
            let before = prepare(&context, &selected).unwrap().review();
            assert_eq!(before["tool_approvals"]["approved"], json!(saved));
            let reset = Options {
                reset_tool_permissions: true,
                dry_run: true,
                ..selected.clone()
            };
            let preview = run(&context, reset.clone(), true).unwrap();
            assert_eq!(preview["tool_approvals"]["approved"], json!(["observe"]));
            assert_eq!(preview["tool_approvals"]["ask"], json!(["app_uninstall"]));
            assert_eq!(prepare(&context, &selected).unwrap().review(), before);

            // The permissions page may revise even a reset's initial defaults.
            let revised = Options {
                approved: Some(vec![]),
                ..reset.clone()
            };
            assert_eq!(
                prepare(&context, &revised).unwrap().review()["tool_approvals"]["approved"],
                json!([])
            );
            prepare(&context, &reset).unwrap().apply().unwrap();
            let after = prepare(&context, &selected).unwrap().review();
            assert_eq!(after["tool_approvals"]["approved"], json!(["observe"]));
            assert_eq!(after["tool_approvals"]["ask"], json!(["app_uninstall"]));
            let removal = Options {
                remove: true,
                ..reset
            };
            assert!(matches!(
                prepare(&context, &removal),
                Err(Error::InvalidSelection(_))
            ));
        }
    }
}

#[test]
fn reset_tool_permissions_flag_supports_preview_and_conflicts_with_removal() {
    use clap::Parser;
    #[derive(Parser)]
    struct Invocation {
        #[command(flatten)]
        options: Options,
    }
    let parsed = Invocation::try_parse_from([
        "acme",
        "--agent",
        "codex",
        "--reset-tool-permissions",
        "--dry-run",
    ])
    .unwrap();
    assert!(parsed.options.reset_tool_permissions);
    assert!(parsed.options.dry_run);
    assert!(Invocation::try_parse_from(["acme", "--reset-tool-permissions", "--remove",]).is_err());
}

#[test]
fn ordinary_setup_keeps_distinct_saved_permissions_and_skips_no_op_checks() {
    let (_temp, mut context) = fixture();
    context.tools = vec![
        Tool::new("observe", "Inspect", true),
        Tool::new("act", "Change", true),
    ];
    for (agent, approved) in [("codex", vec!["observe".into()]), ("claude", vec![])] {
        let selected = Options {
            approved: Some(approved),
            ..options(&[agent])
        };
        let plan = prepare(&context, &selected).unwrap();
        assert!(plan.requires_confirmation());
        plan.apply().unwrap();
    }
    let both = options(&["codex", "claude"]);
    let plan = prepare(&context, &both).unwrap();
    assert!(!plan.requires_confirmation());
    let report = plan.review();
    let agents = report["tool_approvals"]["per_agent"].as_array().unwrap();
    assert_eq!(agents[0]["agents"], json!(["claude"]));
    assert_eq!(agents[0]["approved"], json!([]));
    assert_eq!(agents[1]["agents"], json!(["codex"]));
    assert_eq!(agents[1]["approved"], json!(["observe"]));
    let short = crate::summary(&report);
    assert!(short.contains("Tools for claude: 0 approved by setup, 2 ask each time"));
    assert!(short.contains("Tools for codex: 1 approved by setup, 1 ask each time"));
    context.program = context.root.join("missing-check-executable");
    let outcome = run(&context, both.clone(), true).unwrap();
    assert_eq!(outcome["status"], "unchanged");
    assert_eq!(outcome["configuration_written"], false);
    let reset = Options {
        reset_tool_permissions: true,
        ..both
    };
    assert!(prepare(&context, &reset).unwrap().requires_confirmation());
    assert!(matches!(
        run(&context, reset, true),
        Err(Error::ConfirmationRequired(_))
    ));
}

#[test]
fn confirmation_summary_distinguishes_an_approval_swap() {
    let (_temp, context) = fixture();
    let context = context.with_tools(vec![
        Tool::new("observe", "Inspect", true),
        Tool::new("act", "Change", false),
    ]);
    let options = options(&["codex"]);
    let initial = prepare(&context, &options).unwrap();
    let before = crate::summary(&initial.review());
    initial.apply().unwrap();
    let replacement = Options {
        approved: Some(vec!["act".into()]),
        ..options
    };
    let changed = prepare(&context, &replacement).unwrap();
    assert!(changed.requires_confirmation());
    let after = crate::summary(&changed.review());
    for summary in [&before, &after] {
        assert!(summary.contains("Tools for codex: 1 approved by setup, 1 ask each time"));
    }
    assert!(before.contains("Approved by setup: \"observe\""));
    assert!(after.contains("Approved by setup: \"act\""));
}

fn with_tools(context: Context) -> Context {
    context.with_tools(vec![
        Tool::new("observe", "Read the screen.", true),
        Tool::new("act", "Send input.", true),
        Tool::new("app_uninstall", "Remove an app.", false),
    ])
}

#[test]
fn documentation_defaults_reach_hosts_on_first_and_repeat_setup() {
    for existing in [false, true] {
        let (_temp, context) = fixture();
        let mut context = with_tools(context);
        if existing {
            prepare(&context, &options(&["claude", "codex"]))
                .unwrap()
                .apply()
                .unwrap();
        }
        let docs = [json!({"name":"docs_read","description":"Read an embedded guide."})];
        context.tools.extend(docs.iter().map(|tool| {
            Tool::new(
                tool["name"].as_str().unwrap(),
                tool["description"].as_str().unwrap(),
                true,
            )
        }));
        let plan = prepare(&context, &options(&["claude", "codex"])).unwrap();
        let review = plan.review();
        // Tools added after a saved selection take their defaults too.
        for tool in &docs {
            assert!(
                review["tool_approvals"]["approved"]
                    .as_array()
                    .unwrap()
                    .contains(&tool["name"])
            );
        }
        plan.apply().unwrap();
        let codex: toml_edit::DocumentMut =
            fs::read_to_string(context.root.join(".codex/config.toml"))
                .unwrap()
                .parse()
                .unwrap();
        let rules = claude_rules(&context);
        for tool in &docs {
            let name = tool["name"].as_str().unwrap();
            assert_eq!(
                codex["mcp_servers"]["acme"]["tools"][name]["approval_mode"].as_str(),
                Some("approve")
            );
            assert!(rules.contains(&format!("mcp__acme__{name}")));
        }
    }
}

fn claude_rules(context: &Context) -> Vec<String> {
    let text = fs::read_to_string(context.root.join(".claude/settings.local.json")).unwrap();
    serde_json::from_str::<serde_json::Value>(&text).unwrap()["permissions"]["allow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn default_approvals_reach_claude_rules_and_codex_tool_settings() {
    let (_temp, context) = fixture();
    let context = with_tools(context);
    let settings = context.root.join(".claude/settings.local.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        "{\"permissions\":{\"allow\":[\"Bash(ls)\",\"mcp__acme__act\"]},\"model\":\"acme\"}",
    )
    .unwrap();
    let plan = prepare(&context, &options(&["claude", "codex"])).unwrap();
    let review = plan.review();
    assert_eq!(
        review["tool_approvals"]["approved"],
        json!(["observe", "act"])
    );
    assert_eq!(review["tool_approvals"]["ask"], json!(["app_uninstall"]));
    assert!(human(&review).contains("Ask each time: app_uninstall"));
    plan.apply().unwrap();
    assert_eq!(
        claude_rules(&context),
        ["Bash(ls)", "mcp__acme__act", "mcp__acme__observe"]
    );
    assert!(
        fs::read_to_string(&settings)
            .unwrap()
            .contains("\"model\":\"acme\"")
    );
    let codex = fs::read_to_string(context.root.join(".codex/config.toml")).unwrap();
    let parsed: toml_edit::DocumentMut = codex.parse().unwrap();
    let tools = &parsed["mcp_servers"]["acme"]["tools"];
    assert_eq!(tools["observe"]["approval_mode"].as_str(), Some("approve"));
    assert_eq!(
        tools["app_uninstall"]["approval_mode"].as_str(),
        Some("prompt")
    );
    assert_eq!(
        parsed["mcp_servers"]["acme"]["default_tools_approval_mode"].as_str(),
        Some("prompt")
    );
    // A repeated setup keeps the configured approvals and changes nothing.
    let repeat = prepare(&context, &options(&["claude", "codex"])).unwrap();
    assert!(
        repeat.review()["registrations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["change"] == "unchanged")
    );
    repeat.apply().unwrap();
    assert_eq!(
        fs::read_to_string(context.root.join(".codex/config.toml")).unwrap(),
        codex
    );
}

#[test]
fn changed_and_removed_approvals_keep_rules_the_user_wrote() {
    let (_temp, context) = fixture();
    let context = with_tools(context);
    let settings = context.root.join(".claude/settings.local.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        "{\"permissions\":{\"allow\":[\"mcp__acme__act\"]}}",
    )
    .unwrap();
    prepare(&context, &options(&["claude"]))
        .unwrap()
        .apply()
        .unwrap();
    let mut narrowed = options(&["claude"]);
    narrowed.approved = Some(vec!["act".into(), "app_uninstall".into()]);
    prepare(&context, &narrowed).unwrap().apply().unwrap();
    assert_eq!(
        claude_rules(&context),
        ["mcp__acme__act", "mcp__acme__app_uninstall"]
    );
    // Without a new selection, setup keeps what is configured.
    let review = prepare(&context, &options(&["claude"])).unwrap().review();
    assert_eq!(
        review["tool_approvals"]["approved"],
        json!(["act", "app_uninstall"])
    );
    let mut remove = options(&["claude"]);
    remove.remove = true;
    prepare(&context, &remove).unwrap().apply().unwrap();
    assert_eq!(claude_rules(&context), ["mcp__acme__act"]);
    let ledger = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&settings)));
    assert!(!ledger.exists());
}

#[test]
fn review_reports_tools_still_approved_by_rules_setup_did_not_write() {
    let (_temp, context) = fixture();
    let context = with_tools(context);
    let settings = context.root.join(".claude/settings.local.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        "{\"permissions\":{\"allow\":[\"mcp__acme__act\"]}}",
    )
    .unwrap();
    let mut narrowed = options(&["claude"]);
    narrowed.approved = Some(vec!["observe".into()]);
    let review = prepare(&context, &narrowed).unwrap().review();
    let approvals = &review["tool_approvals"];
    assert_eq!(approvals["ask"], json!(["app_uninstall"]), "{approvals}");
    assert_eq!(approvals["approved_by_other_rules"], json!(["act"]));
    assert_eq!(approvals["other_rules"], json!(["mcp__acme__act"]));
    assert!(human(&review).contains("rules setup did not write"));
    // A server-wide rule approves every tool, whatever is marked.
    fs::write(&settings, "{\"permissions\":{\"allow\":[\"mcp__acme\"]}}").unwrap();
    let review = prepare(&context, &narrowed).unwrap().review();
    assert_eq!(review["tool_approvals"]["ask"], json!([]));
    assert_eq!(
        review["tool_approvals"]["approved_by_other_rules"],
        json!(["act", "app_uninstall"])
    );
    // Rules setup wrote itself are not reported as someone else's.
    fs::write(&settings, "{}").unwrap();
    prepare(&context, &options(&["claude"]))
        .unwrap()
        .apply()
        .unwrap();
    let review = prepare(&context, &narrowed).unwrap().review();
    assert_eq!(
        review["tool_approvals"]["approved_by_other_rules"],
        json!([])
    );
}

#[test]
fn products_without_tools_write_no_permission_settings() {
    let (_temp, context) = fixture();
    let plan = prepare(&context, &options(&["claude", "codex"])).unwrap();
    assert!(plan.review()["tool_approvals"].is_null());
    plan.apply().unwrap();
    assert!(!context.root.join(".claude").exists());
    let codex = fs::read_to_string(context.root.join(".codex/config.toml")).unwrap();
    assert!(!codex.contains("approval"));
}

#[test]
fn copilot_project_registration_does_not_supply_claude_permissions() {
    let (_temp, context) = fixture();
    let context = context.with_tools(vec![Tool::new("observe", "Inspect", true)]);
    prepare(&context, &options(&["copilot-cli"]))
        .unwrap()
        .apply()
        .unwrap();
    let shared = context.root.join(".mcp.json");
    let before = fs::read(&shared).unwrap();
    let settings = agents::claude_settings(&context, Scope::Project);
    assert!(!settings.exists());
    assert_eq!(
        crate::setup_defaults(&context, &Options::default()),
        ["copilot-cli"]
    );

    let selected = options(&["claude"]);
    let plan = prepare(&context, &selected).unwrap();
    assert!(plan.requires_confirmation());
    assert_eq!(
        plan.review()["tool_approvals"]["approved"],
        json!(["observe"])
    );
    assert!(matches!(
        run(&context, selected.clone(), true),
        Err(Error::ConfirmationRequired(_))
    ));
    assert!(!settings.exists());
    plan.apply().unwrap();

    assert_eq!(fs::read(&shared).unwrap(), before);
    let native: Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
    assert_eq!(
        native["permissions"]["allow"],
        json!(["mcp__acme__observe"])
    );
    assert_eq!(
        crate::setup_defaults(&context, &Options::default()),
        ["claude"]
    );
    assert!(
        !prepare(&context, &selected)
            .unwrap()
            .requires_confirmation()
    );
}

#[test]
fn tool_less_claude_install_proposes_defaults_for_its_first_catalog() {
    for hook in [None, Some(prompt_hook("acme hook user-prompt"))] {
        let (_temp, mut context) = fixture();
        context.prompt_hook = hook;
        let options = options(&["claude", "codex"]);
        prepare(&context, &options).unwrap().apply().unwrap();

        context.tools = vec![Tool::new("observe", "Inspect", true)];
        let upgrade = prepare(&context, &options).unwrap();
        assert!(upgrade.requires_confirmation());
        let approvals = &upgrade.review()["tool_approvals"];
        assert_eq!(approvals["agents"], json!(["claude", "codex"]));
        assert_eq!(approvals["approved"], json!(["observe"]));
        let claude = Options {
            agents: vec!["claude".into()],
            ..options
        };
        assert!(matches!(
            run(&context, claude, true),
            Err(Error::ConfirmationRequired(_))
        ));
    }
}

#[test]
fn claude_remembers_an_explicit_empty_tool_selection() {
    let (_temp, mut context) = fixture();
    context.tools = vec![Tool::new("observe", "Inspect", true)];
    let options = options(&["claude"]);
    let empty = Options {
        approved: Some(Vec::new()),
        ..options.clone()
    };
    prepare(&context, &empty).unwrap().apply().unwrap();
    let settings = agents::claude_settings(&context, Scope::Project);
    assert!(!settings.exists());

    let repeat = prepare(&context, &options).unwrap();
    assert!(!repeat.requires_confirmation());
    assert_eq!(repeat.review()["tool_approvals"]["approved"], json!([]));
    let result = repeat.apply().unwrap();
    assert_eq!(result["status"], "unchanged");
    assert!(!settings.exists());

    // A tool added since the empty selection takes its default.
    context.tools.push(Tool::new("act", "Change", true));
    assert_eq!(
        prepare(&context, &options).unwrap().review()["tool_approvals"]["approved"],
        json!(["act"])
    );
}

#[test]
fn tools_added_after_a_saved_selection_take_their_defaults() {
    for agent in ["hub", "claude", "codex"] {
        let (_temp, mut context) = fixture();
        let host = ".hub";
        fs::create_dir_all(context.root.join(host)).unwrap();
        fs::write(
            context.root.join(host).join("config.yml"),
            "schema_version: 1\n",
        )
        .unwrap();
        context.tools = vec![
            Tool::new("observe", "Inspect", true),
            Tool::new("act", "Change", true),
        ];
        let selected = options(&[agent]);
        // The user unmarks a default-approved tool.
        let saved = Options {
            approved: Some(vec!["act".into()]),
            ..selected.clone()
        };
        prepare(&context, &saved).unwrap().apply().unwrap();

        context.tools.push(Tool::new("inspect", "Read more", true));
        context.tools.push(Tool::new("drop", "Delete", false));
        let repeat = prepare(&context, &selected).unwrap();
        let approvals = &repeat.review()["tool_approvals"];
        assert_eq!(approvals["approved"], json!(["act", "inspect"]), "{agent}");
        assert_eq!(approvals["ask"], json!(["observe", "drop"]), "{agent}");
        // Newly approved tools are a material change the user reviews.
        assert!(repeat.requires_confirmation(), "{agent}");
        repeat.apply().unwrap();

        // The next setup keeps both outcomes and has nothing to write.
        let settled = prepare(&context, &selected).unwrap();
        assert_eq!(
            settled.review()["tool_approvals"]["approved"],
            json!(["act", "inspect"]),
            "{agent}"
        );
        assert!(!settled.requires_confirmation(), "{agent}");
        assert_eq!(settled.apply().unwrap()["status"], "unchanged", "{agent}");
    }
}

#[test]
fn claude_selection_saved_without_offered_tools_keeps_new_tools_unapproved() {
    let (_temp, mut context) = fixture();
    context.tools = vec![Tool::new("observe", "Inspect", true)];
    let selected = options(&["claude"]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    // An older release recorded only its rules.
    let settings = agents::claude_settings(&context, Scope::Project);
    let ledger = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&settings)));
    let rules = json!(["mcp__acme__observe"]);
    let record = storage::Record {
        version: 1,
        path: settings,
        product: "acme".into(),
        previous: Some(rules.clone()),
        desired: Some(rules),
        pending: false,
    };
    fs::write(&ledger, serde_json::to_string(&record).unwrap()).unwrap();

    assert_legacy_selection_until_chosen(&mut context, &selected);
}

#[test]
fn definition_saved_without_offered_tools_keeps_new_tools_unapproved() {
    let agent = "hub";
    let (_temp, mut context) = fixture();
    let folder = context.root.join(format!(".{agent}"));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("config.yml"), "schema_version: 1\n").unwrap();
    context.tools = vec![
        Tool::new("observe", "Inspect", true),
        Tool::new("drop", "Delete", false),
    ];
    let selected = options(&[agent]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    // An older release wrote the same definition without the comment.
    let path = folder.join("mcp/acme.yml");
    let legacy: String = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("# Offered"))
        .flat_map(|line| [line, "\n"])
        .collect();
    fs::write(&path, &legacy).unwrap();
    let ledger = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&path)));
    let record = storage::Record {
        version: 1,
        path: path.clone(),
        product: "acme".into(),
        previous: Some(json!(legacy)),
        desired: Some(json!(legacy)),
        pending: false,
    };
    fs::write(&ledger, serde_json::to_string(&record).unwrap()).unwrap();
    assert_legacy_selection_until_chosen(&mut context, &selected);
}

/// A selection saved without its offered tools settles quietly and keeps
/// added tools unapproved until the user chooses; then it records the catalog.
fn assert_legacy_selection_until_chosen(context: &mut Context, selected: &Options) {
    let repeat = prepare(context, selected).unwrap();
    assert!(!repeat.requires_confirmation());
    assert_eq!(repeat.apply().unwrap()["status"], "unchanged");

    context.tools.push(Tool::new("act", "Change", true));
    let upgrade = prepare(context, selected).unwrap();
    assert_eq!(
        upgrade.review()["tool_approvals"]["approved"],
        json!(["observe"])
    );
    assert!(!upgrade.requires_confirmation());
    assert_eq!(upgrade.apply().unwrap()["status"], "unchanged");

    let reset = Options {
        reset_tool_permissions: true,
        ..selected.clone()
    };
    prepare(context, &reset).unwrap().apply().unwrap();
    context.tools.push(Tool::new("inspect", "Read more", true));
    assert_eq!(
        prepare(context, selected).unwrap().review()["tool_approvals"]["approved"],
        json!(["observe", "act", "inspect"])
    );
}

#[test]
fn claude_and_codex_each_keep_their_own_saved_selection() {
    let (_temp, mut context) = fixture();
    context.tools = vec![
        Tool::new("observe", "Inspect", true),
        Tool::new("act", "Change", true),
    ];
    let both = options(&["claude", "codex"]);
    // The user unmarks a default-approved tool for both agents.
    let chosen = Options {
        approved: Some(vec!["observe".into()]),
        ..both.clone()
    };
    prepare(&context, &chosen).unwrap().apply().unwrap();
    // An older release recorded only Claude's rules; Codex entries have always
    // named every offered tool.
    let settings = agents::claude_settings(&context, Scope::Project);
    let ledger = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&settings)));
    let rules = json!(["mcp__acme__observe"]);
    let record = storage::Record {
        version: 1,
        path: settings,
        product: "acme".into(),
        previous: Some(rules.clone()),
        desired: Some(rules),
        pending: false,
    };
    fs::write(&ledger, serde_json::to_string(&record).unwrap()).unwrap();

    context.tools.push(Tool::new("inspect", "Read more", true));
    let plan = prepare(&context, &both).unwrap();
    let per_agent = plan.review()["tool_approvals"]["per_agent"].clone();
    // Codex's entry never drives Claude's rules: the legacy Claude selection
    // keeps every unmarked tool, and Codex approves only the added one.
    assert_eq!(
        per_agent,
        json!([
            {"agents":["claude"],"approved":["observe"],"ask":["act","inspect"],
             "approved_by_other_rules":[],"other_rules":[]},
            {"agents":["codex"],"approved":["observe","inspect"],"ask":["act"],
             "approved_by_other_rules":[],"other_rules":[]}
        ])
    );
    plan.apply().unwrap();
    assert_eq!(claude_rules(&context), ["mcp__acme__observe"]);
    let codex: toml_edit::DocumentMut = fs::read_to_string(context.root.join(".codex/config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let tools = &codex["mcp_servers"]["acme"]["tools"];
    assert_eq!(tools["act"]["approval_mode"].as_str(), Some("prompt"));
    assert_eq!(tools["inspect"]["approval_mode"].as_str(), Some("approve"));
}

#[test]
fn unapproved_tools_stay_unapproved_after_leaving_and_returning() {
    for agent in ["hub", "claude", "codex"] {
        // A tool leaves alone, or the whole catalog empties for a release.
        for keep in [&["observe"][..], &[]] {
            let (_temp, mut context) = fixture();
            let host = ".hub";
            fs::create_dir_all(context.root.join(host)).unwrap();
            fs::write(
                context.root.join(host).join("config.yml"),
                "schema_version: 1\n",
            )
            .unwrap();
            let catalog = vec![
                Tool::new("observe", "Inspect", true),
                Tool::new("act", "Change", true),
            ];
            context.tools.clone_from(&catalog);
            let selected = options(&[agent]);
            // The user unmarks a default-approved tool.
            let chosen = Options {
                approved: Some(vec!["observe".into()]),
                ..selected.clone()
            };
            prepare(&context, &chosen).unwrap().apply().unwrap();

            context
                .tools
                .retain(|tool| keep.contains(&tool.name.as_str()));
            prepare(&context, &selected).unwrap().apply().unwrap();
            // An absent tool is never approved on any host.
            assert!(!approves_act(&context, agent), "{agent} {keep:?}");

            context.tools = catalog;
            let repeat = prepare(&context, &selected).unwrap();
            let approvals = &repeat.review()["tool_approvals"];
            assert_eq!(
                approvals["approved"],
                json!(["observe"]),
                "{agent} {keep:?}"
            );
            assert_eq!(approvals["ask"], json!(["act"]), "{agent} {keep:?}");
            repeat.apply().unwrap();
            assert!(!approves_act(&context, agent), "{agent} {keep:?}");
        }
    }
}

/// Whether the agent's written permission surface approves the `act` tool.
fn approves_act(context: &Context, agent: &str) -> bool {
    match agent {
        "claude" => claude_rules(context).contains(&"mcp__acme__act".to_owned()),
        "codex" => {
            let codex: toml_edit::DocumentMut =
                fs::read_to_string(context.root.join(".codex/config.toml"))
                    .unwrap()
                    .parse()
                    .unwrap();
            codex["mcp_servers"]["acme"]["tools"]["act"]["approval_mode"].as_str()
                == Some("approve")
        }
        host => fs::read_to_string(context.root.join(format!(".{host}/mcp/acme.yml")))
            .unwrap()
            .contains("\"act\": allow"),
    }
}

#[test]
fn shared_connection_only_definition_keeps_approvals_empty() {
    let (_temp, mut context) = fixture();
    context.tools = vec![Tool::new("observe", "Inspect", true)];
    let folder = context.root.join(".hub");
    fs::create_dir_all(folder.join("mcp")).unwrap();
    fs::write(folder.join("config.yml"), "schema_version: 1\n").unwrap();
    let path = folder.join("mcp/acme.yml");
    let source = "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\n  args: [mcp, serve]\n";
    fs::write(&path, source).unwrap();
    let selected = options(&["hub"]);
    let plan = prepare(&context, &selected).unwrap();
    assert_eq!(plan.approvals()["hub"], Vec::<String>::new());
    let result = plan.apply().unwrap();
    assert_eq!(result["status"], "unchanged");
    assert_eq!(human(&result), "Agent registration unchanged.");
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    fs::write(&path, source.replace("command: acme", "command: other")).unwrap();
    assert!(matches!(
        prepare(&context, &selected),
        Err(Error::Conflict(_))
    ));
}

#[test]
fn claude_project_setup_manages_enabled_mcpjson_servers_and_respects_disabled_list() {
    let (_temp, context) = fixture();
    let context = with_tools(context);
    let settings_path = context.root.join(".claude/settings.local.json");
    let selected = options(&["claude"]);

    // Fresh install adds the product to `enabledMcpjsonServers`.
    let install_plan = prepare(&context, &selected).unwrap();
    assert!(
        install_plan.review()["registrations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["enabled_mcpjson_server"] == true)
    );
    install_plan.apply().unwrap();
    let settings: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(settings["enabledMcpjsonServers"], json!(["acme"]));

    // Manually removing the owned `enabledMcpjsonServers` entry refuses rather
    // than silently re-enabling it.
    let without_enabled = json!({
        "permissions": settings["permissions"],
        "enabledMcpjsonServers": []
    });
    fs::write(&settings_path, format!("{without_enabled}\n")).unwrap();
    assert!(matches!(
        prepare(&context, &selected),
        Err(Error::Conflict(_))
    ));
    // Restore settings before testing owned removal.
    fs::write(&settings_path, format!("{settings}\n")).unwrap();

    // Removal withdraws the owned `enabledMcpjsonServers` item.
    let removal = Options {
        remove: true,
        ..selected.clone()
    };
    prepare(&context, &removal).unwrap().apply().unwrap();
    let after_remove: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(after_remove["enabledMcpjsonServers"], json!([]));

    // A pre-existing user approval stays unowned and survives removal.
    fs::write(&settings_path, r#"{"enabledMcpjsonServers":["acme"]}"#).unwrap();
    prepare(&context, &selected).unwrap().apply().unwrap();
    prepare(&context, &removal).unwrap().apply().unwrap();
    let preserved: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(preserved["enabledMcpjsonServers"], json!(["acme"]));

    // An explicit rejection in `disabledMcpjsonServers` refuses setup.
    fs::write(&settings_path, r#"{"disabledMcpjsonServers":["acme"]}"#).unwrap();
    assert!(matches!(
        prepare(&context, &selected),
        Err(Error::Conflict(_))
    ));
}
