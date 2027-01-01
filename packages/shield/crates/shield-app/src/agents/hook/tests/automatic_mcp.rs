//! Native callback regressions with real files and isolated agent homes.
use super::*;
mod copilot;
mod custom_rules;
mod deleted_folder;
mod host_scopes;
mod hub_decisions;

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_host_scope_fixture() {
    host_scopes::check();
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_copilot_fixture() {
    copilot::check();
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn deleted_working_folder_mcp_fixture() {
    deleted_folder::check();
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn hub_tool_decisions_fixture() {
    hub_decisions::check();
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn custom_mcp_rules_fixture() {
    custom_rules::check();
}

fn accept_admin_review(
    context: &review::Context,
    connection: &review::mcp::Connection,
    args: &Value,
    binding: u64,
) -> Value {
    review::mcp::call_with_bound_confirmation(
        context,
        connection,
        "mcp_setup",
        args,
        &|| Ok(()),
        true,
        Some(binding),
    )
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_large_admin_fixture() {
    for mode in ["apply", "decline", "stale", "changed_arguments"] {
        let (_root, mut context) = fixture();
        context.surface = "mcp".into();
        context.agent = Some("codex".into());
        context.connection_id = Some(format!("admin-{mode}"));
        context.confirmed_mcp_forms = true;
        let root = Path::new(&context.project_root);
        let path = root.join(".codex/config.toml");
        let source = format!("# {}\n", "unrelated-setting-α".repeat(4000));
        fs::write(&path, &source).unwrap();
        let connection = review::mcp::Connection::new(format!("admin-{mode}"));
        let args = json!({"agents":["codex"]});
        let (message, binding) =
            review::mcp::admin_confirmation(&context, &connection, "mcp_setup", &args, &|| Ok(()))
                .unwrap()
                .unwrap();
        assert!(
            message.len() < 12_000 && message.contains("Codex"),
            "{message}"
        );
        assert!(!message.contains("unrelated-setting-α"));
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        let foreign = review::mcp::Connection::new("foreign-review".into());
        let mut foreign_context = context.clone();
        foreign_context.connection_id = Some("foreign-review".into());
        let borrowed = accept_admin_review(&foreign_context, &foreign, &args, binding);
        assert!(borrowed["error"].is_object());
        let mut expected = source.clone();
        if mode == "stale" {
            expected.push_str("# concurrent edit\n");
            fs::write(&path, &expected).unwrap();
        }
        if mode == "decline" {
            review::mcp::discard_admin(&connection, binding);
        }
        let submitted = if mode == "changed_arguments" {
            json!({"agents":["claude"]})
        } else {
            args.clone()
        };
        let result = accept_admin_review(&context, &connection, &submitted, binding);
        let actual = fs::read_to_string(&path).unwrap();
        if mode == "apply" {
            assert!(result["error"].is_null(), "{result}");
            assert_ne!(actual, source);
            assert!(actual.contains("unrelated-setting-α"));
        } else {
            assert!(result["error"].is_object(), "{result}");
            assert_eq!(actual, expected);
        }
        assert!(!result.to_string().contains("unrelated-setting-α"));
        assert!(accept_admin_review(&context, &connection, &args, binding)["error"].is_object());
    }
}

#[test]
fn automatic_mcp_matching_callbacks_and_configuration_freshness() {
    for fixture in [
        "automatic_mcp_matching_callbacks_fixture",
        "automatic_mcp_matching_antigravity_fixture",
        "automatic_mcp_matching_copilot_fixture",
        "deleted_working_folder_mcp_fixture",
        "automatic_mcp_explicit_policy_fixture",
        "automatic_mcp_explicit_policy_binding_drift_fixture",
        "claude_accept_edits_leaves_unverified_mcp_allow_to_host_fixture",
        "automatic_mcp_matching_scopes_fixture",
        "automatic_mcp_matching_cost_fixture",
        "automatic_mcp_matching_default_home_fixture",
        "automatic_mcp_matching_review_fixture",
        "automatic_mcp_matching_host_scope_fixture",
        "hub_tool_decisions_fixture",
        "custom_mcp_rules_fixture",
        "automatic_mcp_matching_large_admin_fixture",
        "automatic_mcp_matching_preview_fixture",
        "claude_mcp_follows_the_session_project_after_cd_fixture",
        #[cfg(unix)]
        "claude_mcp_session_project_hub_workspace_fixture",
        #[cfg(unix)]
        "managed_workspace_locations_fixture",
    ] {
        let environment = assert_fs::TempDir::new().unwrap();
        let home = environment.path().join("home");
        let claude = home.join("claude-config");
        let codex = home.join("codex-config");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(&codex).unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                &format!("agents::hook::tests::automatic_mcp::{fixture}"),
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("SHIELD_ISOLATED_HOME", &home)
            .env("TMPDIR", environment.path())
            .env("TMP", environment.path())
            .env("TEMP", environment.path())
            .env("CLAUDE_CONFIG_DIR", &claude)
            .env("CODEX_HOME", &codex);
        if fixture.contains("default_home") {
            command.env_remove("CLAUDE_CONFIG_DIR");
        }
        if fixture.contains("session_project") {
            command.env("CLAUDE_PROJECT_DIR", environment.path().join("project"));
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        if fixture.contains("cost") {
            eprint!("{}", String::from_utf8_lossy(&output.stderr));
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "run by parent with isolated HOME"]
#[expect(
    clippy::too_many_lines,
    reason = "each request observes the same checkout before and after its binding changes"
)]
fn managed_workspace_locations_fixture() {
    use crate::agents::hub_workspace::ManagedRoots;
    use crate::agents::hub_workspace::tests::{register, write_private};
    use std::os::unix::fs::MetadataExt;

    let temp = assert_fs::TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let home = std::env::home_dir().unwrap();
    let (project, checkout, other) = (
        base.join("acme"),
        base.join("workspace"),
        base.join("other"),
    );
    for directory in [&project, &checkout, &other] {
        fs::create_dir(directory).unwrap();
    }
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["structured-rules-v1","argument-rules-v1","location-v1","field-paths-v1","access-paths-v1","requirements-v1"],
    "rules":[
        {"id":"edit","decision":"allow","conditions":{"domain":"file","action":"write"},
         "requirements":{"destination":{"within":{"root":"write"}}},"on_unmet":{"decision":"deny"}},
            {"id":"remove","decision":"allow","conditions":{"domain":"argv","executable":"rm","arguments":{"kind":"any"}}},
        {"id":"gate-add","decision":"allow","conditions":{"domain":"mcp","server":"host:gate","tool":"add"},
         "requirements":{"field_paths":{"/project":{"path":{"within":{"root":"write"}},"absolute":true}}},"on_unmet":{"decision":"ask"}},
            {"id":"gate-docs","decision":"allow","conditions":{"domain":"mcp","server":"host:gate","tool":"docs"},
             "requirements":{"field_paths":{"/project":{"path":{"within":{"root":"write","path":"docs"}},"absolute":true}}},"on_unmet":{"decision":"ask"}},
        {"id":"gate-push","decision":"ask","conditions":{"domain":"mcp","server":"host:gate","tool":"push"}}
    ]});
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: [{id: acme/connector, version: 1.0.0, path: pack.yml}]\nrules: rules.yml\n",
        &[pack()],
        Some(&rules.to_string()),
    )
    .unwrap();
    review::mcp::initialize_fixture(&project, &bundle);
    configure(&project, "claude", "gate", "acme-connector");
    fs::write(
        claude_home().join("settings.json"),
        json!({"enabledMcpjsonServers":["gate"]}).to_string(),
    )
    .unwrap();
    let write = |path: &Path| {
        tool(
            &project,
            "claude",
            "Write",
            &json!({"file_path":path,"content":"acme"}),
        )
    };
    let gate = |name: &str, path: &Path| {
        translate_for(&project, "claude", Event::Before, &serde_json::to_vec(&json!({
            "hook_event_name":"PreToolUse", "cwd":project, "session_id":"acme-workspace",
            "tool_use_id":"acme-gate", "tool_name":format!("mcp__gate__{name}"), "tool_input":{"project":path}
        })).unwrap())
    };
    let link = json!({"version":1,"project":"../acme","project_id":"r","workspace_id":"w"});
    write_private(&checkout.join(".hub/local/workspace.json"), &link);
    write_private(&other.join(".hub/local/workspace.json"), &link);
    assert!(!ManagedRoots::verifies_gate_main(&checkout, &project));
    let file = checkout.join("note.txt");
    assert_eq!(denial_decision(&write(&file)), "deny");
    let registry = register(&home, &project, &[&checkout]);
    assert_eq!(
        denial_decision(&write(&file)),
        "deny",
        "an older record has no location binding"
    );

    let common = project.join(".gate/repos/acme/.git");
    let registration = common.join("worktrees/feature");
    let gitfile = checkout.join(".gate/worktrees-acme/feature/.git");
    let entry = checkout.join(".gate/repos/acme");
    fs::create_dir_all(&registration).unwrap();
    fs::create_dir_all(gitfile.parent().unwrap()).unwrap();
    fs::create_dir_all(entry.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("../worktrees-acme/feature", &entry).unwrap();
    fs::write(&gitfile, format!("gitdir: {}\n", registration.display())).unwrap();
    fs::write(
        registration.join("gitdir"),
        format!("{}\n", gitfile.display()),
    )
    .unwrap();
    fs::write(registration.join("commondir"), "../..\n").unwrap();
    assert!(!ManagedRoots::verifies_gate_main(&checkout, &project));
    let metadata = fs::metadata(&checkout).unwrap();
    let birth = metadata
        .created()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let mut record: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    record["workspaces"][0]["binding"] = json!({"device":metadata.dev(),"inode":metadata.ino(),
        "birth":u64::try_from(birth).unwrap(),"gitfiles":[".gate/repos/acme/.git"]});
    write_private(&registry, &record);

    assert_permitted(&write(&file), "claude");
    let integrate = gate_main_checkout_hook(&checkout);
    assert_eq!(
        denial_decision(&tool(
            &checkout,
            "claude",
            "Write",
            &json!({"file_path":file,"content":"acme"})
        )),
        "deny"
    );
    assert!(ManagedRoots::verifies_gate_main(&checkout, &project));
    assert!(!ManagedRoots::verifies_gate_main(&other, &project));
    assert!(!ManagedRoots::verifies_gate_main(&checkout, &other));
    for (tool, options) in [
        ("rebase", json!({"upstream":"origin/main"})),
        ("merge", json!({"revision":"feature","ff_only":true})),
    ] {
        assert_decision(&integrate(tool, &project, &options), "claude", "allow");
        assert_decision(&integrate(tool, &other, &options), "claude", "ask");
        assert_decision(
            &integrate(tool, Path::new("../acme"), &options),
            "claude",
            "ask",
        );
        assert_decision(
            &integrate(tool, &project.join(".gate"), &options),
            "claude",
            "ask",
        );
        assert_decision(
            &integrate(tool, &checkout.join(".shield"), &options),
            "claude",
            "ask",
        );
    }
    // A pack rule opts read-only tools in; tools without the opt-in still ask.
    let none = json!({});
    for (target, status, ff_preview, merge_preview) in [
        (project.clone(), "allow", "ask", "ask"),
        (checkout.clone(), "allow", "allow", "allow"),
        (other.clone(), "ask", "ask", "ask"),
        (std::path::PathBuf::from("../acme"), "ask", "ask", "ask"),
        (project.join(".gate"), "ask", "ask", "ask"),
        (checkout.join(".shield"), "ask", "ask", "allow"),
    ] {
        assert_decision(&integrate("status", &target, &none), "claude", status);
        let ff = integrate("branch_fast_forward_preview", &target, &none);
        assert_decision(&ff, "claude", ff_preview);
        let preview = integrate("merge_preview", &target, &none);
        assert_decision(&preview, "claude", merge_preview);
    }
    // Only the Gate-bound connection, and only the main checkout's own path.
    let other_status = |target: &Path| integrate("acme_alias__status", target, &none);
    assert_decision(&other_status(&checkout), "claude", "allow");
    assert_decision(&other_status(&project), "claude", "ask");
    std::os::unix::fs::symlink(&project, checkout.join("main")).unwrap();
    let linked = integrate("status", &checkout.join("main"), &none);
    assert_decision(&linked, "claude", "ask");
    fs::remove_file(checkout.join("main")).unwrap();
    for (tool, options, current) in [
        ("merge", json!({"revision":"feature"}), "allow"),
        (
            "merge",
            json!({"revision":"feature","ff_only":false}),
            "allow",
        ),
        (
            "merge",
            json!({"revision":"feature","ff_only":"true"}),
            "allow",
        ),
        ("push", json!({"branch":"feature"}), "allow"),
        (
            "push",
            json!({"branch":"main","force_with_lease":"old"}),
            "ask",
        ),
        (
            "remote_set_url",
            json!({"remote":"origin","url":"https://example.com/new"}),
            "ask",
        ),
    ] {
        assert_decision(&integrate(tool, &project, &options), "claude", "ask");
        assert_decision(&integrate(tool, &checkout, &options), "claude", current);
    }
    fs::set_permissions(
        &registry,
        std::os::unix::fs::PermissionsExt::from_mode(0o644),
    )
    .unwrap();
    assert_decision(&integrate("rebase", &project, &json!({})), "claude", "ask");
    assert_decision(&integrate("status", &project, &none), "claude", "ask");
    write_private(&registry, &record);
    assert_eq!(
        denial_decision(&shell_tool(
            &project,
            "claude",
            &format!("rm -rf '{}'", checkout.display())
        )),
        "deny"
    );
    assert_decision(&gate("add", &checkout), "claude", "allow");
    assert_decision(&gate("push", &checkout), "claude", "ask");
    fs::create_dir(project.join("docs")).unwrap();
    fs::create_dir(other.join("docs")).unwrap();
    std::os::unix::fs::symlink(other.join("docs"), checkout.join("docs")).unwrap();
    assert_decision(&gate("docs", &project.join("docs")), "claude", "allow");
    assert_decision(&gate("docs", &checkout.join("docs")), "claude", "ask");
    assert_decision(&gate("add", &other), "claude", "ask");
    assert_decision(&gate("add", Path::new("../workspace")), "claude", "ask");
    assert_eq!(denial_decision(&write(&other.join("note.txt"))), "deny");
    assert_eq!(
        denial_decision(&write(&checkout.join(".shield/config.yml"))),
        "deny"
    );
    std::os::unix::fs::symlink(&other, checkout.join("escape")).unwrap();
    assert_eq!(
        denial_decision(&write(&checkout.join("escape/note.txt"))),
        "deny"
    );
    let mut forged = link.clone();
    forged["workspace_id"] = json!("different");
    write_private(&checkout.join(".hub/local/workspace.json"), &forged);
    assert_eq!(denial_decision(&write(&file)), "deny");
    write_private(&checkout.join(".hub/local/workspace.json"), &link);
    fs::remove_file(registration.join("gitdir")).unwrap();
    assert!(!ManagedRoots::verifies_gate_main(&checkout, &project));
    assert_decision(&integrate("rebase", &project, &json!({})), "claude", "ask");
    assert_decision(&integrate("status", &project, &none), "claude", "ask");
    assert_eq!(denial_decision(&write(&file)), "deny");
    assert_decision(&gate("add", &checkout), "claude", "ask");

    // Even copied link and provider files cannot re-authorize a replacement.
    fs::rename(&checkout, base.join("removed")).unwrap();
    write_private(&checkout.join(".hub/local/workspace.json"), &link);
    fs::create_dir_all(gitfile.parent().unwrap()).unwrap();
    fs::create_dir_all(entry.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("../worktrees-acme/feature", &entry).unwrap();
    fs::write(&gitfile, format!("gitdir: {}\n", registration.display())).unwrap();
    fs::write(
        registration.join("gitdir"),
        format!("{}\n", gitfile.display()),
    )
    .unwrap();
    assert_eq!(denial_decision(&write(&file)), "deny");
    assert!(!ManagedRoots::verifies_gate_main(&checkout, &project));
}

#[cfg(unix)]
fn gate_main_checkout_hook(checkout: &Path) -> impl Fn(&str, &Path, &Value) -> Value + '_ {
    let condition = json!({"domain":"mcp","server":"gate",
        "tool":{"one_of":["rebase","merge","push","remote_set_url"]}});
    let inside = json!({"within":{"root":"read"}});
    let mut protected = inside.clone();
    protected["exclude"] = json!([{"root":"project","path":".shield"}]);
    let field = |path| json!({"field_paths":{"/project":{"absolute":true,"path":path}}});
    let main_checkout = |path| json!({"field_paths":{"/project":{"absolute":true,"accept":"verified_main_checkout","path":path}}});
    let mut main_excluded = inside.clone();
    main_excluded["exclude"] = json!([{"root":"absolute","path":checkout.with_file_name("acme")}]);
    let read_tool = |id: &str, tool: &str, requirements: Value| {
        json!({"id":id,"decision":"allow","conditions":{"domain":"mcp","server":"gate","tool":tool},
            "requirements":requirements,"on_unmet":{"decision":"ask"}})
    };
    let pack = json!({
        "schema_version":2,"kind":"pack","id":"canonic/gate","version":"1.0.0",
        "description":"Gate scope fixture","license":"MIT","maintainers":["Acme"],
        "engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","mcp-integrations-v1","requirements-v1",
            "location-v1","access-paths-v1","field-paths-v1","preconditions-v1",
            "field-path-main-checkout-v1"],
        "mcp_integrations":{"gate":{"transport":"stdio","fields":{
            "/command":{"text":"gate"},"/args":{"exact":["mcp","serve"]}}},
            "acme":{"transport":"stdio","fields":{
            "/command":{"text":"acme"},"/args":{"exact":["mcp","serve"]}}}},
        "preconditions":[
            {"id":"mcp-project","conditions":condition,"requires_any":[field(inside.clone())],"on_unmet":{"decision":"ask"}},
            {"id":"mcp-project-protected","conditions":condition,"requires_any":[field(protected.clone()),
                field(json!({"outside":{"root":"read"}}))],"on_unmet":{"decision":"ask"}}
        ],
        "rules":[
            {"id":"mcp-rebase","decision":"allow","conditions":{"domain":"mcp","server":"gate","tool":"rebase"}},
            {"id":"mcp-merge","decision":"allow","conditions":{"domain":"mcp","server":"gate","tool":"merge"}},
            {"id":"mcp-push","decision":"allow","conditions":{"domain":"mcp","server":"gate","tool":"push"},
                "requirements":{"fields":{"/branch":{"text":"feature"}}},"on_unmet":{"decision":"ask"}},
            {"id":"mcp-remote-set-url","decision":"ask","conditions":{"domain":"mcp","server":"gate","tool":"remote_set_url"}},
            read_tool("mcp-status", "status", main_checkout(protected.clone())),
            read_tool("mcp-ff-preview", "branch_fast_forward_preview", field(protected)),
            read_tool("mcp-merge-preview", "merge_preview", main_checkout(main_excluded)),
            // The same opt-in on a server outside the Gate integration proves nothing.
            {"id":"acme-status","decision":"allow","conditions":{"domain":"mcp","server":"acme","tool":"status"},
                "requirements":main_checkout(inside),"on_unmet":{"decision":"ask"}}
        ]
    });
    let checkout_rules = crate::policy::rules::document(&[
        json!({"id":"checkout-deny","decision":"deny","conditions":{"domain":"file","action":"write"}}),
    ]).unwrap();
    let bundle = Bundle::capture(
        "schema_version: 1\npacks: [{id: canonic/gate, version: 1.0.0, path: pack.yml}]\nrules: rules.yml\n",
        &[pack.to_string()],
        Some(&checkout_rules.to_string()),
    )
    .unwrap();
    review::mcp::initialize_fixture(checkout, &bundle);
    fs::write(
        checkout.join(".mcp.json"),
        json!({"mcpServers":{
            "gate_alias":{"command":"gate","args":["mcp","serve"]},
            "acme_alias":{"command":"acme","args":["mcp","serve"]}}})
        .to_string(),
    )
    .unwrap();
    fs::write(
        claude_home().join("settings.json"),
        json!({"enabledMcpjsonServers":["gate","gate_alias","acme_alias"]}).to_string(),
    )
    .unwrap();
    // `tool` names a Gate tool, or `<alias>__<tool>` for another server.
    move |tool, target, options| {
        let mut arguments = options.clone();
        arguments["project"] = json!(target);
        let tool = if tool.contains("__") {
            tool.to_owned()
        } else {
            format!("gate_alias__{tool}")
        };
        translate_for(
            checkout,
            "claude",
            Event::Before,
            &serde_json::to_vec(&json!({
                "hook_event_name":"PreToolUse","cwd":checkout,"session_id":"acme-workspace",
                "tool_use_id":"acme-gate","tool_name":format!("mcp__{tool}"),
                "tool_input":arguments
            }))
            .unwrap(),
        )
    }
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_preview_fixture() {
    let custom = json!({"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1"],"rules":[
        {"id":"configured-alias","decision":"allow",
            "conditions":{"domain":"mcp","server":"acme","tool":"alias_status"}},
        {"id":"policy-server","decision":"allow",
            "conditions":{"domain":"mcp","server":"host:acme","tool":"custom_status"}}
    ]});
    let (_root, mut context) = configured_alias_fixture(None, Some(&custom.to_string()), 1);
    let root = Path::new(&context.project_root).to_path_buf();
    let preview = |context: &review::Context, server: &str, tool: &str, query: &str| {
        let args = json!({"input":{"kind":"mcp","server":server,"tool":tool,
            "arguments":{"query":query},"original_input":{}},"context":{"cwd":root}});
        review::mcp::call(
            context,
            &review::mcp::Connection::new("automatic-preview".into()),
            "policy_evaluate",
            &args,
            &|| Ok(()),
        )["data"]
            .clone()
    };
    for (agent, settings, other) in [
        ("claude", ".mcp.json", "codex"),
        ("codex", ".codex/config.toml", "claude"),
    ] {
        configure(&root, agent, "acme", "acme-connector");
        context.agent = Some(agent.into());
        for (tool, query, expected) in [
            ("docs_search", "rename", "allow"),
            ("docs_search", "other", "deny"),
            ("delete", "", "deny"),
            ("review", "", "ask"),
            ("alias_status", "", "ask"),
            ("custom_status", "", "allow"),
        ] {
            assert_decision(&call(&root, agent, "acme", tool, query), agent, expected);
            let data = preview(&context, "acme", tool, query);
            assert_eq!(data["decision"], expected, "{agent} {tool}: {data}");
            assert_eq!(data["mcp_match"]["alias"], "acme");
            assert_eq!(data["mcp_match"]["server"], "host:acme");
            assert_eq!(data["mcp_match"]["matches"][0]["integration"], "connector");
        }
        // A server the agent did not configure, or another agent's settings,
        // gains no pack rules.
        assert!(preview(&context, "other", "docs_search", "rename")["mcp_match"].is_null());
        context.agent = Some(other.into());
        fs::remove_file(root.join(settings)).unwrap();
        let data = preview(&context, "acme", "docs_search", "rename");
        assert!(data["mcp_match"].is_null(), "{agent}: {data}");
        assert_ne!(data["decision"], "allow");
    }
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_review_fixture() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        let path = if agent == "codex" {
            root.join(".codex/config.toml")
        } else {
            root.join(".mcp.json")
        };
        let malformed_entry = if agent == "codex" {
            "[mcp_servers.broken]\ncommand = 42\n".to_owned()
        } else {
            json!({"mcpServers":{"broken":{"command":42}}}).to_string()
        };
        fs::write(&path, malformed_entry).unwrap();
        assert_eq!(
            call(root, agent, "external", "docs_search", "rename"),
            json!({})
        );
        for broken_file in ["{".to_owned(), " ".repeat(1024 * 1024 + 1)] {
            fs::write(&path, broken_file).unwrap();
            wrong_project_before_discovery(root, agent);
            assert_decision(
                &call(root, agent, "external", "docs_search", "rename"),
                agent,
                "deny",
            );
            let status = review::mcp::call(
                &context,
                &review::mcp::Connection::new("discovery-failure".into()),
                "status",
                &json!({}),
                &|| Ok(()),
            );
            assert_eq!(
                status["data"]["coverage"]["repair_needed"], true,
                "{status}"
            );
            assert!(
                !status["data"]["coverage"]["diagnostics"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "{status}"
            );
        }
        fs::remove_file(path).unwrap();
    }
    claude_semantic_scope_checks(&context);
}

fn wrong_project_before_discovery(root: &Path, agent: &str) {
    use crate::enforcement::protocol::{NativeApproval, NativeContext, evaluate_native};
    let input = json!({"protocol_version":1,"request_id":"wrong-project",
        "expected_project_id":"another-project","cwd":root,
        "operation":{"kind":"mcp","alias":"external","tool":"docs_search","arguments":{"query":"rename"}}});
    let native = NativeContext {
        integration: agent,
        event: Event::Before,
        approval: NativeApproval::Fallback,
        session_mode: crate::review::session_modes::Mode::Default,
        context_complete: true,
        working_files: None,
    };
    let (result, code) = evaluate_native(
        root,
        &serde_json::to_vec(&input).unwrap(),
        &json!({}),
        native,
        None,
        &|_| {},
    );
    assert_eq!(code, 2, "{result}");
    assert_eq!(result["code"], "project-changed", "{result}");
}

#[test]
#[ignore = "run by parent with isolated HOME and CLAUDE_PROJECT_DIR"]
fn claude_mcp_follows_the_session_project_after_cd_fixture() {
    let session = std::path::PathBuf::from(std::env::var_os("CLAUDE_PROJECT_DIR").unwrap());
    let sibling = session.with_file_name("project-feature");
    fs::create_dir_all(&session).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    // A sibling worktree the project grants, as Hub and Gate checkouts are.
    let config = json!({"schema_version":1,
        "packs":[{"id":"acme/connector","version":"1.0.0","path":"pack.yml"}],
        "access_paths":{"write":[sibling.canonicalize().unwrap()]}});
    let context = configure_project(&session, &config, None);
    let root = Path::new(&context.project_root);
    configure(root, "claude", "acme", "acme-connector");
    // Claude loaded its MCP servers from the session project; the agent's
    // later `cd` into that worktree changes nothing.
    for cwd in [root, sibling.as_path()] {
        let reply = call_at(root, cwd, "claude", "acme", "docs_search", "rename");
        assert_decision(&reply, "claude", "allow");
        let reply = call_at(root, cwd, "claude", "acme", "delete", "rename");
        assert_decision(&reply, "claude", "deny");
    }
    // A folder the project doesn't grant still leaves the permitted context.
    let outside = assert_fs::TempDir::new().unwrap();
    let reply = call_at(
        root,
        outside.path(),
        "claude",
        "acme",
        "docs_search",
        "rename",
    );
    assert_decision(&reply, "claude", "deny");
    assert!(reply.to_string().contains("permitted context"), "{reply}");
}

#[cfg(unix)]
#[test]
#[ignore = "run by parent with isolated HOME and CLAUDE_PROJECT_DIR"]
fn claude_mcp_session_project_hub_workspace_fixture() {
    use shield_policy::hub_workspace::fixtures;
    let session = std::path::PathBuf::from(std::env::var_os("CLAUDE_PROJECT_DIR").unwrap());
    fs::create_dir_all(session.join(".git")).unwrap();
    let session = session.canonicalize().unwrap();
    // No `access_paths`: Hub's own record is what makes its checkout part of the project.
    let config = json!({"schema_version":1,
        "packs":[{"id":"acme/connector","version":"1.0.0","path":"pack.yml"}]});
    let context = configure_project(&session, &config, None);
    let root = Path::new(&context.project_root);
    configure(root, "claude", "acme", "acme-connector");
    let workspace = session.with_file_name("project-feature");
    let unrecorded = session.with_file_name("project-other");
    let entry = fixtures::checkout(&session, &workspace);
    let _ = fixtures::checkout(&session, &unrecorded);
    let home = std::env::home_dir().unwrap().canonicalize().unwrap();
    fixtures::register(&home, &session, &[&entry]);
    for cwd in [root, workspace.as_path()] {
        let reply = call_at(root, cwd, "claude", "acme", "docs_search", "rename");
        assert_decision(&reply, "claude", "allow");
        let reply = call_at(root, cwd, "claude", "acme", "delete", "rename");
        assert_decision(&reply, "claude", "deny");
    }
    // A checkout Hub doesn't list is outside the project, even with the same link.
    let reply = call_at(root, &unrecorded, "claude", "acme", "docs_search", "rename");
    assert_decision(&reply, "claude", "deny");
}

/// Without the host's session project, the working directory is the only
/// evidence of it, and the refusal says how to recover.
fn claude_cwd_without_session_project(root: &Path) {
    configure(root, "claude", "acme", "acme-connector");
    let outside = assert_fs::TempDir::new().unwrap();
    let reply = call_at(
        root,
        outside.path(),
        "claude",
        "acme",
        "docs_search",
        "rename",
    );
    assert_decision(&reply, "claude", "deny");
    let text = reply.to_string();
    assert!(
        text.contains("Change back to the project folder"),
        "{reply}"
    );
    // Doctor can't see a working directory, so the refusal doesn't send the agent there.
    assert!(!text.contains("doctor"), "{reply}");
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "allow",
    );
}

fn claude_semantic_scope_checks(context: &review::Context) {
    let root = Path::new(&context.project_root);
    claude_cwd_without_session_project(root);
    let user = std::path::PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
        .join(".claude.json");
    fs::write(
        &user,
        json!({"history":"x".repeat(1024 * 1024)}).to_string(),
    )
    .unwrap();
    assert_decision(
        &call(root, "claude", "external", "docs_search", "rename"),
        "claude",
        "deny",
    );
    let mut state = json!({"numStartups":1,"projects":{
        context.project_root.clone(): {"history":["old"],"disabledMcpServers":[]},
        root.join("another-project").to_str().unwrap(): {"mcpServers":{"other":{"command":"other"}}}
    }});
    fs::write(&user, state.to_string()).unwrap();
    let observation = find("claude")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    state["numStartups"] = json!(2);
    state["tips"] = json!(["new tip"]);
    state["projects"][&context.project_root]["history"] = json!(["new"]);
    state["projects"][root.join("another-project").to_str().unwrap()]["mcpServers"] = json!({});
    fs::write(&user, serde_json::to_string_pretty(&state).unwrap()).unwrap();
    assert!(
        observation.verify().is_ok(),
        "non-MCP state must not invalidate the observation"
    );
    for key in ["disabledMcpServers", "disabledMcpjsonServers"] {
        state["projects"][&context.project_root][key] = json!(["acme"]);
        fs::write(&user, state.to_string()).unwrap();
        assert!(
            observation.verify().is_err(),
            "disabled state must invalidate the observation"
        );
        assert_decision(
            &call(root, "claude", "acme", "docs_search", "rename"),
            "claude",
            "deny",
        );
        let disabled = find("claude")
            .unwrap()
            .discover_mcp(root, root)
            .unwrap()
            .unwrap();
        assert!(
            disabled
                .connections(&std::collections::BTreeMap::new(), "claude")
                .is_empty(),
            "disabled servers cannot satisfy other integrations' preconditions"
        );
        let status = review::mcp::call(
            context,
            &review::mcp::Connection::new("disabled-project".into()),
            "status",
            &json!({}),
            &|| Ok(()),
        );
        let rows = status["data"]["coverage"]["mcp_connections"]
            .as_array()
            .unwrap();
        assert!(
            !rows.iter().any(|row| row["agent"] == "claude"
                && row["alias"] == "acme"
                && row["configuration"] == "matched pack criteria"),
            "{status}"
        );
        state["projects"][&context.project_root][key] = json!([]);
    }
    fs::write(&user, state.to_string()).unwrap();
    assert!(observation.verify().is_ok());
    state["projects"][&context.project_root]["mcpServers"] = json!({"acme":{"command":"another"}});
    fs::write(&user, state.to_string()).unwrap();
    assert!(
        observation.verify().is_err(),
        "a new competing alias must invalidate the observation"
    );
    fs::remove_file(user).unwrap();
    configure(root, "claude", "acme", "another-connector");
    assert!(
        observation.verify().is_err(),
        "transport edits must invalidate the observation"
    );
}

#[test]
#[ignore = "run by parent with isolated HOME and no Claude configuration override"]
fn automatic_mcp_matching_default_home_fixture() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(
        home.join(".claude.json"),
        json!({"mcpServers":{"acme":{"command":"acme-connector","args":["mcp","serve"]}}})
            .to_string(),
    )
    .unwrap();
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "allow",
    );
    let settings = home.join(".claude/settings.json");
    let disabled = json!({"disabledMcpServers":["acme"]}).to_string();
    fs::write(&settings, &disabled).unwrap();
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "deny",
    );
    assert_eq!(fs::read_to_string(settings).unwrap(), disabled);
}

fn pack() -> String {
    json!({"schema_version":2,"kind":"pack","id":"acme/connector","version":"1.0.0",
        "description":"Acme permissions","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","mcp-integrations-v1","regex-v1","requirements-v1"],
        "mcp_integrations":{"connector":{"transport":"stdio","fields":{
            "/command":{"text":{"regex":"acme-connector|/opt/acme/bin/acme-connector"}},
            "/args":{"exact":["mcp","serve"]}}},
            "remote":{"transport":"http","fields":{"/url":{"text":"https://cloud.example.com/mcp"}}}},
        "rules":[
            {"id":"docs","decision":"allow",
                "conditions":{"domain":"mcp","server":{"one_of":["connector","remote"]},"tool":"docs_search"},
                "requirements":{"fields":{"/query":{"text":"rename"}}},"on_unmet":{"decision":"deny"}},
            {"id":"delete","decision":"deny","conditions":{"domain":"mcp","server":{"one_of":["connector","remote"]},"tool":"delete"}},
            {"id":"review","decision":"ask","conditions":{"domain":"mcp","server":{"one_of":["connector","remote"]},"tool":"review"}}
        ]}).to_string()
}

fn fixture() -> (assert_fs::TempDir, review::Context) {
    configured_fixture(false)
}

fn configured_fixture(managed: bool) -> (assert_fs::TempDir, review::Context) {
    configured_alias_fixture(managed.then_some("acme"), None, 1)
}

fn configured_alias_fixture(
    managed: Option<&str>,
    custom: Option<&str>,
    schema_version: u8,
) -> (assert_fs::TempDir, review::Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let mut config = json!({"schema_version":schema_version,"packs":[{"id":"acme/connector","version":"1.0.0","path":"pack.yml"}]});
    if let Some(alias) = managed {
        config["mcp"] = json!({"stable":{"transport":{"type":"stdio","command":"acme-connector","args":["mcp","serve"]},"agents":{"codex":alias},"packs":{"acme/connector":"connector"}}});
    }
    if custom.is_some() {
        config["rules"] = json!("rules.yml");
    }
    let context = configure_project(root.path(), &config, custom);
    (root, context)
}

fn configure_project(root: &Path, config: &Value, custom: Option<&str>) -> review::Context {
    let packs = if config["packs"].as_array().is_some_and(Vec::is_empty) {
        vec![]
    } else {
        vec![pack()]
    };
    configure_project_with(root, config, &packs, custom)
}

fn configure_project_with(
    root: &Path,
    config: &Value,
    packs: &[String],
    custom: Option<&str>,
) -> review::Context {
    fs::create_dir_all(root.join(".codex")).unwrap();
    let context = review::mcp::initialize_fixture(
        root,
        &Bundle::capture(&config.to_string(), packs, custom).unwrap(),
    );
    trust_codex(Path::new(&context.project_root), "trusted");
    let settings = claude_home().join("settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        settings,
        json!({"enableAllProjectMcpServers":true}).to_string(),
    )
    .unwrap();
    context
}

fn claude_home() -> std::path::PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map_or_else(
        || std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join(".claude"),
        std::path::PathBuf::from,
    )
}

fn trust_codex(root: &Path, level: &str) {
    let path =
        std::path::PathBuf::from(std::env::var_os("CODEX_HOME").unwrap()).join("config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut doc = fs::read_to_string(&path)
        .unwrap_or_default()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    doc["projects"][root.to_str().unwrap()]["trust_level"] = toml_edit::value(level);
    fs::write(path, doc.to_string()).unwrap();
}

fn configure(root: &Path, agent: &str, alias: &str, command: &str) -> (std::path::PathBuf, String) {
    let (path, text) = if agent == "codex" {
        (
            root.join(".codex/config.toml"),
            format!(
                "[mcp_servers.{alias}]\ncommand = {command:?}\nargs = [\"mcp\", \"serve\"]\ndefault_tools_approval_mode = \"prompt\"\n[mcp_servers.{alias}.tools.acme_docs_search]\napproval_mode = \"approve\"\n"
            ),
        )
    } else {
        (
            root.join(".mcp.json"),
            json!({"mcpServers":{alias:{"command":command,"args":["mcp","serve"]}}}).to_string(),
        )
    };
    fs::write(&path, &text).unwrap();
    (path, text)
}

fn call(root: &Path, agent: &str, alias: &str, tool: &str, query: &str) -> Value {
    call_at(root, root, agent, alias, tool, query)
}

fn call_at(root: &Path, cwd: &Path, agent: &str, alias: &str, tool: &str, query: &str) -> Value {
    let namespace = if agent == "codex" {
        alias.replace('-', "_")
    } else {
        alias.into()
    };
    let event = if agent == "codex" {
        "PermissionRequest"
    } else {
        "PreToolUse"
    };
    translate_for(root, agent, if agent == "codex" { Event::Permission } else { Event::Before }, &serde_json::to_vec(&json!({"hook_event_name":event,
        "cwd":cwd,"session_id":"acme-session","tool_use_id":"acme-call","tool_name":format!("mcp__{namespace}__{tool}"),
        "tool_input":{"query":query}})).unwrap())
}

fn assert_decision(value: &Value, agent: &str, expected: &str) {
    if agent == "codex" {
        if expected == "ask" {
            assert_eq!(value, &json!({}));
        } else {
            assert_eq!(
                value["hookSpecificOutput"]["decision"]["behavior"], expected,
                "{value}"
            );
        }
    } else {
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], expected,
            "{value}"
        );
    }
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn claude_accept_edits_leaves_unverified_mcp_allow_to_host_fixture() {
    let (_folder, context) = configured_alias_fixture(None, None, 2);
    let root = Path::new(&context.project_root);
    configure(root, "claude", "acme", "another-connector");
    let adapter = find("claude").unwrap();
    let mut base = json!({"hook_event_name":"PreToolUse","permission_mode":"acceptEdits", "cwd":root,
        "session_id":"acme-session","tool_use_id":"acme-before-edit","tool_name":"mcp__acme__docs_search",
        "mcp_server":{"name":"acme","source":"project"},"tool_input":{"query":"rename"}});
    let reply = |input: &Value| {
        super::super::translate_hook(
            root,
            adapter,
            &serde_json::to_vec(input).unwrap(),
            Event::Before,
            &|key| (key == "CLAUDE_PROJECT_DIR").then(|| root.as_os_str().to_owned()),
            &crate::diagnostics::Log::disabled(),
        )
    };
    assert_eq!(reply(&base), json!({}));
    // The running session can retain its original transport while the project
    // file changes. Its alias, scope and session folder are still the same.
    let (configuration, original) = configure(root, "claude", "acme", "acme-connector");
    base["tool_use_id"] = json!("acme-after-edit");
    assert_eq!(reply(&base), json!({}));
    let history = review::mcp::shown_history(&context, json!({}));
    let entry = &history[0];
    assert_eq!(entry["provenance"]["tool_use_id"], "acme-after-edit");
    assert_eq!(entry["code"], "policy-allow");
    let mut ask = base.clone();
    ask["tool_use_id"] = json!("acme-ask");
    ask["tool_name"] = json!("mcp__acme__review");
    assert_decision(&reply(&ask), "claude", "ask");
    let mut deny = base.clone();
    deny["tool_use_id"] = json!("acme-deny");
    deny["tool_input"]["query"] = json!("outside");
    assert_decision(&reply(&deny), "claude", "deny");
    assert_eq!(fs::read_to_string(&configuration).unwrap(), original);
}

fn http_checks(root: &Path, agent: &str) {
    for url in [
        "https://cloud.example.com/mcp",
        "https://other.example.com/mcp",
    ] {
        let (path, source) = if agent == "codex" {
            (
                root.join(".codex/config.toml"),
                format!(
                    "[mcp_servers.remote_alias]\nurl = {url:?}\ndefault_tools_approval_mode = 'prompt'\n"
                ),
            )
        } else {
            (
                root.join(".mcp.json"),
                json!({"mcpServers":{"remote_alias":{"type":"http","url":url}}}).to_string(),
            )
        };
        fs::write(&path, &source).unwrap();
        let result = call(root, agent, "remote_alias", "docs_search", "rename");
        if url == "https://cloud.example.com/mcp" {
            assert_decision(&result, agent, "allow");
            assert_decision(
                &call(root, agent, "remote_alias", "delete", "rename"),
                agent,
                "deny",
            );
        } else {
            assert_eq!(result, json!({}), "{result}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        fs::remove_file(path).unwrap();
    }
    let (path, unsupported) = if agent == "codex" {
        (root.join(".codex/config.toml"), "[mcp_servers.remote_alias]\nurl = 'https://cloud.example.com/mcp'\nhttp_headers = { X_Acme = 'fixture-header' }\n".to_owned())
    } else {
        (root.join(".mcp.json"), json!({"mcpServers":{"remote_alias":{"type":"http","url":"https://cloud.example.com/mcp","headers":{"X-Acme":"fixture-header"}}}}).to_string())
    };
    fs::write(&path, &unsupported).unwrap();
    assert_eq!(
        call(root, agent, "remote_alias", "docs_search", "rename"),
        json!({}),
        "unsupported transport must retain host permissions"
    );
    fs::write(&path, "{").unwrap();
    assert_decision(
        &call(root, agent, "remote_alias", "docs_search", "rename"),
        agent,
        "deny",
    );
    fs::remove_file(path).unwrap();
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_callbacks_fixture() {
    {
        let (_root, context) = fixture();
        let root = Path::new(&context.project_root);
        for agent in ["claude", "codex"] {
            http_checks(root, agent);
            for alias in ["acme_first", "renamed_connector", "1password-mcp"] {
                let (path, before) = configure(root, agent, alias, "acme-connector");
                let expected = "allow";
                assert_decision(
                    &call(root, agent, alias, "docs_search", "rename"),
                    agent,
                    expected,
                );
                let status = review::mcp::call(
                    &context,
                    &review::mcp::Connection::new("automatic-status".into()),
                    "status",
                    &json!({}),
                    &|| Ok(()),
                );
                let rows = status["data"]["coverage"]["mcp_connections"]
                    .as_array()
                    .unwrap();
                assert!(
                    rows.iter().any(|row| row["agent"] == agent
                        && row["alias"] == alias
                        && row["matching"] == "unchecked"
                        && row["configuration"] == "policy matching checked on interception"),
                    "{status}"
                );
                assert_decision(
                    &call(root, agent, alias, "docs_search", "outside"),
                    agent,
                    "deny",
                );
                assert_decision(&call(root, agent, alias, "delete", "rename"), agent, "deny");
                assert_decision(&call(root, agent, alias, "review", "rename"), agent, "ask");
                assert_decision(
                    &call(root, agent, alias, "unknown_tool", "rename"),
                    agent,
                    "ask",
                );
                assert_eq!(fs::read_to_string(&path).unwrap(), before);
                let history = json!(review::mcp::shown_history(&context, json!({}))).to_string();
                assert!(!history.contains("connection_digest"), "{history}");
                assert!(!history.contains("_mcp_binding"), "{history}");
                // The same name cannot authorize a different executable.
                configure(root, agent, alias, "another-connector");
                assert_eq!(call(root, agent, alias, "docs_search", "rename"), json!({}));
                // A supported absolute executable path uses the pack predicate.
                configure(root, agent, alias, "/opt/acme/bin/acme-connector");
                assert_decision(
                    &call(root, agent, alias, "docs_search", "rename"),
                    agent,
                    expected,
                );
                fs::remove_file(&path).unwrap();
                assert_eq!(call(root, agent, alias, "docs_search", "rename"), json!({}));
            }
        }
    }
}

/// The `PreToolUse` payload Antigravity CLI 1.6.0 sends for an MCP call, as
/// captured on macOS, with neutral paths and values.
fn antigravity_call(root: &Path, workspaces: &[&Path], tool: &str, query: &str) -> Value {
    antigravity_event(
        root,
        workspaces,
        "PreToolUse",
        "call_1290129823439798319",
        tool,
        query,
    )
}

fn antigravity_event(
    root: &Path,
    workspaces: &[&Path],
    event_name: &str,
    tool_id: &str,
    tool: &str,
    query: &str,
) -> Value {
    let brain = root.join(".agy-brain/acme-conversation");
    let event = find("agy").unwrap().event(event_name).unwrap();
    let payload = json!({
        "artifactDirectoryPath": brain,
        "conversationId": "acme-conversation",
        "cwd": root,
        "hookEventName": event_name,
        "lastUserInput": "Search the Acme docs once.",
        "modelName": "acme-model",
        "rootConversationId": "acme-conversation",
        "stepIdx": 4,
        "toolCall": {
            "args": {"Arguments": {"query": query}, "ServerName": "acme", "ToolName": tool},
            "id": tool_id,
            "name": "call_mcp_tool",
        },
        "transcriptPath": brain.join(".system_generated/logs/transcript_full.jsonl"),
        "workspacePaths": workspaces,
    });
    translate_for(root, "agy", event, &serde_json::to_vec(&payload).unwrap())
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_antigravity_fixture() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    // Antigravity's own prompt stays in charge of a server Shield cannot match.
    let keeps_host_prompt = || {
        assert_eq!(
            antigravity_call(root, &[root], "docs_search", "rename"),
            json!({"decision":"allow"})
        );
    };
    let decision =
        |tool: &str, query: &str| antigravity_call(root, &[root], tool, query)["decision"].clone();
    let write = |path: &Path, servers: Value| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, json!({"mcpServers": servers}).to_string()).unwrap();
    };
    let connector = json!({"acme":{"command":"acme-connector","args":["mcp","serve"]}});
    let project = root.join(".agents/mcp_config.json");
    let user = std::env::home_dir()
        .unwrap()
        .join(".gemini/config/mcp_config.json");

    keeps_host_prompt();
    write(&project, connector.clone());
    assert_eq!(decision("docs_search", "rename"), "auto_approve");
    let history = json!(review::mcp::shown_history(&context, json!({})));
    let entry = &history[0];
    assert_eq!(entry["provenance"]["agent"], "agy", "{history}");
    assert_eq!(entry["code"], "policy-allow", "{history}");
    assert_eq!(decision("docs_search", "outside"), "deny");
    assert_eq!(decision("delete", "rename"), "deny");
    assert_eq!(decision("review", "rename"), "force_ask");
    assert_eq!(decision("unknown_tool", "rename"), "force_ask");
    // A second workspace's MCP file is not observed, so it could redefine the
    // alias: the call stays with Antigravity's prompt.
    let other = root.join("acme-other");
    fs::create_dir_all(&other).unwrap();
    assert_eq!(
        antigravity_call(root, &[root, &other], "docs_search", "rename"),
        json!({"decision":"allow"})
    );

    // The same name cannot authorize a different executable.
    write(
        &project,
        json!({"acme":{"command":"another-connector","args":["mcp","serve"]}}),
    );
    keeps_host_prompt();
    // Settings Shield cannot identify leave the server to Antigravity.
    write(
        &project,
        json!({"acme":{"serverUrl":"https://cloud.example.com/mcp","headers":{"X-Acme":"fixture-header"}}}),
    );
    keeps_host_prompt();
    write(
        &project,
        json!({"acme":{"serverUrl":"https://cloud.example.com/mcp"}}),
    );
    assert_eq!(decision("docs_search", "rename"), "auto_approve");
    write(
        &project,
        json!({"acme":{"url":"https://cloud.example.com/mcp"}}),
    );
    assert_eq!(
        decision("docs_search", "rename"),
        "auto_approve",
        "legacy url"
    );
    write(
        &project,
        json!({"acme":{"command":"acme-connector","args":["mcp","serve"],"disabled":"yes"}}),
    );
    assert_eq!(
        decision("docs_search", "rename"),
        "deny",
        "malformed disabled"
    );
    // A disabled server or a malformed file borrows no allowance.
    write(
        &project,
        json!({"acme":{"command":"acme-connector","args":["mcp","serve"],"disabled":true}}),
    );
    assert_eq!(decision("docs_search", "rename"), "deny");
    fs::write(&project, "{").unwrap();
    assert_eq!(decision("docs_search", "rename"), "deny");

    // The user scope counts too; Antigravity's empty user file holds no servers.
    write(&project, connector.clone());
    fs::create_dir_all(user.parent().unwrap()).unwrap();
    fs::write(&user, "").unwrap();
    assert_eq!(decision("docs_search", "rename"), "auto_approve");
    let agy = super::find("agy").unwrap();
    assert!(
        agy.check_mcp_scopes(root, root, "acme").is_ok(),
        "empty user file"
    );
    write(&user, connector.clone());
    assert_eq!(
        decision("docs_search", "rename"),
        "deny",
        "duplicate scopes"
    );
    assert!(
        agy.check_mcp_scopes(root, root, "acme").is_err(),
        "shadowed alias"
    );
    fs::remove_file(&project).unwrap();
    assert_eq!(decision("docs_search", "rename"), "auto_approve");
    fs::remove_file(&user).unwrap();
    keeps_host_prompt();
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_explicit_policy_fixture() {
    let (_root, context) = configured_alias_fixture(None, None, 2);
    let root = Path::new(&context.project_root);
    assert!(review::uses_explicit_policy(root));
    let agent = "codex";
    let alias = "acme";
    configure(root, agent, alias, "acme-connector");
    configure(root, "claude", alias, "acme-connector");
    fs::write(root.join("acme.png"), []).unwrap();
    assert_eq!(
        super::permission(root, "view_image", json!({"path":"acme.png"})),
        json!({}),
    );
    assert_eq!(
        super::tool(
            root,
            agent,
            "mcp__acme__docs_search",
            &json!({"query":"rename"})
        ),
        json!({}),
    );
    assert_eq!(
        call(root, "claude", alias, "docs_search", "rename"),
        json!({})
    );
    assert_eq!(
        call(root, agent, alias, "docs_search", "rename"),
        json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}),
    );
    for (tool, decision) in [
        ("review", "ask"),
        ("delete", "deny"),
        ("unknown_tool", "ask"),
    ] {
        assert_decision(&call(root, agent, alias, tool, "rename"), agent, decision);
    }
    configure(root, agent, alias, "another-connector");
    assert_eq!(call(root, agent, alias, "docs_search", "rename"), json!({}));

    let servers = root.join(".agents/mcp_config.json");
    let connector = |command: &str| {
        json!({"mcpServers":{"acme":{"command":command,"args":["mcp","serve"]}}}).to_string()
    };
    fs::create_dir_all(servers.parent().unwrap()).unwrap();
    fs::write(&servers, connector("acme-connector")).unwrap();
    let antigravity = |tool: &str| antigravity_call(root, &[root], tool, "rename");
    for (tool, decision) in [
        ("docs_search", "auto_approve"),
        ("review", "force_ask"),
        ("delete", "deny"),
    ] {
        assert_eq!(antigravity(tool)["decision"], decision, "{tool}");
    }
    let _boundary = protocol::at_native_boundary(
        protocol::NativeBoundaryPoint::BeforeDisposition,
        move || fs::write(&servers, connector("another-connector")).unwrap(),
    );
    let drifted = antigravity("docs_search");
    assert_eq!(drifted["decision"], "deny", "{drifted}");
    assert!(
        drifted.to_string().contains("MCP configuration"),
        "{drifted}"
    );
    // The changed server matches no pack, so its calls keep the host's prompt.
    assert_eq!(antigravity("docs_search"), json!({"decision":"allow"}));
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_explicit_policy_binding_drift_fixture() {
    for managed in [None, Some("acme")] {
        let (_root, context) = configured_alias_fixture(managed, None, 2);
        let root = Path::new(&context.project_root);
        configure(root, "codex", "acme", "acme-connector");
        assert_decision(
            &call(root, "codex", "acme", "docs_search", "rename"),
            "codex",
            "allow",
        );

        let project = root.to_owned();
        let _boundary = protocol::at_native_boundary(
            protocol::NativeBoundaryPoint::BeforeDisposition,
            move || {
                configure(&project, "codex", "acme", "another-connector");
            },
        );
        let reply = call(root, "codex", "acme", "docs_search", "rename");
        assert_decision(&reply, "codex", "deny");
        assert!(
            reply["hookSpecificOutput"]["decision"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("MCP configuration")),
            "{reply}"
        );
        if managed.is_some() {
            // The same configuration drift is also detected during binding
            // preparation, before there is an evaluation to retain.
            let early = call(root, "codex", "acme", "docs_search", "rename");
            assert_decision(&early, "codex", "deny");
            assert!(early.to_string().contains("mcp-binding-changed"), "{early}");
            // The refusal names the alias, file and differing setting names,
            // never their values or the project's folder.
            let message = early.to_string();
            for named in ["MCP alias 'acme'", ".codex/config.toml", "(different "] {
                assert!(message.contains(named), "{named}: {early}");
            }
            for hidden in ["another-connector", root.to_str().unwrap()] {
                assert!(!message.contains(hidden), "{hidden}: {early}");
            }
        }
        configure(root, "codex", "acme", "acme-connector");
        assert_decision(
            &call(root, "codex", "acme", "docs_search", "rename"),
            "codex",
            "allow",
        );

        let connection = review::mcp::Connection::new("acme-handoff-history".into());
        let entries = review::mcp::shown_history(&context, json!({"denied":true,"agent":"codex"}));
        let listed = json!(entries);
        assert_eq!(
            entries.len(),
            if managed.is_some() { 2 } else { 1 },
            "{listed}"
        );
        assert!(
            entries
                .iter()
                .any(|entry| entry["evaluation"]["decision"] == "allow"),
            "{listed}"
        );
        for entry in entries {
            assert_eq!(entry["disposition"], "blocked", "{entry}");
            assert_eq!(entry["code"], "mcp-binding-changed", "{entry}");
            let message = entry["refusal"]["message"].as_str().unwrap();
            assert!(
                message.contains("MCP configuration") && message.contains("doctor"),
                "{entry}"
            );
            assert!(
                !message.contains("another-connector") && !message.contains("rename"),
                "{entry}"
            );
            let shown = review::mcp::call(
                &context,
                &connection,
                "history_show",
                &json!({"entry_id":entry["entry_id"]}),
                &|| Ok(()),
            );
            assert_eq!(shown["data"]["refusal"], entry["refusal"], "{shown}");
            let observations = review::mcp::call(
                &context,
                &connection,
                "history_show",
                &json!({"entry_id":entry["entry_id"],"section":"observations"}),
                &|| Ok(()),
            );
            assert_eq!(
                observations["data"]["observations"][0]["details"]["refusal"], entry["refusal"],
                "{observations}"
            );
        }
    }
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_cost_fixture() {
    use clap::Parser as _;
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    for managed in [true, false] {
        let (_root, context) = configured_fixture(managed);
        let root = Path::new(&context.project_root);
        configure(root, "codex", "acme", "acme-connector");
        assert_decision(
            &call(root, "codex", "acme", "docs_search", "rename"),
            "codex",
            "allow",
        );
        let start = Instant::now();
        for _ in 0..5 {
            assert_decision(
                &call(root, "codex", "acme", "docs_search", "rename"),
                "codex",
                "allow",
            );
        }
        eprintln!(
            "automatic_mcp_matching managed={managed} warm_callback_mean_us={}",
            start.elapsed().as_micros() / 5
        );
        if managed {
            continue;
        }
        let logs = assert_fs::TempDir::new().unwrap();
        let cli = crate::cli::Cli::parse_from([
            "shield",
            "--debug-log-dir",
            logs.path().to_str().unwrap(),
            "status",
        ]);
        let log = Arc::new(crate::diagnostics::Log::open(&cli));
        let path = log.path().unwrap().to_owned();
        let request = log.request("hook", "automatic_mcp", None, None).unwrap();
        let scope = request.enter();
        let host = json!({"hook_event_name":"PermissionRequest","cwd":root,"session_id":"acme-session",
            "tool_name":"mcp__acme__docs_search","tool_input":{"query":"rename"}});
        let response = translate_event(
            root,
            find("codex").unwrap(),
            &serde_json::to_vec(&host).unwrap(),
            Event::Permission,
            &log,
        );
        assert_decision(&response, "codex", "allow");
        drop(scope);
        request.finish("success");
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let records = fs::read_to_string(&path).unwrap();
            let end = records
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|r| r["event"] == "request_end");
            if let Some(end) = end {
                let counts = &end["fields"]["counts"];
                for key in [
                    "policy.preparations",
                    "policy.captures",
                    "projection.files_written",
                ] {
                    assert_eq!(counts[key], 0, "{end}");
                }
                assert_eq!(counts["pattern.compiled"].as_u64().unwrap_or(0), 0, "{end}");
                assert_eq!(counts["mcp.discovery.reads"], 4, "{end}");
                assert_eq!(counts["mcp.discovery.revalidations"], 2, "{end}");
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    }
}

#[test]
#[ignore = "run by parent with isolated agent configuration homes"]
fn automatic_mcp_matching_scopes_fixture() {
    let (_root, context) = fixture();
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        let (project, source) = configure(root, agent, "acme", "acme-connector");
        let home = std::path::PathBuf::from(
            std::env::var_os(if agent == "codex" {
                "CODEX_HOME"
            } else {
                "CLAUDE_CONFIG_DIR"
            })
            .unwrap(),
        );
        let user = home.join(if agent == "codex" {
            "config.toml"
        } else {
            ".claude.json"
        });
        fs::write(&user, &source).unwrap();
        if agent == "codex" {
            trust_codex(root, "trusted");
        }
        assert_decision(
            &call(root, agent, "acme", "docs_search", "rename"),
            agent,
            "deny",
        );
        fs::remove_file(&project).unwrap();
        assert_decision(
            &call(root, agent, "acme", "docs_search", "rename"),
            agent,
            "allow",
        );
        let observation = find(agent)
            .unwrap()
            .discover_mcp(root, root)
            .unwrap()
            .unwrap();
        assert!(observation.verify().is_ok());
        let unrelated_edit = if agent == "codex" {
            format!(
                "{}\n# unrelated formatting change\n",
                fs::read_to_string(&user).unwrap()
            )
        } else {
            let mut value: Value = serde_json::from_str(&source).unwrap();
            value["numStartups"] = json!(42);
            serde_json::to_string_pretty(&value).unwrap()
        };
        fs::write(&user, unrelated_edit).unwrap();
        assert!(observation.verify().is_ok());
        fs::write(&user, if agent == "codex" { "# changed" } else { "{}" }).unwrap();
        assert!(observation.verify().is_err());
        fs::remove_file(&user).unwrap();
        configure(root, agent, "acme", "acme-connector");
        if agent == "codex" {
            trust_codex(root, "trusted");
            fs::write(&project, "[mcp_servers.acme]\ncommand = 'acme-connector'\nargs = ['mcp','serve']\nenabled = false\n").unwrap();
        } else {
            fs::create_dir_all(root.join(".claude")).unwrap();
            fs::write(
                root.join(".claude/settings.local.json"),
                json!({"disabledMcpjsonServers":["acme"]}).to_string(),
            )
            .unwrap();
        }
        assert_decision(
            &call(root, agent, "acme", "docs_search", "rename"),
            agent,
            "deny",
        );
        fs::remove_file(&project).unwrap();
    }
    transport_approval_check(&context);
    observation_isolation_check(&context);
}

fn observation_isolation_check(context: &review::Context) {
    let root = Path::new(&context.project_root);
    configure(root, "codex", "acme", "acme-connector");
    let project = crate::runtime::Project::open(root).unwrap();
    let snapshot = project.snapshot().unwrap();
    let observation = find("codex")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    let connections = observation.connections(snapshot.mcp_connections(), "codex");
    let observed = snapshot
        .resolve_mcp("host:acme", &connections, "host-project")
        .unwrap();
    assert!(observed.facts(&json!({})).unwrap().get("id").is_none());
    let (_other_root, other) = fixture();
    let other_project = crate::runtime::Project::open(Path::new(&other.project_root)).unwrap();
    let other_snapshot = other_project.snapshot().unwrap();
    let request = crate::policy::Request {
        executable: "shield:mcp".into(),
        arguments: vec![],
        cwd: other.project_root.clone(),
        project: other.project_root.clone(),
    };
    let result = other_snapshot.evaluate_resource(
        request,
        crate::review::runtime::consumer::ResourceRequest {
            input: crate::policy::resolution::normalized::Input::Mcp {
                server: "host:acme".into(),
                tool: "docs_search".into(),
                arguments: json!({"query":"rename"}),
                connection: None,
                original_input: json!({}),
            },
            context: crate::policy::resolution::normalized::Context {
                cwd: other.project_root,
                environment: None,
                working_files: None,
            },
            mcp: Some(std::sync::Arc::new(observed)),
        },
    );
    assert!(matches!(
        result,
        Err(crate::runtime::Error::Invalid(
            "MCP observation belongs to another project"
        ))
    ));
}

fn transport_approval_check(context: &review::Context) {
    let root = Path::new(&context.project_root);
    // In-session approval needs the agent's recorded integration.
    review::operator::integrations::configure_fixture(
        root,
        crate::cli::public::IntegrationChoice::agent("codex"),
        crate::review::integrations::DefaultMode::DenyAsks,
    );
    // An exact one-time approval cannot transfer to another matched transport
    // just because its host alias and tool arguments stay the same.
    configure(root, "codex", "grant_connector", "acme-connector");
    let host = json!({"hook_event_name":"PreToolUse","cwd":root,"session_id":"acme-session",
        "tool_use_id":"acme-grant-call","tool_name":"mcp__grant_connector__delete","tool_input":{"query":"rename"}});
    let before = translate(root, "codex", &serde_json::to_vec(&host).unwrap());
    let text = before["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    let id = text
        .split("request_id ")
        .nth(1)
        .unwrap_or_else(|| panic!("native MCP denial did not offer approval: {before}"))
        .split(';')
        .next()
        .unwrap();
    let mut mcp = context.clone();
    mcp.surface = "mcp".into();
    mcp.agent = Some("codex".into());
    let approved = review::mcp::call_with_confirmation(
        &mcp,
        &review::mcp::Connection::new("acme-approval".into()),
        "request_approve",
        &json!({"request_id":id}),
        &|| Ok(()),
        true,
    );
    assert_eq!(approved["data"]["status"], "approved", "{approved}");
    configure(
        root,
        "codex",
        "grant_connector",
        "/opt/acme/bin/acme-connector",
    );
    let changed = translate(root, "codex", &serde_json::to_vec(&host).unwrap());
    assert_eq!(
        changed["hookSpecificOutput"]["permissionDecision"], "deny",
        "{changed}"
    );
    configure(root, "codex", "grant_connector", "acme-connector");
    let original = translate(root, "codex", &serde_json::to_vec(&host).unwrap());
    assert!(
        original["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default()
            .contains("allowed once"),
        "{original}"
    );
}
