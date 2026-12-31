//! Copilot CLI's flattened MCP tool names, matched through its MCP files.
use super::*;

pub(super) fn check() {
    policy_decisions();
    configuration_files();
    explicit_policy();
}

/// Copilot CLI's hook input for an MCP server's tool: the server's name and
/// the tool's joined by `-`, with no other server identity.
fn envelope(cwd: &Path, event: &str, tool: &str, query: &str) -> Value {
    let input = json!({"query": query});
    let mut host = native_host(cwd, "copilot-cli", event, tool, &input);
    host["toolCallId"] = json!("acme-call");
    host
}

fn send_at(root: &Path, cwd: &Path, event_name: &str, call_id: &str, tool: &str) -> Value {
    let event = find("copilot-cli").unwrap().event(event_name).unwrap();
    let mut host = envelope(cwd, event_name, tool, "rename");
    host["toolCallId"] = json!(call_id);
    translate_for(
        root,
        "copilot-cli",
        event,
        &serde_json::to_vec(&host).unwrap(),
    )
}

fn call_at(root: &Path, cwd: &Path, tool: &str, query: &str) -> Value {
    let host = envelope(cwd, "preToolUse", tool, query);
    translate_for(
        root,
        "copilot-cli",
        Event::Before,
        &serde_json::to_vec(&host).unwrap(),
    )
}

fn decision(root: &Path, tool: &str, query: &str) -> Value {
    call_at(root, root, tool, query)["permissionDecision"].clone()
}

/// Copilot's own permissions decide a call Shield leaves alone.
fn keeps_host_permissions(root: &Path, tool: &str) {
    assert_eq!(call_at(root, root, tool, "rename"), json!({}), "{tool}");
}

/// A refusal that tells the agent why.
fn refused_for(reply: &Value, reason: &str) {
    assert_eq!(reply["permissionDecision"], "deny", "{reply}");
    let told = reply["permissionDecisionReason"]
        .as_str()
        .unwrap_or_default();
    assert!(told.contains(reason), "{reply}");
}

fn write(path: &Path, servers: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, servers.to_string()).unwrap();
}

fn connector() -> Value {
    json!({"type":"local","command":"acme-connector","args":["mcp","serve"],"tools":["*"]})
}

fn policy_decisions() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let project = root.join(".mcp.json");

    keeps_host_permissions(root, "acme-docs_search");
    write(&project, &json!({"mcpServers":{"acme":connector()}}));
    assert_eq!(decision(root, "acme-docs_search", "rename"), "allow");
    let history = json!(review::mcp::shown_history(&context, json!({})));
    let entry = &history[0];
    assert_eq!(entry["provenance"]["agent"], "copilot-cli", "{history}");
    assert_eq!(entry["code"], "policy-allow", "{history}");
    // The call's completion joins the same history entry.
    let completed = envelope(root, "postToolUse", "acme-docs_search", "rename");
    translate_for(
        root,
        "copilot-cli",
        Event::Completed,
        &serde_json::to_vec(&completed).unwrap(),
    );
    let entries = review::mcp::shown_history(&context, json!({}));
    let history = json!(entries);
    assert_eq!(entries.len(), 1, "{history}");
    let entry = &entries[0];
    assert_eq!(entry["observations_total"], 2, "{history}");
    assert_eq!(entry["outcome"]["evidence"], "host-reported", "{history}");
    assert_eq!(decision(root, "acme-docs_search", "outside"), "deny");
    assert_eq!(decision(root, "acme-delete", "rename"), "deny");
    assert_eq!(decision(root, "acme-review", "rename"), "ask");
    deleted_folder_decisions(&context, root);

    // Tools of a server no file configures, of one Copilot configures itself
    // and of one that matches no pack stay with Copilot.
    keeps_host_permissions(root, "other-docs_search");
    keeps_host_permissions(root, "github-mcp-server-list_issues");
    write(
        &project,
        &json!({"mcpServers":{"acme":{"type":"local","command":"another-connector","args":["mcp","serve"]}}}),
    );
    keeps_host_permissions(root, "acme-docs_search");
    write(
        &project,
        &json!({"mcpServers":{"acme":{"type":"http","url":"https://cloud.example.com/mcp","headers":{"X-Acme":"fixture-header"}}}}),
    );
    keeps_host_permissions(root, "acme-docs_search");

    // A second server whose name `acme-` begins makes its tool names
    // ambiguous; the shorter name's other tools are not.
    write(
        &project,
        &json!({"mcpServers":{"acme":connector(),"acme-browser":connector()}}),
    );
    assert_eq!(decision(root, "acme-docs_search", "rename"), "allow");
    refused_for(
        &call_at(root, root, "acme-browser-docs_search", "rename"),
        "ambiguous",
    );
    // Copilot writes `acme docs` as `acme-docs`, which `acme` begins too.
    write(
        &project,
        &json!({"mcpServers":{"acme":connector(),"acme docs":connector()}}),
    );
    refused_for(
        &call_at(root, root, "acme-docs-docs_search", "rename"),
        "ambiguous",
    );

    // No file shows whether Copilot runs its own `github-mcp-server` or the
    // file's, so the name identifies neither. A name the policy cannot spell,
    // or one Copilot writes another way, gets no rules.
    write(
        &project,
        &json!({"mcpServers":{
            "github-mcp-server":connector(),"Acme":connector(),"acme.docs":connector()
        }}),
    );
    refused_for(
        &call_at(root, root, "github-mcp-server-docs_search", "rename"),
        "ambiguous",
    );
    keeps_host_permissions(root, "Acme-docs_search");
    keeps_host_permissions(root, "acme-docs-docs_search");
}

fn deleted_folder_decisions(context: &review::Context, root: &Path) {
    // A deleted working folder (inside or outside the project) evaluates from
    // the project root while keeping the reported cwd in history so completions
    // join, including when the call itself deletes its own working folder.
    let deleted = root.join("deleted");
    let reply = call_at(root, &deleted, "acme-delete", "rename");
    assert_eq!(reply["permissionDecision"], "deny", "{reply}");
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_deleted = outside.path().join("deleted");
    for (cwd, call_id, expected_cwd) in [
        (&deleted, "acme-deleted-call", "deleted"),
        (
            &outside_deleted,
            "acme-outside-deleted-call",
            outside_deleted.to_str().unwrap(),
        ),
    ] {
        let reply = send_at(root, cwd, "preToolUse", call_id, "acme-docs_search");
        assert_eq!(reply["permissionDecision"], "allow", "{reply}");
        send_at(root, cwd, "postToolUse", call_id, "acme-docs_search");
        assert_joined(context, call_id, expected_cwd);
    }
    let wt = root.join("wt");
    fs::create_dir(&wt).unwrap();
    let reply = send_at(
        root,
        &wt,
        "preToolUse",
        "acme-self-delete",
        "acme-docs_search",
    );
    assert_eq!(reply["permissionDecision"], "allow", "{reply}");
    fs::remove_dir(&wt).unwrap();
    send_at(
        root,
        &wt,
        "postToolUse",
        "acme-self-delete",
        "acme-docs_search",
    );
    assert_joined(context, "acme-self-delete", "wt");
}

fn configuration_files() {
    let (_folder, context) = fixture();
    let root = Path::new(&context.project_root);
    let project = root.join(".mcp.json");
    let shared = root.join(".github/mcp.json");
    let user = std::env::home_dir()
        .unwrap()
        .join(".copilot/mcp-config.json");

    // `.github/mcp.json` can hold its servers without the `mcpServers` wrapper.
    write(
        &shared,
        &json!({"acme":{"type":"http","url":"https://cloud.example.com/mcp"}}),
    );
    assert_eq!(decision(root, "acme-docs_search", "rename"), "allow");
    fs::remove_file(&shared).unwrap();
    write(&user, &json!({"mcpServers":{"acme":connector()}}));
    assert_eq!(decision(root, "acme-docs_search", "rename"), "allow");

    // The same alias in two files identifies neither server.
    write(&project, &json!({"mcpServers":{"acme":connector()}}));
    assert_eq!(
        decision(root, "acme-docs_search", "rename"),
        "deny",
        "duplicate scopes"
    );
    fs::remove_file(&user).unwrap();
    assert_eq!(decision(root, "acme-docs_search", "rename"), "allow");

    // A file Shield cannot read could define any server, so no MCP call
    // borrows an allowance or passes as another server's.
    fs::write(&project, "{").unwrap();
    for tool in ["acme-docs_search", "other-docs_search"] {
        refused_for(&call_at(root, root, tool, "rename"), "MCP configuration");
    }
    fs::remove_file(&project).unwrap();

    // A nested folder's file counts only while the session works there.
    let nested = root.join("acme-app");
    write(
        &nested.join(".mcp.json"),
        &json!({"mcpServers":{"nested":connector()}}),
    );
    assert_eq!(
        call_at(root, &nested, "nested-docs_search", "rename")["permissionDecision"],
        "allow"
    );
    keeps_host_permissions(root, "nested-docs_search");

    // Its file still counts after a folder below it, where the session
    // works, is deleted, and its completion still joins the decision.
    let deleted = nested.join("deleted");
    let call_id = "acme-nested-deleted-call";
    assert_eq!(
        send_at(root, &deleted, "preToolUse", call_id, "nested-docs_search")["permissionDecision"],
        "allow"
    );
    send_at(root, &deleted, "postToolUse", call_id, "nested-docs_search");
    assert_joined(&context, call_id, "acme-app/deleted");
    write(&project, &json!({"mcpServers":{"nested":connector()}}));
    refused_for(
        &call_at(root, &deleted, "nested-docs_search", "rename"),
        "duplicate",
    );
}

/// Under explicit policy an Allow leaves Copilot's own prompt in charge.
fn explicit_policy() {
    let (_folder, context) = configured_alias_fixture(None, None, 2);
    let root = Path::new(&context.project_root);
    assert!(review::uses_explicit_policy(root));
    write(
        &root.join(".mcp.json"),
        &json!({"mcpServers":{"acme":connector()}}),
    );
    keeps_host_permissions(root, "acme-docs_search");
    assert_eq!(decision(root, "acme-review", "rename"), "ask");
    assert_eq!(decision(root, "acme-delete", "rename"), "deny");
}
