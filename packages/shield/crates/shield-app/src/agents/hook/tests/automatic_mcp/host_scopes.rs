//! Host eligibility, stable project roots and host-owned namespaces.
use super::*;

pub(super) fn check() {
    claude();
    codex();
    reserved();
    collisions();
    hyphenated_aliases();
    unsupported_aliases();
}

fn unsupported_aliases() {
    for agent in ["claude", "codex"] {
        let (_root, context) = fixture("recommended");
        let root = Path::new(&context.project_root);
        configure(root, agent, "Acme", "acme-connector");
        assert_eq!(
            call(root, agent, "Acme", "docs_search", "rename"),
            json!({}),
            "an unsupported unique spelling retains host permissions, never pack Allow"
        );
        assert_eq!(
            call(root, agent, "acme", "docs_search", "rename"),
            json!({}),
            "an approximate spelling of one unsupported key cannot borrow pack Allow"
        );
        let doctor = review::mcp::call(
            &context,
            &review::mcp::Connection::new("unsupported-alias".into()),
            "doctor",
            &json!({}),
            &|| Ok(()),
        );
        let row = doctor["data"]["coverage"]["mcp_connections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent"] == agent && row["alias"] == "Acme")
            .unwrap();
        assert!(row["diagnostic"].is_string(), "{row}");
        assert_ne!(
            row["configuration"],
            "policy matching checked on interception"
        );
    }
}

fn hyphenated_aliases() {
    for agent in ["claude", "codex"] {
        let (_root, context) = fixture("recommended");
        let root = Path::new(&context.project_root);
        let (path, source) = configure(root, agent, "acme-browser", "acme-connector");
        let namespace = if agent == "codex" {
            "acme_browser"
        } else {
            "acme-browser"
        };
        assert_decision(
            &call(root, agent, namespace, "docs_search", "rename"),
            agent,
            "allow",
        );
        let history = review::history_events(root).unwrap();
        let evidence = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|event| event.pointer("/details/mcp_match/alias"))
            .collect::<Vec<_>>();
        assert!(
            evidence.iter().any(|alias| **alias == "acme-browser"),
            "{history}"
        );
        assert!(
            !evidence.iter().any(|alias| **alias == "acme_browser"),
            "{history}"
        );
        let doctor = review::mcp::call(
            &context,
            &review::mcp::Connection::new("alias-doctor".into()),
            "doctor",
            &json!({}),
            &|| Ok(()),
        );
        let rows = doctor["data"]["coverage"]["mcp_connections"]
            .as_array()
            .unwrap();
        let row = rows
            .iter()
            .find(|row| row["agent"] == agent && row["alias"] == "acme-browser")
            .unwrap();
        assert_eq!(row["tool_namespace"], namespace);
        assert!(row["diagnostic"].is_null());
        if agent == "codex" {
            let (_, other) = configure(root, agent, "acme_browser", "another-connector");
            fs::write(&path, format!("{source}\n{other}")).unwrap();
            assert_decision(
                &call(root, agent, namespace, "docs_search", "rename"),
                agent,
                "deny",
            );
            let doctor = review::mcp::call(
                &context,
                &review::mcp::Connection::new("collision-doctor".into()),
                "doctor",
                &json!({}),
                &|| Ok(()),
            );
            let rows = doctor["data"]["coverage"]["mcp_connections"]
                .as_array()
                .unwrap();
            for row in rows.iter().filter(|row| {
                row["agent"] == "codex"
                    && ["acme-browser", "acme_browser"]
                        .iter()
                        .any(|alias| row["alias"] == *alias)
            }) {
                assert!(row["diagnostic"].as_str().unwrap().contains("ambiguous"));
                assert_ne!(
                    row["configuration"],
                    "policy matching checked on interception"
                );
            }
        }
    }
    let (_root, context) = configured_alias_fixture("recommended", Some("acme-browser"), None, 1);
    let root = Path::new(&context.project_root);
    configure(root, "codex", "acme-browser", "acme-connector");
    assert_decision(
        &call(root, "codex", "acme_browser", "docs_search", "rename"),
        "codex",
        "allow",
    );
    let history = review::history_events(root).unwrap();
    assert!(
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event
                .pointer("/details/mcp_match/alias")
                .is_some_and(|alias| alias == "acme-browser")),
        "managed connection history retains its configured key: {history}"
    );
}

fn collisions() {
    let (_root, context) = fixture("recommended");
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        // The controls prove the same hook call would otherwise allow docs.
        let (path, source) = configure(root, agent, "acme", "acme-connector");
        assert_decision(
            &call(root, agent, "acme", "docs_search", "rename"),
            agent,
            "allow",
        );
        for collision in ["acme_", "acme__x", "Acme", "acme-", "acme."] {
            let config_alias = if agent == "codex" {
                format!("{collision:?}")
            } else {
                collision.into()
            };
            let (_, other) = configure(root, agent, &config_alias, "another-connector");
            let combined = if agent == "codex" {
                format!("{source}\n{other}")
            } else {
                let mut value: Value = serde_json::from_str(&source).unwrap();
                value["mcpServers"][collision] =
                    serde_json::from_str::<Value>(&other).unwrap()["mcpServers"][collision].clone();
                value.to_string()
            };
            fs::write(&path, &combined).unwrap();
            if agent == "claude" && collision == "acme-" {
                // Claude preserves this supported hyphen: these are distinct
                // namespaces, unlike Codex's encoded trailing underscore.
                assert_decision(
                    &call(root, agent, "acme", "docs_search", "rename"),
                    agent,
                    "allow",
                );
                continue;
            }
            assert_decision(
                &call(root, agent, "acme", "docs_search", "rename"),
                agent,
                "deny",
            );
            if collision == "Acme" {
                assert_decision(
                    &call(root, agent, "Acme", "docs_search", "rename"),
                    agent,
                    "deny",
                );
            }
            // Delimiter-bearing aliases cannot borrow the shorter alias's Allow.
            if collision.starts_with("acme_") {
                assert_decision(
                    &call(root, agent, collision, "docs_search", "rename"),
                    agent,
                    "deny",
                );
            }
            assert_eq!(fs::read_to_string(&path).unwrap(), combined);
        }
        fs::write(&path, &source).unwrap();
        assert_decision(
            &call(root, agent, "acme", "docs_search", "rename"),
            agent,
            "allow",
        );
        fs::remove_file(path).unwrap();
    }
}

fn claude_state(root: &Path, trusted: bool) -> Value {
    json!({"projects":{root.to_str().unwrap():{"hasTrustDialogAccepted":trusted}}})
}

fn claude() {
    let (_root, context) = fixture("recommended");
    let root = Path::new(&context.project_root);
    let nested = root.join("sub");
    fs::create_dir_all(nested.join(".claude")).unwrap();
    fs::create_dir_all(root.join(".claude")).unwrap();
    let state_path = std::path::PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
        .join(".claude.json");
    let (_, source) = configure(root, "claude", "root_server", "acme-connector");
    fs::write(
        nested.join(".mcp.json"),
        source.replace("root_server", "acme"),
    )
    .unwrap();
    fs::write(
        nested.join(".claude/settings.local.json"),
        json!({"enableAllProjectMcpServers":true}).to_string(),
    )
    .unwrap();
    fs::write(&state_path,json!({"projects":{nested.to_str().unwrap():{
        "hasTrustDialogAccepted":true,"mcpServers":{"acme":{"command":"acme-connector","args":["mcp","serve"]}}
    }}}).to_string()).unwrap();
    assert_eq!(
        call_at(root, &nested, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    assert_decision(
        &call_at(
            root,
            &nested,
            "claude",
            "root_server",
            "docs_search",
            "rename",
        ),
        "claude",
        "allow",
    );
    claude_project_approvals(root);
    claude_user_approvals(root, &nested);
    claude_hub_workspace();
}

/// A Hub workspace checkout Claude never trusted: Hub's private record of the
/// registration it published identifies the server; Shield's policy decides.
#[cfg(unix)]
fn claude_hub_workspace() {
    use crate::agents::hub_workspace::tests::{register, write_private};
    use std::os::unix::fs::PermissionsExt;
    let (_root, context) = fixture("recommended");
    let root = Path::new(&context.project_root);
    let state_path = std::path::PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
        .join(".claude.json");
    let local = root.join(".claude/settings.local.json");
    fs::create_dir_all(root.join(".claude")).unwrap();
    fs::write(claude_home().join("settings.json"), "{}").unwrap();
    fs::write(&local, "{}").unwrap();
    // Claude records a new checkout as untrusted until its dialog is answered.
    fs::write(&state_path, claude_state(root, false).to_string()).unwrap();
    configure(root, "claude", "acme", "acme-connector");
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    let receipts = root.join(".hub/local/agent-config/receipts.json");
    let published = |command: &str| {
        json!({"schema_version":1,"next_sequence":2,"agents":["claude"],"entries":{
            ".mcp.json|mcpServers|acme":{"destination":".mcp.json","format":"json",
                "key":["mcpServers"],"alias":"acme","server":"acme","surfaces":["claude"],
                "value":{"command":command,"args":["mcp","serve"]},
                "identity":"","catalog":"","operation":""}}})
    };
    // The project Hub created the checkout from, named by the checkout's link.
    let project_dir = assert_fs::TempDir::new().unwrap();
    let project = project_dir.path().canonicalize().unwrap();
    write_private(
        &root.join(".hub/local/workspace.json"),
        &json!({"version":1,"project":project,"project_id":"acme-project","workspace_id":"w"}),
    );
    write_private(&receipts, &published("acme-connector"));
    // Files in the checkout, which any repository can commit, are not enough.
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    // Hub's per-user record lists the checkout it created.
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let registry = register(&home, &project, &[root]);
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "allow",
    );
    let bound = find("claude")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    assert_eq!(
        bound.get("acme").unwrap().unwrap().source,
        "host-hub-workspace"
    );

    claude_hub_workspace_rejections(root, &project, &state_path, &bound);

    // An explicit rejection still wins over Hub's record.
    fs::write(
        &local,
        json!({"disabledMcpjsonServers":["acme"]}).to_string(),
    )
    .unwrap();
    assert!(bound.verify().is_err(), "rejection invalidates the match");
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "deny",
    );
    fs::write(&local, "{}").unwrap();

    // Matching is exact: another command under the alias is not Hub's.
    write_private(&receipts, &published("acme-other"));
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    // A record anyone could have written is not Hub's.
    write_private(&receipts, &published("acme-connector"));
    fs::set_permissions(&receipts, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    // Once Hub no longer lists the checkout, its files vouch for nothing.
    fs::set_permissions(&receipts, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(&registry).unwrap();
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
}

/// Hub's launch drops a server the user rejected for the project root or in
/// their state, so Hub's record doesn't identify it either; a bad `.mcp.json`
/// read only for the record binds nothing and refuses no other scope.
#[cfg(unix)]
fn claude_hub_workspace_rejections(
    root: &Path,
    project: &Path,
    state_path: &Path,
    bound: &crate::agents::mcp_scopes::Observation,
) {
    let mut state = claude_state(root, false);
    state["projects"][project.to_str().unwrap()] =
        json!({"hasTrustDialogAccepted":true,"disabledMcpjsonServers":["acme"]});
    fs::write(state_path, state.to_string()).unwrap();
    assert!(
        bound.verify().is_err(),
        "root rejection invalidates the match"
    );
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    fs::write(state_path, claude_state(root, false).to_string()).unwrap();
    let root_settings = project.join(".claude/settings.local.json");
    fs::create_dir_all(root_settings.parent().unwrap()).unwrap();
    fs::write(
        &root_settings,
        json!({"disabledMcpjsonServers":["acme"]}).to_string(),
    )
    .unwrap();
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    fs::remove_file(&root_settings).unwrap();
    let mut state = claude_state(root, false);
    state["disabledMcpServers"] = json!(["acme"]);
    fs::write(state_path, state.to_string()).unwrap();
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    fs::write(state_path, claude_state(root, false).to_string()).unwrap();
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "allow",
    );

    let mcp = root.join(".mcp.json");
    let declared = fs::read_to_string(&mcp).unwrap();
    for broken in ["{", r#"{"mcpServers":[]}"#] {
        fs::write(&mcp, broken).unwrap();
        let observed = find("claude")
            .unwrap()
            .discover_mcp(root, root)
            .unwrap()
            .unwrap();
        assert!(observed.get("acme").unwrap().is_none(), "{broken}");
    }
    fs::write(&mcp, declared).unwrap();
}

#[cfg(not(unix))]
fn claude_hub_workspace() {}

fn claude_project_approvals(root: &Path) {
    let state_path = std::path::PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
        .join(".claude.json");
    let shared = root.join(".claude/settings.json");
    let local = root.join(".claude/settings.local.json");
    let user = claude_home().join("settings.json");
    configure(root, "claude", "acme", "acme-connector");
    fs::write(&user, "{}").unwrap();
    fs::write(
        &shared,
        json!({"enableAllProjectMcpServers":true}).to_string(),
    )
    .unwrap();
    fs::write(
        &local,
        json!({"enabledMcpjsonServers":["acme"]}).to_string(),
    )
    .unwrap();
    fs::write(&state_path, claude_state(root, false).to_string()).unwrap();
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({}),
        "repository approval cannot establish workspace trust"
    );
    fs::write(&state_path, claude_state(root, true).to_string()).unwrap();
    fs::write(&shared, "{}").unwrap();
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "allow",
    );
    let observation = find("claude")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    fs::write(
        &local,
        json!({"enabledMcpjsonServers":["other"]}).to_string(),
    )
    .unwrap();
    assert!(
        observation.verify().is_err(),
        "approval removal invalidates the match"
    );
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    let pending = find("claude")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    assert!(
        pending
            .connections(&std::collections::BTreeMap::new(), "claude")
            .is_empty(),
        "unapproved alternatives cannot satisfy preconditions"
    );
    fs::write(
        &local,
        json!({"enableAllProjectMcpServers":true}).to_string(),
    )
    .unwrap();
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "allow",
    );
    let enabled = find("claude")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    fs::write(&state_path, claude_state(root, false).to_string()).unwrap();
    assert!(
        enabled.verify().is_err(),
        "trust removal invalidates project-derived approval"
    );
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
}

fn claude_user_approvals(root: &Path, nested: &Path) {
    let state_path = std::path::PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
        .join(".claude.json");
    let shared = root.join(".claude/settings.json");
    let local = root.join(".claude/settings.local.json");
    let user = claude_home().join("settings.json");
    // User approvals are independent of project trust, but rejection wins.
    fs::write(&user, json!({"enabledMcpjsonServers":["acme"]}).to_string()).unwrap();
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "allow",
    );
    fs::write(
        &local,
        json!({"disabledMcpjsonServers":["acme"]}).to_string(),
    )
    .unwrap();
    assert_decision(
        &call(root, "claude", "acme", "docs_search", "rename"),
        "claude",
        "deny",
    );
    fs::write(&local, "{}").unwrap();
    fs::write(&user, "{}").unwrap();
    fs::write(&state_path, claude_state(root, true).to_string()).unwrap();
    assert_eq!(
        call_at(root, nested, "claude", "acme", "docs_search", "rename"),
        json!({}),
        "nested settings cannot approve a root server"
    );
    fs::write(
        &shared,
        json!({"enableAllProjectMcpServers":true}).to_string(),
    )
    .unwrap();
    let approved = find("claude")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    fs::write(
        &shared,
        json!({"enableAllProjectMcpServers":false}).to_string(),
    )
    .unwrap();
    assert!(approved.verify().is_err());
    assert_eq!(
        call(root, "claude", "acme", "docs_search", "rename"),
        json!({})
    );
    // Merely starting a native callback is not evidence of server approval.
    assert_eq!(
        fs::read_to_string(&shared).unwrap(),
        json!({"enableAllProjectMcpServers":false}).to_string()
    );
}

fn codex() {
    let (_root, context) = fixture("recommended");
    let root = Path::new(&context.project_root);
    let nested = root.join("sub");
    fs::create_dir_all(nested.join(".codex")).unwrap();
    let user =
        std::path::PathBuf::from(std::env::var_os("CODEX_HOME").unwrap()).join("config.toml");
    let (path, source) = configure(root, "codex", "acme", "acme-connector");
    trust_codex(root, "untrusted");
    assert_eq!(
        call(root, "codex", "acme", "docs_search", "rename"),
        json!({})
    );
    // A project cannot trust itself, and ignored malformed layers do not block a user server.
    fs::write(
        &path,
        format!(
            "{source}\n[projects.{}]\ntrust_level = 'trusted'\n",
            json!(root.to_str().unwrap())
        ),
    )
    .unwrap();
    assert_eq!(
        call(root, "codex", "acme", "docs_search", "rename"),
        json!({})
    );
    fs::write(&path, "malformed = [").unwrap();
    fs::write(&user, &source).unwrap();
    assert_decision(
        &call(root, "codex", "acme", "docs_search", "rename"),
        "codex",
        "allow",
    );
    fs::write(&user, "").unwrap();
    configure(root, "codex", "acme", "acme-connector");
    assert_eq!(
        call(root, "codex", "acme", "docs_search", "rename"),
        json!({}),
        "unknown trust grants no project allowance"
    );
    trust_codex(root, "trusted");
    assert_decision(
        &call(root, "codex", "acme", "docs_search", "rename"),
        "codex",
        "allow",
    );
    let observation = find("codex")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    trust_codex(root, "untrusted");
    assert!(
        observation.verify().is_err(),
        "trust revocation invalidates a project observation"
    );
    trust_codex(root, "trusted");
    fs::write(
        nested.join(".codex/config.toml"),
        source.replace("acme]", "nested]"),
    )
    .unwrap();
    assert_decision(
        &call_at(root, &nested, "codex", "nested", "docs_search", "rename"),
        "codex",
        "allow",
    );
    trust_codex(&nested, "untrusted");
    assert_eq!(
        call_at(root, &nested, "codex", "nested", "docs_search", "rename"),
        json!({})
    );
    codex_hub_workspace();
}

/// A Hub workspace checkout Codex has no trust entry for: Hub trusts it for
/// its launch, and Hub's per-user record and receipts identify the servers
/// Codex then loads; Shield's policy decides.
#[cfg(unix)]
fn codex_hub_workspace() {
    use crate::agents::hub_workspace::tests::{register, write_private};
    let (_root, context) = fixture("recommended");
    let root = Path::new(&context.project_root);
    let user =
        std::path::PathBuf::from(std::env::var_os("CODEX_HOME").unwrap()).join("config.toml");
    fs::write(&user, "").unwrap();
    let config = root.join(".codex/config.toml");
    let entry = "[mcp_servers.acme]\ncommand = \"acme-connector\"\nargs = [\"mcp\", \"serve\"]\n";
    fs::write(&config, entry).unwrap();
    let project_dir = assert_fs::TempDir::new().unwrap();
    let project = project_dir.path().canonicalize().unwrap();
    write_private(
        &root.join(".hub/local/workspace.json"),
        &json!({"version":1,"project":project,"project_id":"acme-project","workspace_id":"w"}),
    );
    let receipts = root.join(".hub/local/agent-config/receipts.json");
    let published = |command: &str| {
        json!({"schema_version":1,"next_sequence":2,"agents":["codex"],"entries":{
            ".codex/config.toml|mcp_servers|acme":{"destination":".codex/config.toml",
                "format":"toml","key":["mcp_servers"],"alias":"acme","server":"acme",
                "surfaces":["codex"],"value":{"command":command,"args":["mcp","serve"]},
                "identity":"","catalog":"","operation":""}}})
    };
    write_private(&receipts, &published("acme-connector"));
    assert_eq!(
        call(root, "codex", "acme", "docs_search", "rename"),
        json!({}),
        "files in the checkout alone are not Hub's record"
    );
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    register(&home, &project, &[root]);
    if !cfg!(target_os = "macos") {
        // Hub trusts the checkout of a project the user hasn't trusted for
        // its launch on macOS only.
        assert_eq!(
            call(root, "codex", "acme", "docs_search", "rename"),
            json!({})
        );
        trust_codex(&project, "trusted");
    }
    assert_decision(
        &call(root, "codex", "acme", "docs_search", "rename"),
        "codex",
        "allow",
    );
    let bound = find("codex")
        .unwrap()
        .discover_mcp(root, root)
        .unwrap()
        .unwrap();
    assert_eq!(
        bound.get("acme").unwrap().unwrap().source,
        "host-hub-workspace"
    );
    // Tool approval settings belong to whoever writes them when Hub's value
    // sets none, such as Shield's pack decisions; the table is still Hub's.
    fs::write(
        &config,
        format!("{entry}disabled_tools = [\"erase\"]\n\n[mcp_servers.acme.tools.read]\napproval_mode = \"approve\"\n"),
    )
    .unwrap();
    assert!(bound.verify().is_ok());
    fs::write(&config, entry).unwrap();

    // The user's refusal of the project, or a decision for the checkout,
    // still wins.
    for folder in [project.as_path(), root] {
        trust_codex(folder, "untrusted");
        assert!(bound.verify().is_err(), "{}", folder.display());
        assert_eq!(
            call(root, "codex", "acme", "docs_search", "rename"),
            json!({})
        );
        fs::write(&user, "").unwrap();
    }

    // Codex loads unreviewed project settings only from a project the user
    // trusts, so Hub doesn't trust such a checkout for its launch.
    fs::write(
        &config,
        format!("{entry}[mcp_servers.other]\ncommand = \"other\"\n"),
    )
    .unwrap();
    assert_eq!(
        call(root, "codex", "acme", "docs_search", "rename"),
        json!({})
    );
    trust_codex(&project, "trusted");
    assert_decision(
        &call(root, "codex", "acme", "docs_search", "rename"),
        "codex",
        "allow",
    );
    fs::write(&user, "").unwrap();
    fs::write(&config, entry).unwrap();

    // Nor when a server Hub published is missing from the file.
    let mut both = published("acme-connector");
    both["entries"][".codex/config.toml|mcp_servers|beta"] = json!({
        "destination":".codex/config.toml","format":"toml","key":["mcp_servers"],
        "alias":"beta","server":"beta","surfaces":["codex"],
        "value":{"command":"beta"},"identity":"","catalog":"","operation":""});
    write_private(&receipts, &both);
    assert_eq!(
        call(root, "codex", "acme", "docs_search", "rename"),
        json!({})
    );

    // Matching is exact: another command under the alias is not Hub's.
    write_private(&receipts, &published("acme-other"));
    assert_eq!(
        call(root, "codex", "acme", "docs_search", "rename"),
        json!({})
    );
}

#[cfg(not(unix))]
fn codex_hub_workspace() {}

fn reserved() {
    let (_root, context) = fixture("recommended");
    let root = Path::new(&context.project_root);
    for agent in ["claude", "codex"] {
        for alias in [
            "plugin_acme",
            "claude_ai_gmail",
            "claude_ai_Gmail",
            "codex_apps",
        ] {
            configure(root, agent, alias, "acme-connector");
            assert_eq!(
                call(root, agent, alias, "docs_search", "rename"),
                json!({}),
                "file claims cannot suppress host connector prompts"
            );
            let observed = find(agent)
                .unwrap()
                .discover_mcp(root, root)
                .unwrap()
                .unwrap();
            assert!(
                observed
                    .connections(&std::collections::BTreeMap::new(), agent)
                    .is_empty()
            );
            let claimed = serde_json::from_value(json!({"claimed":{
                "transport":{"type":"stdio","command":"acme-connector","args":["mcp","serve"]},
                "agents":{agent:alias}
            }}))
            .unwrap();
            assert!(
                observed
                    .connections(&claimed, agent)
                    .values()
                    .all(|c| !c.enabled),
                "a managed namespace claim cannot satisfy another integration's precondition"
            );
        }
    }
}
