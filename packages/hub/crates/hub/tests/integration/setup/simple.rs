use super::*;
use crate::cli::short_temp as short_home;

#[test]
fn yes_initializes_registers_and_connects_hub_in_one_call() {
    let root = TestProject::new();
    let home = short_home();
    let run = |args: &[&str]| isolated_command(&root, &home, args);
    let preview = run(&["setup", "--agent", "codex", "--dry-run", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        json(&preview)["data"]["onboarding"]["configuration"],
        "create"
    );
    assert!(!root.path().join("hub.yml").exists());
    assert!(!root.path().join(".hub/local/state").exists());
    let applied = run(&["setup", "--agent", "codex", "--yes", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let value = json(&applied);
    assert_eq!(value["data"]["applied"], true);
    assert_eq!(value["data"]["onboarding"]["workspace"], "registered");
    assert!(value["data"].get("entries").is_none());
    assert!(value["data"].get("digest").is_none());
    assert!(applied.stdout.len() < 2000);
    let native = fs::read_to_string(root.path().join(".codex/config.toml")).unwrap();
    assert!(native.contains("hub"));
    assert!(!native.contains("approval_mode"));
    assert!(
        fs::read_to_string(root.path().join("hub.yml"))
            .unwrap()
            .contains("provider: directory")
    );
    let repeated = run(&["setup", "--agent", "codex", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(json(&repeated)["data"]["changed"], false);
    assert_eq!(json(&repeated)["data"]["reload_required"], false);
    let workspaces = run(&["workspace", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        json(&workspaces)["data"]["workspaces"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn yes_preserves_native_edits_and_existing_project_configuration() {
    let root = unchosen();
    let home = short_home();
    let run = |args: &[&str]| isolated_command(&root, &home, args);
    fs::write(
        root.path().join("hub.yml"),
        "# Keep this\nversion: 2\ncheckout:\n  provider: directory\nservices: {}\ncommands: {}\n",
    )
    .unwrap();
    run(&["setup", "--agent", "codex", "--yes"])
        .assert()
        .success();
    let path = root.path().join(".codex/config.toml");
    let edited = fs::read_to_string(&path)
        .unwrap()
        .replace("http_headers_helper", "user_selected_helper");
    fs::write(&path, &edited).unwrap();
    run(&["setup", "--agent", "codex", "--yes", "--json"])
        .assert()
        .failure();
    assert_eq!(fs::read_to_string(path).unwrap(), edited);
    assert!(
        fs::read_to_string(root.path().join("hub.yml"))
            .unwrap()
            .starts_with("# Keep this")
    );
}

#[test]
fn catalog_probe_in_a_pipe_reports_the_confirmation_route() {
    let root = unchosen();
    let home = short_home();
    fs::write(
        root.path().join(".hub/mcp/catalog-demo.yml"),
        "schema_version: 1\nconnection: {transport: http, url: 'http://127.0.0.1:9/mcp'}\n",
    )
    .unwrap();
    let probe = isolated_command(
        &root,
        &home,
        &["mcp", "catalog", "probe", "catalog-demo", "--json"],
    )
    .assert()
    .failure();
    let refused = json(probe.get_output());
    assert_eq!(
        refused["error"]["code"],
        "agent_setup_confirmation_required"
    );
    assert!(refused.to_string().contains("mcp_catalog_probe"));
}

#[cfg(unix)]
#[test]
fn agent_catalog_probe_reviews_the_expanded_command_in_a_terminal() {
    let root = unchosen();
    let home = short_home();
    let run = |args: &[&str]| isolated_command(&root, &home, args);
    fs::write(
        root.path().join(".hub/mcp/catalog-demo.yml"),
        "schema_version: 1\nagents: [claude, codex]\nconnection: {transport: stdio, command: /bin/sh, args: [catalog-server.sh, '{agent}']}\n",
    )
    .unwrap();
    fs::write(
        root.path().join("catalog-server.sh"),
        r#"[ "$1" = claude ] || exit 7
read line
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
read line
read line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"search","inputSchema":{"type":"object"}}]}}'
read line
"#,
    )
    .unwrap();
    let refused = run(&["mcp", "catalog", "probe", "catalog-demo", "--json"])
        .assert()
        .failure();
    assert!(
        json(refused.get_output())
            .to_string()
            .contains("--agent <name>")
    );
    let args = [
        "mcp",
        "catalog",
        "probe",
        "catalog-demo",
        "--agent",
        "claude",
    ];
    let confirm = |keys| {
        confirm_path_in_terminal_with(
            root.path(),
            home.path(),
            keys,
            &args,
            "Apply reviewed changes",
            |command| {
                command.env("HUB_TEST_USER_DIR", home.path());
            },
        )
    };
    let show = |agent| {
        let shown = run(&[
            "mcp",
            "catalog",
            "show",
            "catalog-demo",
            "--agent",
            agent,
            "--json",
        ])
        .assert()
        .success();
        json(shown.get_output())
    };
    let (code, preview) = confirm("\\r");
    assert_eq!(code, 1, "{preview}");
    assert!(preview.contains("Catalog discovery cancelled"), "{preview}");
    assert!(
        preview.contains("/bin/sh catalog-server.sh claude"),
        "{preview}"
    );
    assert_eq!(show("claude")["data"]["evidence"], "missing");
    let (code, accepted) = confirm("\\x1b[B\\r");
    assert_eq!(code, 0, "{accepted}");
    assert!(accepted.contains("Recorded 1 tool"), "{accepted}");
    assert_eq!(
        show("claude")["data"]["items"],
        serde_json::json!(["search"])
    );
    assert_eq!(show("codex")["data"]["evidence"], "missing");
}

#[test]
fn agent_catalog_import_requires_a_target_and_keeps_the_other_capture() {
    let root = unchosen();
    let home = short_home();
    let run = |args: &[&str]| isolated_command(&root, &home, args);
    fs::write(
        root.path().join(".hub/mcp/catalog-demo.yml"),
        "schema_version: 1\nagents: [claude, codex]\nconnection: {transport: stdio, command: catalog-server, args: ['{agent}']}\n",
    )
    .unwrap();
    let capture = root.path().join("capture.json");
    fs::write(
        &capture,
        r#"[{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}]"#,
    )
    .unwrap();
    let import = [
        "mcp",
        "catalog",
        "import",
        "catalog-demo",
        "--from",
        capture.to_str().unwrap(),
    ];
    run(&import).assert().failure();
    let mut import = import.to_vec();
    import.extend(["--agent", "claude"]);
    run(&import).assert().success();
    fs::write(
        &capture,
        r#"[{"tools":[{"name":"search","inputSchema":{"type":"object"}}]}]"#,
    )
    .unwrap();
    *import.last_mut().unwrap() = "codex";
    run(&import).assert().success();
    let show = |agent| {
        let shown = run(&[
            "mcp",
            "catalog",
            "show",
            "catalog-demo",
            "--agent",
            agent,
            "--json",
        ])
        .assert()
        .success();
        json(shown.get_output())
    };
    assert_eq!(
        show("codex")["data"]["items"],
        serde_json::json!(["search"])
    );
    assert_eq!(
        show("claude")["data"]["items"],
        serde_json::json!(["lookup"])
    );
}

#[test]
fn agent_catalog_show_prints_the_next_command_with_its_selectors() {
    let root = unchosen();
    let home = short_home();
    let folder = root.path().join("alternate config");
    let marker = "alternate config/config.yml";
    fs::create_dir_all(folder.join("mcp")).unwrap();
    fs::write(root.path().join(marker), "schema_version: 1\n").unwrap();
    fs::write(
        folder.join("mcp/acme.yml"),
        "schema_version: 1\nagents: [claude]\nconnection: {transport: stdio, command: acme-mcp, args: ['{agent}']}\n",
    )
    .unwrap();
    fs::write(
        root.path().join("capture.json"),
        r#"[{"tools":[{"name":"list","inputSchema":{"type":"object"}},{"name":"lookup","inputSchema":{"type":"object"}}]}]"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        let mut command = isolated_command(&root, &home, args);
        command.current_dir(root.path());
        command.args([
            "--agent",
            "claude",
            "--scope",
            "project",
            "--agent-config",
            marker,
        ]);
        command
    };
    run(&["mcp", "catalog", "import", "acme", "--from", "capture.json"])
        .assert()
        .success();
    let show = ["mcp", "catalog", "show", "acme", "--limit", "1"];
    let page = run(&show).arg("--json").assert().success();
    let page = json(page.get_output());
    assert_eq!(page["data"]["items"], json!(["list"]));
    let cursor = page["data"]["next_cursor"].as_str().unwrap();

    let shown = run(&show).assert().success();
    let output = std::str::from_utf8(&shown.get_output().stdout).unwrap();
    let next = output
        .lines()
        .find_map(|line| line.strip_prefix("Next: hub --project "));
    let next = next.unwrap_or_else(|| panic!("Missing continuation command in {output}"));
    let project = root.path().display().to_string().replace('\'', "'\\''");
    let command = format!(
        "mcp catalog show acme --limit 1 --agent claude --scope project --agent-config '{marker}' --cursor {cursor}"
    );
    assert!(
        next == format!("{project} {command}") || next == format!("'{project}' {command}"),
        "{next}"
    );

    let shown = run(&show).args(["--cursor", cursor]).assert().success();
    let output = std::str::from_utf8(&shown.get_output().stdout).unwrap();
    assert!(output.lines().any(|line| line == "  lookup"), "{output}");
    assert!(!output.contains("Next:"), "{output}");
}

#[test]
fn catalog_commands_refuse_agent_selection_for_a_non_templated_stdio_server() {
    let root = unchosen();
    let home = short_home();
    fs::write(
        root.path().join(".hub/mcp/catalog-demo.yml"),
        "schema_version: 1\nconnection: {transport: stdio, command: catalog-server}\n",
    )
    .unwrap();
    for (operation, options) in [
        ("show", &[][..]),
        ("probe", &[][..]),
        ("import", &["--from", "capture.json"][..]),
    ] {
        let error = isolated_command(
            &root,
            &home,
            &[
                "mcp",
                "catalog",
                operation,
                "catalog-demo",
                "--agent",
                "codex",
                "--json",
            ],
        )
        .args(options)
        .assert()
        .failure();
        let error = &json(error.get_output())["error"];
        assert_eq!(error["code"], "agent_setup_invalid_selection", "{error}");
        assert!(
            error["context"]["message"]
                .as_str()
                .unwrap()
                .contains("only for stdio launches that pass `{agent}`"),
            "{error}"
        );
    }
}

#[test]
fn tool_catalog_import_validates_pages_and_setup_still_requires_review() {
    let root = unchosen();
    let home = short_home();
    let run = |args: &[&str]| isolated_command(&root, &home, args);
    fs::write(root.path().join(".hub/mcp/acme-tools.yml"), "schema_version: 1\nconnection: {transport: stdio, command: acme-stdio}\npermissions: {tools: {lookup: allow}}\n").unwrap();
    let catalog = root.path().join("tools-list.json");
    let from = catalog.to_str().unwrap();
    let import = || {
        run(&[
            "mcp",
            "catalog",
            "import",
            "acme-tools",
            "--from",
            from,
            "--json",
        ])
    };
    fs::write(&catalog, r#"[{"tools":[],"nextCursor":"more"}]"#).unwrap();
    let invalid = import().assert().failure();
    assert!(
        json(invalid.get_output())
            .to_string()
            .contains("cursor chain")
    );
    fs::write(&catalog, r#"[{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}],"nextCursor":"more"},{"cursor":"more","tools":[{"name":"list","inputSchema":{"type":"object"}}]}]"#).unwrap();
    let recorded = import().assert().success();
    assert_eq!(json(recorded.get_output())["data"]["tools"], 2);
    let human = run(&["mcp", "catalog", "import", "acme-tools", "--from", from])
        .assert()
        .success();
    let human = std::str::from_utf8(&human.get_output().stdout).unwrap();
    assert!(
        human.contains("MCP catalog · acme-tools · project scope"),
        "{human}"
    );
    assert!(human.contains("Recorded 2 tools"), "{human}");
    let shown = run(&[
        "mcp",
        "catalog",
        "show",
        "acme-tools",
        "--limit",
        "1",
        "--scope",
        "project",
        "--json",
    ])
    .assert()
    .success();
    let page = json(shown.get_output());
    assert_eq!(page["data"]["items"], serde_json::json!(["list"]));
    let cursor = page["data"]["next_cursor"].as_str().unwrap();
    let next = run(&[
        "mcp",
        "catalog",
        "show",
        "acme-tools",
        "--cursor",
        cursor,
        "--json",
    ])
    .assert()
    .success();
    assert_eq!(
        json(next.get_output())["data"]["items"],
        serde_json::json!(["lookup"])
    );
    let refused = run(&["setup", "--agent", "codex", "--yes", "--json"])
        .assert()
        .failure();
    assert_eq!(
        json(refused.get_output())["error"]["code"],
        "agent_setup_confirmation_required"
    );
    assert!(!root.path().join(".codex/config.toml").exists());
}

#[test]
fn default_output_stays_short_for_a_large_tool_catalog() {
    let root = unchosen();
    let home = short_home();
    let run = |args: &[&str]| isolated_command(&root, &home, args);
    let output = run(&["setup", "--agent", "codex", "--dry-run"])
        .assert()
        .success()
        .get_output()
        .clone();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.lines().count() <= 10, "{text}");
    assert!(!text.contains("workspace_remove"));
    let details = run(&[
        "setup",
        "--agent",
        "codex",
        "--dry-run",
        "--details",
        "--json",
    ])
    .assert()
    .success()
    .get_output()
    .clone();
    assert!(json(&details)["data"]["entries"].is_array());
}

#[test]
fn mcp_registration_yes_keeps_host_approvals_and_removal_owned() {
    let root = TestProject::new();
    let home = short_home();
    let run = |args: &[&str]| isolated_command(&root, &home, args);
    run(&["mcp", "setup", "--agent", "codex", "--yes", "--json"])
        .assert()
        .success();
    let path = root.path().join(".codex/config.toml");
    assert!(!fs::read_to_string(&path).unwrap().contains("approval_mode"));
    run(&[
        "mcp", "setup", "--agent", "codex", "--remove", "--yes", "--json",
    ])
    .assert()
    .success();
    assert!(
        !fs::read_to_string(path)
            .unwrap()
            .contains("[mcp_servers.hub]")
    );
}
