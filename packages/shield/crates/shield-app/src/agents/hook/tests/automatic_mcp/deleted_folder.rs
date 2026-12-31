//! Deleted working folders keep remaining MCP layers and completion links.
use super::*;

pub(super) fn check() {
    codex_nested_layers();
    codex_outside_project();
    antigravity();
    claude();
    call_deleting_own_working_folder_still_joins();
    nested_shield_project();
}

fn send_mcp(
    root: &Path,
    cwd: &Path,
    agent: &str,
    event_name: &str,
    tool_id: &str,
    tool: &str,
) -> Value {
    let event = find(agent).unwrap().event(event_name).unwrap();
    let mut host = native_host(
        cwd,
        agent,
        event_name,
        &format!("mcp__acme__{tool}"),
        &json!({"query": "rename"}),
    );
    host["tool_use_id"] = json!(tool_id);
    translate_for(root, agent, event, &serde_json::to_vec(&host).unwrap())
}

fn codex_nested_layers() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let app = root.join("app");
    fs::create_dir_all(app.join(".codex")).unwrap();
    let (nested_config, _) = configure(&app, "codex", "acme", "acme-connector");
    let deleted = app.join("deleted");

    // A deleted working folder below `app` still reads `app/.codex/config.toml`.
    let denied = send_mcp(
        root,
        &deleted,
        "codex",
        "PreToolUse",
        "codex-deny",
        "delete",
    );
    assert_eq!(
        denied["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied}"
    );
    let asked = send_mcp(root, &deleted, "codex", "PreToolUse", "codex-ask", "review");
    assert_eq!(
        asked["hookSpecificOutput"]["permissionDecision"], "deny",
        "{asked}"
    );
    assert!(
        asked["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap_or_default()
            .contains("approval required"),
        "{asked}"
    );
    let permission = call_at(root, &deleted, "codex", "acme", "docs_search", "rename");
    assert_decision(&permission, "codex", "allow");

    // History records the host-reported cwd for both events, so they join.
    let allowed = send_mcp(
        root,
        &deleted,
        "codex",
        "PreToolUse",
        "codex-link",
        "docs_search",
    );
    assert_permitted(&allowed, "codex");
    send_mcp(
        root,
        &deleted,
        "codex",
        "PostToolUse",
        "codex-link",
        "docs_search",
    );
    let entry = assert_joined(&context, "codex-link", "app/deleted");
    assert_eq!(entry["outcome"]["evidence"], "host-reported", "{entry}");

    // A duplicate declaration in the root and remaining nested layer refuses.
    configure(root, "codex", "acme", "acme-connector");
    let duplicate = send_mcp(
        root,
        &deleted,
        "codex",
        "PreToolUse",
        "codex-dup",
        "docs_search",
    );
    assert_eq!(
        duplicate["hookSpecificOutput"]["permissionDecision"], "deny",
        "{duplicate}"
    );

    // An untrusted remaining layer still blocks project MCP loading.
    fs::remove_file(&nested_config).unwrap();
    trust_codex(&app, "untrusted");
    let untrusted = send_mcp(
        root,
        &deleted,
        "codex",
        "PreToolUse",
        "codex-untrusted",
        "docs_search",
    );
    assert_eq!(untrusted, json!({}), "{untrusted}");
}

fn codex_outside_project() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    configure(root, "codex", "acme", "acme-connector");
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_deleted = outside.path().join("deleted");

    let denied = send_mcp(
        root,
        &outside_deleted,
        "codex",
        "PreToolUse",
        "codex-out-deny",
        "delete",
    );
    assert_eq!(
        denied["hookSpecificOutput"]["permissionDecision"], "deny",
        "{denied}"
    );
    let allowed = send_mcp(
        root,
        &outside_deleted,
        "codex",
        "PreToolUse",
        "codex-out-link",
        "docs_search",
    );
    assert_permitted(&allowed, "codex");
    send_mcp(
        root,
        &outside_deleted,
        "codex",
        "PostToolUse",
        "codex-out-link",
        "docs_search",
    );
    assert_joined(
        &context,
        "codex-out-link",
        outside_deleted.to_str().unwrap(),
    );
}

fn antigravity() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let app = root.join("app");
    let server = json!({"mcpServers":{"acme":{"command":"acme-connector","args":["mcp","serve"]}}})
        .to_string();
    let write = |folder: &Path| {
        let path = folder.join(".agents/mcp_config.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, &server).unwrap();
    };
    write(&app);

    let deleted = app.join("deleted");
    let call = |workspace: &Path, event: &str, id: &str, tool: &str| {
        antigravity_event(root, &[workspace], event, id, tool, "rename")
    };
    assert_eq!(
        call(&deleted, "PreToolUse", "agy-deny", "delete")["decision"],
        "deny"
    );
    assert_eq!(
        call(&deleted, "PreToolUse", "agy-ask", "review")["decision"],
        "force_ask"
    );

    // History records the host-reported workspace for both events, so they join.
    assert_eq!(
        call(&deleted, "PreToolUse", "agy-link", "docs_search")["decision"],
        "auto_approve"
    );
    call(&deleted, "PostToolUse", "agy-link", "docs_search");
    let entry = assert_joined(&context, "agy-link", "app/deleted");
    assert_eq!(entry["outcome"]["evidence"], "host-reported", "{entry}");

    // Duplicate across root and remaining nested folder refuses.
    write(root);
    assert_eq!(
        call(&deleted, "PreToolUse", "agy-dup", "docs_search")["decision"],
        "deny"
    );

    // A deleted workspace outside the project evaluates from the project root
    // while keeping the reported workspace in history so its completion joins.
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_deleted = outside.path().join("deleted");
    assert_eq!(
        call(&outside_deleted, "PreToolUse", "agy-out-deny", "delete")["decision"],
        "deny"
    );
    assert_eq!(
        call(
            &outside_deleted,
            "PreToolUse",
            "agy-out-link",
            "docs_search"
        )["decision"],
        "auto_approve"
    );
    call(
        &outside_deleted,
        "PostToolUse",
        "agy-out-link",
        "docs_search",
    );
    assert_joined(&context, "agy-out-link", outside_deleted.to_str().unwrap());
}

fn claude() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    configure(root, "claude", "acme", "acme-connector");
    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_deleted = outside.path().join("deleted");
    for (cwd, expected_cwd, after_name, tool_id) in [
        (
            app.join("deleted"),
            "app/deleted",
            "PostToolUse",
            "claude-nested",
        ),
        (
            outside_deleted.clone(),
            outside_deleted.to_str().unwrap(),
            "PostToolUseFailure",
            "claude-outside",
        ),
    ] {
        let reply = send_mcp(root, &cwd, "claude", "PreToolUse", tool_id, "docs_search");
        assert_decision(&reply, "claude", "allow");
        send_mcp(root, &cwd, "claude", after_name, tool_id, "docs_search");
        let entry = assert_joined(&context, tool_id, expected_cwd);
        if after_name == "PostToolUseFailure" {
            assert_eq!(entry["outcome"]["status"], "failed", "{entry}");
        }
    }
}

/// An MCP call whose working folder exists at `PreToolUse` and is deleted
/// before `PostToolUse` (such as removing its own worktree) still joins.
fn call_deleting_own_working_folder_still_joins() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    configure(root, "codex", "acme", "acme-connector");
    let wt = root.join("wt");
    fs::create_dir(&wt).unwrap();

    let allowed = send_mcp(
        root,
        &wt,
        "codex",
        "PreToolUse",
        "codex-self-delete",
        "docs_search",
    );
    assert_permitted(&allowed, "codex");
    fs::remove_dir(&wt).unwrap();
    send_mcp(
        root,
        &wt,
        "codex",
        "PostToolUse",
        "codex-self-delete",
        "docs_search",
    );
    assert_joined(&context, "codex-self-delete", "wt");
}

/// When the nearest remaining folder belongs to an unadmitted nested Shield
/// project, Codex refuses it as a separate Shield project while Claude keeps
/// its session project.
fn nested_shield_project() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    configure(root, "codex", "acme", "acme-connector");
    configure(root, "claude", "acme", "acme-connector");
    let nested = root.join("worktrees/feature");
    fs::create_dir_all(&nested).unwrap();
    let empty = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    review::mcp::initialize_fixture(&nested, &empty);
    let deleted = nested.join("pkg");

    let codex_reply = send_mcp(
        root,
        &deleted,
        "codex",
        "PreToolUse",
        "codex-nested-project",
        "docs_search",
    );
    assert_eq!(
        codex_reply["hookSpecificOutput"]["permissionDecision"], "deny",
        "{codex_reply}"
    );
    assert!(
        codex_reply.to_string().contains("separate Shield project"),
        "{codex_reply}"
    );

    let claude_reply = send_mcp(
        root,
        &deleted,
        "claude",
        "PreToolUse",
        "claude-nested-project",
        "docs_search",
    );
    assert_decision(&claude_reply, "claude", "allow");
}
