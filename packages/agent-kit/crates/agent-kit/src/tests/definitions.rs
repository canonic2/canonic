//! Owned and shared publisher definitions.
use super::*;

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
