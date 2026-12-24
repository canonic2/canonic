//! Native host paths, scope support and format preservation.
use super::*;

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
            .contains("select opencode explicitly")
    );
    assert!(
        user.inspect("opencode", false)
            .detail
            .contains("select opencode explicitly")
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
