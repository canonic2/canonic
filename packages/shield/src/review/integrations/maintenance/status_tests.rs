//! Diagnostics and pending default modes stay local to the affected agent.
use super::super::*;

mod profile;

fn installed() -> (assert_fs::TempDir, Context, State) {
    let root = assert_fs::TempDir::new().unwrap();
    let bundle =
        crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    let state = review::project::checkpoint(&context).unwrap();
    let meta = review::project::metadata(&state);
    let plan = setup::prepare(
        root.path(),
        &meta,
        IntegrationChoice::Agents(IntegrationChoice::bits(&["claude", "codex"]).unwrap()),
    )
    .unwrap()
    .unwrap();
    apply(&context, &meta, &plan).unwrap();
    let state = review::project::checkpoint(&context).unwrap();
    (root, context, state)
}

#[test]
fn registered_binary_diagnostics_distinguish_missing_from_unchecked_other_path() {
    let (root, _, state) = installed();
    let mut registered = registration(&state.operator).unwrap().unwrap();
    registered.binary = root.path().join("other-shield");
    let mut diagnostics = vec![];
    diagnose_binary(&registered, &state.operator, &mut diagnostics).unwrap();
    assert!(diagnostics.contains(&"registered binary is missing"));
    std::fs::write(&registered.binary, "unverified executable content").unwrap();
    diagnostics.clear();
    diagnose_binary(&registered, &state.operator, &mut diagnostics).unwrap();
    assert!(
        diagnostics
            .iter()
            .any(|detail| detail.contains("content identity and compatibility are unchecked"))
    );
    assert!(!diagnostics.contains(&"registered binary is missing"));
    assert_eq!(
        std::fs::read_to_string(&registered.binary).unwrap(),
        "unverified executable content"
    );
}

#[test]
fn current_executable_receipt_distinguishes_location_from_payload_verification() {
    let (root, context, mut state) = installed();
    let mut registered = registration(&state.operator).unwrap().unwrap();
    registered.binary = root.path().join("missing-historical-shield");
    state.operator["integration"] = json!(registered);
    let running = std::env::current_exe().unwrap().canonicalize().unwrap();
    let receipt = json!({"schema_version":1,"path":running,"digest":registered.binary_digest});
    state.operator["current_executable"] = receipt.clone();
    let mut diagnostics = vec![];
    diagnose_binary(&registered, &state.operator, &mut diagnostics).unwrap();
    assert!(!diagnostics.contains(&"registered binary is missing"));
    let report = status(&context, &state);
    assert_eq!(
        report["binary_inspection"]["current_location_recorded"],
        true
    );
    assert_eq!(
        report["binary_inspection"]["payload_integrity"],
        "unchecked"
    );
    assert_eq!(report["binary_inspection"]["compatibility"], "unchecked");
    for field in ["digest", "schema_version", "path", "future"] {
        state.operator["current_executable"] = receipt.clone();
        state.operator["current_executable"][field] = match field {
            "schema_version" => json!(2),
            "path" => json!(root.path().join("missing-current-shield")),
            _ => json!("unverified"),
        };
        diagnostics.clear();
        diagnose_binary(&registered, &state.operator, &mut diagnostics).unwrap();
        assert!(
            diagnostics.contains(&"registered binary is missing"),
            "{field}"
        );
        assert_eq!(
            status(&context, &state)["binary_inspection"]["current_location_recorded"],
            false
        );
    }
}

fn assert_agent(report: &Value, agent: &str, native: &str, mcp: &str) {
    for (key, expected) in [
        ("installed_integrations", native),
        ("registered_integrations", mcp),
    ] {
        let row = report[key]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent"] == agent)
            .unwrap();
        assert_eq!(row["status"], expected, "{report}");
    }
}

#[test]
fn status_keeps_healthy_agent_rows_when_another_configuration_is_unreadable() {
    for broken in ["claude", "codex"] {
        let (root, context, state) = installed();
        let path = if broken == "claude" {
            ".mcp.json"
        } else {
            ".codex/config.toml"
        };
        fs::write(root.path().join(path), "{ malformed host configuration").unwrap();
        let report = status(&context, &state);
        assert_eq!(report["repair_needed"], true, "{report}");
        assert_agent(&report, broken, "degraded", "degraded");
        let healthy = if broken == "claude" {
            "codex"
        } else {
            "claude"
        };
        assert_agent(&report, healthy, "installed", "registered");
    }
}

#[test]
fn pending_setup_blocks_only_affected_agent_default_mode_and_status() {
    let (root, context, mut state) = installed();
    state
        .settings
        .default_mode
        .insert("codex".into(), DefaultMode::AllowAsks);
    let metadata = review::project::metadata(&state);
    let plan = setup::prepare(root.path(), &metadata, IntegrationChoice::agent("claude"))
        .unwrap()
        .unwrap();
    state.operator["integration_pending"] = json!(plan);
    let metadata = review::project::metadata(&state);
    assert!(matches!(
        default_mode(&metadata, &state.settings, "codex").unwrap(),
        DefaultMode::AllowAsks
    ));
    assert!(matches!(
        default_mode(&metadata, &state.settings, "claude").unwrap(),
        DefaultMode::DenyAsks
    ));
    let report = status(&context, &state);
    assert_eq!(report["repair_needed"], true, "{report}");
    assert_agent(&report, "claude", "degraded", "degraded");
    assert_agent(&report, "codex", "installed", "registered");
    state.operator["integration_pending"]["targets"] = Value::Null;
    assert!(matches!(
        default_mode(&review::project::metadata(&state), &state.settings, "codex").unwrap(),
        DefaultMode::DenyAsks
    ));
}

#[cfg(not(windows))]
fn with_publisher(publisher: &str, handover: bool) -> (assert_fs::TempDir, Context, State) {
    let (root, context, _) = installed();
    let config = root.path().join(format!(".{publisher}"));
    fs::create_dir(&config).unwrap();
    fs::write(config.join("config.yml"), "schema_version: 1\n").unwrap();
    let metadata = review::project::metadata(&review::project::checkpoint(&context).unwrap());
    let plan = setup::prepare_with(
        root.path(),
        &metadata,
        IntegrationChoice::agent(publisher),
        false,
        None,
        handover,
        false,
    )
    .unwrap()
    .unwrap();
    apply(&context, &metadata, &plan).unwrap();
    let state = review::project::checkpoint(&context).unwrap();
    (root, context, state)
}

#[cfg(not(windows))]
#[test]
fn box_only_prefix_and_binary_drift_are_attributed_to_box() {
    let (root, context, mut state) = with_publisher("box", true);
    assert!(
        state.operator["integration"]["agents"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    let prefix = root.path().join(".codex/rules/shield.rules");
    fs::create_dir_all(prefix.parent().unwrap()).unwrap();
    fs::write(&prefix, "foreign Codex rules").unwrap();
    let report = status(&context, &state);
    assert_eq!(report["repair_needed"], true, "{report}");
    assert_eq!(report["host_integration"]["status"], "degraded", "{report}");
    assert_eq!(report["host_integration"]["definition_status"], "installed");
    fs::remove_file(prefix).unwrap();
    state.operator["integration"]["binary"] = json!(root.path().join("missing-shield"));
    let report = status(&context, &state);
    assert_eq!(report["host_integration"]["status"], "degraded", "{report}");
    assert_eq!(report["binary_inspection"]["compatibility"], "unchecked");
    assert_eq!(report["host_integration"]["definition_status"], "installed");
}

#[cfg(not(windows))]
#[test]
fn healthy_box_is_not_blamed_for_damage_to_a_retained_direct_agent() {
    let (root, context, state) = with_publisher("box", false);
    fs::write(
        root.path().join(".codex/config.toml"),
        "{ malformed direct Codex configuration",
    )
    .unwrap();
    let report = status(&context, &state);
    assert_eq!(report["repair_needed"], true, "{report}");
    assert_eq!(
        report["host_integration"]["status"], "installed",
        "{report}"
    );
    assert_agent(&report, "codex", "degraded", "degraded");
    assert_agent(&report, "claude", "installed", "registered");
}

#[cfg(not(windows))]
#[test]
fn hub_definition_with_local_shield_drift_routes_to_shield_setup() {
    let (root, context, mut state) = with_publisher("hub", true);
    let healthy = review::project::status(&context).unwrap();
    assert_eq!(healthy["integration_state"], "installed", "{healthy}");
    assert!(healthy["next"].is_null(), "{healthy}");

    let prefix = root.path().join(".codex/rules/shield.rules");
    fs::create_dir_all(prefix.parent().unwrap()).unwrap();
    fs::write(&prefix, "foreign Codex rules").unwrap();
    let mut report = review::project::doctor(&context).unwrap();
    assert_eq!(
        report["coverage"]["host_integration"]["definition_status"], "installed",
        "{report}"
    );
    assert_eq!(
        report["coverage"]["host_integration"]["agent_output_drift"],
        json!(["codex"])
    );
    assert!(
        report["summary"]
            .as_str()
            .unwrap()
            .contains("agent settings need repair for codex"),
        "{report}"
    );
    assert_eq!(report["next"]["server"], "shield");
    assert_eq!(report["next"]["tool"], "mcp_setup");
    assert_eq!(report["next"]["arguments"], json!({"agents":["hub"]}));
    assert_eq!(
        report["next"]["argv"],
        json!([
            "--project",
            context.project_root,
            "mcp",
            "setup",
            "--agent",
            "hub"
        ])
    );
    fs::remove_file(prefix).unwrap();

    state.operator["integration"]["binary"] = json!(root.path().join("missing-shield"));
    let mut binary = review::project::status_from(&context, &state);
    review::project::describe(&mut binary, false);
    assert!(
        binary["summary"]
            .as_str()
            .unwrap()
            .contains("registered binary is missing"),
        "{binary}"
    );
    assert_eq!(binary["next"], report["next"]);

    fs::remove_file(root.path().join(host_definition::HUB.path)).unwrap();
    report = review::project::status(&context).unwrap();
    assert!(
        report["summary"]
            .as_str()
            .unwrap()
            .contains("definition is missing"),
        "{report}"
    );
    assert_eq!(report["next"], binary["next"]);
}
