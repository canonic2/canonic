use super::*;
use crate::interface::cli::Command;
use canonic_mcp_kit::{Decision, schema};
use serde_json::json;

mod documentation;

#[test]
fn every_dry_run_has_a_read_only_preview() {
    let catalog = catalog::catalog().unwrap();
    for tool in catalog.tools() {
        assert!(
            tool.input_schema["properties"].get("dry_run").is_none(),
            "{}",
            tool.name
        );
    }
    for name in catalog::PREVIEWS {
        let tool = catalog.get(name).unwrap();
        let preview = catalog.get(&format!("{}_preview", tool.name)).unwrap();
        for value in [true, false] {
            let mut invalid = minimal(tool);
            invalid["dry_run"] = json!(value);
            assert!(schema::validate(&tool.input_schema, &invalid).is_err());
        }
        assert!(preview.read_only());
        assert_eq!(preview.annotations.destructive_hint, Some(false));
        assert!(catalog::approved_by_default(&preview.name));
        let arguments = minimal(preview);
        schema::validate(&preview.input_schema, &arguments).unwrap();
        let call = canonic_mcp_kit::tool::preview::normalize(
            catalog::PREVIEWS,
            ToolCall {
                name: preview.name.clone(),
                arguments,
                progress_token: None,
            },
        );
        assert_eq!(call.name, tool.name);
        assert_eq!(call.arguments["dry_run"], true);
        assert!(preview.input_schema["properties"].get("dry_run").is_none());
        if let Some(command) = commands::command(&call.name, &call.arguments) {
            assert!(
                matches!(
                    confirmation::step(Cli { command, ..cli() }, &crate::envelope),
                    confirmation::Step::Run(_)
                ),
                "{} asks for confirmation",
                tool.name
            );
        }
    }
}

#[test]
fn collection_tools_declare_pagination_and_cli_parity() {
    use clap::Parser;
    let catalog = catalog::catalog().unwrap();
    for (name, line) in [
        ("workspace_list", "workspace list"),
        ("agent_list", "agent list"),
        ("process_list", "process list"),
        ("operation_list", "operation list"),
        ("process_url", "process url"),
        ("process_logs", "process logs --service web"),
        ("plugin_list", "plugin list"),
        ("plugin_workflow_list", "plugin workflow list"),
        ("plugin_binding_list", "plugin binding list"),
        ("manager_blocker_list", "manager blocker list"),
        ("task_show", "task show --section notes"),
        ("task_step_list", "task step list"),
        ("task_step_next", "task step next --all"),
        ("task_history", "task history"),
        ("task_export", "task export"),
        ("docs_list", "docs list"),
        ("docs_search", "docs search query"),
    ] {
        let tool = catalog.get(name).unwrap();
        let properties = &tool.input_schema["properties"];
        assert!(properties["cursor"].is_object(), "{name}");
        assert!(properties["limit"].is_object(), "{name}");
        Cli::try_parse_from(format!("hub {line} --cursor opaque --limit 2").split_whitespace())
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
    // The owning MCP connection and `hub agent read` take the same reads.
    let properties = &catalog.get("agent_terminal_read").unwrap().input_schema["properties"];
    assert_eq!(properties["cursor"]["type"], "string");
    assert_eq!(properties["limit"]["type"], "integer");
    for options in ["--cursor opaque --limit 4", "--rendered", "--tail 20"] {
        Cli::try_parse_from(format!("hub agent read id {options}").split_whitespace()).unwrap();
    }
    assert!(
        Cli::try_parse_from("hub agent read id --tail 20 --limit 4".split_whitespace()).is_err()
    );
    Cli::try_parse_from("hub mcp auth list --cursor opaque --limit 2".split_whitespace()).unwrap();
}

#[test]
fn preparation_cli_takes_at_most_one_revision_selection() {
    use clap::Parser;
    assert!(
        Cli::try_parse_from([
            "hub",
            "workspace",
            "prepare",
            "-w",
            "acme",
            "--operation",
            "op",
            "--generation",
            "gen",
            "--request-id",
            "retry",
            "--from",
            "HEAD"
        ])
        .is_ok()
    );
    assert!(
        Cli::try_parse_from([
            "hub",
            "workspace",
            "prepare",
            "-w",
            "acme",
            "--operation",
            "op",
            "--generation",
            "gen",
            "--request-id",
            "retry"
        ])
        .is_ok(),
        "without a selection, prepare retries the recorded one"
    );
    assert!(
        Cli::try_parse_from([
            "hub",
            "workspace",
            "prepare",
            "-w",
            "acme",
            "--operation",
            "op",
            "--generation",
            "gen",
            "--request-id",
            "retry",
            "--from",
            "HEAD",
            "--repo-from",
            "a=HEAD"
        ])
        .is_err()
    );
}

#[test]
fn preparation_tools_map_calls_and_keep_blocked_inspection_successful() {
    let catalog = catalog::catalog().unwrap();
    let arguments = json!({"workspace":"acme","operation":"11111111111111111111111111111111","generation":"22222222222222222222222222222222","request_id":"33333333333333333333333333333333","repo_from":{"a":"origin/review"}});
    schema::validate(
        &catalog.get("workspace_prepare").unwrap().input_schema,
        &arguments,
    )
    .unwrap();
    assert!(commands::conflict("workspace_prepare", &arguments).is_none());
    assert!(matches!(
        commands::command("workspace_prepare", &arguments),
        Some(Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Prepare { .. }
        })
    ));
    // Without a revised selection the call retries the recorded one.
    let retry = json!({"workspace":"acme","operation":"11111111111111111111111111111111","generation":"22222222222222222222222222222222","request_id":"33333333333333333333333333333333"});
    schema::validate(
        &catalog.get("workspace_prepare").unwrap().input_schema,
        &retry,
    )
    .unwrap();
    assert!(commands::conflict("workspace_prepare", &retry).is_none());
    let current = json!({"workspace":"acme"});
    let tool = catalog.get("workspace_prepare").unwrap();
    schema::validate(&tool.input_schema, &current).unwrap();
    assert!(commands::conflict("workspace_prepare", &current).is_none());
    assert!(matches!(
        commands::command("workspace_prepare", &current),
        Some(Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Prepare {
                operation: None,
                generation: None,
                request_id: None,
                ..
            }
        })
    ));
    assert!(
        commands::conflict(
            "workspace_prepare",
            &json!({"operation":arguments["operation"]})
        )
        .is_some()
    );
    assert!(
        commands::conflict(
            "workspace_prepare",
            &json!({"generation":arguments["generation"]})
        )
        .is_some()
    );
    assert!(catalog.get("recover").is_none());
    let result = envelopes::result(envelopes::success(
        2,
        json!({"preparation":{"workspace_id":"acme","outcome":"blocked","blocker":{"message":"policy mismatch"}}}),
    ));
    assert!(!result.is_error);
    assert_eq!(
        result.structured_content.unwrap()["data"]["preparation"]["outcome"],
        "blocked"
    );
    assert!(
        serde_json::to_string(&result.content[0])
            .unwrap()
            .contains("policy mismatch")
    );
}

/// The removal options `workspace_remove` maps `args` to.
fn removal_of(args: &Value) -> crate::interface::cli::RemovalOptions {
    match commands::command("workspace_remove", args).unwrap() {
        Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Remove { removal, .. },
        } => removal,
        _ => panic!("wrong command"),
    }
}

#[test]
fn discard_maps_to_removal_and_keeps_host_confirmation_and_terminal_remedies() {
    let catalog = catalog::catalog().unwrap();
    let schema = &catalog.get("workspace_remove").unwrap().input_schema;
    let args = json!({"workspace":"acme#feature","keep":["branches"],"discard_changes":true});
    schema::validate(schema, &args).unwrap();
    assert!(commands::conflict("workspace_remove", &args).is_none());
    let removal = removal_of(&args);
    assert!(removal.discard_changes);
    assert_eq!(removal.keep, [crate::interface::cli::Keep::Branches]);
    // MCP pins the project before deciding; discovery from the test's folder
    // would depend on the checkout around it.
    let temp = tempfile::tempdir().unwrap();
    let cli = Cli {
        root: temp.path().to_path_buf(),
        root_explicit: true,
        command: commands::command("workspace_remove", &args).unwrap(),
        ..cli()
    };
    let declined = confirmation::decide("workspace_remove", &args, Decision::Declined, &cli);
    assert_eq!(declined["data"]["cancelled_by_user"], true);
    let unavailable = confirmation::decide("workspace_remove", &args, Decision::Unavailable, &cli);
    assert!(
        unavailable
            .to_string()
            .contains("workspace remove -w 'acme#feature' --keep branches --discard-changes"),
        "{unavailable}"
    );
    for args in [
        json!({"workspace":"acme","discard_changes":true,"keep":["checkout"]}),
        json!({"workspace":"acme","forget":true,"keep":["data"]}),
        json!({"workspace":"acme","forget":true,"keep":["checkout"]}),
        json!({"workspace":"acme","discard_changes":true,"dry_run":true}),
        json!({"workspace":"acme","keep":["data"],"dry_run":true}),
        json!({"workspace":"acme","forget":true,"keep":["record"]}),
    ] {
        assert!(
            commands::conflict("workspace_remove", &args).is_some(),
            "{args}"
        );
    }
    // The manager forgets, so a caller that does not wait still forgets.
    assert!(
        commands::conflict(
            "workspace_remove",
            &json!({"workspace":"acme","forget":true,"no_wait":true})
        )
        .is_none()
    );
    assert!(schema::validate(schema, &json!({"workspace":"acme","keep":["volumes"]})).is_err());
    assert!(schema::validate(schema, &json!({"workspace":"acme","delete_checkout":true})).is_err());
    let defaults = removal_of(&json!({"workspace":"acme"})).selection();
    assert!(defaults.worktree && defaults.branches && defaults.data);
    assert!(!defaults.discard_changes && defaults.history);
    assert!(
        !removal_of(&json!({"workspace":"acme","keep":["record"]}))
            .selection()
            .history
    );
}

#[test]
fn workspace_tools_have_no_ungrouped_aliases() {
    let catalog = catalog::catalog().unwrap();
    for old in ["create", "attach", "list", "update", "remove", "data_reset"] {
        assert!(catalog.get(old).is_none(), "{old} is still published");
        assert!(
            commands::command(old, &json!({})).is_none(),
            "{old} still dispatches"
        );
        let name = format!("workspace_{old}");
        // Task fields are changed through task_update, not the workspace group.
        assert_eq!(catalog.get(&name).is_some(), old != "update", "{name}");
    }
    // Removal owns every deletion; there is no separate cleanup tool.
    for gone in ["cleanup", "workspace_cleanup"] {
        assert!(catalog.get(gone).is_none(), "{gone} is still published");
        assert!(commands::command(gone, &json!({"workspace":"acme"})).is_none());
    }
}

#[test]
fn moved_and_copied_projects_need_no_repair_tool() {
    let catalog = catalog::catalog().unwrap();
    assert!(catalog.get("repair").is_none());
    assert!(commands::command("repair", &json!({})).is_none());
}

#[test]
fn gate_provider_arguments_preserve_revisions_without_repository_tools() {
    let catalog = catalog::catalog().unwrap();
    let args = json!({"name":"review","provider":"gate","repo_from":{"a":"origin/review"}});
    schema::validate(
        &catalog.get("workspace_create").unwrap().input_schema,
        &args,
    )
    .unwrap();
    assert!(
        matches!(commands::command("workspace_create", &args).unwrap(),
        Command::Workspace { command: crate::interface::cli::WorkspaceCommand::Create{ provider: Some(provider), repo_from, .. } }
        if provider == "gate" && repo_from == ["a=origin/review"])
    );
    assert!(
        commands::conflict(
            "workspace_create",
            &json!({"name":"review","repo_from":{"a":"HEAD"},"from":"HEAD"})
        )
        .is_some()
    );
    let alternative = commands::conflict(
        "workspace_create",
        &json!({"name":"review","repo_from":{"a":"HEAD"},"existing_branch":"review"}),
    )
    .unwrap();
    assert!(
        alternative.contains("pass branch with repo_from"),
        "{alternative}"
    );
    assert!(
        catalog
            .tools()
            .iter()
            .all(|tool| !tool.name.starts_with("repo_"))
    );
}

#[test]
fn task_dry_run_inputs_map_to_nonwriting_previews() {
    let catalog = catalog::catalog().unwrap();
    let name = "task_update_preview";
    let mut args = json!({"workspace":"a".repeat(32),"if_revision":0,"goal":"Reviewed goal"});
    let tool = catalog.get(name).unwrap();
    schema::validate(&tool.input_schema, &args).unwrap();
    let Command::Planning(command) = commands::command(name, &args).unwrap() else {
        panic!("expected a task command");
    };
    let (_, input) = command.input().unwrap();
    assert!(input.preview);
    let doc = crate::features::task::model::Document {
        workspace_id: "a".repeat(32),
        ..Default::default()
    };
    let (next, result) = crate::features::task::apply(&doc, &input, "test").unwrap();
    assert_eq!(next, doc);
    assert_eq!(result["preview"], true);
    args["preview"] = json!(true);
    assert!(schema::validate(&tool.input_schema, &args).is_err());
    assert!(commands::command(name, &args).is_none());
}

#[test]
fn removal_assessment_is_read_only_and_never_enters_confirmation() {
    let command = commands::command(
        "workspace_remove",
        &json!({"workspace":"feature","dry_run":true}),
    )
    .unwrap();
    assert!(
        matches!(&command, Command::Workspace { command: crate::interface::cli::WorkspaceCommand::Remove{ workspace, dry_run: true, .. } } if workspace.first().map(String::as_str) == Some("feature"))
    );
    // Like the CLI's -w, an omitted workspace selects the server's current checkout.
    let catalog = catalog::catalog().unwrap();
    let preview = catalog.get("workspace_remove_preview").unwrap();
    schema::validate(&preview.input_schema, &json!({"workspace":"feature"})).unwrap();
    let remove = catalog.get("workspace_remove").unwrap();
    for (field, value) in [
        ("keep", json!(["data"])),
        ("discard_changes", json!(true)),
        ("forget", json!(true)),
        ("request_id", json!("a".repeat(32))),
        ("no_wait", json!(true)),
        ("allow_self_stop", json!(true)),
    ] {
        let arguments = json!({(field):value});
        assert!(schema::validate(&preview.input_schema, &arguments).is_err());
        schema::validate(&remove.input_schema, &arguments).unwrap();
    }
    for name in ["workspace_remove", "workspace_data_reset", "workspace_show"] {
        let tool = catalog.get(name).expect(name);
        schema::validate(&tool.input_schema, &json!({})).unwrap();
        assert!(matches!(
            commands::command(name, &json!({})),
            Some(Command::Workspace {
                command: crate::interface::cli::WorkspaceCommand::Remove { workspace, .. }
                    | crate::interface::cli::WorkspaceCommand::DataReset { workspace, .. }
                    | crate::interface::cli::WorkspaceCommand::Show { workspace, .. }
            }) if workspace.is_empty()
        ));
    }
    // The same tool deletes resources, so its annotation remains conservative.
    assert!(!catalog::read_only("workspace_remove"));
    assert!(!crate::interface::output::needs_confirmation(&command));
    assert!(matches!(
        confirmation::step(Cli { command, ..cli() }, &crate::envelope),
        confirmation::Step::Run(_)
    ));
}

#[test]
fn initialization_selects_the_connected_agents_handoff_without_changing_tools() {
    use clap::Parser;
    // No project here, so a hub.yml above the source checkout can't change the routes.
    let empty = tempfile::tempdir().unwrap();
    let server = Server::new(&Cli {
        root: empty.path().to_owned(),
        ..cli()
    });
    let before = catalog::catalog().unwrap().listing();
    let initialize = |name: &str| {
        let instructions = server
            .initialize(&Client {
                info: json!({"name":name,"version":"1.0"}),
                name: name.into(),
                version: "1.0".into(),
                protocol_version: "2025-11-25".into(),
                capabilities: json!({}),
                form_elicitation: false,
            })
            .unwrap()
            .instructions
            .unwrap();
        // Exercise the advertised routes rather than the surrounding prose.
        let routes: Vec<_> = instructions
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|route| route.starts_with("hub "))
            .collect();
        assert!(!routes.is_empty(), "no terminal route for {name}");
        for route in routes {
            let parsed = Cli::try_parse_from(crate::interface::cli::shortcut(
                route.split_whitespace().map(Into::into),
            ))
            .unwrap();
            assert_eq!(parsed.root, std::path::PathBuf::from("ROOT"));
            assert!(parsed.root_explicit);
            let Command::Shell {
                workspace, command, ..
            } = parsed.command
            else {
                panic!("not a workspace shell: {route}");
            };
            assert_eq!(workspace.as_deref(), Some("PROJECT#WORKSPACE"));
            match name {
                "codex" | "codex-mcp-client" => {
                    assert_eq!(command.first().map(String::as_str), Some("codex"));
                    if command.len() > 1 {
                        assert_eq!(command, ["codex", "resume", "-C", "CHECKOUT", "SESSION_ID"]);
                    }
                }
                "claude-code" => assert_eq!(command, ["claude"]),
                "gemini" | "gemini-cli" => assert_eq!(command, ["gemini"]),
                "agy" | "antigravity" | "antigravity-cli" => assert_eq!(command, ["agy"]),
                "copilot-cli" | "github-copilot-cli" => assert_eq!(command, ["copilot"]),
                "opencode" => assert_eq!(command, ["opencode"]),
                _ => assert_eq!(command, [] as [String; 0]),
            }
        }
        instructions
    };
    let explicit = crate::features::agents::ProjectSelection::Explicit;
    let codex = initialize("codex-mcp-client");
    assert_eq!(initialize("codex"), codex);
    assert!(codex.starts_with(catalog::INSTRUCTIONS));
    assert!(codex.ends_with(
        &crate::features::agents::resolve("codex").workspace_handoff_instructions(explicit)
    ));
    assert!(codex.contains("codex resume -C"));
    let claude = initialize("claude-code");
    assert!(claude.ends_with(
        &crate::features::agents::resolve("claude-code").workspace_handoff_instructions(explicit)
    ));
    assert!(claude.contains("-- claude"));
    assert_ne!(claude, codex);
    for (names, expected_cmd) in [
        (&["gemini", "gemini-cli"][..], "-- gemini"),
        (&["agy", "antigravity", "antigravity-cli"][..], "-- agy"),
        (&["copilot-cli", "github-copilot-cli"][..], "-- copilot"),
        (&["opencode"][..], "-- opencode"),
    ] {
        let first = initialize(names[0]);
        assert!(first.contains(expected_cmd), "{}: {first}", names[0]);
        assert!(first.ends_with(
            &crate::features::agents::resolve(names[0]).workspace_handoff_instructions(explicit)
        ));
        for alias in &names[1..] {
            assert_eq!(initialize(alias), first, "{alias}");
        }
    }
    for name in ["acme", "claude-custom", "codex-custom", "", "CODEX"] {
        let generic = initialize(name);
        assert!(generic.starts_with(catalog::INSTRUCTIONS));
        assert!(!generic.contains("codex resume"), "{name}: {generic}");
        assert_ne!(generic, codex);
        assert_ne!(generic, claude);
    }
    // Resolving another client must not change the guidance of this one.
    assert_eq!(initialize("codex-mcp-client"), codex);
    assert_eq!(initialize("claude-code"), claude);
    assert_eq!(catalog::catalog().unwrap().listing(), before);
}

#[test]
fn handoff_routes_omit_the_project_the_server_discovered_from_its_directory() {
    use clap::Parser;
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("hub.yml"), "").unwrap();
    let nested = temp.path().join("src");
    std::fs::create_dir(&nested).unwrap();
    let discovered = Cli {
        root: nested,
        root_explicit: false,
        ..cli()
    };
    assert_eq!(
        crate::features::agents::ProjectSelection::of(&discovered),
        crate::features::agents::ProjectSelection::Discovered
    );
    let given = Cli {
        root: temp.path().to_owned(),
        root_explicit: true,
        ..cli()
    };
    assert_eq!(
        crate::features::agents::ProjectSelection::of(&given),
        crate::features::agents::ProjectSelection::Explicit
    );
    for name in ["codex", "claude-code", "acme"] {
        let instructions = crate::features::agents::resolve(name)
            .workspace_handoff_instructions(crate::features::agents::ProjectSelection::Discovered);
        let routes: Vec<_> = instructions
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|route| route.starts_with("hub "))
            .collect();
        assert!(!routes.is_empty(), "no terminal route for {name}");
        for route in routes {
            let parsed = Cli::try_parse_from(crate::interface::cli::shortcut(
                route.split_whitespace().map(Into::into),
            ))
            .unwrap();
            assert!(!parsed.root_explicit, "{route}");
            assert!(parsed.command.is_shell(), "{route}");
        }
    }
}

/// Minimal valid arguments for a tool: each required string or list filled.
fn minimal(tool: &canonic_mcp_kit::Tool) -> Value {
    let mut arguments = json!({});
    for field in tool.input_schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        arguments[field] = schema_example(&tool.input_schema["properties"][field]);
    }
    arguments
}

fn schema_example(schema: &Value) -> Value {
    if schema["pattern"] == "^[0-9a-f]{32}$" {
        return json!("a".repeat(32));
    }
    if let Some(value) = schema["enum"].as_array().and_then(|values| values.first()) {
        return value.clone();
    }
    match schema["type"].as_str() {
        Some("integer") => schema.get("minimum").cloned().unwrap_or(json!(0)),
        Some("boolean") => json!(false),
        Some("array") => json!([schema_example(&schema["items"])]),
        Some("object") => {
            let mut object = json!({});
            for key in schema["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                object[key] = schema_example(&schema["properties"][key]);
            }
            object
        }
        _ => json!("acme"),
    }
}

#[test]
fn every_tool_maps_to_a_single_result_command_or_an_owned_flow() {
    let catalog = catalog::catalog().expect("valid catalog");
    for tool in catalog.tools() {
        if tool.name == "process_list" {
            assert_eq!(tool.input_schema["properties"]["limit"]["default"], 10);
        }
        let arguments = minimal(tool);
        schema::validate(&tool.input_schema, &arguments)
            .unwrap_or_else(|error| panic!("{}: {error}", tool.name));
        match (
            canonic_mcp_kit::tool::preview::source(catalog::PREVIEWS, &tool.name)
                .unwrap_or(&tool.name),
            commands::command(&tool.name, &arguments),
        ) {
            (
                "process_run"
                | "process_exec"
                | "process_restart"
                | "process_recreate"
                | "process_pause"
                | "process_resume"
                | "agent_run"
                | "agent_terminal_read"
                | "agent_wait"
                | "docs_list"
                | "docs_search"
                | "docs_read"
                | "proxy_login"
                | "proxy_connect"
                | "proxy_disconnect"
                | "mcp_app_create_preview"
                | "mcp_catalog_probe"
                | "mcp_catalog_show"
                | "setup",
                None,
            ) => {}
            (
                "process_run"
                | "process_exec"
                | "process_restart"
                | "process_recreate"
                | "process_pause"
                | "process_resume"
                | "agent_run"
                | "agent_terminal_read"
                | "agent_wait"
                | "docs_list"
                | "docs_search"
                | "docs_read"
                | "proxy_login"
                | "proxy_connect"
                | "proxy_disconnect"
                | "mcp_app_create_preview"
                | "mcp_catalog_probe"
                | "mcp_catalog_show"
                | "setup",
                Some(_),
            ) => {
                panic!("{} is served without a command", tool.name)
            }
            (name, None) => panic!("{name} maps to no command"),
            (name, Some(command)) => {
                assert!(
                    !matches!(
                        command,
                        Command::Process {
                            command: crate::interface::cli::ProcessCommand::Run { .. }
                                | crate::interface::cli::ProcessCommand::Exec { .. }
                        } | Command::Shell { .. }
                            | Command::Mcp { .. }
                    ),
                    "{name} maps to a streaming command"
                );
            }
        }
    }
    let operation = json!({"operation":"acme"});
    assert!(commands::command("process_logs", &operation).is_some());
}

#[test]
fn every_tool_has_a_corresponding_cli_workflow() {
    use clap::CommandFactory;
    let cli = crate::interface::cli::Cli::command();
    for tool in catalog::catalog().expect("valid catalog").tools() {
        let mut command = &cli;
        let name = if tool.name == "mcp_app_create_preview" {
            assert!(
                cli.find_subcommand("mcp")
                    .unwrap()
                    .find_subcommand("app")
                    .unwrap()
                    .find_subcommand("create")
                    .unwrap()
                    .get_arguments()
                    .any(|arg| arg.get_long() == Some("dry-run"))
            );
            "mcp_app_create"
        } else if tool.name == "config_check_compose" {
            assert!(
                cli.find_subcommand("config")
                    .unwrap()
                    .find_subcommand("check")
                    .unwrap()
                    .get_arguments()
                    .any(|arg| arg.get_long() == Some("lenient"))
            );
            "config_check"
        } else {
            canonic_mcp_kit::tool::preview::source(catalog::PREVIEWS, &tool.name)
                .unwrap_or(&tool.name)
        };
        if matches!(name, "proxy_connector_revoke" | "proxy_disconnect") {
            let workflow = if name == "proxy_disconnect" {
                "connect"
            } else {
                "revoke"
            };
            assert!(
                cli.find_subcommand("proxy")
                    .unwrap()
                    .find_subcommand(workflow)
                    .is_some()
            );
            continue;
        }
        // The naming rule exempts Hub's terminal reader, `hub agent read`.
        if name == "agent_terminal_read" {
            assert!(
                cli.find_subcommand("agent")
                    .unwrap()
                    .find_subcommand("read")
                    .is_some()
            );
            continue;
        }
        // Relay runs use the MCP client's elicitation, through `hub mcp serve`.
        if name == "agent_run" {
            assert!(
                cli.find_subcommand("mcp")
                    .unwrap()
                    .find_subcommand("serve")
                    .is_some()
            );
            continue;
        }
        let mut words = name.split('_');
        while let Some(word) = words.next() {
            // A hyphenated CLI word is one tool word per part: `data-reset`
            // is `data_reset`.
            let mut word = word.to_owned();
            while command.find_subcommand(&word).is_none()
                && let Some(next) = words.next()
            {
                word = format!("{word}-{next}");
            }
            command = command
                .find_subcommand(&word)
                .unwrap_or_else(|| panic!("{} has no matching `hub` command", tool.name));
            assert!(
                !command.is_hide_set(),
                "{} names a hidden command",
                tool.name
            );
        }
        assert!(
            !command.has_subcommands(),
            "{} names a command group, not a command",
            tool.name
        );
    }
}

#[test]
fn setup_preserves_review_for_tools_with_sensitive_effects() {
    let catalog = catalog::catalog().expect("valid catalog");
    let tools = setup_tools().expect("valid catalog");
    assert_eq!(
        tools.iter().map(|tool| &tool.name).collect::<Vec<_>>(),
        catalog
            .tools()
            .iter()
            .map(|tool| &tool.name)
            .collect::<Vec<_>>()
    );
    // Workspace-scoped interruption stays approved. Starting or steering
    // another agent, probing a remote catalog and draining the manager ask.
    for (offered, published) in tools.iter().zip(catalog.tools()) {
        let destructive = published.annotations.destructive_hint == Some(true);
        let interrupting = matches!(
            offered.name.as_str(),
            "process_stop" | "process_forget" | "process_gateway_disable"
        );
        let turns = matches!(
            offered.name.as_str(),
            "agent_start"
                | "agent_run"
                | "agent_message"
                | "agent_interrupt"
                | "agent_answer"
                | "plugin_workflow_run"
                | "plugin_workflow_resume"
        );
        assert_eq!(
            offered.approved,
            (!(destructive || turns) || interrupting)
                && offered.name != "mcp_catalog_probe"
                && offered.name != "config_check_compose"
                && (!offered.name.starts_with("proxy_") || catalog::read_only(&offered.name)),
            "{}",
            offered.name
        );
        assert_eq!(
            destructive && offered.approved,
            interrupting,
            "{}",
            offered.name
        );
    }
    let asking: Vec<&str> = tools
        .iter()
        .filter(|tool| !tool.approved)
        .map(|tool| tool.name.as_str())
        .collect();
    for name in [
        "workspace_remove",
        "workspace_data_reset",
        "agent_start",
        "agent_run",
        "agent_message",
        "agent_stop",
        "manager_drain",
        "mcp_catalog_probe",
    ] {
        assert!(asking.contains(&name), "{name} must ask each time");
    }
}

#[test]
fn plain_configuration_check_cannot_request_compose_resolution() {
    let catalog = catalog::catalog().unwrap();
    assert!(catalog.get("config_check").unwrap().read_only());
    assert!(catalog::approved_by_default("config_check"));
    assert!(catalog.get("config_check").unwrap().input_schema["properties"]["lenient"].is_null());
    assert!(!catalog::approved_by_default("config_check_compose"));
    for (tool, resolves) in [("config_check", false), ("config_check_compose", true)] {
        let command = commands::command(tool, &json!({"lenient":true})).unwrap();
        assert!(matches!(command, Command::Config {
            command: crate::interface::cli::ConfigCommand::Check { lenient, .. }
        } if lenient == resolves));
    }
}

#[test]
fn tools_have_one_sentence_and_every_argument_is_described() {
    let catalog = catalog::catalog().expect("valid catalog");
    let mut problems = Vec::new();
    for tool in catalog.tools() {
        let sentence = tool.description.trim_end_matches('.');
        if !tool.description.ends_with('.') || sentence.contains(". ") {
            problems.push(format!("{}: description is not one sentence", tool.name));
        }
        for (name, schema) in tool.input_schema["properties"]
            .as_object()
            .into_iter()
            .flatten()
        {
            if schema["description"].as_str().is_none_or(str::is_empty) {
                problems.push(format!("{}.{name}: no description", tool.name));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn task_discovery_route_survives_host_instruction_prefix() {
    let info = super::server_info(
        Some("codex"),
        "Saved workspace snapshot",
        crate::features::agents::ProjectSelection::Discovered,
    );
    let prefix: String = info.instructions.unwrap().chars().take(512).collect();
    for route in [
        "task_show with section: summary",
        "goal, description and progress",
        "including tasks without steps",
        "Saved context grants no extra authority",
    ] {
        assert!(prefix.contains(route), "initial prefix omits {route}");
    }
}

#[test]
fn instructions_name_only_published_tools() {
    let catalog = catalog::catalog().expect("valid catalog");
    let skills =
        crate::integrations::agent_config::skills::bundled::catalog().expect("valid skill catalog");
    for uri in catalog::INSTRUCTIONS
        .split_whitespace()
        .filter(|word| word.starts_with("skill://"))
    {
        let uri = uri.trim_end_matches(['.', ',']);
        assert!(
            skills.read(uri).is_some(),
            "instructions name unknown skill {uri}"
        );
    }
    let words: Vec<&str> = catalog::INSTRUCTIONS
        .split(|character: char| {
            !character.is_ascii_alphanumeric() && character != '_' && character != '.'
        })
        .map(|word| word.trim_end_matches('.'))
        .collect();
    for word in words.iter().filter(|word| word.contains('_')) {
        assert!(
            [
                "next_cursor",
                "invalid_cursor",
                "_total",
                "_tool",
                "HUB_ARTIFACTS_DIR"
            ]
            .contains(word)
                || catalog.get(word).is_some()
                || catalog
                    .tools()
                    .iter()
                    .any(|tool| tool.input_schema["properties"].get(*word).is_some()),
            "instructions name unknown tool or argument {word}"
        );
    }
    for tool in [
        "workspace_create",
        "workspace_list",
        "workspace_show",
        "status",
        "process_run",
        "process_stop",
        "process_exec",
        "process_logs",
        "process_url",
        "task_show",
        "task_step_next",
        "agent_start",
        "agent_message",
        "workspace_remove",
    ] {
        assert!(words.contains(&tool), "instructions omit {tool}");
        assert!(catalog.get(tool).is_some());
    }
    // Shortening keeps these routing triggers and authority limits.
    for phrase in [
        "checkout.provider",
        "unless detached",
        "allow_self_stop",
        "ask the user to run the returned terminal command",
        // Both initialization paths preserve the remaining workflow routes.
        "skill://hub/workspace-cleanup/SKILL.md",
        "skill://hub/workspace-progress/SKILL.md",
        // A Hub checkout is removed through Hub, whatever made its Git worktree.
        ".gate/worktrees/",
        ".hub/local/workspace.json",
        "never Gate, Git or the filesystem",
    ] {
        assert!(
            catalog::INSTRUCTIONS.contains(phrase),
            "instructions omit {phrase}"
        );
    }
}

#[test]
fn configuration_paths_must_be_absolute_and_reach_the_command() {
    for (tool, field) in [
        ("config_check", "config"),
        ("process_run", "config"),
        ("setup", "agent_config"),
    ] {
        let relative = json!({field: "hub.yml", "targets": ["web"]});
        assert!(
            commands::conflict(tool, &relative).is_some_and(|message| message.contains("absolute")),
            "{tool}"
        );
        let absolute = std::env::temp_dir().join("hub.yml");
        assert!(commands::conflict(tool, &json!({field: absolute})).is_none());
    }
    let catalog = catalog::catalog().unwrap();
    for tool in [
        "init",
        "config_check",
        "config_plan",
        "doctor",
        "process_run",
        "process_exec",
        "workspace_create",
    ] {
        assert!(
            catalog.get(tool).unwrap().input_schema["properties"]["config"].is_object(),
            "{tool}"
        );
    }
    assert!(catalog.get("setup").unwrap().input_schema["properties"]["agent_config"].is_object());
}

#[test]
fn catalog_publishes_exactly_the_specified_tools_in_order() {
    let catalog = catalog::catalog().unwrap();
    let names: Vec<_> = catalog
        .tools()
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    let expected: Vec<String> = catalog::ORDER
        .iter()
        .filter(|name| !name.starts_with("docs_"))
        .map(|name| (*name).to_owned())
        .chain(
            catalog::PREVIEWS
                .iter()
                .map(|name| format!("{name}_preview")),
        )
        .chain(
            catalog::ORDER
                .iter()
                .filter(|name| name.starts_with("docs_"))
                .map(|name| (*name).to_owned()),
        )
        .collect();
    assert_eq!(names, expected);
}

#[test]
fn status_is_read_only_and_self_stop_acknowledgement_maps_without_a_prompt() {
    let catalog = catalog::catalog().unwrap();
    for removed in ["context_show", "project_rename"] {
        assert!(catalog.get(removed).is_none(), "{removed}");
        assert!(
            commands::command(removed, &json!({})).is_none(),
            "{removed}"
        );
    }
    let status = catalog.get("status").unwrap();
    assert_eq!(status.annotations.read_only_hint, Some(true));
    assert_eq!(status.annotations.open_world_hint, Some(false));
    for name in ["workspace_create", "workspace_prepare"] {
        assert_eq!(
            catalog.get(name).unwrap().annotations.open_world_hint,
            Some(true)
        );
    }
    schema::validate(&status.input_schema, &json!({})).unwrap();
    // Status describes the caller's place; it never takes a workspace.
    assert!(schema::validate(&status.input_schema, &json!({"workspace":"acme"})).is_err());
    assert!(matches!(
        commands::command("status", &json!({})),
        Some(Command::Status)
    ));
    let args = json!({"execution":"acme-execution", "allow_self_stop":true});
    schema::validate(&catalog.get("process_stop").unwrap().input_schema, &args).unwrap();
    assert!(matches!(
        commands::command("process_stop", &args),
        Some(Command::Process {
            command: crate::interface::cli::ProcessCommand::Stop {
                allow_self_stop: true,
                ..
            }
        })
    ));
    assert!(
        schema::validate(
            &catalog.get("process_stop").unwrap().input_schema,
            &json!({"workspace":"acme", "allow_self_stop":"yes"})
        )
        .is_err()
    );
}

#[test]
fn tools_never_accept_confirmation_or_assertion_arguments() {
    let catalog = catalog::catalog().expect("valid catalog");
    for tool in catalog.tools() {
        let properties = &tool.input_schema["properties"];
        for forbidden in ["confirm", "external_files_closed", "yes", "follow", "shell"] {
            assert!(
                properties.get(forbidden).is_none(),
                "{} accepts {forbidden}",
                tool.name
            );
        }
    }
    // Hosts refuse root-level unions; process_stop's either-or is checked before it runs.
    for tool in catalog.tools() {
        for union in ["oneOf", "anyOf", "allOf"] {
            assert!(
                tool.input_schema.get(union).is_none(),
                "{} has a root-level {union}",
                tool.name
            );
        }
    }
    let stop = catalog.get("process_stop").expect("process_stop");
    schema::validate(&stop.input_schema, &json!({})).unwrap();
    assert_eq!(
        commands::conflict("process_stop", &json!({})).as_deref(),
        Some("process_stop needs workspace, workspaces, execution or executions.")
    );
    assert!(
        commands::conflict("process_stop", &json!({"workspace":"a","execution":"b"})).is_some()
    );
    assert_eq!(
        commands::conflict("process_logs", &json!({})).as_deref(),
        Some("process_logs needs service or operation.")
    );
    // The CLI requires at least one target or program argument.
    for (name, field) in [("process_run", "targets"), ("process_exec", "command")] {
        let tool = catalog.get(name).expect(name);
        assert!(schema::validate(&tool.input_schema, &json!({ field: [] })).is_err());
    }
}

#[test]
fn declined_and_unavailable_confirmations_change_nothing_and_name_the_terminal_command() {
    let server = Server::new(&Cli {
        root: PathBuf::from("/tmp/acme-server"),
        ..cli()
    });
    let (project, prefix) = if cfg!(windows) {
        (
            r"C:\tmp\Acme's workspace\$(project)",
            r"hub --project 'C:\tmp\Acme'\''s workspace\$(project)'",
        )
    } else {
        (
            "/tmp/Acme's workspace/$(project)",
            r"hub --project '/tmp/Acme'\''s workspace/$(project)'",
        )
    };
    let confirmed = server.cli(&json!({"project":project}));
    let declined = confirmation::decide(
        "workspace_data_reset",
        &json!({"workspace":"acme"}),
        Decision::Declined,
        &confirmed,
    );
    assert_eq!(
        declined,
        json!({"version":2,"ok":true,"data":{"cancelled_by_user":true}})
    );
    for (arguments, flags) in [
        (json!({"workspace":"acme#feature"}), ""),
        (
            json!({"workspace":"acme#feature","keep":["branches"],"forget":true}),
            " --keep branches --forget",
        ),
        (
            json!({"workspace":"acme#feature","keep":["data"],"no_wait":true,"request_id":REQUEST}),
            " --keep data --no-wait --request-id 0123456789abcdef0123456789abcdef",
        ),
    ] {
        let remove = Cli {
            command: commands::command("workspace_remove", &arguments).unwrap(),
            ..confirmed.clone()
        };
        let runtime = confirmation::decide(
            "workspace_remove",
            &arguments,
            Decision::Unavailable,
            &remove,
        );
        assert_eq!(
            runtime["error"]["context"]["code"],
            "confirmation_unavailable"
        );
        let remove_command = format!("{prefix} workspace remove -w 'acme#feature'{flags}`");
        assert!(
            runtime["error"]["context"]["message"]
                .as_str()
                .is_some_and(|message| message.contains(&remove_command)),
            "{runtime}"
        );
    }
    let arguments = json!({"workspace":"acme"});
    let reset = confirmation::decide(
        "workspace_data_reset",
        &arguments,
        Decision::Unavailable,
        &Cli {
            command: commands::command("workspace_data_reset", &arguments).unwrap(),
            ..confirmed
        },
    );
    assert!(
        reset["error"]["context"]["message"].as_str().is_some_and(
            |message| message.contains(&format!("{prefix} workspace data-reset -w acme"))
        )
    );
}

/// A tool call and the CLI command line it corresponds to.
type Combination = (&'static str, Value, &'static str);

const REQUEST: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn removal_combines_forgetting_with_checkout_deletion_and_discard() {
    let catalog = catalog::catalog().unwrap();
    for discard in [false, true] {
        let input = json!({"workspace":"acme#feature","project":"/tmp/acme","forget":true,
            "discard_changes":discard,"request_id":REQUEST});
        schema::validate(
            &catalog.get("workspace_remove").unwrap().input_schema,
            &input,
        )
        .unwrap();
        assert!(commands::conflict("workspace_remove", &input).is_none());
        let selected = removal_of(&input).selection();
        assert!(selected.worktree && selected.branches && selected.data && selected.history);
        assert_eq!(selected.discard_changes, discard);
    }
}

#[test]
fn removal_feedback_reports_removal_instead_of_old_preparation() {
    let old = json!({"workspace_id":"feature","outcome":"unknown"});
    for removal in [
        json!({"ok":true,"plan":{"retained":["borrowed checkout and branches","workspace record and history"]}}),
        json!({"ok":false,"error":{"code":"gate_changed","message":"Repository binding changed"}}),
    ] {
        let data = json!({"advisory":true,"workspace":{"id":"feature","preparation":old},"removal":removal});
        let result = envelopes::result(envelopes::success(2, data.clone()));
        assert!(
            !result.is_error,
            "a blocked assessment is still a successful read"
        );
        assert_eq!(result.structured_content.unwrap()["data"], data);
        let summary = serde_json::to_value(&result.content[0]).unwrap();
        let text = summary["text"].as_str().unwrap();
        assert!(text.contains("removal assessment"));
        assert!(!text.contains("preparation"));
        if removal["ok"] == false {
            assert!(text.contains("Repository binding changed"));
        } else {
            assert!(
                text.contains(
                    "Keeps borrowed checkout and branches, workspace record and history."
                ),
                "{text}"
            );
        }
    }
    let result = envelopes::result(envelopes::success(
        2,
        json!({
            "operation":{"phase":"recovery_required","message":"Gate timed out","cleanup":{"kind":"remove"}},
            "workspace":{"id":"feature","preparation":old,"removal":{"checkout":"retained"}}
        }),
    ));
    let summary = serde_json::to_value(&result.content[0]).unwrap();
    let text = summary["text"].as_str().unwrap();
    assert!(text.contains("recovery_required") && text.contains("Gate timed out"));
    assert!(text.contains("checkout retained"));
    assert!(!text.contains("preparation"));
    let partial = envelopes::result(envelopes::success(
        2,
        json!({
            "operation":{"phase":"succeeded","detail":"cleanup_partial","cleanup":{"kind":"cleanup","results":{
                "branch/0":{"failed":["branch_changed"]},"branch/1":{"kept":"branch_unmerged: not merged"}}}},
            "workspace":{"id":"feature"}
        }),
    ));
    let summary = serde_json::to_value(&partial.content[0]).unwrap();
    let text = summary["text"].as_str().unwrap();
    assert!(
        text.contains("Workspace feature removal: partially completed"),
        "{text}"
    );
    assert!(text.contains("branch/0 retained: branch_changed"), "{text}");
    assert!(text.contains("branch/1 kept: branch_unmerged"), "{text}");
}

fn refused_combinations() -> Vec<Combination> {
    let mut combinations = refused_removal_combinations();
    combinations.extend(refused_other_combinations());
    combinations
}

fn refused_removal_combinations() -> Vec<Combination> {
    vec![
        (
            "workspace_remove_preview",
            json!({"workspace":"acme","keep":["data"]}),
            "workspace remove -w acme --dry-run --keep data",
        ),
        (
            "workspace_remove_preview",
            json!({"workspace":"acme","forget":true}),
            "workspace remove -w acme --dry-run --forget",
        ),
        (
            "workspace_remove_preview",
            json!({"workspace":"acme","discard_changes":true}),
            "workspace remove -w acme --dry-run --discard-changes",
        ),
        (
            "workspace_remove_preview",
            json!({"workspace":"acme","request_id":REQUEST}),
            "workspace remove -w acme --dry-run --request-id 0123456789abcdef0123456789abcdef",
        ),
        (
            "workspace_remove",
            json!({"workspace":"acme","forget":true,"allow_self_stop":true}),
            "workspace remove -w acme --forget --allow-self-stop",
        ),
    ]
}

fn refused_other_combinations() -> Vec<Combination> {
    vec![
        (
            "process_stop",
            json!({"execution":"e1","request_id":REQUEST}),
            "process stop --execution e1 --request-id 0123456789abcdef0123456789abcdef",
        ),
        (
            "process_stop",
            json!({"workspace":"acme","execution":"e1"}),
            "process stop -w acme --execution e1",
        ),
        (
            "workspace_create",
            json!({"name":"acme","branch":"b","existing_branch":"c"}),
            "workspace create acme --branch b --existing-branch c",
        ),
        (
            "init",
            json!({"local":true,"provider":"git"}),
            "init --local --provider git",
        ),
        (
            "process_logs",
            json!({"workspace":"acme","service":"web","operation":"o1"}),
            "process logs -w acme --service web --operation o1",
        ),
        (
            "process_logs",
            json!({"workspace":"acme"}),
            "process logs -w acme",
        ),
    ]
}

fn accepted_combinations() -> Vec<Combination> {
    vec![
        (
            "workspace_remove_preview",
            json!({"workspace":"acme"}),
            "workspace remove -w acme --dry-run",
        ),
        (
            "workspace_remove",
            json!({"workspace":"acme","keep":["branches","data"]}),
            "workspace remove -w acme --keep branches --keep data",
        ),
        (
            "workspace_remove",
            json!({"workspace":"acme","keep":["checkout"],"forget":false,"no_wait":true}),
            "workspace remove -w acme --keep checkout --no-wait",
        ),
        (
            "workspace_remove",
            json!({"workspace":"acme","forget":true,"request_id":REQUEST}),
            "workspace remove -w acme --forget --request-id 0123456789abcdef0123456789abcdef",
        ),
        (
            "process_stop",
            json!({"workspace":"acme","request_id":REQUEST}),
            "process stop -w acme --request-id 0123456789abcdef0123456789abcdef",
        ),
        (
            "workspace_create",
            json!({"name":"acme","branch":"b","from":"HEAD"}),
            "workspace create acme --branch b --from HEAD",
        ),
        ("init", json!({"provider":"git"}), "init --provider git"),
        (
            "process_logs",
            json!({"workspace":"acme","operation":"o1"}),
            "process logs -w acme --operation o1",
        ),
    ]
}

#[test]
fn checked_compose_stop_requires_an_exact_execution_and_doctor_accepts_it() {
    let catalog = catalog::catalog().unwrap();
    let checked = json!({"execution":REQUEST,"check_replacement":true});
    schema::validate(&catalog.get("process_stop").unwrap().input_schema, &checked).unwrap();
    assert!(matches!(
        commands::command("process_stop", &checked),
        Some(Command::Process {
            command: crate::interface::cli::ProcessCommand::Stop {
                check_replacement: true,
                ..
            }
        })
    ));
    let workspace_stop = json!({"workspace":"acme","check_replacement":true});
    assert!(
        commands::conflict("process_stop", &workspace_stop)
            .unwrap()
            .contains("execution")
    );
    let doctor = json!({"execution":REQUEST});
    schema::validate(&catalog.get("doctor").unwrap().input_schema, &doctor).unwrap();
    assert!(
        matches!(commands::command("doctor", &doctor), Some(Command::Doctor { execution: Some(id) }) if id == REQUEST)
    );
}

#[test]
fn argument_combinations_the_cli_refuses_are_refused_before_any_command() {
    use clap::Parser;
    let catalog = catalog::catalog().unwrap();
    let parses = |line: &str| Cli::try_parse_from(format!("hub {line}").split(' ')).is_ok();
    for (name, arguments, line) in refused_combinations() {
        assert!(!parses(line), "the CLI accepts {line}");
        let validation = schema::validate(&catalog.get(name).unwrap().input_schema, &arguments);
        if name == "workspace_remove_preview" {
            assert!(validation.is_err(), "{name} accepts {arguments}");
            continue;
        }
        validation.unwrap();
        let call = canonic_mcp_kit::tool::preview::normalize(
            catalog::PREVIEWS,
            ToolCall {
                name: name.into(),
                arguments,
                progress_token: None,
            },
        );
        let message = commands::conflict(&call.name, &call.arguments)
            .unwrap_or_else(|| panic!("{name} accepts {}", call.arguments));
        assert!(message.starts_with(&call.name), "{message}");
    }
    for (name, arguments, line) in accepted_combinations() {
        schema::validate(&catalog.get(name).unwrap().input_schema, &arguments).unwrap();
        assert!(parses(line), "the CLI refuses {line}");
        let call = canonic_mcp_kit::tool::preview::normalize(
            catalog::PREVIEWS,
            ToolCall {
                name: name.into(),
                arguments,
                progress_token: None,
            },
        );
        assert_eq!(
            commands::conflict(&call.name, &call.arguments),
            None,
            "{name} {}",
            call.arguments
        );
    }
}

#[test]
fn terminal_fallback_resolves_relative_paths_and_keeps_the_server_root_by_default() {
    let server = Server::new(&Cli {
        root: PathBuf::from("acme workspace"),
        ..cli()
    });
    let arguments = json!({"workspace":"acme"});
    let confirmed = Cli {
        command: commands::command("workspace_data_reset", &arguments).unwrap(),
        root_explicit: true,
        ..server.cli(&json!({}))
    };
    let unavailable = confirmation::decide(
        "workspace_data_reset",
        &arguments,
        Decision::Unavailable,
        &confirmed,
    );
    let cwd = std::env::current_dir().unwrap();
    let expected = format!(
        "hub --project '{}' workspace data-reset -w acme",
        cwd.join("acme workspace").display()
    );
    assert!(
        unavailable["error"]["context"]["message"]
            .as_str()
            .is_some_and(|message| message.contains(&expected)),
        "{unavailable}"
    );
}

#[test]
fn admission_separates_reads_changes_and_owned_executions() {
    let read = admission("workspace_show", &json!({"workspace":"acme"}));
    assert_eq!((read.lane, read.key, read.timeout), (READS, None, None));
    let change = admission("task_note_add", &json!({"workspace":"acme"}));
    assert_eq!(change.lane, CHANGES);
    assert_eq!(change.key.as_deref(), Some("workspace:acme"));
    let run = admission("process_run", &json!({"targets":["web"],"wait_ms":5000}));
    assert_eq!(run.lane, EXECUTIONS);
    assert_eq!(run.timeout, None);
    let operation = admission("operation_show", &json!({"id":"op","wait_ms":5000}));
    assert_eq!(operation.lane, EXECUTIONS);
    assert_eq!(operation.timeout, None);
    assert_eq!(admission("operation_show", &json!({"id":"op"})).lane, READS);
    assert_eq!(admission("lint", &json!({})).lane, READS);
    assert!(catalog::approved_by_default("lint"));
    assert!(matches!(
        commands::command(
            "lint",
            &json!({"paths": ["sources"], "agents": ["agy"], "severity": "warning", "strict": true})
        ),
        Some(Command::Lint(ref args))
            if args.path == [PathBuf::from("sources")]
                && args.agent == ["agy"]
                && args.severity == Some(crate::features::lint::api::SeverityArg::Warning)
                && args.strict
    ));
    let exec = admission("process_exec", &json!({"command":["true"]}));
    assert_eq!(exec.timeout, None);
    // Parked agent waits keep their own workers, away from executions.
    let wait = admission("agent_wait", &json!({"execution":"acme"}));
    assert_eq!((wait.lane, wait.key, wait.timeout), (WAITS, None, None));
    // A removal and its preview can scan large trees. Keep short calls responsive.
    for name in ["workspace_remove", "workspace_remove_preview"] {
        for arguments in [
            json!({"workspace":"acme"}),
            json!({"workspace":"acme","no_wait":true}),
        ] {
            let removal = admission(name, &arguments);
            assert_eq!(removal.lane, EXECUTIONS, "{name} {arguments}");
            assert_eq!(removal.key.as_deref(), Some("workspace:acme"), "{name}");
        }
    }
    // Waiting creations leave the change lane free; no_wait and deferred
    // calls return at once and stay with other changes.
    for name in [
        "workspace_create",
        "workspace_attach",
        "workspace_prepare",
        "workspace_data_reset",
    ] {
        let waiting = admission(name, &json!({"name":"acme","workspace":"acme"}));
        assert_eq!(waiting.lane, EXECUTIONS, "{name}");
        assert_eq!(waiting.key.as_deref(), Some("workspace:acme"), "{name}");
        assert_eq!(waiting.timeout, None, "{name}");
        for quick in [
            json!({"name":"acme","no_wait":true}),
            json!({"name":"acme","deferred":true}),
        ] {
            assert_eq!(admission(name, &quick).lane, CHANGES, "{name} {quick}");
        }
    }
}

pub(super) fn cli() -> Cli {
    Cli {
        root: PathBuf::from("."),
        root_explicit: false,
        config: None,
        agent_config: None,
        json: true,
        command: Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::List {
                page: crate::features::pagination::Arguments::default(),
                removed: false,
                filters: crate::features::task::filter::Filters::default(),
                details: false,
            },
        },
    }
}

#[test]
fn schema_errors_report_expected_format_for_patterns_lengths_and_bounds() {
    let catalog = catalog::catalog().expect("valid catalog");
    for (tool, arguments, expected) in [
        (
            "process_exec",
            json!({"command": ["/bin/pwd"], "request_id": "z".repeat(32)}),
            &[
                "arguments.request_id",
                "^[0-9a-f]{32}$",
                "32 lowercase hex digits",
            ][..],
        ),
        (
            "process_run",
            json!({"targets": ["web"], "request_id": "z".repeat(32)}),
            &[
                "arguments.request_id",
                "^[0-9a-f]{32}$",
                "32 lowercase hex digits",
            ][..],
        ),
        (
            "process_exec",
            json!({"command": ["/bin/pwd"], "request_id": "abc"}),
            &["arguments.request_id", "32 lowercase hex digits"][..],
        ),
        (
            "task_note_add",
            json!({"text": "note", "request_id": "z".repeat(32)}),
            &[
                "arguments.request_id",
                "^[0-9a-f]{32}$",
                "32 lowercase hexadecimal digits",
            ][..],
        ),
        (
            "task_step_add",
            json!({"title": "Step", "if_revision": -1}),
            &["arguments.if_revision", "at least 0"][..],
        ),
    ] {
        let entry = catalog
            .tools()
            .iter()
            .find(|entry| entry.name == tool)
            .unwrap_or_else(|| panic!("missing tool {tool}"));
        let error = schema::validate(&entry.input_schema, &arguments).unwrap_err();
        for needle in expected {
            assert!(
                error.message.contains(needle),
                "{tool}: expected {needle:?} in {:?}",
                error.message
            );
        }
    }

    // Pure-append task tools do not require if_revision; edits/removals still do.
    for optional in ["task_note_add", "task_check_add", "task_step_add"] {
        let entry = catalog.tools().iter().find(|t| t.name == optional).unwrap();
        let required = entry.input_schema["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(!required.contains(&json!("if_revision")), "{optional}");
    }
    for required_tool in ["task_note_update", "task_note_remove", "task_update"] {
        let entry = catalog
            .tools()
            .iter()
            .find(|t| t.name == required_tool)
            .unwrap();
        let required = entry.input_schema["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(required.contains(&json!("if_revision")), "{required_tool}");
    }

    // workspace_list exposes details and branch filters.
    let list = catalog
        .tools()
        .iter()
        .find(|t| t.name == "workspace_list")
        .unwrap();
    assert_eq!(
        list.input_schema["properties"]["details"]["type"],
        "boolean"
    );
    assert_eq!(list.input_schema["properties"]["branch"]["type"], "string");
}

#[test]
fn hosts_with_unavailable_native_forms_fail_fast_with_scoped_terminal_commands() {
    for (name, version, unavailable) in [
        (Some("antigravity-client"), Some("v1.0.0"), true),
        (Some("antigravity-client"), Some("1.0.0"), true),
        (Some("antigravity-client"), Some("1.6.4"), true),
        (Some("antigravity-client"), Some("1.6.5"), false),
        (Some("agy"), Some("1.5.1"), true),
        (Some("antigravity-cli"), Some("1.6.4"), true),
        (Some("gemini-cli"), Some("0.67.0"), true),
        (Some("gemini"), Some("v0.67.0"), true),
        (Some("gemini-cli"), Some("0.73.0"), false),
        (Some("claude-code"), Some("2.0.0"), false),
        (Some("codex"), Some("1.0.0"), false),
        (Some("antigravity-client"), Some("2.0.0"), false),
        (None, Some("1.0.0"), false),
    ] {
        assert_eq!(
            confirmation::native_forms_unavailable(name, version),
            unavailable,
            "{name:?} {version:?}"
        );
    }

    // Batch terminal fallback preserves keep, discard-changes, forget and no-wait.
    let confirmed = Cli {
        root: PathBuf::from("/tmp/acme"),
        root_explicit: true,
        ..cli()
    };
    let prefix = format!(
        "hub --project {}",
        crate::interface::output::shell_quote(
            &std::path::absolute(&confirmed.root)
                .unwrap()
                .to_string_lossy()
        )
    );
    let arguments = json!({
        "workspaces": ["feature-a", "feature-b"],
        "keep": ["record"],
        "discard_changes": true,
        "no_wait": true
    });
    let remove = Cli {
        command: commands::command("workspace_remove", &arguments).unwrap(),
        ..confirmed.clone()
    };
    let result = confirmation::decide(
        "workspace_remove",
        &arguments,
        Decision::Unavailable,
        &remove,
    );
    assert_eq!(result["error"]["code"], "confirmation_unavailable");
    let message = result["error"]["context"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!(
            "`{prefix} workspace remove feature-a feature-b --keep record --discard-changes --no-wait`"
        )),
        "{message}"
    );
}
