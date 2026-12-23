//! Registration policy, preparation sessions and unattended setup.
use super::*;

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
