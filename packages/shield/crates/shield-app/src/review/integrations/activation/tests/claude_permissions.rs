use super::super::super::{claude_permissions as publication, recovery};
use super::*;
use crate::review::integrations::IntegrationChoice;
use std::fs;

const SETTINGS: &str = ".claude/settings.local.json";

fn policy(profile: &str, alias: Option<&str>, version: &str) -> Bundle {
    policy_in(profile, alias, version, false)
}

/// `neutral` declares the agent-neutral `permissions` form instead of the
/// Claude-only `agents.claude.permissions` form published packs use.
fn policy_in(profile: &str, alias: Option<&str>, version: &str, neutral: bool) -> Bundle {
    let mut pack = json!({"schema_version":1,"kind":"pack","id":"acme/fixture","version":version,
        "description":"Acme MCP fixture","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","mcp-integrations-v1","claude-mcp-permissions-v1"],"rules":[],
        "mcp_integrations":{"edit":{"transport":"stdio","fields":{"/command":{"exact":"acme-connector"}},
            "agents":{"claude":{"permissions":{"image_edit":{"loose":"allow","recommended":"allow","strict":"deny"},
                "image_view":"ask","image_delete":"deny","image_list":"allow"}}}}}});
    if version == "1.1.0" {
        pack["mcp_integrations"]["edit"]["agents"]["claude"]["permissions"]["image_edit"] =
            json!("ask");
    }
    if neutral {
        let integration = &mut pack["mcp_integrations"]["edit"];
        integration["permissions"] = integration["agents"]["claude"]["permissions"].take();
        integration.as_object_mut().unwrap().remove("agents");
        pack["capabilities"][2] = json!("mcp-tool-permissions-v1");
    }
    let packs = if profile.is_empty() {
        json!([])
    } else {
        json!([{"id":"acme/fixture","version":version,"profile":profile,"path":"acme.yml"}])
    };
    let mut config = json!({"schema_version":1,"packs":packs});
    if let Some(alias) = alias {
        let enabled = !alias.is_empty();
        config["mcp"] = json!({"acme":{"transport":{"type":"stdio","command":"acme-connector"},
            "agents":{"claude":if enabled { alias } else { "acme-images" }},"enabled":enabled}});
    }
    let artifacts = if profile.is_empty() {
        vec![]
    } else {
        vec![pack.to_string()]
    };
    Bundle::capture(&config.to_string(), &artifacts, None).unwrap()
}

fn activate(context: &Context, profile: &str, alias: &str, version: &str) -> Value {
    let before = state(context);
    review::files::write::commit_fixture(
        context,
        &before,
        json!(policy(profile, Some(alias), version)),
        before.operator.clone(),
        None,
    )
    .unwrap()
}

fn settings(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(root.join(SETTINGS)).unwrap()).unwrap()
}

fn permissions(root: &Path) -> Value {
    let mut permissions = settings(root)["permissions"].clone();
    for key in ["allow", "ask", "deny"] {
        if let Some(entries) = permissions[key].as_array_mut() {
            entries.retain(|entry| !entry.as_str().unwrap().starts_with("mcp__shield__"));
        }
    }
    permissions
}

fn apply_setup(context: &Context, choice: IntegrationChoice) -> Plan {
    let before = state(context);
    let plan = setup::prepare(Path::new(&context.project_root), &before.operator, choice)
        .unwrap()
        .unwrap();
    integrations::apply(context, &before.operator, &plan).unwrap();
    plan
}

#[test]
fn agent_neutral_permissions_publish_the_same_claude_entries() {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context = review::mcp::initialize_fixture(path, &policy("", Some("acme-images"), "1.0.0"));
    apply_setup(&context, IntegrationChoice::agent("claude"));
    let before = state(&context);
    let receipt = review::files::write::commit_fixture(
        &context,
        &before,
        json!(policy_in("recommended", Some("acme-images"), "1.0.0", true)),
        before.operator.clone(),
        None,
    )
    .unwrap();
    assert_eq!(receipt["connection_publication"], "published", "{receipt}");
    let published = permissions(path);
    for (list, tools) in [
        ("allow", ["image_edit", "image_list"].as_slice()),
        ("ask", &["image_view"]),
        ("deny", &["image_delete"]),
    ] {
        for tool in tools {
            let entry = json!(format!("mcp__acme-images__{tool}"));
            assert!(
                published[list].as_array().unwrap().contains(&entry),
                "{list} {published}"
            );
        }
    }
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one setup carries the same owned and user entries through the activation lifecycle"
)]
fn claude_mcp_permissions_follow_activation_and_preserve_user_entries() {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context = review::mcp::initialize_fixture(path, &policy("", Some("acme-images"), "1.0.0"));
    fs::create_dir(path.join(".claude")).unwrap();
    fs::write(
        path.join(SETTINGS),
        json!({"permissions":{
        "allow":["mcp__acme-images__image_list","Read"],
        "ask":["mcp__acme-images__image_edit","Bash"],
        "deny":["mcp__user_server"],"defaultMode":"acceptEdits"},"userSetting":true})
        .to_string(),
    )
    .unwrap();
    apply_setup(&context, IntegrationChoice::agent("claude"));
    let receipt = activate(&context, "recommended", "acme-images", "1.0.0");
    assert_eq!(receipt["connection_publication"], "published", "{receipt}");
    let before = state(&context);
    let mut metadata = before.operator.clone();
    let pending = setup::prepare(path, &metadata, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    metadata["integration_pending"] = json!(pending);
    let evaluator = review::files::load(path).unwrap().evaluator;
    assert!(
        super::prepare(
            path,
            &metadata,
            &connections(&before),
            evaluator.effective().mcp_connections(),
            evaluator.revision(),
            &evaluator
        )
        .unwrap()
        .is_none()
    );
    let initial = permissions(path);
    assert_eq!(
        initial["allow"],
        json!([
            "mcp__acme-images__image_list",
            "Read",
            "mcp__acme-images__image_edit"
        ])
    );
    assert_eq!(
        initial["ask"],
        json!([
            "mcp__acme-images__image_edit",
            "Bash",
            "mcp__acme-images__image_view"
        ])
    );
    assert_eq!(
        initial["deny"],
        json!(["mcp__user_server", "mcp__acme-images__image_delete"])
    );
    let mut with_duplicate = settings(path);
    with_duplicate["permissions"]["deny"]
        .as_array_mut()
        .unwrap()
        .push(json!("mcp__acme-images__image_delete"));
    fs::write(path.join(SETTINGS), with_duplicate.to_string()).unwrap();

    activate(&context, "strict", "acme-images", "1.0.0");
    let strict = permissions(path);
    assert_eq!(
        strict["allow"],
        json!(["mcp__acme-images__image_list", "Read"])
    );
    assert!(
        strict["deny"]
            .as_array()
            .unwrap()
            .contains(&json!("mcp__acme-images__image_edit"))
    );

    activate(&context, "strict", "acme-images", "1.1.0");
    let replaced = permissions(path);
    assert_eq!(
        replaced["ask"],
        json!([
            "mcp__acme-images__image_edit",
            "Bash",
            "mcp__acme-images__image_view"
        ])
    );
    assert_eq!(
        replaced["deny"],
        json!([
            "mcp__user_server",
            "mcp__acme-images__image_delete",
            "mcp__acme-images__image_delete"
        ])
    );

    activate(&context, "recommended", "renamed", "1.1.0");
    assert_eq!(
        permissions(path)["ask"],
        json!([
            "mcp__acme-images__image_edit",
            "Bash",
            "mcp__renamed__image_edit",
            "mcp__renamed__image_view"
        ])
    );
    activate(&context, "recommended", "", "1.1.0");
    assert_eq!(
        permissions(path)["ask"],
        json!(["mcp__acme-images__image_edit", "Bash"])
    );

    activate(&context, "recommended", "acme-images", "1.0.0");
    activate(&context, "", "acme-images", "1.0.0");
    assert_eq!(
        permissions(path),
        json!({"allow":["mcp__acme-images__image_list","Read"],
        "ask":["mcp__acme-images__image_edit","Bash"],"deny":["mcp__user_server","mcp__acme-images__image_delete"],"defaultMode":"acceptEdits"})
    );
    assert_eq!(settings(path)["userSetting"], true);
    assert!(
        super::super::super::claude_permissions::owned(Some(&registered(&context)))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn claude_mcp_permissions_discovery_follows_the_reviewed_alias_and_transport() {
    if !shield_test_support::isolated_home_with(
        concat!(
            module_path!(),
            "::claude_mcp_permissions_discovery_follows_the_reviewed_alias_and_transport"
        ),
        false,
        |_| {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("CLAUDE_PROJECT_DIR");
            command
        },
    ) {
        return;
    }
    let home = std::env::home_dir().unwrap();
    let servers = |alias: &str, command: &str| {
        fs::write(
            home.join(".claude.json"),
            json!({"mcpServers":{(alias):{"type":"stdio","command":command}}}).to_string(),
        )
        .unwrap();
    };
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context = review::mcp::initialize_fixture(path, &policy("recommended", None, "1.0.0"));
    servers("observed", "acme-connector");
    let before = state(&context);
    let planned = setup::prepare(path, &before.operator, IntegrationChoice::agent("claude"))
        .unwrap()
        .unwrap();
    servers("observed", "other-connector");
    assert!(integrations::apply(&context, &before.operator, &planned).is_err());
    assert!(!path.join(SETTINGS).exists());

    servers("observed", "acme-connector");
    apply_setup(&context, IntegrationChoice::agent("claude"));
    assert_eq!(
        permissions(path)["allow"],
        json!(["mcp__observed__image_edit", "mcp__observed__image_list"])
    );
    servers("renamed", "acme-connector");
    apply_setup(&context, IntegrationChoice::agent("claude"));
    assert_eq!(
        permissions(path)["ask"],
        json!(["mcp__renamed__image_view"])
    );
    servers("renamed", "other-connector");
    apply_setup(&context, IntegrationChoice::agent("claude"));
    assert_eq!(permissions(path)["allow"], json!([]));
    assert_eq!(permissions(path)["ask"], json!([]));
    assert_eq!(permissions(path)["deny"], json!([]));
}

#[test]
fn generic_resume_cannot_publish_a_superseded_claude_mcp_allow() {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context = review::mcp::initialize_fixture(path, &policy("", Some("acme-images"), "1.0.0"));
    apply_setup(&context, IntegrationChoice::agent("claude"));
    let (pending, _) = stage_fixture(
        &context,
        json!(policy("recommended", Some("acme-images"), "1.0.0")),
    );
    let before = fs::read(path.join(SETTINGS)).unwrap();
    let metadata = state(&context).operator;
    let files = review::publication::projections::projections(
        &json!(policy("", Some("acme-images"), "1.0.0")),
        &metadata,
    )
    .unwrap();
    review::publication::projections::materialize(&context, &files).unwrap();
    assert!(setup::resume_for(&context, true).is_err());
    assert_eq!(fs::read(path.join(SETTINGS)).unwrap(), before);
    assert_eq!(
        state(&context).operator["integration_pending"],
        json!(pending)
    );
}

#[test]
fn pack_activation_refuses_a_new_collision_with_an_unchanged_claude_alias() {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context = review::mcp::initialize_fixture(path, &policy("", Some("acme_images"), "1.0.0"));
    apply_setup(&context, IntegrationChoice::agent("claude"));
    stage_fixture(
        &context,
        json!(policy("recommended", Some("acme_images"), "1.0.0")),
    );
    let shared = path.join(".mcp.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&shared).unwrap()).unwrap();
    config["mcpServers"]["acme_images_"] = json!({"type":"stdio","command":"other-connector"});
    fs::write(shared, config.to_string()).unwrap();
    assert!(
        setup::resume_for(&context, true)
            .unwrap_err()
            .to_string()
            .contains("colliding configured aliases")
    );
    assert!(
        permissions(path)["allow"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
}

#[test]
fn pending_native_review_preserves_unrelated_settings() {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context = review::mcp::initialize_fixture(path, &policy("", Some("acme-images"), "1.0.0"));
    apply_setup(&context, IntegrationChoice::agent("claude"));
    stage_fixture(
        &context,
        json!(policy("recommended", Some("acme-images"), "1.0.0")),
    );
    let mut current = settings(path);
    current["userSetting"] = json!(true);
    fs::write(path.join(SETTINGS), current.to_string()).unwrap();
    assert!(setup::resume_for(&context, true).is_err());
    let prepared =
        recovery::prepare(path, &state(&context).operator, recovery::Action::Review).unwrap();
    prepared.commit(&context, &|| Ok(())).unwrap();
    assert_eq!(settings(path)["userSetting"], true);
    assert_eq!(
        permissions(path)["allow"],
        json!([
            "mcp__acme-images__image_edit",
            "mcp__acme-images__image_list"
        ])
    );
    assert!(state(&context).operator["integration_pending"].is_null());
}

#[test]
fn cancelling_an_unwritten_native_plan_keeps_identical_user_entries() {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context = review::mcp::initialize_fixture(path, &policy("", Some("acme-images"), "1.0.0"));
    apply_setup(&context, IntegrationChoice::agent("claude"));
    let (plan, _) = stage_fixture(
        &context,
        json!(policy("recommended", Some("acme-images"), "1.0.0")),
    );
    let exact = plan
        .files
        .iter()
        .find(|file| file.path == SETTINGS)
        .unwrap()
        .after
        .as_ref()
        .unwrap();
    fs::write(path.join(SETTINGS), exact).unwrap();
    assert!(setup::resume_for(&context, true).is_err());
    let prepared =
        recovery::prepare(path, &state(&context).operator, recovery::Action::Cancel).unwrap();
    prepared.commit(&context, &|| Ok(())).unwrap();
    assert_eq!(fs::read_to_string(path.join(SETTINGS)).unwrap(), *exact);
    assert!(
        publication::owned(Some(&registered(&context)))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn cancelling_a_partial_native_removal_cannot_restore_an_allow() {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context =
        review::mcp::initialize_fixture(path, &policy("recommended", Some("acme-images"), "1.0.0"));
    apply_setup(&context, IntegrationChoice::agent("claude"));
    let (plan, _) = stage_fixture(&context, json!(policy("", Some("acme-images"), "1.0.0")));
    let key = publication::publication_key(&plan).unwrap().unwrap();
    Store::open(path)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            state.operator[publication::PUBLICATION] = json!(key);
            Ok(Value::Null)
        })
        .unwrap();
    super::super::super::files::publish_plan(path, &plan).unwrap();
    assert_eq!(permissions(path)["allow"], json!([]));
    let prepared =
        recovery::prepare(path, &state(&context).operator, recovery::Action::Cancel).unwrap();
    prepared.commit(&context, &|| Ok(())).unwrap();
    assert_eq!(permissions(path)["allow"], json!([]));
    assert!(state(&context).operator["integration_pending"].is_null());
}

#[cfg(not(windows))]
#[test]
fn claude_mcp_permissions_coexist_with_hub_publication_and_remove_only_owned_entries() {
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path();
    let context =
        review::mcp::initialize_fixture(path, &policy("recommended", Some("acme-images"), "1.0.0"));
    fs::create_dir(path.join(".hub")).unwrap();
    fs::write(path.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::create_dir(path.join(".claude")).unwrap();
    // Seed the settings shared with the publisher, independently of any live hook.
    let publisher_settings = json!({"hooks":{},"permissions":{"deny":["mcp__acme-images__image_edit"]},"enabledMcpjsonServers":["hub-connector"]});
    fs::write(path.join(SETTINGS), publisher_settings.to_string()).unwrap();
    let plan = apply_setup(&context, IntegrationChoice::agent("hub"));
    let projection = setup::preview(path, Some(&plan));
    assert_eq!(
        projection["claude_mcp_permission_changes"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        settings(path)["permissions"]["allow"],
        json!([
            "mcp__acme-images__image_edit",
            "mcp__acme-images__image_list"
        ])
    );
    assert_eq!(settings(path)["hooks"], publisher_settings["hooks"]);
    assert!(
        fs::read_to_string(path.join(".hub/mcp/shield.yml"))
            .unwrap()
            .contains("pre_tool_use")
    );
    let remove =
        IntegrationChoice::RemoveAgents(IntegrationChoice::removal_bits(&["hub"]).unwrap());
    apply_setup(&context, remove);
    let after = settings(path);
    assert_eq!(after["permissions"]["allow"], json!([]));
    assert_eq!(after["permissions"]["ask"], json!([]));
    assert_eq!(
        after["permissions"]["deny"],
        publisher_settings["permissions"]["deny"]
    );
    assert_eq!(
        after["enabledMcpjsonServers"],
        publisher_settings["enabledMcpjsonServers"]
    );
    assert_eq!(after["hooks"], publisher_settings["hooks"]);
}
