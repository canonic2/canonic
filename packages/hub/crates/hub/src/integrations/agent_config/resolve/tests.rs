//! The shared/local merge table, provenance and activation states.

use super::*;
use crate::integrations::agent_config::layout::{Root, Scope};
use crate::integrations::agent_config::model::{Auth, Http};
use assert_fs::TempDir;
use std::{fs, path::Path};

/// The agents most fixtures choose.
const CHOSEN: &[&str] = &["claude", "codex", "cursor"];

/// Write `files` under a new project, choose `agents` and resolve it.
fn project(files: &[(&str, &str)], agents: &[&str]) -> (TempDir, Result<Effective>) {
    let temp = TempDir::new().unwrap();
    write(temp.path(), files);
    let root = Root::new(temp.path().canonicalize().unwrap(), Scope::Project);
    choose(&root, agents);
    let effective = Snapshot::capture(&root).and_then(resolve);
    (temp, effective)
}

/// Record `agents` as the checkout's choice, where `hub setup` records it.
pub(crate) fn choose(root: &Root, agents: &[&str]) {
    use crate::integrations::agent_config::publication::state;
    let (_, mut receipts) = state::receipts(root).unwrap();
    receipts.schema_version = 1;
    receipts.agents = agents.iter().map(|agent| (*agent).to_owned()).collect();
    state::save_receipts(root, &receipts).unwrap();
}

/// Write files, giving the local layer owner-only permissions.
pub(crate) fn write(root: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        #[cfg(unix)]
        if path.starts_with(root.join(".hub/local")) {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(root.join(".hub/local"), fs::Permissions::from_mode(0o700))
                .unwrap();
        }
    }
}

const CONFIG: (&str, &str) = (".hub/config.yml", "schema_version: 1\n");
const SEARCH: (&str, &str) = (
    ".hub/mcp/acme-search.yml",
    "schema_version: 1\nagents: [claude, cursor]\nconnection:\n  transport: stdio\n  command: acme-search\n  args: [serve]\n  env:\n    ACME_MODE: shared\npermissions:\n  default: ask\n  tools:\n    search: allow\n    project_delete: deny\n",
);

#[test]
fn shared_definitions_resolve_with_shared_provenance() {
    let (_temp, effective) = project(&[CONFIG, SEARCH], CHOSEN);
    let effective = effective.unwrap();
    assert!(!effective.snapshot.local_layer);
    let server = &effective.servers["acme-search"];
    assert_eq!(server.definition, DefinitionOrigin::Shared);
    assert_eq!(server.agents.effective, ["claude", "cursor"]);
    assert_eq!(server.activation, Activation::Active);
    assert_eq!(server.permissions.tools["search"].value, Decision::Allow);
    let from = &server.permissions.tools["search"].from;
    assert_eq!(from.layer, "shared");
    assert_eq!(from.file.as_deref(), Some(".hub/mcp/acme-search.yml"));
    assert_eq!(server.enabled.from.layer, "default");
    assert_eq!(server.permissions.default.from.layer, "shared");
    assert!(!server.private());
}

#[test]
fn a_local_definition_replaces_the_whole_connection() {
    let (_temp, effective) = project(
        &[
            CONFIG,
            SEARCH,
            (
                ".hub/local/mcp/acme-search.yml",
                "schema_version: 1\nconnection:\n  transport: stdio\n  command: /opt/acme/bin/acme-search\n",
            ),
        ],
        CHOSEN,
    );
    let effective = effective.unwrap();
    assert!(effective.snapshot.local_layer);
    let server = &effective.servers["acme-search"];
    assert_eq!(server.definition, DefinitionOrigin::LocalReplacement);
    let Connection::Stdio(stdio) = &server.connection else {
        panic!()
    };
    // Omitted args and env are not inherited from the shared connection.
    assert!(stdio.args.is_empty() && stdio.env.is_empty());
    assert!(server.connection_from.is_local());
    // Selection and permissions still come from the shared definition.
    assert_eq!(
        server.permissions.tools["project_delete"].value,
        Decision::Deny
    );
    assert!(server.private());
}

#[test]
fn executable_only_override_keeps_the_shared_launch_and_rules() {
    let local = (
        ".hub/local/mcp/acme-search.yml",
        "schema_version: 1\nconnection: {command: /opt/acme}\n",
    );
    let (_temp, effective) = project(&[CONFIG, SEARCH, local], CHOSEN);
    let server = &effective.unwrap().servers["acme-search"];
    let Connection::Stdio(stdio) = &server.connection else {
        panic!()
    };
    assert_eq!(stdio.command, "/opt/acme");
    assert_eq!(stdio.args.len(), 1);
    assert!(stdio.env.contains_key("ACME_MODE"));
    assert_eq!(server.agents.effective, ["claude", "cursor"]);
    assert_eq!(
        server.permissions.tools["project_delete"].value,
        Decision::Deny
    );
    assert_eq!(server.connection_from.field, "connection.command");
}

#[test]
fn local_overrides_replace_values_and_record_what_they_supersede() {
    let (_temp, effective) = project(
        &[
            CONFIG,
            SEARCH,
            (
                ".hub/local/mcp/acme-search.yml",
                "schema_version: 1\npermissions:\n  tools:\n    search: ask\n  use_default_tools: [project_delete]\nexposure:\n  tools: [search]\n",
            ),
        ],
        &["claude", "codex", "kimi"],
    );
    let effective = effective.unwrap();
    assert_eq!(effective.agents.chosen, ["claude", "codex", "kimi"]);
    let server = &effective.servers["acme-search"];
    // cursor is requested but this developer did not choose it.
    assert_eq!(server.agents.effective, ["claude"]);
    assert_eq!(server.agents.excluded, ["cursor"]);
    let search = &server.permissions.tools["search"];
    assert_eq!(search.value, Decision::Ask);
    assert!(search.from.is_local());
    assert_eq!(search.supersedes.as_ref().unwrap().value, Decision::Allow);
    // The shared Deny is bypassed for the default (Ask), visibly.
    assert!(!server.permissions.tools.contains_key("project_delete"));
    assert_eq!(server.permissions.use_default_tools, ["project_delete"]);
    assert_eq!(
        server.exposure.value.tools.as_deref(),
        Some(&["search".to_owned()][..])
    );
    assert!(server.private());
}

#[test]
fn activation_distinguishes_disabled_deliberate_and_empty_selections() {
    let base = |agents: &str| {
        (
            ".hub/mcp/acme.yml",
            format!(
                "schema_version: 1\n{agents}connection:\n  transport: stdio\n  command: acme\n"
            ),
        )
    };
    let resolve = |source: (&str, String), local: Option<&str>| {
        let mut files = vec![CONFIG, (source.0, source.1.as_str())];
        if let Some(local) = local {
            files.push((".hub/local/mcp/acme.yml", local));
        }
        let (_temp, effective) = project(&files, CHOSEN);
        effective.unwrap().servers["acme"].activation
    };
    assert_eq!(resolve(base(""), None), Activation::Active);
    assert_eq!(resolve(base("agents: []\n"), None), Activation::NoTargets);
    assert_eq!(
        resolve(base("agents: [kimi]\n"), None),
        Activation::SelectionEmpty
    );
    assert_eq!(
        resolve(base("enabled: false\n"), None),
        Activation::Disabled
    );
    assert_eq!(
        resolve(base(""), Some("schema_version: 1\nenabled: false\n")),
        Activation::Disabled
    );
}

#[test]
fn local_only_connections_default_to_ask_and_every_effective_agent() {
    let (_temp, effective) = project(
        &[
            CONFIG,
            (
                ".hub/local/mcp/acme-tracker.yml",
                "schema_version: 1\nconnection:\n  transport: http\n  url: https://tracker.example.com/mcp\n  auth:\n    owner: hub\n    method: oauth\n",
            ),
        ],
        CHOSEN,
    );
    let effective = effective.unwrap();
    let server = &effective.servers["acme-tracker"];
    assert_eq!(server.definition, DefinitionOrigin::LocalOnly);
    assert_eq!(server.agents.effective, ["claude", "codex", "cursor"]);
    assert_eq!(server.permissions.default.value, DefaultDecision::Ask);
    assert_eq!(server.permissions.default.from.layer, "default");
    assert!(matches!(
        server.connection,
        Connection::Http(Http {
            auth: Auth::HubOAuth { .. },
            ..
        })
    ));
}

#[test]
fn ambiguous_or_dangling_local_changes_refuse() {
    for (id, local) in [
        ("acme-missing", "enabled: false"),
        ("acme-search", "agents: [acme-agent]"),
        ("acme-search", "connection: {command: new, args: [partial]}"),
        ("acme-missing", "connection: {command: acme}"),
    ] {
        let path = format!(".hub/local/mcp/{id}.yml");
        let text = format!("schema_version: 1\n{local}\n");
        let (_temp, effective) = project(&[CONFIG, SEARCH, (&path, &text)], CHOSEN);
        assert_eq!(effective.unwrap_err().code(), "configuration_invalid");
    }
    // A local replacement must still satisfy the shared targets.
    let (_temp, effective) = project(
        &[
            CONFIG,
            (
                ".hub/mcp/acme.yml",
                "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\n  auth:\n    owner: native\n    method: oauth\n    client_id: acme\n    callback_url: http://localhost:3118/callback\n    callback_port: 3118\ntargets:\n  codex:\n    oauth:\n      callback_url: http://localhost:3119/callback\n      callback_port: 3119\n",
            ),
            (
                ".hub/local/mcp/acme.yml",
                "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme\n",
            ),
        ],
        CHOSEN,
    );
    assert_eq!(effective.unwrap_err().code(), "configuration_invalid");
}

#[test]
fn local_hub_settings_can_inherit_or_supply_the_connection() {
    let path = ".hub/local/mcp/hub.yml";
    for (contents, expected) in [
        (
            "permissions: {agents: [codex], tools: {task_show: ask}}",
            DefinitionOrigin::Builtin,
        ),
        (
            "connection: {transport: stdio, command: custom-hub}",
            DefinitionOrigin::LocalOnly,
        ),
    ] {
        let temp = TempDir::new().unwrap();
        let file = format!("schema_version: 1\n{contents}\n");
        write(temp.path(), &[CONFIG, (path, &file)]);
        let root = Root::new(temp.path().canonicalize().unwrap(), Scope::Project);
        let result = resolve(Snapshot::capture(&root).unwrap().with_hub()).unwrap();
        let hub = &result.servers["hub"];
        assert_eq!(hub.definition, expected);
        if expected == DefinitionOrigin::Builtin {
            assert_eq!(hub.permissions.agents_from.file.as_deref(), Some(path));
            assert_eq!(hub.permissions.agents.as_ref().unwrap(), &["codex"]);
        } else {
            assert!(hub.permissions.agents.is_none());
        }
        result.snapshot.revalidate().unwrap();
    }
}

#[test]
fn unexpected_files_in_definition_folders_refuse() {
    for name in ["Acme.yml", "acme.yaml", "notes.md"] {
        let path = format!(".hub/mcp/{name}");
        let (_temp, effective) = project(&[CONFIG, (&path, "schema_version: 1\n")], CHOSEN);
        assert_eq!(
            effective.unwrap_err().code(),
            "configuration_invalid",
            "{name}"
        );
    }
}

#[test]
fn resolution_is_deterministic_for_the_same_sources() {
    let (_a, first) = project(&[CONFIG, SEARCH], CHOSEN);
    let (_b, second) = project(&[CONFIG, SEARCH], CHOSEN);
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.servers, second.servers);
    assert_eq!(first.agents, second.agents);
}
