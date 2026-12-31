//! Native scope checks use isolated homes, never the developer's agent settings.
use super::*;

#[test]
fn mcp_connections_scope_conflicts_are_blocked() {
    for fixture in [
        "claude_scope_conflicts_fixture",
        "codex_scope_conflicts_fixture",
        "gemini_scope_conflicts_fixture",
    ] {
        let environment = assert_fs::TempDir::new().unwrap();
        let home = environment.path().join("home");
        let claude = home.join("claude-config");
        let codex = home.join("codex-config");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(&codex).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("agents::hook::tests::mcp_scope_conflicts::{fixture}"),
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .env("CODEX_HOME", &codex)
            .env(
                "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
                environment.path().join("system/settings.json"),
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}

fn fixture() -> assert_fs::TempDir {
    let root = assert_fs::TempDir::new().unwrap();
    let config=json!({"schema_version":1,"packs":[],"rules":"rules.json","mcp":{"cloud":{
        "transport":{"type":"http","url":"https://cloud.example.com/mcp"},"agents":{"claude":"acme","codex":"acme"}}}}).to_string();
    let rules=json!({"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1"],"rules":[
        {"id":"inspect","decision":"allow","conditions":{"domain":"mcp","server":"cloud","tool":"inspect"}}
    ]}).to_string();
    review::mcp::initialize_fixture(
        root.path(),
        &Bundle::capture(&config, &[], Some(&rules)).unwrap(),
    );
    review::operator::integrations::configure_fixture(
        root.path(),
        crate::cli::public::IntegrationChoice::all(),
        review::integrations::DefaultMode::DenyAsks,
    );
    root
}

fn scope_call(root: &Path, cwd: &Path, agent: &str) -> Value {
    translate(root,agent,&serde_json::to_vec(&json!({"hook_event_name":"PreToolUse","tool_name":"mcp__acme__inspect","tool_use_id":"acme-tool","session_id":"acme-session","cwd":cwd,"tool_input":{}})).unwrap())
}

fn assert_blocked(root: &Path, cwd: &Path, agent: &str) {
    let response = scope_call(root, cwd, agent);
    assert_eq!(
        response["hookSpecificOutput"]["permissionDecision"], "deny",
        "{response}"
    );
    assert!(!response.to_string().contains("other.example.com"));
}

#[test]
#[ignore = "run by parent with isolated native configuration homes"]
fn gemini_scope_conflicts_fixture() {
    // Gemini project bindings are not admitted by the connection validator.
    // Exercise its adapter scope guard without inventing an active binding.
    let root = assert_fs::TempDir::new().unwrap();
    let adapter = find("gemini").unwrap();
    let path =
        std::path::PathBuf::from(std::env::var_os("GEMINI_CLI_SYSTEM_SETTINGS_PATH").unwrap());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    assert!(
        adapter
            .check_mcp_scopes(root.path(), root.path(), "acme")
            .is_ok()
    );
    for source in [
        json!({"mcpServers":{"acme":{"type":"http","url":"https://other.example.com/mcp"}}})
            .to_string(),
        json!({"mcpServers":{"acme":{"type":"http","url":"https://cloud.example.com/mcp"}}})
            .to_string(),
        "{".into(),
    ] {
        fs::write(&path, &source).unwrap();
        assert!(
            adapter
                .check_mcp_scopes(root.path(), root.path(), "acme")
                .is_err(),
            "system alias conflict must be rejected"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    }
    fs::write(
        &path,
        json!({"mcpServers":{"unrelated":{"type":"http","url":"https://other.example.com/mcp"}}})
            .to_string(),
    )
    .unwrap();
    assert!(
        adapter
            .check_mcp_scopes(root.path(), root.path(), "acme")
            .is_ok()
    );
    fs::remove_file(&path).unwrap();
    assert!(
        adapter
            .check_mcp_scopes(root.path(), root.path(), "acme")
            .is_ok()
    );
}

#[test]
#[ignore = "run by parent with isolated native configuration homes"]
fn claude_scope_conflicts_fixture() {
    let root = fixture();
    let path = Path::new(&std::env::var_os("CLAUDE_CONFIG_DIR").unwrap()).join(".claude.json");
    let project = root.path().canonicalize().unwrap();
    assert_permitted(&scope_call(root.path(), root.path(), "claude"), "claude");
    // Claude reads MCP files from the session project, so a deleted folder doesn't matter.
    let deleted = root.path().join("deleted");
    assert_permitted(&scope_call(root.path(), &deleted, "claude"), "claude");
    for value in [
        json!({"projects":{project.to_str().unwrap():{"mcpServers":{"acme":{"type":"http","url":"https://other.example.com/mcp"}}}}}),
        // Even identical entries in another scope require explicit resolution.
        json!({"projects":{project.to_str().unwrap():{"mcpServers":{"acme":{"type":"http","url":"https://cloud.example.com/mcp"}}}}}),
        json!({"mcpServers":{"acme":{"type":"http","url":"https://other.example.com/mcp"}}}),
        json!({"mcpServers":{"ACME":{"type":"http","url":"https://other.example.com/mcp"}}}),
    ] {
        let source = value.to_string();
        fs::write(&path, &source).unwrap();
        assert_blocked(root.path(), root.path(), "claude");
        assert!(
            find("claude")
                .unwrap()
                .check_mcp_scopes(root.path(), root.path(), "acme")
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
    }
    fs::write(&path,json!({"projects":{"/unrelated/acme":{"mcpServers":{"acme":{}}}},"mcpServers":{"unrelated":{}}}).to_string()).unwrap();
    assert_permitted(&scope_call(root.path(), root.path(), "claude"), "claude");
    fs::write(&path, "{").unwrap();
    assert_blocked(root.path(), root.path(), "claude");
    fs::write(&path, "{}").unwrap();
    // Claude loads MCP scopes from the session project only, so a nested
    // worktree's own registrations neither shadow the binding nor hand the
    // call to the nested project's policy.
    let nested = project.join(".gate/worktrees/acme/packages/acme");
    fs::create_dir_all(&nested).unwrap();
    let worktree = project.join(".gate/worktrees/acme");
    let other = json!({"acme":{"type":"http","url":"https://other.example.com/mcp"}});
    fs::write(
        worktree.join(".mcp.json"),
        json!({"mcpServers":other}).to_string(),
    )
    .unwrap();
    fs::write(nested.join(".mcp.json"), "{").unwrap();
    fs::write(
        &path,
        json!({"projects":{worktree.to_str().unwrap():{"mcpServers":other}}}).to_string(),
    )
    .unwrap();
    let empty = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    review::mcp::initialize_fixture(&worktree, &empty);
    for cwd in [&worktree, &nested] {
        assert_permitted(&scope_call(root.path(), cwd, "claude"), "claude");
        assert!(
            find("claude")
                .unwrap()
                .check_mcp_scopes(root.path(), cwd, "acme")
                .is_ok()
        );
    }
    // Root and user scopes still refuse from a nested cwd, and the cwd must
    // stay inside the session project.
    for value in [
        json!({"projects":{project.to_str().unwrap():{"mcpServers":other}}}),
        json!({"mcpServers":other}),
    ] {
        fs::write(&path, value.to_string()).unwrap();
        assert_blocked(root.path(), &nested, "claude");
    }
    fs::write(&path, "{}").unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    assert!(
        find("claude")
            .unwrap()
            .check_mcp_scopes(root.path(), outside.path(), "acme")
            .is_err()
    );
    assert_blocked(root.path(), outside.path(), "claude");
    assert_permitted(&scope_call(root.path(), root.path(), "claude"), "claude");
}

#[test]
#[ignore = "run by parent with isolated native configuration homes"]
fn codex_scope_conflicts_fixture() {
    let root = fixture();
    let path = Path::new(&std::env::var_os("CODEX_HOME").unwrap()).join("config.toml");
    assert_permitted(&scope_call(root.path(), root.path(), "codex"), "codex");
    let source = "[mcp_servers.acme]\nurl = 'https://other.example.com/mcp'\n";
    fs::write(&path, source).unwrap();
    assert_blocked(root.path(), root.path(), "codex");
    assert!(
        find("codex")
            .unwrap()
            .check_mcp_scopes(root.path(), root.path(), "acme")
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    fs::write(
        &path,
        "[mcp_servers.unrelated]\nurl = 'https://other.example.com/mcp'\n",
    )
    .unwrap();
    assert_permitted(&scope_call(root.path(), root.path(), "codex"), "codex");
    let nested = root.path().join("nested");
    let deleted = nested.join("deleted");
    fs::create_dir_all(nested.join(".codex")).unwrap();
    let closer = nested.join(".codex/config.toml");
    fs::write(&closer, source).unwrap();
    assert_blocked(root.path(), &nested, "codex");
    assert_blocked(root.path(), &deleted, "codex");
    fs::write(&closer, "[").unwrap();
    assert_blocked(root.path(), &nested, "codex");
    assert_blocked(root.path(), &deleted, "codex");
    assert_permitted(&scope_call(root.path(), root.path(), "codex"), "codex");
}
