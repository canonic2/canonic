use super::*;
use serde_json::{Value, json};
use std::fs;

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
fn shared_policy_exclusive_routes_refuse_install_and_allow_combined_removal() {
    let (_temp, context) = fixture();
    let policy = SetupPolicy {
        exclusive_routes: true,
        ..SetupPolicy::default()
    };
    fs::create_dir_all(context.root.join(".hub")).unwrap();
    fs::write(context.root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    for agents in [&["hub", "codex"][..], &["codex", "hub"]] {
        assert!(matches!(
            prepare_with_policy(&context, &options(agents), policy),
            Err(Error::InvalidSelection(_))
        ));
    }
    // Hub is selected when its project marker exists.
    assert_eq!(
        detection::defaults_on_path(&context, &Options::default(), &[]),
        ["hub"]
    );
    let definition = context.root.join(".hub/mcp/acme.yml");
    let native = context.root.join(".codex/config.toml");
    assert!(!definition.exists());
    assert!(!native.exists());
    assert!(!context.state.exists());
    for agent in ["hub", "codex"] {
        prepare_with_policy(&context, &options(&[agent]), policy)
            .unwrap()
            .apply()
            .unwrap();
    }
    assert!(definition.is_file());
    assert!(native.is_file());
    let removal = Options {
        remove: true,
        ..options(&["hub", "codex"])
    };
    let result = prepare_with_policy(&context, &removal, policy)
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(result["registration_verified"], true);
    assert!(!definition.exists());
    let source = fs::read_to_string(&native).unwrap();
    let parsed: toml_edit::DocumentMut = source.parse().unwrap();
    assert!(
        parsed
            .get("mcp_servers")
            .and_then(|group| group.get("acme"))
            .is_none()
    );
}

#[test]
fn shared_policy_config_host_removal_does_not_require_the_configuration_marker() {
    let agent = "hub";
    let (_temp, context) = fixture();
    let marker = context.root.join(format!(".{agent}/config.yml"));
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, "schema_version: 1\n").unwrap();
    let selected = options(&[agent]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    let definition = context.root.join(format!(".{agent}/mcp/acme.yml"));
    assert!(definition.is_file());
    fs::remove_file(&marker).unwrap();
    assert!(matches!(
        prepare(&context, &selected),
        Err(Error::InvalidSelection(_))
    ));
    let session = PreparationSession::new(&context, Scope::Project, SetupPolicy::default());
    assert!(session.inspect(agent, true).unavailable.is_none());
    let removal = Options {
        remove: true,
        ..selected
    };
    session.prepare(&removal).unwrap().apply().unwrap();
    assert!(!definition.exists());
    assert!(!marker.exists());
    let ledger = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&definition)));
    assert!(!ledger.exists());
}

#[test]
fn shared_policy_repeated_codex_selections_plan_and_apply_one_change() {
    let (_temp, context) = fixture();
    let user_file = context.home.join(".codex/config.toml");
    fs::create_dir_all(user_file.parent().unwrap()).unwrap();
    let user_source = "[mcp_servers.acme]\ncommand = \"user-acme\"\n";
    fs::write(&user_file, user_source).unwrap();
    let selected = options(&["codex", "codex"]);
    let plan = prepare(&context, &selected).unwrap();
    let review = plan.review();
    assert_eq!(review["registrations"].as_array().unwrap().len(), 1);
    assert_eq!(review["registrations"][0]["agents"], json!(["codex"]));
    assert_eq!(review["other_scopes"].as_array().unwrap().len(), 1);
    plan.apply().unwrap();
    let source = fs::read_to_string(context.root.join(".codex/config.toml")).unwrap();
    let parsed: toml_edit::DocumentMut = source.parse().unwrap();
    assert_eq!(parsed["mcp_servers"].as_table_like().unwrap().len(), 1);
    assert_eq!(
        parsed["mcp_servers"]["acme"]["command"].as_str(),
        Some("acme")
    );
    assert_eq!(fs::read_to_string(user_file).unwrap(), user_source);
    let repeated = prepare(&context, &selected).unwrap().review();
    assert_eq!(repeated["registrations"][0]["change"], "unchanged");
}

#[test]
fn shared_policy_catalog_observer_runs_once_for_install_and_never_for_removal() {
    fn observe(program: &std::path::Path) -> Box<dyn std::any::Any> {
        let marker = program.with_extension("observed");
        let count: usize = fs::read_to_string(&marker).map_or(0, |text| text.parse().unwrap());
        fs::write(marker, (count + 1).to_string()).unwrap();
        Box::new(())
    }
    let (_temp, mut context) = fixture();
    // A missing executable tests observer invocation even when preflight fails,
    // without creating a subprocess or depending on an installed host tool.
    context.program = context.root.join("missing-catalog-program");
    let marker = context.program.with_extension("observed");
    let policy = SetupPolicy {
        catalog_observer: Some(observe),
        ..SetupPolicy::default()
    };
    let install = Options {
        yes: true,
        ..options(&["codex"])
    };
    assert!(matches!(
        run_with_policy(&context, install.clone(), true, policy),
        Err(Error::CatalogCheck(_))
    ));
    assert_eq!(fs::read_to_string(&marker).unwrap(), "1");
    assert!(!context.root.join(".codex/config.toml").exists());
    assert!(!context.state.exists());
    prepare(&context, &options(&["codex"]))
        .unwrap()
        .apply()
        .unwrap();
    let removal = Options {
        remove: true,
        ..install
    };
    let result = run_with_policy(&context, removal, true, policy).unwrap();
    assert_eq!(result["registration_verified"], true);
    assert_eq!(fs::read_to_string(marker).unwrap(), "1");
}

#[test]
fn public_preparation_session_shares_inspection_and_rejects_scope_or_file_changes() {
    let (_temp, context) = fixture();
    let session = PreparationSession::new(&context, Scope::Project, SetupPolicy::default());
    assert_eq!(session.inspect("claude", false).detail, "not registered");
    let selected = options(&["claude"]);
    let wrong_scope = Options {
        scope: Scope::User,
        ..selected.clone()
    };
    assert!(matches!(
        session.prepare(&wrong_scope),
        Err(Error::Invalid(_))
    ));
    let path = context.root.join(".mcp.json");
    fs::write(&path, "{\"external\":true}").unwrap();
    let plan = session.prepare(&selected).unwrap();
    assert!(matches!(plan.apply(), Err(Error::Conflict(_))));
    assert_eq!(fs::read_to_string(path).unwrap(), "{\"external\":true}");
}

#[test]
fn terminal_policy_preserves_project_launch_and_rejects_unattended_changes() {
    let (_temp, context) = fixture();
    let policy = SetupPolicy {
        authorization: Authorization::TerminalOnly,
        project_directory: true,
        exclusive_routes: true,
        ..SetupPolicy::default()
    };
    let selected = options(&["codex"]);
    let review = prepare_with_policy(&context, &selected, policy)
        .unwrap()
        .review();
    assert_eq!(
        review["registrations"][0]["entry"]["cwd"],
        json!(context.root)
    );
    let user = Options {
        scope: Scope::User,
        ..selected.clone()
    };
    let review = prepare_with_policy(&context, &user, policy)
        .unwrap()
        .review();
    assert!(review["registrations"][0]["entry"].get("cwd").is_none());
    let default = prepare(&context, &selected).unwrap().review();
    assert!(default["registrations"][0]["entry"].get("cwd").is_none());
    let unattended = Options {
        yes: true,
        ..selected.clone()
    };
    assert!(matches!(
        run_with_policy(&context, unattended, true, policy),
        Err(Error::InvalidSelection(_))
    ));
    assert!(matches!(
        run_with_policy(&context, selected.clone(), true, policy),
        Err(Error::ConfirmationRequired(_))
    ));
    let removal = Options {
        remove: true,
        ..selected
    };
    assert!(matches!(
        run_with_policy(&context, removal, true, policy),
        Err(Error::ConfirmationRequired(_))
    ));
    assert!(!context.state.exists());
    assert!(!context.root.join(".codex").exists());
}

#[test]
fn explicit_context_root_does_not_expand_to_the_enclosing_project() {
    let (_temp, context) = fixture();
    fs::write(context.root.join("gate.yml"), "").unwrap();
    let nested = context.root.join("nested");
    fs::create_dir(&nested).unwrap();
    let explicit = Context::local_at_root("acme", &nested, vec!["serve".into()]).unwrap();
    let discovered = Context::local("acme", &nested, vec!["serve".into()]).unwrap();
    assert_eq!(explicit.root, nested);
    assert_eq!(discovered.root, context.root);
}

#[test]
fn explicit_path_launch_policy_and_product_names_are_respected_in_both_scopes() {
    let (_temp, mut context) = fixture();
    context.product = "acme".into();
    context.launch_command = Some("acme".into());
    for scope in [Scope::Project, Scope::User] {
        let selected = Options {
            scope,
            agents: vec!["claude".into()],
            ..Default::default()
        };
        let review = prepare(&context, &selected).unwrap().review();
        assert_eq!(review["registrations"][0]["entry"]["command"], "acme");
    }
    context.product = "../outside".into();
    assert!(prepare(&context, &options(&["claude"])).is_err());
    assert!(!context.root.join(".mcp.json").exists());
}

#[cfg(unix)]
#[test]
fn discovery_defaults_follow_catalog_scope_and_explicit_intent() {
    use std::os::unix::fs::PermissionsExt;

    let (temp, context) = fixture();
    let bin = temp.path().join("cli");
    fs::create_dir(&bin).unwrap();
    for (_, names) in agents::catalog() {
        for name in names {
            let path = bin.join(name);
            // Valid executable metadata; discovery must never try to run it.
            fs::write(&path, "not a runnable program").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    // Editor launchers and ambiguous names cannot establish agent identity.
    for name in [
        "code", "cursor", "kilo", "kiro", "windsurf", "copilot", "goose",
    ] {
        let path = bin.join(name);
        fs::write(&path, "not a runnable program").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let paths = vec![temp.path().join("missing"), bin];
    for scope in [Scope::Project, Scope::User] {
        let mut selected = Options {
            scope,
            ..Options::default()
        };
        let expected: Vec<_> = agents::SURFACES
            .iter()
            .filter(|surface| {
                surface.auto_discoverable(scope)
                    && agents::destination(&context, surface.id, scope).is_ok()
            })
            .map(|surface| surface.id.to_owned())
            .collect();
        let detected = detection::defaults_on_path(&context, &selected, &paths);
        assert_eq!(detected, expected);
        for id in ["claude", "codex", "agy", "kimi", "qwen"] {
            assert!(
                detected.iter().any(|agent| agent == id),
                "{id} in {scope:?}"
            );
        }
        assert_eq!(
            detected.iter().any(|agent| agent == "augment-cli"),
            scope == Scope::User,
            "augment-cli auto-discovers only in user scope"
        );
        for id in [
            "copilot-vscode",
            "cursor",
            "kilo",
            "kiro",
            "opencode",
            "windsurf",
            "cline",
            "augment",
            "copilot-cli",
            "goose",
        ] {
            assert!(
                !detected.iter().any(|agent| agent == id),
                "{id} should not auto-discover in {scope:?}"
            );
        }
        selected.remove = true;
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &paths),
            Vec::<String>::new()
        );
        selected.agents = vec!["cursor".into()];
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &paths),
            ["cursor"]
        );
        selected.remove = false;
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &paths),
            ["cursor"]
        );
    }
    assert_eq!(
        detection::defaults_on_path(&context, &Options::default(), &[]),
        Vec::<String>::new()
    );
}

#[test]
fn config_host_setup_writes_an_owned_definition_the_host_accepts() {
    // Hub is offered before native agents.
    assert_eq!(
        agents::catalog()
            .take(1)
            .map(|(id, _)| id)
            .collect::<Vec<_>>(),
        ["hub"]
    );
    config_host_definition_round_trip("hub", "hub setup");
}

fn config_host_definition_round_trip(agent: &str, init: &str) {
    let (_temp, context) = fixture();
    let context = context.with_tools(vec![
        Tool::new("observe", "Read the screen.", true),
        Tool::new("app_uninstall", "Remove an app.", false),
    ]);
    let options = options(&[agent]);
    // Each host is offered only where it is configured.
    let error = prepare(&context, &options).err().unwrap();
    assert!(matches!(error, Error::InvalidSelection(_)), "{error}");
    assert!(error.to_string().contains(init), "{error}");
    let folder = context.root.join(format!(".{agent}"));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("config.yml"), "schema_version: 1\n").unwrap();
    assert_eq!(
        detection::defaults_on_path(&context, &Options::default(), &[]),
        [agent]
    );

    let plan = prepare(&context, &options).unwrap();
    let review = plan.review();
    assert_eq!(review["tool_approvals"]["approved"], json!(["observe"]));
    assert_eq!(review["registrations"][0]["agents"], json!([agent]));
    let report = human(&review);
    assert!(report.contains(&format!("run `{agent} setup`")), "{report}");
    assert!(!report.contains("--scope user"), "{report}");
    plan.apply().unwrap();
    let path = folder.join("mcp/acme.yml");
    let text = fs::read_to_string(&path).unwrap();
    // The definition the host reads: the PATH command, its own arguments, the
    // approved tool allowed and the other left to ask, recorded as offered.
    assert_eq!(
        text,
        format!(
            "# Written by `acme mcp setup --agent {agent}`; rerun it to change this file.\n\
             schema_version: 1\n\
             connection:\n  transport: stdio\n  command: \"acme\"\n  args: [\"mcp\", \"serve\"]\n\
             permissions:\n  agents: [\"claude\", \"codex\"]\n  tools:\n    \"observe\": allow\n\
             # Offered without approval: [\"app_uninstall\"]\n"
        )
    );

    // Rerunning changes nothing and keeps the earlier approvals.
    let review = prepare(&context, &options).unwrap().review();
    assert_eq!(review["registrations"][0]["change"], "unchanged");
    assert_eq!(review["tool_approvals"]["approved"], json!(["observe"]));

    // An edit is the user's; removal deletes only the owned file.
    fs::write(&path, format!("{text}# mine\n")).unwrap();
    assert!(matches!(
        prepare(&context, &options),
        Err(Error::Conflict(_))
    ));
    fs::write(&path, &text).unwrap();
    let removal = Options {
        remove: true,
        ..options.clone()
    };
    prepare(&context, &removal).unwrap().apply().unwrap();
    assert!(!path.exists());

    // Exact shared bytes can be used, but never grant removal rights.
    fs::write(&path, "schema_version: 1\n").unwrap();
    assert!(matches!(
        prepare(&context, &options),
        Err(Error::Conflict(_))
    ));
    fs::write(&path, &text).unwrap();
    assert_eq!(
        prepare(&context, &options).unwrap().apply().unwrap()["status"],
        "unchanged"
    );
    assert!(matches!(
        prepare(&context, &removal),
        Err(Error::Conflict(_))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    fs::remove_file(&path).unwrap();

    // A personal definition is published by the host's user-scope commands,
    // since they default to the project.
    let user_folder = context.home.join(format!(".{agent}"));
    fs::create_dir_all(&user_folder).unwrap();
    fs::write(user_folder.join("config.yml"), "schema_version: 1\n").unwrap();
    let user = Options {
        scope: Scope::User,
        ..options
    };
    let report = human(&prepare(&context, &user).unwrap().review());
    assert!(
        report.contains(&format!("run `{agent} setup --scope user`")),
        "{report}"
    );
}

#[test]
fn hub_uses_its_grouped_folder_when_the_root_folder_has_no_marker() {
    let (_temp, context) = fixture();
    let grouped = context.root.join(".config/hub");
    fs::create_dir_all(&grouped).unwrap();
    fs::write(grouped.join("config.yml"), "schema_version: 1\n").unwrap();
    // Hub's runtime state alone does not configure the root folder.
    fs::create_dir_all(context.root.join(".hub/local")).unwrap();
    assert_eq!(
        detection::defaults_on_path(&context, &Options::default(), &[]),
        ["hub"]
    );
    let selected = options(&["hub"]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    let definition = grouped.join("mcp/acme.yml");
    assert!(definition.is_file());
    assert!(!context.root.join(".hub/mcp").exists());
    let removal = Options {
        remove: true,
        ..selected.clone()
    };
    prepare(&context, &removal).unwrap().apply().unwrap();
    assert!(!definition.exists());

    // A root marker takes precedence, as in Hub's own discovery.
    fs::write(context.root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    prepare(&context, &selected).unwrap().apply().unwrap();
    assert!(context.root.join(".hub/mcp/acme.yml").is_file());
    assert!(!definition.exists());

    // User scope always uses the home folder.
    let (_temp, context) = fixture();
    fs::create_dir_all(context.home.join(".config/hub")).unwrap();
    fs::write(
        context.home.join(".config/hub/config.yml"),
        "schema_version: 1\n",
    )
    .unwrap();
    let user = Options {
        scope: Scope::User,
        ..options(&["hub"])
    };
    let error = prepare(&context, &user).err().unwrap();
    assert!(
        error.to_string().contains("hub setup --scope user"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
fn discovery_ignores_bad_candidates_and_follows_executable_symlinks() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (temp, context) = fixture();
    let bin = temp.path().join("cli");
    fs::create_dir(&bin).unwrap();
    let claude = bin.join("claude");
    fs::write(&claude, "fixture").unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o644)).unwrap();
    fs::create_dir(bin.join("codex")).unwrap();
    symlink(bin.join("missing"), bin.join("kimi")).unwrap();
    let paths = vec![bin.clone()];
    let selected = Options::default();
    assert_eq!(
        detection::defaults_on_path(&context, &selected, &paths),
        Vec::<String>::new()
    );

    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&claude, bin.join("qwen")).unwrap();
    assert_eq!(
        detection::defaults_on_path(&context, &selected, &paths),
        ["claude", "qwen"]
    );
    // An ambiguous CLI remains unselected, even at its supported user scope.
    symlink(&claude, bin.join("goose")).unwrap();
    symlink(&claude, bin.join("copilot")).unwrap();
    assert_eq!(
        detection::defaults_on_path(&context, &selected, &paths),
        ["claude", "qwen"]
    );
    // Existing executables reached via relative PATH entries are not defaults.
    let upward: std::path::PathBuf = std::env::current_dir()
        .unwrap()
        .ancestors()
        .skip(1)
        .map(|_| "..")
        .collect();
    let relative = upward.join(bin.canonicalize().unwrap().strip_prefix("/").unwrap());
    let relative_paths = vec![std::path::PathBuf::new(), ".".into(), relative];
    let user = Options {
        scope: Scope::User,
        ..Options::default()
    };
    assert_eq!(
        detection::defaults_on_path(&context, &user, &relative_paths),
        Vec::<String>::new()
    );
    assert_eq!(
        detection::defaults_on_path(&context, &user, &paths),
        ["claude", "qwen"]
    );
    let explicit = Options {
        agents: vec!["goose".into(), "copilot-cli".into()],
        ..user
    };
    assert_eq!(
        detection::defaults_on_path(&context, &explicit, &paths),
        ["goose", "copilot-cli"]
    );
}

fn fixture() -> (tempfile::TempDir, Context) {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let context = Context {
        product: "acme".into(),
        program: base.join("Program Files/acme"),
        arguments: vec!["mcp".into(), "serve".into()],
        launch_command: None,
        check_arguments: vec!["--check".into()],
        root: base.join("project"),
        home: base.join("home"),
        state: base.join("state"),
        agent_homes: BTreeMap::default(),
        tools: Vec::new(),
        prompt_hook: None,
    };
    fs::create_dir_all(&context.root).unwrap();
    fs::create_dir_all(&context.home).unwrap();
    (temp, context)
}
fn options(ids: &[&str]) -> Options {
    Options {
        agents: ids.iter().map(|s| (*s).into()).collect(),
        ..Options::default()
    }
}

fn prompt_hook(command: &str) -> Value {
    json!({"hooks":[{"type":"command","command":command,"timeout":5}]})
}

#[test]
fn prompt_hook_setup_repeat_repair_and_removal_preserve_other_settings_in_both_scopes() {
    for scope in [Scope::Project, Scope::User] {
        let (_temp, mut context) = fixture();
        context.prompt_hook = Some(prompt_hook("acme hook user-prompt"));
        let mut options = options(&["claude", "codex"]);
        options.scope = scope;
        let base = if scope == Scope::Project {
            &context.root
        } else {
            &context.home
        };
        let claude = agents::claude_settings(&context, scope);
        let codex = base.join(".codex/hooks.json");
        let other = prompt_hook("other audit");
        for path in [&claude, &codex] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                path,
                json!({"model":"kept","hooks":{"UserPromptSubmit":[other],"Stop":[other]}})
                    .to_string(),
            )
            .unwrap();
        }
        let plan = prepare(&context, &options).unwrap();
        assert!(
            !fs::read_to_string(&codex).unwrap().contains("acme hook"),
            "preparation writes nothing"
        );
        assert!(human(&plan.review()).contains("UserPromptSubmit"));
        plan.apply().unwrap();
        let first: Vec<_> = [&claude, &codex]
            .iter()
            .map(|p| fs::read_to_string(p).unwrap())
            .collect();
        prepare(&context, &options).unwrap().apply().unwrap();
        for (path, before) in [&claude, &codex].iter().zip(&first) {
            assert_eq!(
                &fs::read_to_string(path).unwrap(),
                before,
                "repeat is byte-stable"
            );
        }
        fs::write(
            &codex,
            json!({"model":"kept","hooks":{"UserPromptSubmit":[other],"Stop":[other]}}).to_string(),
        )
        .unwrap();
        prepare(&context, &options).unwrap().apply().unwrap();
        let repaired: Value = serde_json::from_str(&fs::read_to_string(&codex).unwrap()).unwrap();
        assert_eq!(
            repaired["hooks"]["UserPromptSubmit"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        options.remove = true;
        prepare(&context, &options).unwrap().apply().unwrap();
        for path in [&claude, &codex] {
            let value: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(value["model"], "kept");
            assert_eq!(value["hooks"]["UserPromptSubmit"], json!([other]));
            assert_eq!(value["hooks"]["Stop"], json!([other]));
        }
    }
}

#[test]
fn prompt_hook_preserves_preexisting_equivalents_and_refuses_modified_or_stale_plans() {
    let (_temp, mut context) = fixture();
    let group = prompt_hook("acme hook user-prompt");
    context.prompt_hook = Some(group.clone());
    let mut options = options(&["codex"]);
    let path = context.root.join(".codex/hooks.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        json!({"hooks":{"UserPromptSubmit":[group]}}).to_string(),
    )
    .unwrap();
    prepare(&context, &options).unwrap().apply().unwrap();
    options.remove = true;
    prepare(&context, &options).unwrap().apply().unwrap();
    assert!(
        fs::read_to_string(&path).unwrap().contains("acme hook"),
        "preexisting equivalent stays unowned"
    );
    options.remove = false;
    fs::write(&path, "{}").unwrap();
    let plan = prepare(&context, &options).unwrap();
    fs::write(&path, "{\"external\":true}").unwrap();
    assert!(matches!(plan.apply(), Err(Error::Conflict(_))));
    prepare(&context, &options).unwrap().apply().unwrap();
    let mut edited = group.clone();
    edited["hooks"][0]["timeout"] = json!(12);
    fs::write(
        &path,
        json!({"hooks":{"UserPromptSubmit":[edited]}}).to_string(),
    )
    .unwrap();
    assert!(matches!(
        prepare(&context, &options),
        Err(Error::Conflict(_))
    ));
}

#[test]
fn prompt_hook_refuses_preexisting_command_with_different_fields_without_changing_it() {
    let (_temp, mut context) = fixture();
    let group = prompt_hook("acme hook user-prompt");
    let options = options(&["codex"]);
    // Own the server first so its independent registration conflict cannot
    // hide the conflict in a preexisting, unowned hook.
    context.prompt_hook = None;
    prepare(&context, &options).unwrap().apply().unwrap();
    context.prompt_hook = Some(group.clone());
    let mut existing = group;
    existing["hooks"][0]["statusMessage"] = json!("Another status message");
    let path = context.root.join(".codex/hooks.json");
    let before = json!({"hooks":{"UserPromptSubmit":[existing]}}).to_string();
    fs::write(&path, &before).unwrap();
    let Err(Error::Conflict(message)) = prepare(&context, &options) else {
        panic!("different hook fields must conflict");
    };
    assert!(message.contains("UserPromptSubmit hook command exists with different fields"));
    assert!(message.contains("align the existing group"));
    assert_eq!(fs::read_to_string(path).unwrap(), before);
}

#[test]
fn prompt_hook_composes_with_existing_claude_permission_ownership_and_codex_home() {
    let (_temp, mut context) = fixture();
    context.tools = vec![Tool::new("observe", "Observe", true)];
    let mut options = options(&["claude", "codex"]);
    options.scope = Scope::User;
    let codex_home = context.home.join("custom-codex");
    context
        .agent_homes
        .insert("codex".into(), codex_home.clone());
    prepare(&context, &options).unwrap().apply().unwrap();
    context.prompt_hook = Some(prompt_hook("acme hook user-prompt"));
    prepare(&context, &options).unwrap().apply().unwrap();
    assert!(codex_home.join("hooks.json").is_file());
    assert!(!context.home.join(".codex/hooks.json").exists());
    let path = agents::claude_settings(&context, Scope::User);
    let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(value["permissions"]["allow"], json!(["mcp__acme__observe"]));
    options.remove = true;
    prepare(&context, &options).unwrap().apply().unwrap();
    let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(value["permissions"]["allow"], json!([]));
    assert_eq!(value["hooks"]["UserPromptSubmit"], json!([]));
}

#[test]
fn prompt_hook_host_definition_carries_only_supported_agent_events_and_removes_owned_file() {
    let agent = "hub";
    prompt_hook_host_definition(agent);
}

fn prompt_hook_host_definition(agent: &str) {
    let (_temp, mut context) = fixture();
    context.prompt_hook = Some(prompt_hook("acme hook user-prompt"));
    let folder = context.root.join(format!(".{agent}"));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("config.yml"), "schema_version: 1\n").unwrap();
    let mut options = options(&[agent]);
    let plan = prepare(&context, &options).unwrap();
    let review = plan.review();
    assert!(
        review["registrations"][0]["definition"]
            .as_str()
            .unwrap()
            .contains("user_prompt_submit")
    );
    assert!(crate::summary(&review).contains("UserPromptSubmit: \"acme hook user-prompt\""));
    plan.apply().unwrap();
    let path = folder.join("mcp/acme.yml");
    let value: Value = serde_saphyr::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(value["hooks"][0]["agents"], json!(["claude", "codex"]));
    assert_eq!(value["hooks"][0]["events"], json!(["user_prompt_submit"]));
    assert_eq!(value["hooks"][0]["command"], "acme hook user-prompt");
    assert_eq!(value["hooks"][0]["timeout"], 5);
    assert_eq!(value["hooks"][1]["agents"], json!(["gemini"]));
    assert_eq!(value["hooks"][1]["events"], json!(["user_prompt_submit"]));
    assert_eq!(value["hooks"][1]["name"], "acme-user-prompt");
    assert_eq!(value["hooks"][1]["command"], "acme hook user-prompt");
    assert_eq!(value["hooks"][1]["timeout"], 5);
    assert_eq!(value["hooks"][2]["agents"], json!(["copilot-cli"]));
    assert_eq!(value["hooks"][2]["events"], json!(["user_prompt_submit"]));
    assert_eq!(value["hooks"][2]["command"], "acme hook user-prompt");
    assert_eq!(value["hooks"][2]["timeout"], 5);
    prepare(&context, &options).unwrap().apply().unwrap();
    options.remove = true;
    prepare(&context, &options).unwrap().apply().unwrap();
    assert!(!path.exists());
    assert!(
        !context.root.join(".codex/hooks.json").exists(),
        "{agent} owns native publication"
    );
}

#[test]
fn prompt_hook_recovers_either_side_of_an_interrupted_update() {
    for agent in ["claude", "codex"] {
        for published in [false, true] {
            let (_temp, mut context) = fixture();
            let old = prompt_hook("acme hook old");
            let new = prompt_hook("acme hook user-prompt");
            context.prompt_hook = Some(old.clone());
            let options = options(&[agent]);
            prepare(&context, &options).unwrap().apply().unwrap();
            context.prompt_hook = Some(new.clone());
            let changed = prepare(&context, &options).unwrap();
            assert!(changed.requires_confirmation());
            assert!(
                crate::summary(&changed.review())
                    .contains("UserPromptSubmit: \"acme hook user-prompt\"")
            );
            let path = if agent == "claude" {
                agents::claude_settings(&context, Scope::Project)
            } else {
                context.root.join(".codex/hooks.json")
            };
            let ledger = context
                .state
                .join("acme")
                .join(format!("{}.json", storage::identity(&path)));
            let mut record: Value =
                serde_json::from_str(&fs::read_to_string(&ledger).unwrap()).unwrap();
            record["pending"] = json!(true);
            record["previous"] = record["desired"].clone();
            if agent == "claude" {
                record["desired"]["prompt_hook"] = new.clone();
            } else {
                record["desired"] = new.clone();
            }
            fs::write(&ledger, record.to_string()).unwrap();
            if published {
                let mut value: Value =
                    serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
                value["hooks"]["UserPromptSubmit"] = json!([new]);
                fs::write(&path, value.to_string()).unwrap();
            }
            let repair = prepare(&context, &options).unwrap();
            assert!(!repair.requires_confirmation());
            repair.apply().unwrap();
            let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(value["hooks"]["UserPromptSubmit"], json!([new]));
        }
    }
}

#[test]
fn prompt_hook_removal_does_not_recreate_missing_files_and_invalid_handlers_never_publish() {
    let (_temp, mut context) = fixture();
    let mut options = options(&["claude", "codex"]);
    context.prompt_hook = Some(prompt_hook("acme hook user-prompt"));
    prepare(&context, &options).unwrap().apply().unwrap();
    let paths = [
        agents::claude_settings(&context, Scope::Project),
        context.root.join(".codex/hooks.json"),
    ];
    for path in &paths {
        fs::remove_file(path).unwrap();
    }
    options.remove = true;
    prepare(&context, &options).unwrap().apply().unwrap();
    for path in &paths {
        assert!(!path.exists());
    }
    options.remove = false;
    context.prompt_hook =
        Some(json!({"hooks":[{"type":"command","command":"acme hook","timeout":0}]}));
    assert!(prepare(&context, &options).is_err());
    for path in &paths {
        assert!(!path.exists());
    }
}

#[test]
fn claude_setup_without_tools_or_hook_never_parses_the_settings_file() {
    let (_temp, context) = fixture();
    let settings = agents::claude_settings(&context, Scope::Project);
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "{ not json").unwrap();
    let plan = prepare(&context, &options(&["claude"])).unwrap();
    let paths: Vec<_> = plan.review()["registrations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["path"].clone())
        .collect();
    assert!(!paths.contains(&json!(settings)));
    plan.apply().unwrap();
    assert_eq!(fs::read_to_string(settings).unwrap(), "{ not json");
}

#[test]
fn dropped_claude_prompt_hook_records_plain_rules_immediately() {
    let (_temp, mut context) = fixture();
    context.tools = vec![Tool::new("observe", "Observe", true)];
    context.prompt_hook = Some(prompt_hook("acme hook user-prompt"));
    let options = options(&["claude"]);
    prepare(&context, &options).unwrap().apply().unwrap();
    context.prompt_hook = None;
    prepare(&context, &options).unwrap().apply().unwrap();
    let path = agents::claude_settings(&context, Scope::Project);
    let ledger = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&path)));
    let recorded = fs::read_to_string(&ledger).unwrap();
    let record: storage::Record = serde_json::from_str(&recorded).unwrap();
    // The settled shape on the first run, so the next run republishes nothing.
    assert_eq!(
        record.desired,
        Some(json!({
            "enabled_mcpjson_server": true,
            "permission_rules": ["mcp__acme__observe"],
            "tools": ["observe"]
        }))
    );
    assert_eq!(record.previous, record.desired);
    let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(value["hooks"]["UserPromptSubmit"], json!([]));
    prepare(&context, &options).unwrap().apply().unwrap();
    assert_eq!(fs::read_to_string(ledger).unwrap(), recorded);
}

#[test]
fn codex_prompt_hook_respects_inline_config_hooks() {
    for same_fields in [true, false] {
        let (_temp, mut context) = fixture();
        let group = prompt_hook("acme hook user-prompt");
        context.prompt_hook = Some(group);
        let config = context.root.join(".codex/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let timeout = if same_fields { 5 } else { 12 };
        fs::write(
            &config,
            format!(
                "[[hooks.UserPromptSubmit]]\n\n[[hooks.UserPromptSubmit.hooks]]\ntype = \"command\"\ncommand = \"acme hook user-prompt\"\ntimeout = {timeout}\n"
            ),
        )
        .unwrap();
        let hooks = context.root.join(".codex/hooks.json");
        let result = prepare(&context, &options(&["codex"]));
        if same_fields {
            // The inline group already runs; a hooks.json copy would run twice.
            result.unwrap().apply().unwrap();
            assert!(!hooks.exists());
            assert!(
                fs::read_to_string(&config)
                    .unwrap()
                    .contains("[mcp_servers.acme]")
            );
        } else {
            assert!(matches!(result, Err(Error::Conflict(_))));
            assert!(!hooks.exists());
        }
    }
}

#[test]
fn prompt_hook_commands_with_expansion_tokens_refuse_before_writes() {
    for token in ["{project}", "{agent}", "{event}", "{command}"] {
        let (_temp, mut context) = fixture();
        context.prompt_hook = Some(prompt_hook(&format!("acme hook {token}")));
        let Err(Error::Invalid(message)) = prepare(&context, &options(&["claude", "codex"])) else {
            panic!("{token} must refuse");
        };
        assert!(message.contains("Hub expands them and native hosts do not"));
        assert!(!context.root.join(".mcp.json").exists());
    }
}

#[test]
fn prompt_hook_repeat_keeps_the_order_after_another_product_adds_a_hook() {
    let (_temp, mut context) = fixture();
    context.prompt_hook = Some(prompt_hook("acme hook user-prompt"));
    let options = options(&["claude", "codex"]);
    prepare(&context, &options).unwrap().apply().unwrap();
    let paths = [
        agents::claude_settings(&context, Scope::Project),
        context.root.join(".codex/hooks.json"),
    ];
    for path in &paths {
        let mut value: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        value["hooks"]["UserPromptSubmit"]
            .as_array_mut()
            .unwrap()
            .push(prompt_hook("other audit"));
        fs::write(path, value.to_string()).unwrap();
    }
    let before: Vec<_> = paths
        .iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    prepare(&context, &options).unwrap().apply().unwrap();
    for (path, expected) in paths.iter().zip(before) {
        assert_eq!(fs::read_to_string(path).unwrap(), expected);
    }
    prepare(
        &context,
        &Options {
            remove: true,
            ..options
        },
    )
    .unwrap()
    .apply()
    .unwrap();
    for path in &paths {
        let value: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(
            value["hooks"]["UserPromptSubmit"],
            json!([prompt_hook("other audit")])
        );
    }
}

#[test]
fn gemini_prompt_hook_shares_settings_file_preserves_siblings_conflicts_and_removes() {
    for scope in [Scope::Project, Scope::User] {
        let (_temp, mut context) = fixture();
        context.prompt_hook = Some(json!({"hooks":[{
            "type": "command",
            "command": "acme hook user-prompt",
            "timeout": 5,
            "statusMessage": "Loading Acme context"
        }]}));
        let mut options = options(&["gemini"]);
        options.scope = scope;
        let gemini_home = context.home.join("custom-gemini");
        if scope == Scope::User {
            context
                .agent_homes
                .insert("gemini".into(), gemini_home.clone());
        }
        let path = if scope == Scope::Project {
            context.root.join(".gemini/settings.json")
        } else {
            gemini_home.join(".gemini/settings.json")
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            json!({
                "theme": "dark",
                "mcpServers": {"other": {"command": "other"}},
                "hooks": {
                    "BeforeTool": [{"hooks": [{"type": "command", "command": "other tool"}]}]
                }
            })
            .to_string(),
        )
        .unwrap();

        let plan = prepare(&context, &options).unwrap();
        assert!(human(&plan.review()).contains("BeforeAgent: \"acme hook user-prompt\""));
        plan.apply().unwrap();

        let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["theme"], "dark");
        assert_eq!(doc["mcpServers"]["other"]["command"], "other");
        assert!(doc["mcpServers"]["acme"].is_object());
        assert_eq!(
            doc["hooks"]["BeforeAgent"],
            json!([{
                "hooks": [{
                    "type": "command",
                    "command": "acme hook user-prompt",
                    "timeout": 5000,
                    "name": "acme-user-prompt",
                    "description": "Loading Acme context"
                }]
            }])
        );

        let before = fs::read_to_string(&path).unwrap();
        prepare(&context, &options).unwrap().apply().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        let mut edited = doc.clone();
        edited["hooks"]["BeforeAgent"][0]["hooks"][0]["timeout"] = json!(9999);
        fs::write(&path, edited.to_string()).unwrap();
        assert!(matches!(
            prepare(&context, &options),
            Err(Error::Conflict(_))
        ));
        fs::write(&path, &before).unwrap();

        options.remove = true;
        prepare(&context, &options).unwrap().apply().unwrap();
        let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after["theme"], "dark");
        assert!(after["mcpServers"].get("acme").is_none());
        assert_eq!(after["mcpServers"]["other"]["command"], "other");
        assert_eq!(after["hooks"]["BeforeAgent"], json!([]));
        assert_eq!(
            after["hooks"]["BeforeTool"][0]["hooks"][0]["command"],
            "other tool"
        );
    }
}

#[test]
fn copilot_cli_prompt_hook_publishes_repairs_version_conflicts_and_removes() {
    for scope in [Scope::Project, Scope::User] {
        let (_temp, mut context) = fixture();
        context.prompt_hook = Some(json!({"hooks":[{
            "type": "command",
            "command": "acme hook user-prompt",
            "timeout": 5,
            "statusMessage": "Loading Acme context"
        }]}));
        let mut options = if scope == Scope::Project {
            options(&["copilot-cli"])
        } else {
            options(&["claude", "copilot-cli"])
        };
        options.scope = scope;
        let copilot_home = context.home.join("custom-copilot");
        if scope == Scope::User {
            context
                .agent_homes
                .insert("copilot-cli".into(), copilot_home.clone());
        }
        let path = if scope == Scope::Project {
            context.root.join(".github/hooks/acme.json")
        } else {
            copilot_home.join("hooks/acme.json")
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            json!({
                "version": 1,
                "hooks": {"preToolUse": [{"type": "command", "command": "other pre"}]}
            })
            .to_string(),
        )
        .unwrap();

        let plan = prepare(&context, &options).unwrap();
        assert!(human(&plan.review()).contains("userPromptSubmitted: \"acme hook user-prompt\""));
        plan.apply().unwrap();

        let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["version"], 1);
        assert_eq!(
            doc["hooks"]["userPromptSubmitted"],
            json!([{"type": "command", "command": "acme hook user-prompt", "timeoutSec": 5}])
        );
        assert_eq!(doc["hooks"]["preToolUse"][0]["command"], "other pre");

        // Stripped version is repaired even when handlers are unchanged.
        let mut no_version = doc.clone();
        no_version.as_object_mut().unwrap().remove("version");
        fs::write(&path, no_version.to_string()).unwrap();
        prepare(&context, &options).unwrap().apply().unwrap();
        let repaired: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(repaired["version"], 1);

        let before = fs::read_to_string(&path).unwrap();
        prepare(&context, &options).unwrap().apply().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);

        let mut edited = doc.clone();
        edited["hooks"]["userPromptSubmitted"][0]["timeoutSec"] = json!(99);
        fs::write(&path, edited.to_string()).unwrap();
        assert!(matches!(
            prepare(&context, &options),
            Err(Error::Conflict(_))
        ));
        fs::write(&path, &before).unwrap();

        // Removal on a versionless file withdraws the handler without injecting version.
        fs::write(&path, no_version.to_string()).unwrap();
        options.remove = true;
        prepare(&context, &options).unwrap().apply().unwrap();
        let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(after.get("version").is_none());
        assert_eq!(after["hooks"]["userPromptSubmitted"], json!([]));
        assert_eq!(after["hooks"]["preToolUse"][0]["command"], "other pre");
    }
}

#[test]
fn copilot_cli_prompt_hook_refuses_project_claude_coexistence_and_handles_missing_file_and_matcher()
{
    let (_temp, mut context) = fixture();
    context.prompt_hook = Some(prompt_hook("acme hook user-prompt"));
    let conflict = prepare(&context, &options(&["claude", "copilot-cli"]));
    assert!(matches!(conflict, Err(Error::Conflict(_))));

    // Install copilot-cli alone, delete the hook file, then remove -> clears ledger without recreating.
    let mut copilot_opts = options(&["copilot-cli"]);
    prepare(&context, &copilot_opts).unwrap().apply().unwrap();
    let path = context.root.join(".github/hooks/acme.json");
    let ledger_path = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&path)));
    assert!(path.is_file() && ledger_path.is_file());
    fs::remove_file(&path).unwrap();
    copilot_opts.remove = true;
    prepare(&context, &copilot_opts).unwrap().apply().unwrap();
    assert!(!path.exists(), "missing hook file must not be recreated");
    assert!(!ledger_path.exists(), "ledger must be cleared on removal");

    // Matcher-bearing prompt hook skips Copilot CLI while still publishing Gemini.
    context.prompt_hook = Some(json!({
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "acme hook user-prompt", "timeout": 5}]
    }));
    copilot_opts.remove = false;
    prepare(&context, &copilot_opts).unwrap().apply().unwrap();
    assert!(!path.exists());
}

#[test]
fn copilot_cli_prompt_hook_refuses_foreign_version() {
    let (_temp, mut context) = fixture();
    context.prompt_hook = Some(prompt_hook("acme hook user-prompt"));
    let options = options(&["copilot-cli"]);
    let path = context.root.join(".github/hooks/acme.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, r#"{"version":2,"hooks":{}}"#).unwrap();
    assert!(matches!(
        prepare(&context, &options),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn install_repeat_relocate_and_remove_preserve_other_servers_and_comments() {
    let (_temp, mut context) = fixture();
    let path = context.root.join("opencode.jsonc");
    fs::write(&path, "{\n // user comment\n \"mcp\": {\"other\": {\"url\": \"https://example.com/mcp\"},},\n \"setting\": true,\n}\n").unwrap();
    prepare(&context, &options(&["opencode"]))
        .unwrap()
        .apply()
        .unwrap();
    let installed = fs::read_to_string(&path).unwrap();
    assert!(installed.contains("// user comment"));
    assert!(installed.contains("\"other\": {\"url\": \"https://example.com/mcp\"}"));
    // A shareable project file names the command, not this user's paths.
    assert!(installed.contains("\"acme\""));
    assert!(!installed.contains("Program Files"));
    assert!(!installed.contains("cwd"));
    prepare(&context, &options(&["opencode"]))
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    // Relocating the install leaves project files as they are.
    context.program = context.home.join("new acme");
    prepare(&context, &options(&["opencode"]))
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    // User files keep the absolute install path and follow a relocation.
    let mut user = options(&["codex"]);
    user.scope = Scope::User;
    prepare(&context, &user).unwrap().apply().unwrap();
    let user_file = fs::read_to_string(context.home.join(".codex/config.toml")).unwrap();
    assert!(user_file.contains("new acme"));
    let mut remove = options(&["opencode"]);
    remove.remove = true;
    prepare(&context, &remove).unwrap().apply().unwrap();
    let removed = fs::read_to_string(&path).unwrap();
    assert!(!removed.contains("acme"));
    assert!(removed.contains("// user comment"));
    assert!(removed.contains("\"setting\": true"));
    prepare(&context, &remove).unwrap().apply().unwrap();
}

#[test]
fn project_scope_from_home_or_above_writes_nothing() {
    let (_temp, mut context) = fixture();
    let home = context.home.clone();
    for root in [home.clone(), home.parent().unwrap().to_path_buf()] {
        context.root = root;
        for agent in ["codex", "gemini", "cursor", "claude"] {
            assert!(prepare(&context, &options(&[agent])).is_err(), "{agent}");
        }
    }
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
    assert!(!context.state.exists());
    // User scope from home stays available.
    let mut user = options(&["codex"]);
    user.scope = Scope::User;
    prepare(&context, &user).unwrap().apply().unwrap();
    assert!(home.join(".codex/config.toml").is_file());
}

#[test]
fn all_selected_files_are_validated_before_writes() {
    let (_temp, context) = fixture();
    fs::create_dir(context.root.join(".codex")).unwrap();
    fs::write(context.root.join(".codex/config.toml"), "not valid [toml").unwrap();
    assert!(prepare(&context, &options(&["claude", "codex"])).is_err());
    assert!(!context.root.join(".mcp.json").exists());
    assert!(!context.state.exists());
}

#[test]
fn ownership_conflicts_and_concurrent_review_changes_are_refused() {
    let (_temp, context) = fixture();
    let path = context.root.join(".mcp.json");
    fs::write(&path, "{\"mcpServers\":{\"acme\":{\"command\":\"mine\"}}}").unwrap();
    assert!(matches!(
        prepare(&context, &options(&["claude"])),
        Err(Error::Conflict(_))
    ));
    fs::write(&path, "{}").unwrap();
    let plan = prepare(&context, &options(&["claude"])).unwrap();
    fs::write(&path, "{\"concurrent\":true}").unwrap();
    assert!(matches!(plan.apply(), Err(Error::Conflict(_))));
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"concurrent\":true}");
    let retry = prepare(&context, &options(&["claude"])).unwrap();
    assert!(retry.requires_confirmation());
    retry.apply().unwrap();
    let source = fs::read_to_string(&path)
        .unwrap()
        .replace("serve", "changed");
    fs::write(&path, &source).unwrap();
    assert!(matches!(
        prepare(&context, &options(&["claude"])),
        Err(Error::Conflict(_))
    ));
    let mut remove = options(&["claude"]);
    remove.remove = true;
    assert!(prepare(&context, &remove).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
}

#[test]
fn staged_replacement_refuses_destinations_edited_after_preparation() {
    let (_temp, context) = fixture();
    let path = context.root.join(".mcp.json");
    fs::write(&path, "{}").unwrap();
    let staged = storage::stage(&path, "{\"mcpServers\":{}}", false).unwrap();
    fs::write(&path, "{\"concurrent\":true}").unwrap();
    assert!(staged.replace(Some("{}")).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"concurrent\":true}");
    let created = context.root.join(".cursor.json");
    let staged = storage::stage(&created, "{}", false).unwrap();
    fs::write(&created, "{\"concurrent\":true}").unwrap();
    assert!(staged.replace(None).is_err());
    assert_eq!(
        fs::read_to_string(&created).unwrap(),
        "{\"concurrent\":true}"
    );
    assert_eq!(fs::read_dir(&context.root).unwrap().count(), 2);
    storage::stage(&path, "{}", false)
        .unwrap()
        .replace(Some("{\"concurrent\":true}"))
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
}

#[test]
fn missing_owned_entry_is_repaired_and_shared_surfaces_are_deduplicated() {
    let (_temp, context) = fixture();
    let options = options(&["claude", "copilot-cli", "claude"]);
    let plan = prepare(&context, &options).unwrap();
    assert_eq!(plan.review()["registrations"].as_array().unwrap().len(), 1);
    plan.apply().unwrap();
    fs::write(context.root.join(".mcp.json"), "{\"user\":true}").unwrap();
    let repair = prepare(&context, &options).unwrap();
    assert!(!repair.requires_confirmation());
    repair.apply().unwrap();
    let text = fs::read_to_string(context.root.join(".mcp.json")).unwrap();
    assert!(text.contains("\"user\":true"));
    assert!(text.contains("acme"));
}

#[test]
fn partial_write_repair_preserves_the_reviewed_entry() {
    let (_temp, context) = fixture();
    let plan = prepare(&context, &options(&["claude"])).unwrap();
    let review = plan.review();
    let path = context.root.join(".mcp.json");
    let identity = storage::identity(&path);
    let ledger = context.state.join("acme").join(format!("{identity}.json"));
    let record = storage::Record {
        version: 1,
        path: path.clone(),
        product: "acme".into(),
        previous: None,
        desired: Some(review["registrations"][0]["entry"].clone()),
        pending: true,
    };
    storage::write(
        &ledger,
        &serde_json::to_string(&record).unwrap(),
        true,
        None,
    )
    .unwrap();
    prepare(&context, &options(&["claude"]))
        .unwrap()
        .apply()
        .unwrap();
    assert!(path.exists());
    let record: storage::Record =
        serde_json::from_str(&fs::read_to_string(ledger).unwrap()).unwrap();
    assert!(!record.pending);
    assert_eq!(record.desired, record.previous);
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

#[test]
fn unchanged_setup_checks_inputs_under_the_destination_lock() {
    let (_temp, context) = fixture();
    let options = options(&["claude"]);
    prepare(&context, &options).unwrap().apply().unwrap();
    let plan = prepare(&context, &options).unwrap();
    let path = context.root.join(".mcp.json");
    let lock = storage::lock(&context.state, &storage::identity(&path)).unwrap();
    assert!(matches!(plan.apply(), Err(Error::Conflict(_))));
    drop(lock);
    let result = prepare(&context, &options).unwrap().apply().unwrap();
    assert_eq!(result["status"], "unchanged");
    assert_eq!(result["registration_verified"], true);
    assert_eq!(result["configuration_written"], false);
}

#[test]
fn publication_failure_reports_completed_and_pending_agents() {
    let (_temp, context) = fixture();
    let path = context.root.join(".qwen/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Valid input fits the read budget; adding the server exceeds the write budget.
    fs::write(
        &path,
        format!(
            "{{\"padding\":\"{}\"}}",
            "x".repeat(usize::try_from(storage::LIMIT).unwrap() - 32)
        ),
    )
    .unwrap();
    let error = prepare(&context, &options(&["claude", "qwen"]))
        .unwrap()
        .apply()
        .unwrap_err();
    let Error::Partial {
        completed,
        pending,
        source,
    } = error
    else {
        panic!("Expected a partial publication failure")
    };
    assert_eq!(completed, ["claude", "copilot-cli"]);
    assert_eq!(pending, ["qwen"]);
    assert!(matches!(*source, Error::Invalid(_)));
    assert!(
        fs::read_to_string(context.root.join(".mcp.json"))
            .unwrap()
            .contains("acme")
    );
    assert!(!fs::read_to_string(path).unwrap().contains("acme"));
}

#[test]
fn project_default_user_scope_and_unavailable_scopes_are_separate() {
    let (_temp, context) = fixture();
    prepare(
        &context,
        &options(&[
            "qwen",
            "kimi",
            "gemini",
            "agy",
            "cursor",
            "kiro",
            "kilo",
            "opencode",
            "amp",
            "droid",
            "copilot-vscode",
        ]),
    )
    .unwrap()
    .apply()
    .unwrap();
    assert!(!context.home.join(".qwen/settings.json").exists());
    let agy_project = context.root.join(".agents/mcp_config.json");
    let agy_user = context.home.join(".gemini/config/mcp_config.json");
    let project = fs::read_to_string(&agy_project).unwrap();
    assert!(!agy_user.exists());
    let mut user = options(&["qwen", "agy"]);
    user.scope = Scope::User;
    prepare(&context, &user).unwrap().apply().unwrap();
    assert!(context.home.join(".qwen/settings.json").exists());
    assert!(agy_user.is_file());
    assert_eq!(fs::read_to_string(&agy_project).unwrap(), project);
    let text = fs::read_to_string(context.home.join(".qwen/settings.json")).unwrap();
    assert!(!text.contains("cwd"));
    for id in ["goose", "cline", "augment", "windsurf", "example-unknown"] {
        assert!(matches!(
            prepare(&context, &options(&[id])),
            Err(Error::InvalidSelection(_))
        ));
    }
}

#[test]
fn agy_project_setup_repairs_and_removes_only_the_owned_entry() {
    let (_temp, context) = fixture();
    let relative = ".agents/mcp_config.json";
    let path = context.root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = json!({
        "mcpServers": {"other": {"command": "other", "args": []}},
        "setting": true,
    });
    fs::write(&path, original.to_string()).unwrap();
    let mut selected = options(&["agy"]);
    let policy = SetupPolicy {
        project_directory: true,
        ..SetupPolicy::default()
    };
    prepare_with_policy(&context, &selected, policy)
        .unwrap()
        .apply()
        .unwrap();
    let mut expected = original.clone();
    expected["mcpServers"]["acme"] = json!({"command": "acme", "args": ["mcp", "serve"]});
    let read = || fs::read(&path).unwrap();
    let parse = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).unwrap();
    assert_eq!(parse(&read()), expected);

    fs::write(&path, original.to_string()).unwrap();
    let repair = prepare_with_policy(&context, &selected, policy).unwrap();
    assert!(!repair.requires_confirmation());
    repair.apply().unwrap();
    let installed = read();
    assert_eq!(parse(&installed), expected);

    let mut relocated = context.clone();
    relocated.root = context.root.with_file_name("copy");
    let copied = relocated.root.join(relative);
    fs::create_dir_all(copied.parent().unwrap()).unwrap();
    fs::write(&copied, &installed).unwrap();
    assert_eq!(
        relocate_project(&relocated, &context.root).unwrap(),
        Vec::<PathBuf>::new()
    );
    assert_eq!(fs::read(&copied).unwrap(), installed);
    let malformed = b"{malformed";
    fs::write(&copied, malformed).unwrap();
    assert_eq!(
        relocate_project(&relocated, &context.root).unwrap(),
        Vec::<PathBuf>::new()
    );
    assert_eq!(fs::read(&copied).unwrap(), malformed);
    assert_eq!(read(), installed);

    let mut edited = expected;
    edited["mcpServers"]["acme"]["command"] = json!("manual-launcher");
    fs::write(&path, edited.to_string()).unwrap();
    assert!(matches!(
        prepare_with_policy(&context, &selected, policy),
        Err(Error::Conflict(_))
    ));
    selected.remove = true;
    assert!(matches!(
        prepare(&context, &selected),
        Err(Error::Conflict(_))
    ));
    assert_eq!(parse(&read()), edited);

    fs::write(&path, installed).unwrap();
    prepare(&context, &selected).unwrap().apply().unwrap();
    assert_eq!(parse(&read()), original);
}

#[test]
fn agy_user_setup_uses_absolute_command_and_respects_agent_home() {
    let (_temp, mut context) = fixture();
    let mut selected = options(&["agy"]);
    selected.scope = Scope::User;
    prepare(&context, &selected).unwrap().apply().unwrap();
    let path = context.home.join(".gemini/config/mcp_config.json");
    let installed = fs::read_to_string(&path).unwrap();
    let expected = json!({
        "mcpServers": {"acme": {"command": context.program, "args": ["mcp", "serve"]}},
    });
    assert_eq!(serde_json::from_str::<Value>(&installed).unwrap(), expected);

    let custom_home = context.home.join("custom-agy");
    context
        .agent_homes
        .insert("agy".into(), custom_home.clone());
    prepare(&context, &selected).unwrap().apply().unwrap();
    let custom = fs::read_to_string(custom_home.join("mcp_config.json")).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&custom).unwrap(), expected);
    assert_eq!(fs::read_to_string(path).unwrap(), installed);
    assert!(!context.root.join(".agents/mcp_config.json").exists());
}

#[cfg(unix)]
#[test]
fn agy_discovery_matches_only_the_agy_executable_name() {
    use std::os::unix::fs::PermissionsExt;

    let (temp, context) = fixture();
    let make_bin = |dir: &str, names: &[&str]| {
        let bin = temp.path().join(dir);
        fs::create_dir(&bin).unwrap();
        for name in names {
            let path = bin.join(name);
            fs::write(&path, "not a runnable program").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        vec![bin]
    };
    let agy_paths = make_bin("agy-only", &["agy"]);
    let other_paths = make_bin("other-names", &["gemini", "antigravity"]);
    for scope in [Scope::Project, Scope::User] {
        let selected = Options {
            scope,
            ..Options::default()
        };
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &agy_paths),
            vec!["agy"]
        );
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &other_paths),
            vec!["gemini"]
        );
    }
}

#[test]
fn toml_entry_changes_preserve_other_settings_and_servers() {
    use agents::Format;
    let text = "# preserved\nmodel = 'example'\n[mcp_servers.other]\ncommand = 'other'\n";
    let entry = json!({"command":"/Program Files/acme", "args":["serve"], "cwd":"/project"});
    let (before, installed) =
        document::edit(text, Format::Toml, "mcp_servers", "acme", Some(&entry)).unwrap();
    assert!(before.is_none());
    assert!(installed.contains("# preserved\nmodel = 'example'"));
    assert!(installed.contains("command = 'other'"));
    let (current, repeated) = document::edit(
        &installed,
        Format::Toml,
        "mcp_servers",
        "acme",
        Some(&entry),
    )
    .unwrap();
    assert_eq!(current, Some(entry));
    assert_eq!(repeated, installed);
    let (_, removed) =
        document::edit(&installed, Format::Toml, "mcp_servers", "acme", None).unwrap();
    assert!(removed.contains("mcp_servers.other"));
    assert!(!removed.contains("Program Files"));
    let inline = "mcp_servers = { other = { command = 'other' } }\n";
    let entry = json!({"command":"/opt/acme/acme", "args":["serve"]});
    let (_, edited) =
        document::edit(inline, Format::Toml, "mcp_servers", "acme", Some(&entry)).unwrap();
    let (actual, _) = document::edit(&edited, Format::Toml, "mcp_servers", "acme", None).unwrap();
    assert_eq!(actual, Some(entry));
    assert!(edited.contains("other"));
}

#[test]
fn jsonc_editing_preserves_comments_and_rejects_ambiguous_documents() {
    use agents::Format;
    for text in [
        "{\"mcpServers\":{\"a\":1,\"owned\":2,\"b\":3}}",
        "{\"mcpServers\":{\"a\":1,\"owned\":2}}",
        "{\"mcpServers\":{\"owned\":2, /* keep */}}",
    ] {
        let (_, removed) =
            document::edit(text, Format::Jsonc, "mcpServers", "owned", None).unwrap();
        assert!(
            document::edit(&removed, Format::Jsonc, "mcpServers", "owned", None).is_ok(),
            "{removed}"
        );
        if text.contains("keep") {
            assert!(removed.contains("/* keep */"));
        }
    }
    for text in [
        "{\"x\":1,\"x\":2}",
        "{\"mcpServers\":[]}",
        "{} trailing",
        "{ /* unclosed",
        "[]",
        "{\"x\": [1 2]}",
    ] {
        assert!(
            document::edit(text, Format::Json, "mcpServers", "owned", None).is_err(),
            "{text}"
        );
    }
}

#[test]
fn dry_run_and_noninteractive_apply_never_write() {
    let (_temp, context) = fixture();
    let mut preview = options(&["claude"]);
    preview.dry_run = true;
    let value = run(&context, preview, true).unwrap();
    assert_eq!(value["scope"], "project");
    assert!(matches!(
        run(&context, options(&["claude"]), true),
        Err(Error::ConfirmationRequired(_))
    ));
    assert!(matches!(
        run(&context, Options::default(), true),
        Err(Error::ConfirmationRequired(_))
    ));
    assert!(!context.state.exists());
    assert!(!context.root.join(".mcp.json").exists());
}

#[test]
fn yes_applies_without_a_terminal_after_the_catalog_check() {
    let (_temp, context) = fixture();
    let mut install = options(&["claude"]);
    install.yes = true;
    // The fixture's program does not exist, so the catalog check refuses
    // before any write; --yes skips only the confirmation.
    assert!(matches!(
        run(&context, install, true),
        Err(Error::CatalogCheck(_))
    ));
    assert!(!context.root.join(".mcp.json").exists());
    prepare(&context, &options(&["claude"]))
        .unwrap()
        .apply()
        .unwrap();
    assert!(
        fs::read_to_string(context.root.join(".mcp.json"))
            .unwrap()
            .contains("acme")
    );
    let mut remove = options(&["claude"]);
    remove.remove = true;
    remove.yes = true;
    run(&context, remove, true).unwrap();
    assert!(
        !fs::read_to_string(context.root.join(".mcp.json"))
            .unwrap()
            .contains("acme")
    );
}

#[cfg(unix)]
#[test]
fn linked_destinations_refuse_and_existing_file_modes_survive() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let (_temp, context) = fixture();
    symlink(&context.home, context.root.join(".qwen")).unwrap();
    assert!(prepare(&context, &options(&["qwen"])).is_err());
    let path = context.root.join(".mcp.json");
    fs::write(&path, "{}").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    prepare(&context, &options(&["claude"]))
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[cfg(unix)]
#[test]
fn special_settings_files_are_refused_without_blocking() {
    let (_temp, context) = fixture();
    let path = context.root.join(".qwen/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut preview = options(&["qwen"]);
        preview.dry_run = true;
        let _ = sender.send(run(&context, preview, true).is_err());
    });
    // A regression blocks in open; the deadline only bounds that hang.
    assert_eq!(
        receiver.recv_timeout(std::time::Duration::from_secs(10)),
        Ok(true)
    );
}

#[test]
fn nested_project_resolution_stops_at_the_closest_checkout() {
    let (_temp, context) = fixture();
    fs::write(context.root.join("gate.yml"), "").unwrap();
    let nested = context.root.join("nested/project/deep");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(project_root(&nested).unwrap(), context.root);
    fs::write(
        context.root.join("nested/project/.git"),
        "gitdir: elsewhere",
    )
    .unwrap();
    assert_eq!(
        project_root(&nested).unwrap(),
        context.root.join("nested/project")
    );
}

#[test]
fn gate_repository_metadata_resolves_to_its_workspace_but_tasks_stay_boundaries() {
    let (_temp, context) = fixture();
    fs::write(context.root.join("gate.yml"), "").unwrap();
    let metadata = context.root.join(".gate/repos/a/.git/hooks");
    fs::create_dir_all(&metadata).unwrap();
    assert_eq!(project_root(&metadata).unwrap(), context.root);
    assert_eq!(
        project_root(&context.root.join(".gate/repos/a")).unwrap(),
        context.root
    );
    let task = context.root.join(".gate/tasks/acme");
    fs::create_dir_all(task.join("src")).unwrap();
    fs::write(task.join(".git"), "gitdir: elsewhere").unwrap();
    assert_eq!(project_root(&task.join("src")).unwrap(), task);
}

#[test]
fn user_only_surfaces_and_yaml_preserve_other_values() {
    let (_temp, context) = fixture();
    let mut options = options(&["goose", "augment-cli", "cline-cli", "kilo"]);
    options.scope = Scope::User;
    let path = agents::destination(&context, "goose", Scope::User)
        .unwrap()
        .path;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        "active_provider: example\nextensions:\n  other:\n    type: builtin\n    name: other\n",
    )
    .unwrap();
    let plan = prepare(&context, &options).unwrap();
    assert!(human(&plan.review()).contains("comments and formatting"));
    plan.apply().unwrap();
    let result: serde_json::Value =
        serde_saphyr::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(result["active_provider"], "example");
    assert_eq!(result["extensions"]["other"]["name"], "other");
    assert_eq!(result["extensions"]["acme"]["type"], "stdio");
}

#[test]
fn other_scope_entries_are_reported_and_preserved() {
    let (_temp, context) = fixture();
    let path = context.home.join(".qwen/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let existing = "{\"mcpServers\":{\"acme\":{\"command\":\"other\"}}}";
    fs::write(&path, existing).unwrap();
    let plan = prepare(&context, &options(&["qwen"])).unwrap();
    assert!(
        plan.review()["other_scopes"][0]["status"]
            .as_str()
            .unwrap()
            .contains("exists")
    );
    plan.apply().unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), existing);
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
fn matching_shared_definitions_are_used_without_ownership() {
    let agent = "hub";
    let (_temp, mut context) = fixture();
    let folder = context.root.join(format!(".{agent}"));
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("config.yml"), "schema_version: 1\n").unwrap();
    context.tools = vec![
        Tool::new("observe", "Inspect", true),
        Tool::new("drop", "Delete", false),
    ];
    let host = agents::config_host(agent).unwrap();
    let approved = ["observe".to_owned()];
    // A teammate's checkout holds the definition an older release wrote,
    // without a local ownership record.
    let legacy = agents::definition(host, &context, Scope::Project, &approved, &[], false).unwrap();
    let path = folder.join("mcp/acme.yml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, &legacy).unwrap();
    let selected = options(&[agent]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    // Settled without a receipt, including on the next run.
    assert_eq!(fs::read_to_string(&path).unwrap(), legacy, "{agent}");
    let repeat = prepare(&context, &selected).unwrap();
    assert!(!repeat.requires_confirmation(), "{agent}");
    assert_eq!(repeat.apply().unwrap()["status"], "unchanged", "{agent}");

    // An edited legacy file is the user's.
    let removal = Options {
        remove: true,
        ..selected.clone()
    };
    assert!(matches!(
        prepare(&context, &removal),
        Err(Error::Conflict(_))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
    fs::write(&path, format!("{legacy}# mine\n")).unwrap();
    assert!(
        matches!(prepare(&context, &selected), Err(Error::Conflict(_))),
        "{agent}"
    );
}

#[test]
fn unowned_definitions_from_older_releases_are_upgraded_unless_edited() {
    let (_temp, mut context) = fixture();
    context.prompt_hook = Some(json!({"hooks":[
        {"type":"command","command":"acme hook","timeout":5,"statusMessage":"Loading"}
    ]}));
    let folder = context.root.join(".hub");
    fs::create_dir_all(folder.join("mcp")).unwrap();
    fs::write(folder.join("config.yml"), "schema_version: 1\n").unwrap();
    context.tools = vec![
        Tool::new("observe", "Inspect", true),
        Tool::new("drop", "Delete", false),
    ];
    let host = agents::config_host("hub").unwrap();
    let approved = ["observe".to_owned()];
    let path = folder.join("mcp/acme.yml");
    let selected = options(&["hub"]);
    for record_offered in [false, true] {
        let current = agents::definition(
            host,
            &context,
            Scope::Project,
            &approved,
            &[],
            record_offered,
        )
        .unwrap();
        // Older releases approved tools without naming the agents they apply
        // to, and published the prompt hook only to Claude Code and Codex.
        let older_hooks = format!(
            "hooks: {}",
            json!([{"agents":["claude","codex"],"events":["user_prompt_submit"],
                "command":"acme hook","timeout":5,"status_message":"Loading"}])
        );
        let older: String = current
            .lines()
            .filter(|line| *line != "  agents: [\"claude\", \"codex\"]")
            .map(|line| {
                if line.starts_with("hooks: ") {
                    &older_hooks
                } else {
                    line
                }
            })
            .flat_map(|line| [line, "\n"])
            .collect();
        assert_ne!(older, current);

        fs::write(&path, format!("{older}# mine\n")).unwrap();
        assert!(matches!(
            prepare(&context, &selected),
            Err(Error::Conflict(_))
        ));

        // A fresh clone has the committed file and no ownership record.
        fs::write(&path, &older).unwrap();
        let plan = prepare(&context, &selected).unwrap();
        assert!(plan.requires_confirmation());
        plan.apply().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), current);
        let repeat = prepare(&context, &selected).unwrap();
        assert_eq!(repeat.apply().unwrap()["status"], "unchanged");

        let removal = Options {
            remove: true,
            ..selected.clone()
        };
        prepare(&context, &removal).unwrap().apply().unwrap();
    }
}

#[test]
fn removal_of_an_already_missing_file_clears_ownership_without_recreating_it() {
    let (_temp, context) = fixture();
    let selected = options(&["claude"]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    let path = context.root.join(".mcp.json");
    let ledger = context
        .state
        .join("acme")
        .join(format!("{}.json", storage::identity(&path)));
    assert!(ledger.exists());
    fs::remove_file(&path).unwrap();
    let mut remove = selected;
    remove.remove = true;
    prepare(&context, &remove).unwrap().apply().unwrap();
    assert!(!path.exists());
    assert!(!ledger.exists());
}

#[test]
fn surface_catalog_invariants_and_lookup_match_catalog() {
    use std::collections::BTreeSet;

    let all = surfaces();
    assert_eq!(all.len(), 20);
    let mut ids = BTreeSet::new();
    for entry in all {
        assert!(ids.insert(entry.id), "duplicate surface id {}", entry.id);
        assert!(!entry.name.is_empty(), "empty label for {}", entry.id);
        assert_eq!(surface(entry.id), Some(entry));
        for peer in entry.shares_project_file_with {
            let other = surface(peer).expect("shared peer must exist in catalog");
            assert!(
                other.shares_project_file_with.contains(&entry.id),
                "shared project file link must be symmetric between {} and {peer}",
                entry.id
            );
            assert_eq!(
                entry.file(Scope::Project).unwrap().path,
                other.file(Scope::Project).unwrap().path
            );
        }
    }
    assert!(surface("unknown-host").is_none());
    let from_catalog: Vec<_> = catalog().skip(1).collect();
    let from_surfaces: Vec<_> = all.iter().map(|s| (s.id, s.executables)).collect();
    assert_eq!(from_catalog, from_surfaces);
}

#[test]
fn agy_and_augment_cli_project_scope_install_repeat_and_remove() {
    let (_temp, context) = fixture();

    // Antigravity CLI project & user scopes.
    let project_plan = prepare(&context, &options(&["agy"])).unwrap();
    project_plan.apply().unwrap();
    let project_file = context.root.join(".agents/mcp_config.json");
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&project_file).unwrap()).unwrap();
    assert_eq!(parsed["mcpServers"]["acme"]["command"], "acme");
    assert_eq!(
        parsed["mcpServers"]["acme"]["args"],
        json!(["mcp", "serve"])
    );
    assert!(parsed["mcpServers"]["acme"].get("cwd").is_none());

    let repeat = prepare(&context, &options(&["agy"])).unwrap();
    assert_eq!(repeat.apply().unwrap()["status"], "unchanged");

    let mut user_opt = options(&["agy"]);
    user_opt.scope = Scope::User;
    prepare(&context, &user_opt).unwrap().apply().unwrap();
    let user_file = context.home.join(".gemini/config/mcp_config.json");
    let user_parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&user_file).unwrap()).unwrap();
    assert_eq!(
        user_parsed["mcpServers"]["acme"]["command"],
        context.program.to_str().unwrap()
    );

    let mut remove_agy = options(&["agy"]);
    remove_agy.remove = true;
    prepare(&context, &remove_agy).unwrap().apply().unwrap();
    let after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&project_file).unwrap()).unwrap();
    assert!(after["mcpServers"].get("acme").is_none());

    // Augment CLI explicit project scope (Auggie 1.x prerelease).
    prepare(&context, &options(&["augment-cli"]))
        .unwrap()
        .apply()
        .unwrap();
    let aug_file = context.root.join(".augment/settings.json");
    let aug_parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&aug_file).unwrap()).unwrap();
    assert_eq!(aug_parsed["mcpServers"]["acme"]["command"], "acme");
}

#[test]
fn user_overrides_cover_gemini_cline_hierarchy_and_windsurf_xdg() {
    let (temp, mut context) = fixture();
    let base = temp.path().canonicalize().unwrap();

    // GEMINI_CLI_HOME replaces the parent holding `.gemini/settings.json`.
    let gemini_home = base.join("gemini-home");
    context
        .agent_homes
        .insert("gemini".into(), gemini_home.clone());
    assert_eq!(
        agents::destination(&context, "gemini", Scope::User)
            .unwrap()
            .path,
        gemini_home.join(".gemini/settings.json")
    );

    // Cline CLI override precedence: CLINE_MCP_SETTINGS_PATH > CLINE_DATA_DIR > CLINE_DIR.
    let cline_dir = base.join("cline-dir");
    context
        .agent_homes
        .insert("cline-dir".into(), cline_dir.clone());
    assert_eq!(
        agents::destination(&context, "cline-cli", Scope::User)
            .unwrap()
            .path,
        cline_dir.join("data/settings/cline_mcp_settings.json")
    );
    let cline_data = base.join("cline-data");
    context
        .agent_homes
        .insert("cline-data".into(), cline_data.clone());
    assert_eq!(
        agents::destination(&context, "cline-cli", Scope::User)
            .unwrap()
            .path,
        cline_data.join("settings/cline_mcp_settings.json")
    );
    let cline_exact = base.join("custom-cline.json");
    context
        .agent_homes
        .insert("cline-cli".into(), cline_exact.clone());
    assert_eq!(
        agents::destination(&context, "cline-cli", Scope::User)
            .unwrap()
            .path,
        cline_exact
    );

    // XDG_CONFIG_HOME moves Windsurf user config.
    let xdg = base.join("xdg");
    context.agent_homes.insert("xdg".into(), xdg.clone());
    assert_eq!(
        agents::destination(&context, "windsurf", Scope::User)
            .unwrap()
            .path,
        xdg.join("devin/mcp_config.json")
    );

    // Relative home overrides are rejected for gemini, cline-data and cline-dir.
    for key in ["gemini", "cline-data", "cline-dir"] {
        let mut relative = context.clone();
        relative.agent_homes.clear();
        relative
            .agent_homes
            .insert(key.into(), "relative/path".into());
        let agent = if key == "gemini" {
            "gemini"
        } else {
            "cline-cli"
        };
        assert!(
            matches!(
                agents::destination(&relative, agent, Scope::User),
                Err(Error::Invalid(_))
            ),
            "relative {key} should be rejected"
        );
    }

    // Relative XDG override is ignored for windsurf, and GEMINI_CLI_HOME never alters project scope.
    let mut fallback = context.clone();
    fallback
        .agent_homes
        .insert("xdg".into(), "relative/xdg".into());
    assert_eq!(
        agents::destination(&fallback, "windsurf", Scope::User)
            .unwrap()
            .path,
        fallback.home.join(".config/devin/mcp_config.json")
    );
    assert_eq!(
        agents::destination(&context, "gemini", Scope::Project)
            .unwrap()
            .path,
        context.root.join(".gemini/settings.json")
    );
}

#[test]
fn kilo_json_alternate_switches_format_while_vscode_stays_jsonc() {
    let (temp, mut context) = fixture();
    assert_eq!(
        agents::destination(&context, "copilot-vscode", Scope::Project)
            .unwrap()
            .format,
        Format::Jsonc
    );
    assert_eq!(
        agents::destination(&context, "kilo", Scope::Project)
            .unwrap()
            .format,
        Format::Jsonc
    );
    let kilo_json = context.root.join("kilo.json");
    fs::write(&kilo_json, "{}").unwrap();
    let dest = agents::destination(&context, "kilo", Scope::Project).unwrap();
    assert_eq!(dest.path, kilo_json);
    assert_eq!(dest.format, Format::Json);

    // User-scope kilo.json under XDG_CONFIG_HOME also switches to strict JSON.
    let xdg = temp.path().canonicalize().unwrap().join("xdg");
    fs::create_dir_all(xdg.join("kilo")).unwrap();
    let user_kilo_json = xdg.join("kilo/kilo.json");
    fs::write(&user_kilo_json, "{}").unwrap();
    context.agent_homes.insert("xdg".into(), xdg);
    let user_dest = agents::destination(&context, "kilo", Scope::User).unwrap();
    assert_eq!(user_dest.path, user_kilo_json);
    assert_eq!(user_dest.format, Format::Json);
}

#[test]
fn inspection_surfaces_version_requirements_per_scope() {
    let (_temp, context) = fixture();
    let project = PreparationSession::new(&context, Scope::Project, SetupPolicy::default());
    let user = PreparationSession::new(&context, Scope::User, SetupPolicy::default());

    assert!(
        project
            .inspect("opencode", false)
            .detail
            .contains("OpenCode 1.x")
    );
    assert!(
        user.inspect("opencode", false)
            .detail
            .contains("OpenCode 1.x")
    );
    assert!(
        project
            .inspect("augment-cli", false)
            .detail
            .contains("Auggie 1.x")
    );
    assert_eq!(user.inspect("augment-cli", false).detail, "not registered");
    assert_eq!(project.inspect("agy", false).detail, "not registered");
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

#[test]
fn claude_config_dir_moves_user_state_and_settings_and_rejects_relative_override() {
    let (temp, mut context) = fixture();
    let override_dir = temp.path().canonicalize().unwrap().join("claude-cfg");
    context
        .agent_homes
        .insert("claude".into(), override_dir.clone());
    let dest = agents::destination(&context, "claude", Scope::User).unwrap();
    assert_eq!(dest.path, override_dir.join(".claude.json"));
    assert_eq!(
        agents::claude_settings(&context, Scope::User),
        override_dir.join("settings.json")
    );

    context
        .agent_homes
        .insert("claude".into(), PathBuf::from("relative/claude"));
    assert!(agents::destination(&context, "claude", Scope::User).is_err());
}

#[test]
fn terminal_options_and_public_config_host_helpers_cover_terminal_only_and_dual_layer_hub() {
    let terminal = TerminalOptions {
        agents: vec!["hub".into()],
        scope: Scope::Project,
        dry_run: true,
        ..TerminalOptions::default()
    };
    let shared: Options = terminal.into();
    assert!(!shared.yes);
    assert_eq!(shared.agents, vec!["hub"]);
    assert!(shared.dry_run);

    let host = config_host("hub").expect("HUB exported");
    assert_eq!(host, &HUB);
    assert_eq!(
        host.publish_command(Scope::User, Path::new("/tmp/project")),
        "hub setup --scope user"
    );
    assert_eq!(
        host.publish_command(Scope::Project, Path::new("/tmp/my project")),
        "hub setup --project '/tmp/my project'"
    );
    let pin = host.render_local_pin("shield", "/opt/bin/shield");
    assert!(pin.contains("schema_version: 1"));
    assert!(pin.contains("\"/opt/bin/shield\""));
}
