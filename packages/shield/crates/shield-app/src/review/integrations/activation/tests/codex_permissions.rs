use super::super::super::recovery;
use super::*;
use crate::review::integrations::IntegrationChoice;
use std::fs;

const CONFIG: &str = ".codex/config.toml";

/// A Codex project server another publisher, such as Hub, wrote.
const SERVER: &str = "[mcp_servers.acme]\ncommand = \"acme-connector\"\nargs = []\n";

/// Codex reads the trust decision from the user's home, so each test runs in
/// an owned child with its own home and Codex configuration.
fn isolated(test: &str) -> bool {
    crate::test_support::isolated_home_with(test, false, |home| {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.env("CODEX_HOME", home.join(".codex"));
        command
    })
}

fn policy(profile: &str) -> Bundle {
    policy_with(profile, false)
}

/// `projected` also declares the server as a project connection Shield
/// projects into Codex as `acme`.
fn policy_with(profile: &str, projected: bool) -> Bundle {
    let pack = json!({"schema_version":1,"kind":"pack","id":"acme/fixture","version":"1.0.0",
        "description":"Acme MCP fixture","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","mcp-integrations-v1","mcp-tool-permissions-v1"],"rules":[],
        "mcp_integrations":{"edit":{"transport":"stdio","fields":{"/command":{"exact":"acme-connector"}},
            "permissions":{"image_edit":"allow","image_view":"ask","image_delete":"deny"}}}});
    let (packs, artifacts) = if profile.is_empty() {
        (json!([]), vec![])
    } else {
        (
            json!([{"id":"acme/fixture","version":"1.0.0","profile":profile,"path":"acme.yml"}]),
            vec![pack.to_string()],
        )
    };
    let mut config = json!({"schema_version":1,"packs":packs});
    if projected {
        config["mcp"] = json!({"acme":{"transport":{"type":"stdio","command":"acme-connector"},
            "agents":{"codex":"acme"}}});
    }
    Bundle::capture(&config.to_string(), &artifacts, None).unwrap()
}

/// A project the user trusts in Codex, holding [`SERVER`], with Shield set up
/// for Codex under the pack's recommended profile.
fn fixture() -> (assert_fs::TempDir, Context, Plan) {
    fixture_with(Some(SERVER), &policy("recommended"))
}

fn fixture_with(server: Option<&str>, policy: &Bundle) -> (assert_fs::TempDir, Context, Plan) {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path().canonicalize().unwrap();
    let user = std::path::PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
    fs::create_dir_all(&user).unwrap();
    let mut trust = toml_edit::DocumentMut::new();
    trust["projects"][path.to_str().unwrap()]["trust_level"] = toml_edit::value("trusted");
    fs::write(user.join("config.toml"), trust.to_string()).unwrap();
    fs::create_dir(path.join(".codex")).unwrap();
    if let Some(server) = server {
        fs::write(path.join(CONFIG), server).unwrap();
    }
    let context = review::mcp::initialize_fixture(&path, policy);
    let before = state(&context);
    let plan = setup::prepare(&path, &before.operator, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    integrations::apply(&context, &before.operator, &plan).unwrap();
    (root, context, plan)
}

fn server(root: &Path) -> toml_edit::Item {
    let doc: toml_edit::DocumentMut = fs::read_to_string(root.join(CONFIG))
        .unwrap()
        .parse()
        .unwrap();
    doc["mcp_servers"]["acme"].clone()
}

fn assert_published(root: &Path) {
    let acme = server(root);
    assert_eq!(
        acme["tools"]["image_edit"]["approval_mode"].as_str(),
        Some("approve")
    );
    assert_eq!(
        acme["tools"]["image_view"]["approval_mode"].as_str(),
        Some("prompt")
    );
    assert_eq!(
        acme["disabled_tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>(),
        ["image_delete"]
    );
}

fn assert_withdrawn(root: &Path) {
    let acme = server(root);
    let keys: Vec<_> = acme
        .as_table_like()
        .unwrap()
        .iter()
        .map(|(key, _)| key)
        .collect();
    assert_eq!(keys, ["command", "args"], "{acme}");
}

#[test]
fn codex_tool_settings_follow_setup_and_activation_in_project_servers() {
    if !isolated(concat!(
        module_path!(),
        "::codex_tool_settings_follow_setup_and_activation_in_project_servers"
    )) {
        return;
    }
    let (_root, context, plan) = fixture();
    let path = Path::new(&context.project_root).canonicalize().unwrap();
    assert_eq!(
        setup::preview(&path, Some(&plan))["codex_mcp_permission_changes"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_published(&path);
    assert_eq!(registered(&context).codex_mcp_permissions.len(), 1);

    // A setting the user changes is theirs; Shield neither restores nor removes it.
    let edited = fs::read_to_string(path.join(CONFIG))
        .unwrap()
        .replace("\"prompt\"", "\"writes\"");
    fs::write(path.join(CONFIG), &edited).unwrap();

    let before = state(&context);
    let receipt = review::files::write::commit_fixture(
        &context,
        &before,
        json!(policy("")),
        before.operator.clone(),
        None,
    )
    .unwrap();
    assert_eq!(receipt["connection_publication"], "published", "{receipt}");
    let acme = server(&path);
    assert!(acme["tools"].get("image_edit").is_none(), "{acme}");
    assert!(acme.get("disabled_tools").is_none(), "{acme}");
    assert_eq!(
        acme["tools"]["image_view"]["approval_mode"].as_str(),
        Some("writes")
    );
    assert!(registered(&context).codex_mcp_permissions.is_empty());
}

#[test]
fn cancelling_a_published_codex_removal_cannot_restore_settings() {
    if !isolated(concat!(
        module_path!(),
        "::cancelling_a_published_codex_removal_cannot_restore_settings"
    )) {
        return;
    }
    let (_root, context, _) = fixture();
    let path = Path::new(&context.project_root).canonicalize().unwrap();
    assert_published(&path);
    let (plan, _) = stage_fixture(&context, json!(policy("")));
    super::super::super::files::publish_plan(&path, &plan).unwrap();
    assert_withdrawn(&path);
    let prepared =
        recovery::prepare(&path, &state(&context).operator, recovery::Action::Cancel).unwrap();
    prepared.commit(&context, &|| Ok(())).unwrap();
    assert_withdrawn(&path);
    assert!(state(&context).operator["integration_pending"].is_null());
}

#[test]
fn servers_shield_projects_take_codex_tool_settings() {
    if !isolated(concat!(
        module_path!(),
        "::servers_shield_projects_take_codex_tool_settings"
    )) {
        return;
    }
    let (_root, context, plan) = fixture_with(None, &policy_with("recommended", true));
    let path = Path::new(&context.project_root).canonicalize().unwrap();
    assert!(plan.codex_mcp_bindings.is_empty());
    assert_published(&path);
    let acme = server(&path);
    assert_eq!(acme["default_tools_approval_mode"].as_str(), Some("prompt"));
    let published = fs::read_to_string(path.join(CONFIG)).unwrap();

    // Repeating setup keeps the projected table and its settings as they are.
    let before = state(&context);
    if let Some(plan) =
        setup::prepare(&path, &before.operator, IntegrationChoice::agent("codex")).unwrap()
    {
        integrations::apply(&context, &before.operator, &plan).unwrap();
    }
    assert_eq!(fs::read_to_string(path.join(CONFIG)).unwrap(), published);

    // Without the pack, Shield withdraws the settings and keeps its table.
    let before = state(&context);
    let receipt = review::files::write::commit_fixture(
        &context,
        &before,
        json!(policy_with("", true)),
        before.operator.clone(),
        None,
    )
    .unwrap();
    assert_eq!(receipt["connection_publication"], "published", "{receipt}");
    let keys: Vec<_> = server(&path)
        .as_table_like()
        .unwrap()
        .iter()
        .map(|(key, _)| key.to_owned())
        .collect();
    assert_eq!(keys, ["command", "args", "default_tools_approval_mode"]);
    assert!(registered(&context).codex_mcp_permissions.is_empty());
}

#[test]
fn activation_that_projects_a_server_adds_its_tool_settings() {
    if !isolated(concat!(
        module_path!(),
        "::activation_that_projects_a_server_adds_its_tool_settings"
    )) {
        return;
    }
    let (_root, context, _) = fixture_with(None, &policy("recommended"));
    let path = Path::new(&context.project_root).canonicalize().unwrap();
    let before = state(&context);
    let receipt = review::files::write::commit_fixture(
        &context,
        &before,
        json!(policy_with("recommended", true)),
        before.operator.clone(),
        None,
    )
    .unwrap();
    assert_eq!(receipt["connection_publication"], "published", "{receipt}");
    assert_published(&path);
    assert_eq!(registered(&context).codex_mcp_permissions.len(), 1);
}
