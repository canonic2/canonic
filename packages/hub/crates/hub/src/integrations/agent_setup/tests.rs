use super::workflow::prepare;
use super::*;
use serde_json::{Value, json};
use std::fs;

#[test]
fn own_server_setup_keeps_opencode_2_servers() {
    let (_temp, context) = fixture();
    let path = context.root.join("opencode.jsonc");
    let v2 =
        "{\n  // OpenCode 2.x\n  \"mcp\": {\"servers\": {\"example\": {\"type\": \"local\"}}}\n}\n";
    fs::write(&path, v2).unwrap();
    let selected = options(&["opencode"]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("\"servers\": {\"example\": {\"type\": \"local\"}}"),
        "{text}"
    );
    assert!(text.contains(&format!("\"{}\"", context.product)), "{text}");

    // A server named `servers` is a valid, unrelated server.
    let (_temp, context) = fixture();
    let path = context.root.join("opencode.jsonc");
    let v1 = r#"{"mcp":{"servers":{"type":"local","command":["other"]}}}"#;
    fs::write(&path, v1).unwrap();
    prepare(&context, &selected).unwrap().apply().unwrap();
    let file: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(file["mcp"]["servers"]["command"], json!(["other"]));
    assert_eq!(file["mcp"][context.product.as_str()]["type"], "local");
}

#[test]
fn reset_tool_permissions_restores_defaults_without_changing_saved_choices_on_preview() {
    for agent in ["hub", "claude", "codex"] {
        for saved in [vec![], vec!["app_uninstall".to_owned()]] {
            let (_temp, context) = fixture();
            let context = context.with_tools(vec![
                Tool::new("observe", "Inspect.", true),
                Tool::new("app_uninstall", "Remove an app.", false),
            ]);
            fs::create_dir_all(context.root.join(".hub")).unwrap();
            fs::write(context.root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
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
fn explicit_cli_approvals_can_select_none_and_reject_unknown_tools() {
    use clap::Parser;
    #[derive(Parser)]
    struct Invocation {
        #[command(flatten)]
        options: Options,
    }
    let parsed = Invocation::try_parse_from([
        "hub",
        "--agent",
        "codex",
        "--approve-tool",
        "--dry-run",
        "--details",
    ])
    .unwrap();
    assert_eq!(parsed.options.approved, Some(vec![]));
    let (_temp, context) = fixture();
    let context = context.with_tools(vec![Tool::new("status", "Inspect.", true)]);
    let review = run(&context, parsed.options, true).unwrap();
    assert_eq!(review["tool_approvals"]["approved"], json!([]));
    let unknown = Options {
        approved: Some(vec!["unknown".into()]),
        ..options(&["codex"])
    };
    assert!(prepare(&context, &unknown).is_err());
    assert!(!context.root.join(".codex/config.toml").exists());
    for args in [
        vec!["--dry-run", "--yes"],
        vec!["--remove", "--approve-tool", "status"],
    ] {
        assert!(Invocation::try_parse_from(std::iter::once("hub").chain(args)).is_err());
    }
}

#[cfg(unix)]
#[test]
fn catalog_check_preserves_failure_cause_and_rejects_invalid_output() {
    let (_temp, mut context) = fixture();
    context.program = std::path::PathBuf::from("/bin/sh");
    context.arguments = vec![
        "-c".into(),
        "printf 'hub: invalid MCP skills: invalid skill address: skill://hub/workspace-cleanup\\n' >&2; exit 1".into(),
    ];
    context.check_arguments.clear();
    let error = canonic_agent_kit::check_catalog(&context).unwrap_err();
    assert_eq!(error.code(), "agent_setup_catalog_check");
    assert!(error.to_string().contains("exit status: 1"), "{error}");
    assert!(
        error.to_string().contains("skill://hub/workspace-cleanup"),
        "{error}"
    );

    context.arguments = vec!["-c".into(), "printf 'not JSON'".into()];
    let error = canonic_agent_kit::check_catalog(&context).unwrap_err();
    assert!(error.to_string().contains("invalid JSON"), "{error}");

    context.arguments = vec!["-c".into(), r#"printf '{"ok":true}'"#.into()];
    assert!(canonic_agent_kit::check_catalog(&context).is_ok());
}

#[cfg(unix)]
#[test]
fn discovery_defaults_follow_catalog_scope_and_explicit_intent() {
    use std::os::unix::fs::PermissionsExt;

    let (temp, context) = fixture();
    let bin = temp.path().join("cli");
    fs::create_dir(&bin).unwrap();
    for (_, names) in canonic_agent_kit::catalog() {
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
        let expected: Vec<_> = canonic_agent_kit::catalog()
            .filter(|(id, names)| {
                !names.is_empty()
                    && canonic_agent_kit::destination_file(
                        &context.root,
                        &context.home,
                        &context.agent_homes,
                        id,
                        scope,
                    )
                    .is_ok()
                    && !matches!(
                        (*id, scope),
                        ("opencode", _) | ("augment-cli", Scope::Project)
                    )
            })
            .map(|(id, _)| id.to_owned())
            .collect();
        let detected = detection::defaults_on_path(&context, &selected, &paths);
        assert_eq!(detected, expected);
        for id in ["claude", "codex", "kimi", "qwen"] {
            assert!(detected.iter().any(|agent| agent == id));
        }
        for id in [
            "copilot-vscode",
            "cursor",
            "kilo",
            "kiro",
            "windsurf",
            "cline",
            "augment",
            "copilot-cli",
            "goose",
        ] {
            assert!(!detected.iter().any(|agent| agent == id));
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
        selected.agents = vec!["opencode".into()];
        assert_eq!(
            detection::defaults_on_path(&context, &selected, &paths),
            ["opencode"]
        );
        let review = prepare(&context, &selected).unwrap().review();
        assert!(
            review["version_requirements"][0]
                .as_str()
                .unwrap()
                .contains("select opencode explicitly")
        );
        let choice = canonic_agent_kit::PreparationSession::new(&context, scope, workflow::POLICY)
            .inspect("opencode", false);
        assert!(choice.detail.contains("select opencode explicitly"));
    }
    assert_eq!(
        detection::defaults_on_path(&context, &Options::default(), &[]),
        Vec::<String>::new()
    );
}

#[test]
fn hub_setup_writes_an_owned_definition_that_hub_accepts() {
    let (_temp, context) = fixture();
    let context = context.with_tools(vec![
        Tool::new("status", "Show status", true),
        Tool::new("workspace_remove", "Remove a workspace", false),
    ]);
    let options = Options {
        agents: vec!["hub".into()],
        reset_tool_permissions: true,
        ..Options::default()
    };
    // Hub is offered first, and only where Hub is configured.
    assert_eq!(
        canonic_agent_kit::catalog().next().map(|(id, _)| id),
        Some("hub")
    );
    let error = prepare(&context, &options).err().unwrap();
    assert_eq!(error.code(), "agent_setup_invalid_selection");
    assert!(error.to_string().contains("run `hub setup`"), "{error}");
    fs::create_dir_all(context.root.join(".hub")).unwrap();
    fs::write(context.root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    assert_eq!(
        detection::defaults_on_path(&context, &Options::default(), &[]),
        ["hub"]
    );

    let plan = prepare(&context, &options).unwrap();
    assert_eq!(
        plan.review()["tool_approvals"]["approved"],
        json!(["status"])
    );
    plan.apply().unwrap();
    let path = context.root.join(".hub/mcp/hub.yml");
    let text = fs::read_to_string(&path).unwrap();
    // Hub reads it as an ordinary definition: the PATH command, its own
    // arguments, the approved tool allowed and the other left to ask.
    let definition = crate::integrations::agent_config::model::server_source(
        text.as_bytes(),
        ".hub/mcp/hub.yml",
        crate::integrations::agent_config::model::Origin::Shared,
    )
    .unwrap();
    let crate::integrations::agent_config::model::Connection::Stdio(stdio) = &definition.connection
    else {
        panic!("stdio definition expected");
    };
    assert_eq!(stdio.command, "hub");
    assert_eq!(
        definition.connection.to_value()["args"],
        serde_json::json!(["mcp", "serve"])
    );
    assert_eq!(
        definition.permissions.tools.keys().collect::<Vec<_>>(),
        ["status"]
    );
    // Approvals reach only agents that enforce them, so `hub setup` keeps
    // publishing to hosts without native tool approval.
    assert_eq!(
        definition.permissions.agents.as_deref(),
        Some(&["claude".to_owned(), "codex".to_owned()][..])
    );

    // Rerunning changes nothing and keeps the earlier approvals.
    let review = prepare(&context, &options).unwrap().review();
    assert_eq!(review["registrations"][0]["change"], "unchanged");
    assert_eq!(review["tool_approvals"]["approved"], json!(["status"]));

    // An edit is the user's; removal deletes only the owned file.
    fs::write(&path, format!("{text}# mine\n")).unwrap();
    assert_eq!(
        prepare(&context, &options).err().unwrap().code(),
        "agent_setup_conflict"
    );
    fs::write(&path, &text).unwrap();
    let removal = Options {
        remove: true,
        reset_tool_permissions: false,
        ..options.clone()
    };
    prepare(&context, &removal).unwrap().apply().unwrap();
    assert!(!path.exists());

    // Matching shared definitions are usable without acquiring removal rights.
    fs::write(&path, "schema_version: 1\n").unwrap();
    assert_eq!(
        prepare(&context, &options).err().unwrap().code(),
        "agent_setup_conflict"
    );
    fs::write(&path, &text).unwrap();
    prepare(&context, &options).unwrap().apply().unwrap();
    assert_eq!(
        prepare(&context, &removal).err().unwrap().code(),
        "agent_setup_conflict"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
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
    // Ambiguous CLI names do not add discovery defaults.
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
    // Ambiguous CLIs remain unselected even in their supported user scope.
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
        product: "hub".into(),
        program: base.join("Program Files/hub"),
        arguments: vec!["mcp".into(), "serve".into()],
        launch_command: None,
        check_arguments: vec!["--check".into()],
        root: base.join("project"),
        home: base.join("home"),
        state: base.join("state"),
        agent_homes: std::collections::BTreeMap::default(),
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
        details: true,
        ..Options::default()
    }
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
    // A project file names the command, not this user's install path, and no
    // folder: the agent's own working folder selects the project.
    assert!(installed.contains("\"hub\""));
    assert!(!installed.contains("Program Files"));
    assert!(!installed.contains(context.root.to_str().unwrap()));
    assert!(!installed.contains("cwd"));
    prepare(&context, &options(&["opencode"]))
        .unwrap()
        .apply()
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), installed);
    // Relocating the install leaves project files as they are.
    context.program = context.home.join("new hub");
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
    assert!(user_file.contains("new hub"));
    let mut remove = options(&["opencode"]);
    remove.remove = true;
    prepare(&context, &remove).unwrap().apply().unwrap();
    let removed = fs::read_to_string(&path).unwrap();
    assert!(!removed.contains("hub"));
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
    // The picker's disabled row names the reason, not a generic label.
    let row =
        canonic_agent_kit::PreparationSession::new(&context, Scope::Project, workflow::POLICY)
            .inspect("codex", false);
    let reason = row
        .unavailable
        .expect("disabled in project scope from home");
    assert!(reason.contains("home folder"), "{reason}");
    assert!(
        canonic_agent_kit::PreparationSession::new(&context, Scope::User, workflow::POLICY)
            .inspect("codex", false)
            .unavailable
            .is_none()
    );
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
    fs::write(&path, "{\"mcpServers\":{\"hub\":{\"command\":\"mine\"}}}").unwrap();
    assert!(matches!(
        prepare(&context, &options(&["claude"])),
        Err(Error::Conflict(_))
    ));
    fs::write(&path, "{}").unwrap();
    let plan = prepare(&context, &options(&["claude"])).unwrap();
    fs::write(&path, "{\"concurrent\":true}").unwrap();
    assert!(matches!(plan.apply(), Err(Error::Conflict(_))));
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"concurrent\":true}");
    prepare(&context, &options(&["claude"]))
        .unwrap()
        .apply()
        .unwrap();
    let source = fs::read_to_string(&path)
        .unwrap()
        .replace("\"mcp\"", "\"changed\"");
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
#[cfg(unix)]
fn staged_private_files_do_not_inherit_broad_destination_modes() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().canonicalize().unwrap();
    let path = directory.join("settings.json");
    fs::write(&path, "{}").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let staged = storage::stage(&path, "{\"private\":true}", true).unwrap();
    let temporary = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|entry| entry != &path)
        .unwrap();
    assert_eq!(
        fs::metadata(temporary).unwrap().permissions().mode() & 0o777,
        0o600
    );
    staged.replace(Some("{}")).unwrap();
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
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
    prepare(&context, &options).unwrap().apply().unwrap();
    let text = fs::read_to_string(context.root.join(".mcp.json")).unwrap();
    assert!(text.contains("\"user\":true"));
    assert!(text.contains("hub"));
}

#[test]
fn partial_write_repair_preserves_the_reviewed_entry() {
    let (_temp, context) = fixture();
    let plan = prepare(&context, &options(&["claude"])).unwrap();
    let review = plan.review();
    let path = context.root.join(".mcp.json");
    let identity = storage::identity(&path);
    let ledger = context.state.join("hub").join(format!("{identity}.json"));
    let record = storage::Record {
        version: 1,
        path: path.clone(),
        product: "hub".into(),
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
    // The earlier per-user record of this project file moves into the
    // project, named by the file's project-relative path.
    assert!(!ledger.exists());
    let record: storage::Record =
        serde_json::from_str(&fs::read_to_string(project_ledger(&context, ".mcp.json")).unwrap())
            .unwrap();
    assert!(!record.pending);
    assert_eq!(record.path, std::path::Path::new(".mcp.json"));
    assert_eq!(record.desired, record.previous);
}

/// Where setup records its ownership of a project file.
fn project_ledger(context: &Context, relative: &str) -> std::path::PathBuf {
    context
        .root
        .join(".hub/local/agent-setup/hub")
        .join(format!(
            "{}.json",
            storage::identity(std::path::Path::new(relative))
        ))
}

#[test]
fn project_ownership_moves_and_copies_with_the_project() {
    let (temp, mut context) = fixture();
    prepare(&context, &options(&["claude", "codex"]))
        .unwrap()
        .apply()
        .unwrap();
    // Only runtime path locks live in the per-user state; no ownership record.
    assert!(
        !context.state.join("hub").exists(),
        "no per-user record for project files"
    );
    let moved = temp.path().canonicalize().unwrap().join("moved project");
    fs::rename(&context.root, &moved).unwrap();
    context.root = moved;
    // The moved project's files are still owned: a repeat is unchanged and
    // removal takes its entries out.
    let review = prepare(&context, &options(&["claude", "codex"]))
        .unwrap()
        .review();
    for row in review["registrations"].as_array().unwrap() {
        assert_eq!(row["change"], "unchanged", "{row}");
    }
    let mut remove = options(&["claude", "codex"]);
    remove.remove = true;
    prepare(&context, &remove).unwrap().apply().unwrap();
    for file in [".mcp.json", ".codex/config.toml"] {
        let text = fs::read_to_string(context.root.join(file)).unwrap_or_default();
        assert!(!text.contains("mcp\""), "{file}: {text}");
        assert!(!project_ledger(&context, file).exists());
    }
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
            .contains("hub")
    );
    assert!(!fs::read_to_string(path).unwrap().contains("hub"));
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
    let mut user = options(&["qwen"]);
    user.scope = Scope::User;
    prepare(&context, &user).unwrap().apply().unwrap();
    assert!(context.home.join(".qwen/settings.json").exists());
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
fn toml_entry_changes_preserve_other_settings_and_servers() {
    use canonic_agent_kit::Format;
    let text = "# preserved\nmodel = 'example'\n[mcp_servers.other]\ncommand = 'other'\n";
    let entry = json!({"command":"/Program Files/hub", "args":["mcp", "serve"], "cwd":"/project"});
    let (before, installed) =
        document::edit(text, Format::Toml, "mcp_servers", "hub", Some(&entry)).unwrap();
    assert!(before.is_none());
    assert!(installed.contains("# preserved\nmodel = 'example'"));
    assert!(installed.contains("command = 'other'"));
    let (current, repeated) =
        document::edit(&installed, Format::Toml, "mcp_servers", "hub", Some(&entry)).unwrap();
    assert_eq!(current, Some(entry));
    assert_eq!(repeated, installed);
    let (_, removed) =
        document::edit(&installed, Format::Toml, "mcp_servers", "hub", None).unwrap();
    assert!(removed.contains("mcp_servers.other"));
    assert!(!removed.contains("Program Files"));
    let inline = "mcp_servers = { other = { command = 'other' } }\n";
    let entry = json!({"command":"/opt/acme/hub", "args":["mcp", "serve"]});
    let (_, edited) =
        document::edit(inline, Format::Toml, "mcp_servers", "hub", Some(&entry)).unwrap();
    let (actual, _) = document::edit(&edited, Format::Toml, "mcp_servers", "hub", None).unwrap();
    assert_eq!(actual, Some(entry));
    assert!(edited.contains("other"));
}

#[test]
fn jsonc_editing_preserves_comments_and_rejects_ambiguous_documents() {
    use canonic_agent_kit::Format;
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

#[cfg(unix)]
#[test]
fn unattended_setup_cannot_change_tool_approvals_or_remove_registrations() {
    for agent in ["claude", "codex"] {
        for scope in [Scope::Project, Scope::User] {
            let (_temp, context) = fixture();
            let context = with_tools(context);
            let selected = Options {
                scope,
                approved: Some(Vec::new()),
                ..options(&[agent])
            };
            let plan = prepare(&context, &selected).unwrap();
            let paths: Vec<std::path::PathBuf> = plan.review()["registrations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].as_str().unwrap().into())
                .collect();
            // Trusted test setup stands in for a previously confirmed install.
            plan.apply().unwrap();
            let bytes = |path: &std::path::PathBuf| path.exists().then(|| fs::read(path).unwrap());
            let before: Vec<_> = paths.iter().map(bytes).collect();
            for remove in [false, true] {
                let mut requested = Options {
                    remove,
                    approved: Some(vec!["app_uninstall".into()]),
                    ..selected.clone()
                };
                assert!(matches!(
                    run(&context, requested.clone(), true),
                    Err(Error::ConfirmationRequired(_))
                ));
                for (path, bytes) in paths.iter().zip(&before) {
                    assert_eq!(&path.exists().then(|| fs::read(path).unwrap()), bytes);
                }
                requested.dry_run = true;
                run(&context, requested, true).unwrap();
                for (path, bytes) in paths.iter().zip(&before) {
                    assert_eq!(&path.exists().then(|| fs::read(path).unwrap()), bytes);
                }
            }
        }
    }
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
    fs::write(context.root.join("hub.yml"), "").unwrap();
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
fn user_only_surfaces_and_yaml_preserve_other_values() {
    let (_temp, context) = fixture();
    let mut options = options(&["goose", "augment-cli", "cline-cli", "kilo"]);
    options.scope = Scope::User;
    let path = context.home.join(if cfg!(windows) {
        "AppData/Roaming/Block/goose/config/config.yaml"
    } else {
        ".config/goose/config.yaml"
    });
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
    assert_eq!(result["extensions"]["hub"]["type"], "stdio");
}

#[test]
fn other_scope_entries_are_reported_and_preserved() {
    let (_temp, context) = fixture();
    let path = context.home.join(".qwen/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let existing = "{\"mcpServers\":{\"hub\":{\"command\":\"other\"}}}";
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

#[cfg(unix)]
#[test]
fn bundled_docs_defaults_reach_each_supported_host() {
    let docs = ["docs_list", "docs_search", "docs_read"];
    for agent in ["claude", "codex"] {
        let (_temp, context) = fixture();
        let context = context.with_tools(crate::interface::mcp::setup_tools().unwrap());
        let selected = Options {
            reset_tool_permissions: true,
            ..options(&[agent])
        };
        let plan = prepare(&context, &selected).unwrap();
        for name in docs {
            assert!(
                plan.review()["tool_approvals"]["approved"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(name))
            );
        }
        plan.apply().unwrap();
        if agent == "claude" {
            let rules = claude_rules(&context);
            for name in docs {
                assert!(rules.contains(&format!("mcp__hub__{name}")));
            }
        } else {
            let text = fs::read_to_string(context.root.join(".codex/config.toml")).unwrap();
            let parsed: toml_edit::DocumentMut = text.parse().unwrap();
            for name in docs {
                assert_eq!(
                    parsed["mcp_servers"]["hub"]["tools"][name]["approval_mode"].as_str(),
                    Some("approve")
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn bundled_docs_keep_saved_approvals_until_explicitly_selected() {
    let docs = ["docs_list", "docs_search", "docs_read"];
    // An older installation has saved choices but no docs tools in its catalog.
    for agent in ["claude", "codex"] {
        let (_temp, context) = fixture();
        let mut old_tools = crate::interface::mcp::setup_tools().unwrap();
        old_tools.retain(|tool| !docs.contains(&tool.name.as_str()));
        let old = context.clone().with_tools(old_tools);
        let selected = options(&[agent]);
        prepare(
            &old,
            &Options {
                reset_tool_permissions: true,
                ..selected.clone()
            },
        )
        .unwrap()
        .apply()
        .unwrap();
        let context = context.with_tools(crate::interface::mcp::setup_tools().unwrap());
        let review = prepare(&context, &selected).unwrap().review();
        for name in docs {
            assert!(
                review["tool_approvals"]["ask"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(name))
            );
        }
        let mut approved = review["tool_approvals"]["approved"]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        approved.extend(docs.map(str::to_owned));
        let selected = Options {
            approved: Some(approved),
            ..selected
        };
        prepare(&context, &selected).unwrap().apply().unwrap();
        let repeat = prepare(&context, &options(&[agent])).unwrap().review();
        for name in docs {
            assert!(
                repeat["tool_approvals"]["approved"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(name))
            );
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
        "{\"permissions\":{\"allow\":[\"Bash(ls)\",\"mcp__hub__act\"]},\"model\":\"acme\"}",
    )
    .unwrap();
    let plan = prepare(
        &context,
        &Options {
            reset_tool_permissions: true,
            ..options(&["claude", "codex"])
        },
    )
    .unwrap();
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
        ["Bash(ls)", "mcp__hub__act", "mcp__hub__observe"]
    );
    assert!(
        fs::read_to_string(&settings)
            .unwrap()
            .contains("\"model\":\"acme\"")
    );
    let codex = fs::read_to_string(context.root.join(".codex/config.toml")).unwrap();
    let parsed: toml_edit::DocumentMut = codex.parse().unwrap();
    let tools = &parsed["mcp_servers"]["hub"]["tools"];
    assert_eq!(tools["observe"]["approval_mode"].as_str(), Some("approve"));
    assert_eq!(
        tools["app_uninstall"]["approval_mode"].as_str(),
        Some("prompt")
    );
    assert_eq!(
        parsed["mcp_servers"]["hub"]["default_tools_approval_mode"].as_str(),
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
        "{\"permissions\":{\"allow\":[\"mcp__hub__act\"]}}",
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
        ["mcp__hub__act", "mcp__hub__app_uninstall"]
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
    assert_eq!(claude_rules(&context), ["mcp__hub__act"]);
    let relative = settings.strip_prefix(&context.root).unwrap();
    assert!(!project_ledger(&context, relative.to_str().unwrap()).exists());
}

#[test]
fn review_reports_tools_still_approved_by_rules_setup_did_not_write() {
    let (_temp, context) = fixture();
    let context = with_tools(context);
    let settings = context.root.join(".claude/settings.local.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        "{\"permissions\":{\"allow\":[\"mcp__hub__act\"]}}",
    )
    .unwrap();
    let mut narrowed = options(&["claude"]);
    narrowed.approved = Some(vec!["observe".into()]);
    let review = prepare(&context, &narrowed).unwrap().review();
    let approvals = &review["tool_approvals"];
    assert_eq!(approvals["ask"], json!(["app_uninstall"]), "{approvals}");
    assert_eq!(approvals["approved_by_other_rules"], json!(["act"]));
    assert_eq!(approvals["other_rules"], json!(["mcp__hub__act"]));
    assert!(human(&review).contains("rules setup did not write"));
    // A server-wide rule approves every tool, whatever is marked.
    fs::write(&settings, "{\"permissions\":{\"allow\":[\"mcp__hub\"]}}").unwrap();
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
fn removal_of_an_already_missing_file_clears_ownership_without_recreating_it() {
    let (_temp, context) = fixture();
    let selected = options(&["claude"]);
    prepare(&context, &selected).unwrap().apply().unwrap();
    let path = context.root.join(".mcp.json");
    let ledger = project_ledger(&context, ".mcp.json");
    assert!(ledger.exists());
    fs::remove_file(&path).unwrap();
    let mut remove = selected;
    remove.remove = true;
    prepare(&context, &remove).unwrap().apply().unwrap();
    assert!(!path.exists());
    assert!(!ledger.exists());
}

#[test]
fn cli_flags_match_agent_kit_yes_and_tool_permissions_contracts() {
    use clap::Parser;
    #[derive(Parser)]
    struct Invocation {
        #[command(flatten)]
        options: Options,
    }
    assert!(Invocation::try_parse_from(["hub", "--yes"]).is_err());
    let yes = Invocation::try_parse_from(["hub", "--agent", "codex", "--yes"]).unwrap();
    assert!(yes.options.yes);
    assert_eq!(yes.options.agents, ["codex"]);

    let picker =
        Invocation::try_parse_from(["hub", "--agent", "codex", "--tool-permissions"]).unwrap();
    assert!(picker.options.tool_permissions);
    assert!(Invocation::try_parse_from(["hub", "--tool-permissions", "--remove"]).is_err());
    assert!(
        Invocation::try_parse_from([
            "hub",
            "--agent",
            "codex",
            "--tool-permissions",
            "--approve-tool",
            "status",
        ])
        .is_err()
    );

    let (_temp, mut context) = fixture();
    context.tools = vec![
        Tool::new("observe", "Inspect state", true),
        Tool::new("mutate", "Change state", false),
    ];
    let error = run(&context, picker.options, true).unwrap_err();
    assert!(matches!(error, Error::ConfirmationRequired(_)), "{error}");

    // Programmatic conflict and --yes checks fail before terminal checks.
    assert!(matches!(
        run(
            &context,
            Options {
                agents: vec!["codex".into()],
                tool_permissions: true,
                remove: true,
                ..Options::default()
            },
            true
        ),
        Err(Error::InvalidSelection(_))
    ));
    assert!(matches!(
        run(
            &context,
            Options {
                yes: true,
                ..Options::default()
            },
            true
        ),
        Err(Error::InvalidSelection(_))
    ));

    // Picker defaults use catalog defaults on fresh setup, saved selections on repeat,
    // and catalog defaults with saved=false when resetting.
    let fresh = options(&["codex"]);
    assert_eq!(
        workflow::picker_defaults(&context, &fresh),
        (vec!["observe".into()], false)
    );
    let mut saved_choice = fresh.clone();
    saved_choice.approved = Some(vec!["mutate".into()]);
    prepare(&context, &saved_choice).unwrap().apply().unwrap();
    assert_eq!(
        workflow::picker_defaults(&context, &fresh),
        (vec!["mutate".into()], true)
    );
    let mut reset = fresh;
    reset.reset_tool_permissions = true;
    assert_eq!(
        workflow::picker_defaults(&context, &reset),
        (vec!["observe".into()], false)
    );
}
