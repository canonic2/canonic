//! Hub MCP definition setup against real project files and state: refusal,
//! exact content, dry runs, owned removal and repair of edited definitions.
//! Hub hook commands are POSIX command lines, so Windows refuses Hub setup.
#![cfg(not(windows))]
use super::tests::fixture;
use super::*;
use crate::review::integrations::host_definition::HUB;
use crate::review::integrations::setup::check_handed_over_plugin;
use crate::review::integrations::{default_mode, status};

fn meta(context: &Context) -> Value {
    crate::review::project::metadata(&crate::review::project::load(context).unwrap())
}

/// The default mode in effect for `agent` in the project's current state.
fn default_mode_in(context: &Context, agent: &str) -> Result<DefaultMode, Error> {
    let state = crate::review::project::load(context).unwrap();
    default_mode(
        &crate::review::project::metadata(&state),
        &state.settings,
        agent,
    )
}

fn choice(ids: &[&str]) -> IntegrationChoice {
    IntegrationChoice::Agents(IntegrationChoice::bits(ids).unwrap())
}

fn removal(ids: &[&str]) -> IntegrationChoice {
    IntegrationChoice::RemoveAgents(IntegrationChoice::bits(ids).unwrap())
}

fn hub_project(root: &Path) {
    fs::create_dir_all(root.join(".hub")).unwrap();
    fs::write(root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    agents::hub_workspace::tests::write_private(
        &root.join(".hub/local/agent-config/receipts.json"),
        &json!({"schema_version":1,"agents":["copilot-cli","opencode"]}),
    );
}

#[test]
fn project_setup_repairs_only_the_exact_private_pin() {
    let (root, context) = fixture();
    hub_project(root.path());
    let prepare =
        || crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    let first = prepare();
    assert!(first.needs_review());
    first.commit(&context, &|| Ok(())).unwrap();
    let pin = root.path().join(HUB.local_path);
    let expected = fs::read(&pin).unwrap();
    let shared = definition(root.path()).unwrap();
    fs::remove_file(&pin).unwrap();
    let stale = prepare();
    assert!(!stale.needs_review(), "{}", stale.review());
    fs::write(&pin, "# manual edit\n").unwrap();
    assert!(stale.commit(&context, &|| Ok(())).is_err());
    assert!(prepare().needs_review());
    assert_eq!(fs::read_to_string(&pin).unwrap(), "# manual edit\n");
    fs::remove_file(&pin).unwrap();
    let result = prepare().commit(&context, &|| Ok(())).unwrap();
    assert_eq!(result["setup_status"], "repaired", "{result}");
    assert_eq!(fs::read(&pin).unwrap(), expected);
    assert_eq!(definition(root.path()).unwrap(), shared);
    assert_eq!(
        prepare().committed_result().unwrap()["setup_status"],
        "unchanged"
    );
    fs::remove_file(root.path().join(HUB.path)).unwrap();
    assert!(prepare().needs_review());
}

#[test]
fn new_definition_uses_hub_choices_only_once() {
    for selected in [vec![], vec!["opencode"], vec!["copilot-cli"]] {
        let (root, context) = fixture();
        hub_project(root.path());
        let receipts = root.path().join(".hub/local/agent-config/receipts.json");
        if selected.is_empty() {
            fs::remove_file(&receipts).unwrap();
        } else {
            agents::hub_workspace::tests::write_private(
                &receipts,
                &json!({"schema_version":1,"agents":selected}),
            );
        }
        let initial = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
        for id in ["copilot-cli", "opencode"] {
            assert_eq!(initial.native_covers(id), selected.contains(&id));
        }
        let shared = definition(root.path()).unwrap();
        assert!(!shared.contains("// Shield owned OpenCode"));
        agents::hub_workspace::tests::write_private(
            &receipts,
            &json!({"schema_version":1,"agents":["copilot-cli","opencode"]}),
        );
        fs::remove_file(root.path().join(HUB.local_path)).unwrap();
        setup(&context, choice(&["hub"])).unwrap();
        assert_eq!(definition(root.path()).unwrap(), shared);
        fs::remove_file(root.path().join(HUB.path)).unwrap();
        setup(&context, choice(&["hub"])).unwrap();
        assert_eq!(definition(root.path()).unwrap(), shared);
    }
}

fn definition(root: &Path) -> Option<String> {
    fs::read_to_string(root.join(HUB.path)).ok()
}

fn local(root: &Path) -> Option<String> {
    fs::read_to_string(root.join(HUB.local_path)).ok()
}

/// Prepare and apply `choice` like a confirmed `shield mcp setup`.
fn setup(context: &Context, choice: IntegrationChoice) -> Result<Plan, Error> {
    let before = meta(context);
    let plan =
        prepare(Path::new(&context.project_root), &before, choice)?.expect("an integration plan");
    apply(context, &before, &plan)?;
    Ok(plan)
}

fn coverage(context: &Context) -> Value {
    status(context, &crate::review::project::load(context).unwrap())
}

#[test]
fn retired_publisher_receipt_defaults_to_reviewed_hub_migration() {
    let (root, context) = fixture();
    let before = retired_publisher(&context);
    assert!(
        crate::review::setup::agents(root.path(), &before, &[], Some("claude"))
            .unwrap_err()
            .to_string()
            .contains("--remove")
    );
    assert_eq!(
        super::workflow::preselected(root.path(), &before).unwrap(),
        [] as [String; 0]
    );
    hub_project(root.path());
    let defaults = crate::review::setup::agents(root.path(), &before, &[], None).unwrap();
    assert_eq!(defaults, ["hub"]);
    assert_eq!(
        super::workflow::preselected(root.path(), &before).unwrap(),
        ["hub"]
    );
    let plan = prepare(root.path(), &before, choice(&["hub"]))
        .unwrap()
        .unwrap();
    let preview = crate::review::integrations::setup::preview(root.path(), Some(&plan));
    let rendered = super::super::presentation::review(&preview);
    assert!(rendered.contains("retired publisher definition"));
    assert!(rendered.contains(".box/mcp/shield.yml"));
}

#[test]
fn edited_retired_publisher_receipt_preserves_the_operator_edit() {
    let (root, context) = fixture();
    let before = retired_publisher(&context);
    hub_project(root.path());
    let path = root.path().join(".box/mcp/shield.yml");
    fs::write(&path, "operator edit\n").unwrap();
    let Err(error) = prepare(root.path(), &before, choice(&["hub"])) else {
        panic!("edited definition must stop migration");
    };
    let message = error.to_string();
    assert!(message.contains("recorded content"), "{message}");
    assert_eq!(fs::read_to_string(path).unwrap(), "operator edit\n");
    assert!(definition(root.path()).is_none());
}

#[test]
fn retired_publisher_receipt_can_be_removed_without_hub() {
    use std::os::unix::fs::PermissionsExt;

    let (root, context) = fixture();
    let before = retired_publisher(&context);
    fs::write(root.path().join(".box/config.yml"), "schema_version: 1\n").unwrap();
    fs::set_permissions(
        root.path().join(".box/local/mcp/shield.yml"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let report = crate::review::project::status(&context).unwrap();
    assert_eq!(report["integration_state"], "retired-publisher", "{report}");
    let path = root.path().join(".mcp.json");
    let unrelated = "{\"mcpServers\":{\"unrelated\":{\"command\":\"fixture\"}}}";
    fs::write(&path, unrelated).unwrap();
    let targets = ["box"];
    let selected =
        IntegrationChoice::RemoveAgents(IntegrationChoice::removal_bits(&targets).unwrap());
    let plan = prepare(root.path(), &before, selected).unwrap().unwrap();
    assert_eq!(plan.targets.as_deref(), Some(["box".to_owned()].as_slice()));
    assert!(plan.affects("claude"));
    apply(&context, &before, &plan).unwrap();
    assert!(registration(&meta(&context)).unwrap().is_none());
    assert!(!root.path().join(".box/mcp/shield.yml").exists());
    assert!(!root.path().join(".box/local/mcp/shield.yml").exists());
    assert_eq!(fs::read_to_string(path).unwrap(), unrelated);

    hub_project(root.path());
    setup(&context, choice(&["hub"])).unwrap();
    assert!(matches!(
        prepare(root.path(), &meta(&context), selected),
        Err(Error::Invalid(
            "no retired publisher definition is registered"
        ))
    ));
}

fn retired_publisher(context: &Context) -> Value {
    let root = Path::new(&context.project_root);
    let shared = root.join(".box/mcp/shield.yml");
    let local = root.join(".box/local/mcp/shield.yml");
    for path in [&shared, &local] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "owned definition\n").unwrap();
    }
    let mut owned =
        serde_json::to_value(crate::review::integrations::setup::desired(root).unwrap()).unwrap();
    owned["box_definition"] = json!({"shared":"owned definition\n","local":"owned definition\n"});
    crate::review::update_operator_fixture(context, |operator| {
        operator["integration"] = owned;
    })
    .unwrap();
    meta(context)
}

#[test]
fn hub_opencode_plugin_setup_preserves_host_definition_and_published_mcp() {
    let (root, context) = fixture();
    fs::create_dir_all(root.path().join(".hub")).unwrap();
    fs::write(root.path().join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let mut owned = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    // Simulate a legacy Hub definition that predates OpenCode plugin coverage.
    let legacy = owned.definition.as_mut().unwrap();
    let mut shared: Value = crate::policy::parse(&legacy.shared).unwrap();
    shared["hooks"]
        .as_array_mut()
        .unwrap()
        .retain(|hook| hook["agents"] != json!(["opencode"]));
    legacy.shared = shared.to_string();
    fs::write(root.path().join(HUB.path), &legacy.shared).unwrap();
    crate::review::update_operator_fixture(&context, |operator| {
        operator["integration"] = json!(owned);
    })
    .unwrap();
    let host_before = fs::read(root.path().join(HUB.path)).unwrap();
    let binary = std::env::current_exe().unwrap().canonicalize().unwrap();
    let published = json!({"mcp":{"shield":{"type":"local","command":[binary,"mcp","serve","--project",".","--agent","opencode"],"enabled":true},"acme":{"type":"remote","url":"https://example.com/mcp"}},"theme":"acme"}).to_string();
    fs::write(root.path().join("opencode.json"), &published).unwrap();
    assert_eq!(
        coverage(&context)["mcp_only_integrations"][0]["agent"],
        "opencode"
    );
    let before = meta(&context);
    let plan = prepare(root.path(), &before, choice(&["opencode"]))
        .unwrap()
        .unwrap();
    let preview = crate::review::integrations::setup::preview(root.path(), Some(&plan));
    assert_eq!(preview["agents"][0]["mcp_ownership"], "external");
    assert!(
        super::super::presentation::review(&preview)
            .contains("Preserve the external MCP entry unchanged")
    );
    assert!(!root.path().join(".opencode/plugins/shield.js").exists());
    apply(&context, &before, &plan).unwrap();
    assert_eq!(
        coverage(&context)["mcp_only_integrations"]
            .as_array()
            .unwrap()
            .as_slice(),
        [] as [serde_json::Value; 0]
    );
    assert_eq!(fs::read(root.path().join(HUB.path)).unwrap(), host_before);
    let repeat = crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    let receipt = repeat.commit(&context, &|| Ok(())).unwrap();
    assert!(receipt["setup_error"].is_null(), "{receipt}");
    let repeat = crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    assert_eq!(
        repeat.committed_result().unwrap()["setup_status"],
        "unchanged"
    );
    assert!(root.path().join(".opencode/plugins/shield.js").is_file());
    assert_eq!(
        fs::read_to_string(root.path().join("opencode.json")).unwrap(),
        published
    );
    setup(&context, removal(&["opencode"])).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("opencode.json")).unwrap(),
        published
    );
    assert!(
        registration(&meta(&context))
            .unwrap()
            .unwrap()
            .definition
            .is_some()
    );
}

#[test]
fn hub_portability_copy_keeps_its_registration_and_local_pin() {
    let (root, context) = fixture();
    hub_project(root.path());
    let plan = setup(&context, choice(&["hub"])).unwrap();
    let mut owned = plan.desired.unwrap();
    owned.binary = Path::new("/acme/previous-install/shield").to_path_buf();
    let previous =
        host_definition::render(&HUB, &owned.binary, &crate::review::mcp::default_approved())
            .unwrap();
    fs::write(root.path().join(HUB.path), &previous.shared).unwrap();
    fs::write(root.path().join(HUB.local_path), &previous.local).unwrap();
    owned.definition = Some(previous.clone());
    crate::review::update_operator_fixture(&context, |operator| {
        operator["integration"] = json!(owned);
        operator["portable_registration_epoch"] = json!(context.project_id);
    })
    .unwrap();
    let unrelated =
        "{\"mcpServers\":{\"gate\":{\"type\":\"http\",\"url\":\"https://gate.example.com/mcp\"}}}";
    fs::write(root.path().join(".mcp.json"), unrelated).unwrap();
    let checkpoint = fs::read(root.path().join(".shield/state/state.json")).unwrap();
    let copied = assert_fs::TempDir::new().unwrap();
    crate::test_support::copy_fixture_directory(root.path(), copied.path());
    let child = crate::review::open(copied.path()).unwrap();
    let current = registration(&meta(&child)).unwrap().unwrap();
    assert!(current.definition.is_some());
    assert!(current.covers("codex"));
    assert!(current.covers("claude"));
    assert_eq!(definition(copied.path()).unwrap(), previous.shared);
    // The copy is the same project: its maintained registration and private
    // pin are copied as they are.
    assert_eq!(child.project_id, context.project_id);
    assert_eq!(current.binary, owned.binary);
    assert_eq!(local(copied.path()).unwrap(), previous.local);
    assert_eq!(
        fs::read_to_string(copied.path().join(".mcp.json")).unwrap(),
        unrelated
    );
    assert!(!copied.path().join(".codex/config.toml").exists());
    assert!(!copied.path().join(".claude/settings.local.json").exists());
    assert_eq!(
        fs::read(root.path().join(".shield/state/state.json")).unwrap(),
        checkpoint
    );
    assert_eq!(local(root.path()).unwrap(), previous.local);

    // An edited local definition is its publisher's review boundary.
    let edited = assert_fs::TempDir::new().unwrap();
    crate::test_support::copy_fixture_directory(root.path(), edited.path());
    let text = "schema_version: 1\nconnection:\n  command: acme-user-connector\n";
    fs::write(edited.path().join(HUB.local_path), text).unwrap();
    crate::review::open(edited.path()).unwrap();
    assert_eq!(local(edited.path()).unwrap(), text);
    assert_eq!(definition(edited.path()).unwrap(), previous.shared);
}

/// Hub's expansion of the definition's hooks: the quoted pinned binary and an
/// unquoted `--project .`.
fn hub_published_claude_hooks(root: &Path, binary: &Path) {
    let adapter = agents::find("claude").unwrap();
    let pinned = crate::review::integrations::native::quoted(binary).unwrap();
    let hooks: serde_json::Map<String, Value> = adapter
        .spec()
        .events
        .iter()
        .map(|(event, _)| {
            let command = format!(
                "{pinned} __internal native-hook --project . --agent claude --event {event} || exit 2"
            );
            ((*event).to_owned(), json!([adapter.hook_group(&command)]))
        })
        .collect();
    fs::create_dir_all(root.join(".claude")).unwrap();
    fs::write(
        root.join(".claude/settings.local.json"),
        serde_json::to_string_pretty(&json!({"hooks":hooks})).unwrap(),
    )
    .unwrap();
}

#[test]
fn hub_published_hooks_with_the_pinned_binary_are_installed() {
    let (root, context) = fixture();
    hub_project(root.path());
    let registered = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    hub_published_claude_hooks(root.path(), &registered.binary);
    let report = coverage(&context);
    let claude = report["installed_integrations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["agent"] == "claude")
        .cloned()
        .unwrap();
    assert_eq!(claude["status"], "installed", "{report}");
    assert!(
        !report["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d.as_str().is_some_and(|d| d.contains("Hub-published"))),
        "{report}"
    );
}

#[test]
fn copilot_direct_installation_requires_removal_before_hub_setup() {
    let (root, context) = fixture();
    hub_project(root.path());
    let spec = agents::find("copilot-cli").unwrap().spec();
    let direct = setup(&context, choice(&["copilot-cli"]))
        .unwrap()
        .desired
        .unwrap();
    let hook_path = root.path().join(spec.hooks_path);
    let mcp_path = root.path().join(spec.mcp_path.unwrap());
    let before = [fs::read(&hook_path).unwrap(), fs::read(&mcp_path).unwrap()];
    let Err(error) = setup(&context, choice(&["hub"])) else {
        panic!("Hub setup must refuse while direct Copilot is installed");
    };
    assert!(
        error
            .to_string()
            .contains("shield mcp setup --remove --agent copilot-cli"),
        "{error}"
    );
    let retained = registration(&meta(&context)).unwrap().unwrap();
    assert_eq!(json!(retained), json!(direct));
    assert_eq!(
        [fs::read(&hook_path).unwrap(), fs::read(&mcp_path).unwrap()],
        before
    );
    assert!(definition(root.path()).is_none());

    setup(&context, removal(&["copilot-cli"])).unwrap();
    assert!(!hook_path.exists());
    assert!(!mcp_path.exists());
    assert!(registration(&meta(&context)).unwrap().is_none());

    let after = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    assert!(!after.agents.contains_key("copilot-cli"));
    assert!(after.native_covers("copilot-cli"));
    assert!(definition(root.path()).is_some());
}

#[test]
fn copilot_coverage_follows_the_stored_hub_hook_definition() {
    let (root, context) = fixture();
    hub_project(root.path());
    let mut owned = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    let legacy = owned.definition.as_mut().unwrap();
    let mut shared: Value = crate::policy::parse(&legacy.shared).unwrap();
    let hooks = shared["hooks"].as_array_mut().unwrap();
    hooks.retain(|hook| hook["agents"] != json!(["copilot-cli"]));
    assert_eq!(hooks.len(), 5);
    legacy.shared = shared.to_string();
    fs::write(root.path().join(HUB.path), &legacy.shared).unwrap();
    crate::review::update_operator_fixture(&context, |operator| {
        operator["integration"] = json!(owned);
    })
    .unwrap();

    let legacy = registration(&meta(&context)).unwrap().unwrap();
    assert!(legacy.native_covers("claude"));
    assert!(!legacy.native_covers("copilot-cli"));
    let direct = setup(&context, choice(&["copilot-cli"]))
        .unwrap()
        .desired
        .unwrap();
    assert!(direct.agents.contains_key("copilot-cli"));
    assert!(direct.definition == legacy.definition);
    assert!(direct.native_covers("copilot-cli"));
    let report = coverage(&context);
    assert!(
        !report["installed_integrations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| { row["agent"] == "copilot-cli" && row["managed_by"] == "hub" }),
        "{report}"
    );

    setup(&context, removal(&["copilot-cli"])).unwrap();
    let after = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    assert!(!after.native_covers("copilot-cli"));
    assert!(after.definition == legacy.definition);
    assert!(!after.agents.contains_key("copilot-cli"));
}

fn copilot_status(report: &Value) -> &Value {
    &report["installed_integrations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["agent"] == "copilot-cli" && row["managed_by"] == "hub")
        .unwrap()["status"]
}

#[test]
fn copilot_hub_published_hooks_are_recognized_and_coexistence_degrades_status() {
    let (root, context) = fixture();
    hub_project(root.path());
    let registered = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    let definition: Value = crate::policy::parse(&registered.definition.unwrap().shared).unwrap();
    let hook = definition["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hook| hook["agents"] == json!(["copilot-cli"]))
        .unwrap();
    assert_eq!(
        hook["events"],
        json!(["pre_tool_use", "post_tool_use", "post_tool_use_failure"])
    );
    assert_eq!(
        hook["command"],
        "{command} __internal native-hook --project . --agent {agent} --event {event} || exit 2"
    );
    assert_eq!(hook["timeout"], 10);
    let path = root.path().join(".github/hooks/shield.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let pinned = native::quoted(&registered.binary).unwrap();
    for agent_flag in ["copilot-cli", "copilot"] {
        for command in [pinned.as_str(), "'shield'", "shield"] {
            let hooks: serde_json::Map<String, Value> =
                ["preToolUse", "postToolUse", "postToolUseFailure"]
                    .into_iter()
                    .map(|event| {
                        (
                            event.to_owned(),
                            json!([{
                                "type":"command",
                                "command":hook["command"]
                                    .as_str()
                                    .unwrap()
                                    .replace("{command}", command)
                                    .replace("{agent}", agent_flag)
                                    .replace("{event}", event),
                                "timeoutSec":10
                            }]),
                        )
                    })
                    .collect();
            fs::write(&path, json!({"version":1,"hooks":hooks}).to_string()).unwrap();
            let report = coverage(&context);
            assert_eq!(copilot_status(&report), "installed", "{report}");
        }
    }
    let before = fs::read(&path).unwrap();
    let mut disabled: Value = serde_json::from_slice(&before).unwrap();
    disabled["disableAllHooks"] = json!(true);
    let disabled = disabled.to_string().into_bytes();
    fs::write(&path, &disabled).unwrap();
    let report = coverage(&context);
    assert_eq!(copilot_status(&report), "degraded", "{report}");
    assert_eq!(report["repair_needed"], true, "{report}");
    assert_eq!(fs::read(&path).unwrap(), disabled);
    fs::write(&path, &before).unwrap();
    hub_published_claude_hooks(root.path(), &registered.binary);
    let report = coverage(&context);
    assert_eq!(copilot_status(&report), "degraded", "{report}");
    assert_eq!(report["repair_needed"], true, "{report}");
    assert!(
        report["diagnostics"].to_string().contains("conflicting"),
        "{report}"
    );
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn legacy_copilot_registration_and_hub_definition_remain_compatible() {
    let (root, context) = fixture();
    hub_project(root.path());
    let spec = agents::find("copilot-cli").unwrap().spec();
    let direct = setup(&context, choice(&["copilot-cli"]))
        .unwrap()
        .desired
        .unwrap();
    // Simulate a pre-migration installation with `"copilot"` in meta, `.github/hooks/shield.json`,
    // and `.mcp.json`.
    let hook_path = root.path().join(spec.hooks_path);
    let mcp_path = root.path().join(spec.mcp_path.unwrap());
    for file in [&hook_path, &mcp_path] {
        let text = fs::read_to_string(file)
            .unwrap()
            .replace("copilot-cli", "copilot");
        fs::write(file, text).unwrap();
    }
    let mut legacy_meta = json!(direct);
    let entry_val = legacy_meta["agents"]
        .as_object_mut()
        .unwrap()
        .remove("copilot-cli")
        .unwrap();
    let legacy_entry: Value =
        serde_json::from_str(&entry_val.to_string().replace("copilot-cli", "copilot")).unwrap();
    legacy_meta["agents"]
        .as_object_mut()
        .unwrap()
        .insert("copilot".into(), legacy_entry);
    crate::review::update_operator_fixture(&context, |operator| {
        operator["integration"] = legacy_meta.clone();
    })
    .unwrap();
    let loaded = registration(&meta(&context)).unwrap().unwrap();
    assert!(loaded.agents.contains_key("copilot-cli"));
    let report = coverage(&context);
    assert!(
        report["installed_integrations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["agent"] == "copilot-cli" && row["status"] == "installed"),
        "{report}"
    );
    // Simulate a pre-migration pending plan with `targets: ["copilot"]` and verify it loads.
    let removal_plan = prepare(root.path(), &meta(&context), removal(&["copilot-cli"]))
        .unwrap()
        .unwrap();
    let mut pending_plan = json!(removal_plan);
    pending_plan["targets"] = json!(["copilot"]);
    pending_plan["previous"] = legacy_meta;
    let mut pending_meta = meta(&context);
    pending_meta["integration_pending"] = pending_plan;
    let loaded_pending = crate::review::integrations::pending(&pending_meta)
        .unwrap()
        .unwrap();
    assert_eq!(
        loaded_pending.targets.as_deref(),
        Some(&["copilot-cli".to_owned()][..])
    );

    // Removing the legacy installation with canonical `copilot-cli` succeeds cleanly.
    setup(&context, removal(&["copilot-cli"])).unwrap();
    assert!(!hook_path.exists());
    assert!(!mcp_path.exists());
    assert!(registration(&meta(&context)).unwrap().is_none());

    // Simulate a pre-migration Hub definition using literal `--agent copilot`.
    let registered = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    let mut def = registered.definition.unwrap();
    def.shared = def.shared.replace(
        "--agent {agent} --event {event}",
        "--agent copilot --event {event}",
    );
    let mut parsed: Value = crate::policy::parse(&def.shared).unwrap();
    for hook in parsed["hooks"].as_array_mut().unwrap() {
        if hook["agents"] != json!(["copilot-cli"])
            && let Some(command) = hook["command"].as_str()
        {
            hook["command"] = json!(command.replace(
                "--agent copilot --event {event}",
                "--agent {agent} --event {event}"
            ));
        }
    }
    def.shared = parsed.to_string();
    assert!(def.portable_codec(&registered.approved_tools.unwrap_or_default()));
}

#[test]
fn a_fresh_worktree_adopts_its_committed_hub_definition() {
    let (root, context) = fixture();
    hub_project(root.path());
    let registered = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    hub_published_claude_hooks(root.path(), &registered.binary);
    let shared = definition(root.path()).unwrap();
    let pin = local(root.path()).unwrap();
    // A worktree carries the committed files and Hub's publications, but its
    // own review state records no registration and Hub's private layer is empty.
    let worktree = assert_fs::TempDir::new().unwrap();
    crate::test_support::copy_fixture_directory(root.path(), worktree.path());
    fs::remove_file(worktree.path().join(HUB.local_path)).unwrap();
    let copied = crate::review::open(worktree.path()).unwrap();
    crate::review::update_operator_fixture(&copied, |operator| {
        operator["integration"] = Value::Null;
    })
    .unwrap();
    assert_eq!(
        default_mode_in(&copied, "codex").unwrap(),
        DefaultMode::DenyAsks
    );

    let adopted = crate::review::open(worktree.path()).unwrap();
    let current = registration(&meta(&adopted)).unwrap().unwrap();
    assert!(current.covers("claude") && current.covers("codex"));
    assert!(current.definition == registered.definition);
    assert_eq!(definition(worktree.path()).unwrap(), shared);
    assert_eq!(local(worktree.path()).unwrap(), pin);
    assert_eq!(
        default_mode_in(&adopted, "codex").unwrap(),
        default_mode_in(&context, "codex").unwrap()
    );
    let report = coverage(&adopted);
    assert_eq!(
        report["host_integration"]["status"], "installed",
        "{report}"
    );
    assert_eq!(report["repair_needed"], false, "{report}");

    // An edited committed definition is not adopted.
    let edited = assert_fs::TempDir::new().unwrap();
    crate::test_support::copy_fixture_directory(worktree.path(), edited.path());
    let copied = crate::review::open(edited.path()).unwrap();
    crate::review::update_operator_fixture(&copied, |operator| {
        operator["integration"] = Value::Null;
    })
    .unwrap();
    fs::write(
        edited.path().join(HUB.path),
        shared.replace("timeout: 10", "timeout: 11"),
    )
    .unwrap();
    let reopened = crate::review::open(edited.path()).unwrap();
    assert!(registration(&meta(&reopened)).unwrap().is_none());
    // The attempt is recorded once, so later requests skip it without
    // rendering the definition again; a further edit is tried afresh.
    let checked = |root: &Path| {
        crate::review::storage::Store::open(root)
            .unwrap()
            .read_checkpoint()
            .unwrap()
            .operator["box_adoption_checked"]
            .clone()
    };
    let first = checked(edited.path());
    assert!(first.is_string(), "{first}");
    let state = fs::read(edited.path().join(".shield/state/state.json")).unwrap();
    crate::review::open(edited.path()).unwrap();
    assert_eq!(
        fs::read(edited.path().join(".shield/state/state.json")).unwrap(),
        state
    );
    fs::write(
        edited.path().join(HUB.path),
        shared.replace("timeout: 10", "timeout: 12"),
    )
    .unwrap();
    crate::review::open(edited.path()).unwrap();
    let second = checked(edited.path());
    assert!(second.is_string() && second != first, "{second}");
}

#[test]
fn hub_is_listed_first_on_every_agent_page() {
    let rows = workflow::rows(|_| "Acme host", "Acme agent", "Acme MCP only", true);
    assert_eq!((rows[0].0, rows[0].1), ("hub", "Hub"));
    let rest: Vec<_> = rows[1..].iter().map(|row| row.0).collect();
    let surfaces: Vec<_> = canonic_agent_kit::SURFACES.iter().map(|s| s.id).collect();
    assert_eq!(rest, surfaces);
}

#[test]
fn hub_setup_refuses_projects_without_hub_configuration() {
    let (root, context) = fixture();
    let refused = prepare(root.path(), &meta(&context), choice(&["hub"]))
        .err()
        .expect("refusal")
        .to_string();
    assert!(refused.contains("hub setup"), "{refused}");
    assert!(!root.path().join(".hub").exists());
    assert!(meta(&context)["integration"].is_null());
}

/// An earlier setup left the exact private pin readable by others, which Hub
/// refuses. Status reports it and setup repairs the mode without rewriting it.
#[test]
fn hub_setup_restricts_an_unchanged_private_pin_left_readable() {
    use std::os::unix::fs::PermissionsExt;
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["hub"])).unwrap();
    let pin = root.path().join(HUB.local_path);
    let text = local(root.path()).unwrap();
    fs::set_permissions(&pin, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(coverage(&context)["host_integration"]["status"], "changed");
    setup(&context, choice(&["hub"])).unwrap();
    let mode = fs::metadata(&pin).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    assert_eq!(local(root.path()).unwrap(), text);
    assert_eq!(
        coverage(&context)["host_integration"]["status"],
        "installed"
    );
}

#[test]
fn hub_definition_renders_the_hooks_and_server_shield_installs_directly() {
    let (root, context) = fixture();
    hub_project(root.path());
    let plan = setup(&context, choice(&["hub"])).unwrap();
    let registered = plan.desired.as_ref().unwrap();
    assert!(registered.agents.is_empty());
    let text = definition(root.path()).unwrap();
    let pinned = local(root.path()).unwrap();
    let owned = registered.definition.as_ref().unwrap();
    assert_eq!((&owned.shared, &owned.local), (&text, &pinned));
    let written: Value = crate::policy::parse(&text).unwrap();
    let binary = registered.binary.to_str().unwrap();
    let args = json!(["mcp", "serve", "--project", ".", "--agent", "{agent}"]);
    // The shared file is portable: the bare command and no absolute path.
    assert!(!text.contains(binary) && !text.contains(root.path().to_str().unwrap()));
    assert_eq!(written["schema_version"], 1);
    assert_eq!(
        written["connection"],
        json!({"transport":"stdio","command":"shield","args":args})
    );
    // Hub's private layer pins this binary with a complete connection only.
    assert_eq!(
        crate::policy::parse::<Value>(&pinned).unwrap(),
        json!({"schema_version":1,"connection":{"transport":"stdio","command":binary,"args":args}})
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [".hub/local/mcp", HUB.local_path] {
            let mode = fs::metadata(root.path().join(path))
                .unwrap()
                .permissions()
                .mode();
            // Hub refuses its private layer unless it is owner-only.
            assert_eq!(mode & 0o077, 0, "{path}: {mode:o}");
        }
    }
    let allowed: Vec<_> = crate::review::mcp::default_approved();
    // Every tool has a decision; unapproved tools and policy_apply ask.
    let decisions = written["permissions"]["tools"].as_object().unwrap();
    assert_eq!(written["permissions"]["agents"], json!(["claude", "codex"]));
    assert_eq!(decisions.len(), crate::review::mcp::tool_summaries().len());
    for (tool, _) in crate::review::mcp::tool_summaries() {
        let allow = tool != "policy_apply" && allowed.contains(&tool);
        assert_eq!(
            decisions[&tool],
            if allow { "allow" } else { "ask" },
            "{tool}"
        );
    }
    assert_eq!(decisions["policy_apply"], "ask");
    assert!(decisions.values().any(|decision| decision == "ask"));
    matches_direct_installation(root.path(), &written, &allowed);
    let report = coverage(&context);
    assert_eq!(report["host_integration"]["status"], "installed");
    assert_eq!(report["repair_needed"], false, "{report}");
}

/// The shared definition's expansions reproduce direct installation. The
/// private connection's executable pin is checked separately above.
fn matches_direct_installation(root: &Path, written: &Value, allowed: &[String]) {
    let canonical_root = root.canonicalize().unwrap();
    let root = canonical_root.as_path();
    let binary = Path::new("shield");
    let pinned_word = native::quoted(binary).unwrap();
    let direct = prepare(root, &json!({}), IntegrationChoice::all())
        .unwrap()
        .unwrap();
    let direct = direct.desired.unwrap();
    let hooks = written["hooks"].as_array().unwrap();
    let supported: Vec<_> = agents::ADAPTERS
        .iter()
        .filter(|adapter| adapter.supports_published_hooks())
        .collect();
    assert_eq!(hooks.len(), supported.len());
    for (hook, adapter) in hooks.iter().zip(supported) {
        let spec = adapter.spec();
        assert_eq!(hook["agents"], json!([spec.id]));
        if spec.id == "copilot-cli" {
            // Copilot's direct setup uses exec/args; its publisher uses a command string.
            continue;
        }
        if spec.id == "opencode" {
            assert_eq!(hook["events"], json!(["pre_tool_use", "post_tool_use"]));
            assert_eq!(
                hook["plugin"],
                adapter.published_hook("").unwrap()["plugin"]
            );
            assert!(hook.get("command").is_none());
            continue;
        }
        let events = hook["events"].as_array().unwrap();
        assert_eq!(events.len(), spec.events.len());
        for ((event, _), portable) in spec.events.iter().zip(events) {
            assert_eq!(
                portable.as_str().unwrap().replace('_', ""),
                match *event {
                    "BeforeTool" => "pretooluse".into(),
                    "AfterTool" => "posttooluse".into(),
                    _ => event.to_ascii_lowercase(),
                }
            );
            let template = hook["command"].as_str().unwrap();
            assert!(template.starts_with("{command} "), "{template}");
            assert!(!template.contains("{project}"), "{template}");
            // Quoting the literal dot does not change the shell argument;
            // direct hooks quote it while the Hub template leaves it bare.
            let command = template
                .replace("{command}", &pinned_word)
                .replace("--project . ", "--project '.' ")
                .replace("{agent}", spec.id)
                .replace("{event}", event);
            assert_eq!(command, native::hook_command(root, spec.id, event).unwrap());
            let mut handler = json!({"type":"command","command":command,"timeout":hook["timeout"]});
            if spec.id == "gemini" {
                handler["timeout"] = json!(hook["timeout"].as_u64().unwrap() * 1000);
                handler["name"] = hook["name"].clone();
                handler["description"] = hook["description"].clone();
            } else if !hook["status_message"].is_null() {
                handler["statusMessage"] = hook["status_message"].clone();
            }
            let published = json!({"matcher":hook["matcher"],"hooks":[handler]});
            assert_eq!(published, direct.agents[spec.id].groups[*event]);
        }
        let expanded: Vec<String> = written["connection"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| match arg.as_str().unwrap() {
                "{agent}" => spec.id.to_owned(),
                other => other.to_owned(),
            })
            .collect();
        let entry = adapter.mcp_entry(binary, root, allowed);
        let direct_entry = serde_json::from_str::<Value>(&entry).unwrap_or_else(|_| {
            toml_json(entry.parse::<toml_edit::DocumentMut>().unwrap().as_item())
        });
        // The shared executable and direct arguments match, with Codex's
        // prompt default and every tool's approval in the server entry.
        let mut projected = json!({"command":"shield","args":expanded});
        match spec.id {
            "claude" => projected["type"] = json!("stdio"),
            "codex" => {
                projected["default_tools_approval_mode"] = json!("prompt");
                projected["tools"] = written["permissions"]["tools"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(tool, decision)| {
                        let mode = if decision == "allow" {
                            "approve"
                        } else {
                            "prompt"
                        };
                        (tool.clone(), json!({"approval_mode":mode}))
                    })
                    .collect();
            }
            "gemini" | "agy" => {}
            other => panic!("no Hub projection modelled for {other}"),
        }
        assert_eq!(direct_entry, projected, "{}", spec.id);
    }
}

/// A Codex TOML entry as the JSON value Hub compares.
fn toml_json(item: &toml_edit::Item) -> Value {
    fn scalar(toml: &toml_edit::Value) -> Value {
        match toml {
            toml_edit::Value::String(text) => json!(text.value()),
            toml_edit::Value::Array(items) => items.iter().map(scalar).collect(),
            toml_edit::Value::InlineTable(table) => table
                .iter()
                .map(|(key, item)| (key.to_owned(), scalar(item)))
                .collect(),
            other => panic!("unexpected TOML value {other}"),
        }
    }
    match item {
        toml_edit::Item::Value(item) => scalar(item),
        toml_edit::Item::Table(table) => table
            .iter()
            .map(|(key, item)| (key.to_owned(), toml_json(item)))
            .collect(),
        other => panic!("unexpected TOML item {other:?}"),
    }
}

#[test]
fn reset_tool_permissions_previews_current_defaults_and_preserves_saved_choices() {
    for saved in [vec![], vec!["status".to_owned()]] {
        let (root, context) = fixture();
        hub_project(root.path());
        let before = meta(&context);
        let plan = prepare_approving(
            root.path(),
            &before,
            choice(&["hub"]),
            false,
            Some(saved.clone()),
            true,
        )
        .unwrap()
        .unwrap();
        apply(&context, &before, &plan).unwrap();
        let saved_meta = meta(&context);
        let saved_definition = definition(root.path()).unwrap();

        let kept = workflow::review(&context, Some(choice(&["hub"])), true, false).unwrap();
        assert_eq!(kept["tool_approvals"]["approved"], json!(saved));
        let reset = workflow::review(&context, Some(choice(&["hub"])), true, true).unwrap();
        assert_eq!(reset["tool_approvals"]["ask"], json!(["policy_apply"]));
        let file = reset["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["path"] == HUB.path)
            .unwrap();
        let projected: Value = crate::policy::parse(file["after"].as_str().unwrap()).unwrap();
        for (tool, _) in crate::review::mcp::tool_summaries() {
            assert_eq!(
                projected["permissions"]["tools"][&tool],
                if tool == "policy_apply" {
                    "ask"
                } else {
                    "allow"
                },
                "{tool}"
            );
        }
        assert_eq!(meta(&context), saved_meta);
        assert_eq!(definition(root.path()).unwrap(), saved_definition);
    }
}

#[test]
fn hub_dry_run_reviews_the_definition_without_writing() {
    let (root, context) = fixture();
    hub_project(root.path());
    let review = workflow::review(&context, Some(choice(&["hub"])), true, false).unwrap();
    assert_eq!(review["dry_run"], true);
    assert_eq!(review["agents"][0]["agent"], "hub");
    assert_eq!(review["agents"][0]["change"], "added");
    let file = review["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == HUB.path)
        .unwrap();
    assert!(file["before"].is_null() && file["after"].is_string());
    assert!(
        review["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == HUB.local_path)
    );
    let text = super::super::presentation::review(&review);
    assert!(text.contains("hub setup"), "{text}");
    assert!(text.contains("Hub MCP definition"), "{text}");
    assert!(text.contains("Hub local Shield path"), "{text}");
    assert!(definition(root.path()).is_none());
    assert!(!root.path().join(".hub/mcp").exists());
    assert!(!root.path().join(".hub/local/mcp").exists());
    assert!(!root.path().join(".claude").exists());
    assert!(meta(&context)["integration"].is_null());
}

#[test]
fn hub_removal_deletes_only_the_definition_shield_wrote() {
    let (root, context) = fixture();
    hub_project(root.path());
    for folder in [".hub/mcp", ".hub/local/mcp"] {
        fs::create_dir_all(root.path().join(folder)).unwrap();
        fs::write(
            root.path().join(folder).join("acme.yml"),
            "schema_version: 1\n",
        )
        .unwrap();
    }
    setup(&context, choice(&["hub"])).unwrap();
    hub_published_claude_hooks(
        root.path(),
        &registration(&meta(&context)).unwrap().unwrap().binary,
    );
    let claude = root.path().join(".claude/settings.local.json");
    let hooks = fs::read(&claude).unwrap();
    setup(&context, removal(&["hub"])).unwrap();
    assert!(definition(root.path()).is_none() && local(root.path()).is_none());
    assert_eq!(fs::read(&claude).unwrap(), hooks);
    assert!(root.path().join(".hub/config.yml").is_file());
    assert!(root.path().join(".hub/mcp/acme.yml").is_file());
    assert!(root.path().join(".hub/local/mcp/acme.yml").is_file());
    assert!(registration(&meta(&context)).unwrap().is_none());

    // An edited file of the pair is never deleted, nor is its partner.
    setup(&context, choice(&["hub"])).unwrap();
    let edited = "schema_version: 1\n# Acme edit\n";
    fs::write(root.path().join(HUB.local_path), edited).unwrap();
    let shared = definition(root.path()).unwrap();
    let refused = setup(&context, removal(&["hub"]))
        .err()
        .expect("refusal")
        .to_string();
    assert!(refused.contains("edited"), "{refused}");
    assert_eq!(local(root.path()).as_deref(), Some(edited));
    assert_eq!(definition(root.path()), Some(shared));
    // Once the operator deletes the edited file, removal deletes only the
    // unchanged one.
    fs::remove_file(root.path().join(HUB.local_path)).unwrap();
    let forgotten = setup(&context, removal(&["hub"])).unwrap();
    assert_eq!(
        forgotten
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        [HUB.path]
    );
    assert!(definition(root.path()).is_none());
    assert!(registration(&meta(&context)).unwrap().is_none());
}

#[test]
fn edited_or_deleted_definitions_are_reported_and_repaired() {
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["hub"])).unwrap();
    let owned = (
        definition(root.path()).unwrap(),
        local(root.path()).unwrap(),
    );
    let recorded = || {
        registration(&meta(&context))
            .unwrap()
            .unwrap()
            .definition
            .unwrap()
    };
    let pair = recorded();
    assert_eq!((pair.shared, pair.local), owned.clone());
    for (path, damage) in [
        (HUB.path, Some("schema_version: 1\n# Acme edit\n")),
        (HUB.path, None),
        (HUB.local_path, Some("schema_version: 1\n# Acme edit\n")),
        (HUB.local_path, None),
    ] {
        let path = root.path().join(path);
        match damage {
            Some(text) => fs::write(&path, text).unwrap(),
            None => fs::remove_file(&path).unwrap(),
        }
        let report = coverage(&context);
        let expected = if damage.is_some() {
            "changed"
        } else {
            "missing"
        };
        assert_eq!(report["host_integration"]["status"], expected);
        assert_eq!(report["repair_needed"], true);
        let route = crate::review::project::status(&context).unwrap()["repair_route"].clone();
        assert_eq!(route, "shield mcp setup --agent hub");
        // A second native route may not replace Hub or its damaged definition.
        let error = prepare(root.path(), &meta(&context), choice(&["claude"]))
            .err()
            .expect("competing native route");
        assert!(
            error.to_string().contains("--remove --agent hub"),
            "{error}"
        );
        assert!(registration(&meta(&context)).unwrap().unwrap().definition == Some(recorded()));
        setup(&context, choice(&["hub"])).unwrap();
        assert_eq!(
            (
                definition(root.path()).unwrap(),
                local(root.path()).unwrap()
            ),
            owned
        );
        assert_eq!(
            coverage(&context)["host_integration"]["status"],
            "installed"
        );
    }
}

#[test]
fn hub_setup_never_replaces_a_definition_shield_did_not_write() {
    let (root, context) = fixture();
    hub_project(root.path());
    fs::create_dir_all(root.path().join(".hub/mcp")).unwrap();
    let foreign = "schema_version: 1\n# Acme server\n";
    fs::write(root.path().join(HUB.path), foreign).unwrap();
    assert!(prepare(root.path(), &meta(&context), choice(&["hub"])).is_err());
    assert_eq!(definition(root.path()).as_deref(), Some(foreign));
    // A foreign private pin refuses too, and identical files are adopted.
    fs::remove_file(root.path().join(HUB.path)).unwrap();
    fs::create_dir_all(root.path().join(".hub/local/mcp")).unwrap();
    fs::write(root.path().join(HUB.local_path), foreign).unwrap();
    assert!(prepare(root.path(), &meta(&context), choice(&["hub"])).is_err());
    assert_eq!(local(root.path()).as_deref(), Some(foreign));
    let expected = prepare(root.path(), &json!({}), choice(&["claude"]))
        .unwrap()
        .unwrap()
        .desired
        .unwrap()
        .binary;
    let rendered =
        host_definition::render(&HUB, &expected, &crate::review::mcp::default_approved()).unwrap();
    fs::write(root.path().join(HUB.path), &rendered.shared).unwrap();
    fs::write(root.path().join(HUB.local_path), &rendered.local).unwrap();
    let adopted = setup(&context, choice(&["hub"])).unwrap();
    assert!(adopted.files.iter().all(|f| f.before == f.after));
}

#[test]
fn hub_setup_leaves_an_unconfigured_default_mode_absent() {
    let (root, context) = fixture();
    fs::write(
        root.path().join(".shield/config.yml"),
        "schema_version: 2\npacks: []\n",
    )
    .unwrap();
    hub_project(root.path());
    // Without a confirmed choice, a Hub-only Codex refuses Ask requests.
    setup(&context, choice(&["hub"])).unwrap();
    assert!(matches!(
        default_mode_in(&context, "codex").unwrap(),
        DefaultMode::DenyAsks
    ));
    let review = workflow::review(&context, Some(choice(&["hub"])), true, false).unwrap();
    assert!(review["default_modes"]["codex"]["after"].is_null());
    let before = meta(&context);
    let mut plan = prepare(root.path(), &before, choice(&["hub"]))
        .unwrap()
        .unwrap();
    let settings = crate::review::project::load(&context).unwrap().settings;
    crate::review::integrations::setup::with_default_modes(
        root.path(),
        &settings,
        choice(&["hub"]),
        Some(&mut plan),
    );
    apply(&context, &before, &plan).unwrap();
    let registered = registration(&meta(&context)).unwrap().unwrap();
    assert!(registered.agents.is_empty());
    assert!(registered.default_mode.is_empty());
    assert!(
        crate::review::project::load(&context)
            .unwrap()
            .settings
            .default_mode
            .is_empty()
    );
}

#[test]
fn hub_install_hands_direct_installations_over_without_touching_their_files() {
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["claude", "codex"])).unwrap();
    let native = [
        ".mcp.json",
        ".claude/settings.local.json",
        ".codex/hooks.json",
        ".codex/config.toml",
    ];
    let snapshot = || {
        native
            .iter()
            .map(|path| fs::read(root.path().join(path)).unwrap())
            .collect::<Vec<_>>()
    };
    let before = snapshot();
    // The Hub route always takes over compatible direct installations.
    let kept = prepare_with(
        root.path(),
        &meta(&context),
        choice(&["hub"]),
        false,
        None,
        false,
        false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(kept.handed_over, ["claude", "codex"]);
    assert!(kept.desired.as_ref().unwrap().agents.is_empty());
    // The default hand-over is part of the reviewed plan.
    let review = workflow::review(&context, Some(choice(&["hub"])), true, false).unwrap();
    assert_eq!(review["host"]["handed_over"], json!(["claude", "codex"]));
    assert_eq!(review["agents"][1]["change"], "handed over");
    let text = super::super::presentation::review(&review);
    assert!(text.contains("hub setup --adopt"), "{text}");
    let plan = kept;
    let args = json!({"agents":["hub"]});
    let receipt = crate::review::admin::prepare(&context, "setup", &args, &|| Ok(()))
        .unwrap()
        .commit(&context, &|| Ok(()))
        .unwrap();
    assert_eq!(receipt["next"]["server"], "hub", "{receipt}");
    assert_eq!(receipt["next"]["arguments"]["adopt"], true);
    assert_eq!(receipt["next"]["arguments"]["servers"], json!(["shield"]));
    assert_eq!(plan.handed_over, ["claude", "codex"]);
    assert!(
        plan.files
            .iter()
            .all(|f| [HUB.path, HUB.local_path].contains(&f.path.as_str()))
    );
    assert_eq!(snapshot(), before);
    let registered = registration(&meta(&context)).unwrap().unwrap();
    assert!(registered.agents.is_empty());
    assert!(registered.definition.is_some());
    let report = coverage(&context);
    assert_eq!(
        report["installed_integrations"],
        json!([
            {"agent":"claude","surface":"native-hooks","managed_by":"hub","status":"installed","default_mode":null},
            {"agent":"codex","surface":"native-hooks","managed_by":"hub","status":"installed","default_mode":null}
        ])
    );
    assert_eq!(report["repair_needed"], false, "{report}");
    let repeat = crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    assert!(!repeat.needs_review(), "{}", repeat.review());
    assert!(matches!(
        default_mode_in(&context, "codex").unwrap(),
        DefaultMode::DenyAsks
    ));
    // Plain removal of a direct installation still deletes its entries.
    let (root, context) = fixture();
    setup(&context, choice(&["claude"])).unwrap();
    setup(&context, removal(&["claude"])).unwrap();
    let settings =
        fs::read_to_string(root.path().join(".claude/settings.local.json")).unwrap_or_default();
    assert!(!settings.contains("native-hook"), "{settings}");
}

#[test]
fn google_adapters_hand_over_to_hub_with_native_hooks() {
    let (root, context) = fixture();
    hub_project(root.path());
    let direct = setup(&context, IntegrationChoice::all())
        .unwrap()
        .desired
        .unwrap();
    let retained: Vec<_> = direct
        .agents
        .keys()
        .filter(|id| !agents::find(id).is_some_and(agents::AgentAdapter::supports_published_hooks))
        .map(String::as_str)
        .collect();
    let before = fs::read(root.path().join(".gemini/settings.json")).unwrap();
    let plan = setup(&context, choice(&["hub"])).unwrap();
    assert_eq!(
        plan.handed_over,
        ["agy", "claude", "codex", "gemini", "opencode"]
    );
    let registered = registration(&meta(&context)).unwrap().unwrap();
    assert_eq!(
        registered
            .agents
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        retained
    );
    assert_eq!(
        fs::read(root.path().join(".gemini/settings.json")).unwrap(),
        before
    );
    let config: Value = crate::policy::parse(&definition(root.path()).unwrap()).unwrap();
    assert_eq!(config["hooks"].as_array().unwrap().len(), 6);
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["hub"])).unwrap();
    let registered = registration(&meta(&context)).unwrap().unwrap();
    assert!(registered.covers("gemini"));
    assert!(registered.covers("agy"));
    assert!(registered.covers("claude"));
}

#[test]
fn guided_setup_preselects_only_hub_in_a_hub_project() {
    let (root, context) = fixture();
    assert!(
        !workflow::preselected(root.path(), &meta(&context))
            .unwrap()
            .contains(&"hub".to_owned())
    );
    hub_project(root.path());
    assert_eq!(
        workflow::preselected(root.path(), &meta(&context)).unwrap(),
        ["hub"]
    );
    // Recorded integrations still take precedence.
    setup(&context, choice(&["claude"])).unwrap();
    assert_eq!(
        workflow::preselected(root.path(), &meta(&context)).unwrap(),
        ["claude"]
    );
}

#[test]
fn codex_covered_through_hub_keeps_its_prefix_rules() {
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["hub"])).unwrap();
    // Hub has no form for Codex's prefix rules, so Shield writes them itself
    // whenever the active policy has some.
    allow_acme_logs(&context);
    let text = fs::read_to_string(root.path().join(PREFIX_RULES)).unwrap();
    assert!(text.contains("acme"), "{text}");
}

const PREFIX_RULES: &str = ".codex/rules/shield.rules";

/// Activate a policy giving Codex the `acme logs` prefix.
fn allow_acme_logs(context: &Context) {
    let state = crate::review::project::load(context).unwrap();
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["agent-outputs-v1","argument-rules-v1","structured-rules-v1"],
        "rules":[{"id":"logs","decision":"allow","agents":{"codex":{"prefixes":[["acme","logs"]]}},
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["logs"]}}}]})
    .to_string();
    let candidate =
        crate::review::packs::rebuild(&state.candidates["project"], &mut [], &[], Some(&rules))
            .unwrap();
    crate::review::files::write::commit_fixture(
        context,
        &state,
        candidate,
        crate::review::project::metadata(&state),
        None,
    )
    .unwrap();
}

/// The prefix rules file's (before, after) in a setup review.
fn previewed_prefix_rules(review: &Value) -> (Value, Value) {
    let file = review["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == PREFIX_RULES)
        .unwrap_or_else(|| panic!("{review}"));
    (file["before"].clone(), file["after"].clone())
}

#[test]
fn setup_previews_codex_prefix_rules_hub_writes_or_keeps() {
    // A first Hub setup previews the prefix rules file it then creates.
    let (root, context) = fixture();
    hub_project(root.path());
    allow_acme_logs(&context);
    assert!(!root.path().join(PREFIX_RULES).exists());
    let review = workflow::review(&context, Some(choice(&["hub"])), true, false).unwrap();
    let (before, after) = previewed_prefix_rules(&review);
    assert!(before.is_null());
    assert!(after.as_str().unwrap().contains("acme"), "{after}");
    assert_eq!(review["codex_prefixes"].as_array().map(Vec::len), Some(1));
    setup_and_publish_prefix_rules(&context);
    assert_eq!(
        fs::read_to_string(root.path().join(PREFIX_RULES)).unwrap(),
        after.as_str().unwrap()
    );

    // Handing a direct Codex installation over to Hub keeps the file, and
    // the preview says so instead of reporting its deletion.
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["codex"])).unwrap();
    allow_acme_logs(&context);
    let existing = fs::read_to_string(root.path().join(PREFIX_RULES)).unwrap();
    let review = workflow::review(&context, Some(choice(&["hub"])), true, false).unwrap();
    assert_eq!(review["host"]["handed_over"], json!(["codex"]));
    assert_eq!(
        previewed_prefix_rules(&review),
        (json!(existing), json!(existing))
    );
    setup_and_publish_prefix_rules(&context);
    assert_eq!(
        fs::read_to_string(root.path().join(PREFIX_RULES)).unwrap(),
        existing
    );
}

#[test]
fn a_direct_installation_refuses_while_hub_is_recorded() {
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["hub"])).unwrap();
    let before = fs::read(root.path().join(HUB.path)).unwrap();
    for agents in [&["claude"][..], &["codex"]] {
        let refused = prepare(root.path(), &meta(&context), choice(agents))
            .err()
            .expect("refusal")
            .to_string();
        assert!(refused.contains("--agent hub"), "{refused}");
        assert!(refused.contains("--remove --agent hub"), "{refused}");
    }
    assert_eq!(fs::read(root.path().join(HUB.path)).unwrap(), before);
    // After Hub is removed, the direct installation proceeds.
    setup(&context, removal(&["hub"])).unwrap();
    let registered = setup(&context, choice(&["claude"]))
        .unwrap()
        .desired
        .unwrap();
    assert!(registered.agents.contains_key("claude"));
    assert!(registered.definition.is_none());
}

/// Set Hub up, then bring prefix rules in line as a confirmed setup does.
fn setup_and_publish_prefix_rules(context: &Context) {
    setup(context, choice(&["hub"])).unwrap();
    let root = Path::new(&context.project_root);
    prefix_rules::sync(
        root,
        &meta(context),
        &prefix_rules::active(root).unwrap(),
        crate::review::mode::current(root).unwrap(),
    )
    .unwrap();
}

#[test]
fn opencode_hub_published_plugin_is_recognized() {
    let (root, context) = fixture();
    hub_project(root.path());
    let registered = setup(&context, choice(&["hub"])).unwrap().desired.unwrap();
    let definition: Value = crate::policy::parse(&registered.definition.unwrap().shared).unwrap();
    let hook = definition["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hook| hook["agents"] == json!(["opencode"]))
        .unwrap();
    assert_eq!(hook["events"], json!(["pre_tool_use", "post_tool_use"]));
    assert_eq!(hook["plugin"]["adapter"], "shield-opencode-v2");
    let group = crate::agents::find("opencode").unwrap().hook_group("");
    let plugin = group["source"].as_str().unwrap();
    assert!(plugin.starts_with("// Shield owned OpenCode plugin; protocol 1.\n"));

    // Direct OpenCode registration is refused while Hub's definition covers OpenCode.
    let refused = prepare(root.path(), &meta(&context), choice(&["opencode"]))
        .err()
        .expect("refusal")
        .to_string();
    assert!(refused.contains("--agent hub"), "{refused}");

    // MCP entry without the Hub-published plugin flags plugin-not-registered
    // and directs the caller to Hub rather than the refused direct route.
    let published_mcp = json!({"mcp":{"shield":{"type":"local","command":["shield","mcp","serve","--project",".","--agent","opencode"],"enabled":true}}}).to_string();
    fs::write(root.path().join("opencode.json"), &published_mcp).unwrap();
    let missing_report = coverage(&context);
    assert_eq!(
        missing_report["mcp_only_integrations"][0]["agent"],
        "opencode"
    );
    assert_eq!(
        missing_report["mcp_only_integrations"][0]["managed_by"],
        "hub"
    );
    assert_eq!(
        missing_report["mcp_only_integrations"][0]["next_action"],
        "hub setup"
    );
    assert!(
        missing_report["mcp_only_integrations"][0]
            .get("setup")
            .is_none()
    );

    // Once Hub writes the exact plugin file, status reports Hub-managed installed and clears mcp_only.
    let plugin_path = root.path().join(".opencode/plugins/shield.js");
    fs::create_dir_all(plugin_path.parent().unwrap()).unwrap();
    fs::write(&plugin_path, plugin).unwrap();
    let report = coverage(&context);
    assert_eq!(
        report["mcp_only_integrations"].as_array().unwrap().len(),
        0,
        "{report}"
    );
    let opencode_row = report["installed_integrations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["agent"] == "opencode" && row["managed_by"] == "hub")
        .unwrap();
    assert_eq!(opencode_row["status"], "installed", "{report}");
    assert_eq!(report["repair_needed"], false, "{report}");

    // Tampering with the plugin degrades Hub-published coverage without modifying the file.
    let tampered = "// tampered\n";
    fs::write(&plugin_path, tampered).unwrap();
    let report = coverage(&context);
    let opencode_row = report["installed_integrations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["agent"] == "opencode" && row["managed_by"] == "hub")
        .unwrap();
    assert_eq!(opencode_row["status"], "degraded", "{report}");
    assert_eq!(report["repair_needed"], true, "{report}");
    assert_eq!(fs::read_to_string(&plugin_path).unwrap(), tampered);
}

#[test]
fn direct_opencode_setup_hands_its_current_plugin_over_to_hub() {
    let group = crate::agents::find("opencode").unwrap().hook_group("");
    let plugin = group["source"].as_str().unwrap();
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["opencode"])).unwrap();
    let direct_plugin =
        fs::read_to_string(root.path().join(".opencode/plugins/shield.js")).unwrap();
    assert_eq!(direct_plugin, plugin);
    let mut direct = registration(&meta(&context)).unwrap().unwrap();
    let opencode = ["opencode".to_owned()];
    check_handed_over_plugin(Some(&direct), &opencode).unwrap();
    for group in direct
        .agents
        .get_mut("opencode")
        .unwrap()
        .groups
        .values_mut()
    {
        group["source"] = json!("// earlier plugin");
    }
    let outdated = check_handed_over_plugin(Some(&direct), &opencode).unwrap_err();
    assert!(outdated.to_string().contains("--agent opencode"));
    let handover = setup(&context, choice(&["hub"])).unwrap();
    assert_eq!(handover.handed_over, ["opencode"]);
    assert!(
        !registration(&meta(&context))
            .unwrap()
            .unwrap()
            .agents
            .contains_key("opencode")
    );
    assert_eq!(
        fs::read_to_string(root.path().join(".opencode/plugins/shield.js")).unwrap(),
        plugin
    );
}

#[test]
fn hub_setup_moves_an_earlier_opencode_plugin_to_the_current_one() {
    let (root, context) = fixture();
    hub_project(root.path());
    setup(&context, choice(&["hub"])).unwrap();
    let path = root.path().join(HUB.path);
    let read = || -> Value { crate::policy::parse(&fs::read_to_string(&path).unwrap()).unwrap() };
    let current = read();
    let mut earlier = current.clone();
    let hooks = earlier["hooks"].as_array_mut().unwrap();
    hooks.retain(|hook| hook["agents"] != json!(["copilot-cli"]));
    let hook = hooks
        .iter_mut()
        .find(|hook| hook["agents"] == json!(["opencode"]))
        .unwrap();
    hook["plugin"] = json!({"adapter":"shield-opencode-v1","sha256":"53dbf512adbf8c2dcd26ece837b7c4d50008cef0bbf02fcfde56656f359b031d"});
    fs::write(&path, crate::policy_files::render(&earlier).unwrap()).unwrap();

    setup(&context, choice(&["hub"])).unwrap();
    let updated = read();
    let mut expected = current;
    expected["hooks"]
        .as_array_mut()
        .unwrap()
        .retain(|hook| hook["agents"] != json!(["copilot-cli"]));
    assert_eq!(updated, expected);
    let bytes = fs::read(&path).unwrap();
    setup(&context, choice(&["hub"])).unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

/// Pretty JSON with every object's keys in reverse order, as another writer
/// such as Hub may lay out the same settings.
fn reversed(value: &Value, depth: usize) -> String {
    let (pad, end) = ("  ".repeat(depth + 1), "  ".repeat(depth));
    let block = |open: char, entries: Vec<String>, close: char| {
        format!("{open}\n{}\n{end}{close}", entries.join(",\n"))
    };
    match value {
        Value::Object(map) if !map.is_empty() => block(
            '{',
            map.iter()
                .rev()
                .map(|(key, value)| format!("{pad}{}: {}", json!(key), reversed(value, depth + 1)))
                .collect(),
            '}',
        ),
        Value::Array(items) if !items.is_empty() => block(
            '[',
            items
                .iter()
                .map(|value| format!("{pad}{}", reversed(value, depth + 1)))
                .collect(),
            ']',
        ),
        scalar => scalar.to_string(),
    }
}

#[test]
fn repeated_hub_setup_is_unchanged_when_agent_json_uses_another_key_order() {
    let root = assert_fs::TempDir::new().unwrap();
    let source = json!({"schema_version":1,"packs":[],"mcp":{"cloud":{
        "transport":{"type":"stdio","command":"acme-connector","args":["serve"]},
        "agents":{"claude":"acme_cloud","codex":"acme_cloud"}}}});
    let context = crate::review::mcp::initialize_fixture(
        root.path(),
        &crate::configuration::Bundle::capture(&source.to_string(), &[], None).unwrap(),
    );
    hub_project(root.path());
    let settings = root.path().join(".claude/settings.local.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        json!({"permissions":{"allow":["Read"]}}).to_string(),
    )
    .unwrap();
    fs::write(
        root.path().join(".mcp.json"),
        json!({"mcpServers":{"acme_cloud":{"type":"stdio","command":"acme-connector","args":["serve"]}}})
            .to_string(),
    )
    .unwrap();
    let prepare =
        || crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
    prepare().commit(&context, &|| Ok(())).unwrap();
    let paths = [".mcp.json", ".claude/settings.local.json"].map(|path| root.path().join(path));
    for path in &paths {
        let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        fs::write(path, format!("{}\n", reversed(&value, 0))).unwrap();
    }
    let written = paths.each_ref().map(|path| fs::read(path).unwrap());
    let repeated = prepare();
    assert!(!repeated.needs_review(), "{}", repeated.review());
    assert_eq!(
        repeated.committed_result().unwrap()["setup_status"],
        "unchanged"
    );
    assert_eq!(
        paths.each_ref().map(|path| fs::read(path).unwrap()),
        written
    );

    // A manual change to the entry Shield wrote is still a conflict.
    let mut config: Value = serde_json::from_slice(&written[0]).unwrap();
    config["mcpServers"]["acme_cloud"]["command"] = json!("manual-connector");
    fs::write(&paths[0], format!("{}\n", reversed(&config, 0))).unwrap();
    let edited = crate::review::admin::prepare(&context, "setup", &json!({}), &|| Ok(()));
    assert!(
        matches!(&edited, Err(Error::McpAliasConflict { alias, path, fields, .. })
            if alias == "acme_cloud" && *path == ".mcp.json" && *fields == ["command"]),
        "{:?}",
        edited.err()
    );
}
