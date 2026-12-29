//! Real file/state acceptance for owned registration and interrupted reconciliation.
use super::*;
use crate::configuration::{Bundle, Evaluator, settings::Values};
use crate::review::path_access::NativeSettings;
use crate::review::{
    integrations::{default_mode, publish, status},
    storage::Store,
};
use std::collections::BTreeMap;
mod agent_isolation;
mod interrupted;
mod repository_independence;
mod status_reporting;

#[test]
fn init_in_a_clone_needs_no_review_and_creates_no_activation() {
    let original = assert_fs::TempDir::new().unwrap();
    let config = "schema_version: 1\npacks: []\nrules: rules.yml\n";
    let rules = r#"{"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1","argument-rules-v1"],"rules":[{"id":"inspect","decision":"allow","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["inspect"]}}}]}"#;
    let bundle = Bundle::capture(config, &[], Some(rules)).unwrap();
    let before = review::mcp::initialize_fixture(original.path(), &bundle);
    let clone = assert_fs::TempDir::new().unwrap();
    fs::create_dir(clone.path().join(".shield")).unwrap();
    fs::write(clone.path().join(".shield/config.yml"), config).unwrap();
    fs::write(clone.path().join(".shield/rules.yml"), rules).unwrap();
    // JSON mode has no terminal: init succeeds because there is nothing to review.
    let report = initialize_in_cache(clone.path(), None, true, None, false).unwrap();
    assert_ne!(report["project_id"], before.project_id);
    assert!(report["policy_files"]["digest"].is_string(), "{report}");
    let saved: Value =
        serde_json::from_slice(&fs::read(clone.path().join(".shield/state/state.json")).unwrap())
            .unwrap();
    assert!(saved.get("active").is_none(), "{saved}");
    // The next request is decided by the files.
    let evaluated = crate::runtime::Project::open(clone.path())
        .unwrap()
        .snapshot()
        .unwrap()
        .evaluate(crate::policy::Request {
            executable: "acme".into(),
            arguments: vec!["inspect".into()],
            cwd: clone
                .path()
                .canonicalize()
                .unwrap()
                .to_str()
                .unwrap()
                .into(),
            project: clone
                .path()
                .canonicalize()
                .unwrap()
                .to_str()
                .unwrap()
                .into(),
        })
        .unwrap();
    assert_eq!(
        evaluated.evaluation().decision,
        crate::policy::Decision::Allow
    );
    let state = Store::open(clone.path())
        .unwrap()
        .read_checkpoint()
        .unwrap();
    assert_eq!(
        fs::read_to_string(clone.path().join(".shield/config.yml")).unwrap(),
        config
    );
    assert_eq!(
        fs::read_to_string(clone.path().join(".shield/rules.yml")).unwrap(),
        rules
    );
    assert!(
        state.proposals.is_empty()
            && state.read_requests.is_empty()
            && state.run_requests.is_empty()
    );
}

#[test]
fn antigravity_doctor_reports_disabled_hooks_and_removal_deletes_empty_mcp_settings() {
    let (root, context) = fixture();
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::agent("agy"))
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    let hooks_path = root.path().join(".agents/hooks.json");
    let original = fs::read_to_string(&hooks_path).unwrap();
    let mut hooks: Value = serde_json::from_str(&original).unwrap();
    hooks["shield-project-enforcement"]["enabled"] = json!(false);
    fs::write(&hooks_path, hooks.to_string()).unwrap();
    let report = status(
        &context,
        &crate::review::project::checkpoint(&context).unwrap(),
    );
    assert!(
        report["diagnostics"].to_string().contains("disabled"),
        "{report}"
    );
    fs::write(&hooks_path, original).unwrap();
    let before = meta(&context);
    let plan = prepare(
        root.path(),
        &before,
        IntegrationChoice::RemoveAgents(IntegrationChoice::bits(&["agy"]).unwrap()),
    )
    .unwrap()
    .unwrap();
    apply(&context, &before, &plan).unwrap();
    assert!(!root.path().join(".agents/mcp_config.json").exists());
}

#[test]
fn retained_setup_records_preserve_legacy_deny_asks_mode_and_require_file_ownership() {
    let (root, context) = fixture();
    let plan = prepare(root.path(), &meta(&context), IntegrationChoice::all())
        .unwrap()
        .unwrap();
    let desired = plan.desired.as_ref().unwrap();
    let choice = IntegrationChoice::all();
    assert_eq!(
        desired.agents.len(),
        crate::agents::ADAPTERS
            .iter()
            .filter(|a| choice.contains(a.spec().id))
            .count()
    );
    for adapter in crate::agents::ADAPTERS {
        assert_eq!(
            desired.agents.contains_key(adapter.spec().id),
            choice.contains(adapter.spec().id)
        );
    }
    let mut incomplete_plan = json!(plan);
    incomplete_plan.as_object_mut().unwrap().remove("files");
    assert!(pending(&json!({"integration_pending":incomplete_plan})).is_err());

    let mut incomplete_registration = json!(plan.desired.as_ref().unwrap());
    incomplete_registration
        .as_object_mut()
        .unwrap()
        .remove("default_mode");
    let legacy_meta = json!({"integration":incomplete_registration});
    assert!(
        registration(&legacy_meta)
            .unwrap()
            .unwrap()
            .default_mode
            .is_empty()
    );
    assert!(matches!(
        default_mode(&legacy_meta, &Values::default(), "codex").unwrap(),
        DefaultMode::DenyAsks
    ));
    // The same retained codec is used inside interrupted setup plans.
    let mut legacy_plan = json!(plan);
    legacy_plan["desired"] = legacy_meta["integration"].clone();
    assert!(
        pending(&json!({"integration_pending":legacy_plan}))
            .unwrap()
            .unwrap()
            .desired
            .unwrap()
            .default_mode
            .is_empty()
    );
}

#[test]
fn historical_native_registration_retains_exact_ownership_without_new_permissions() {
    // Native registration shape and launch bytes from 27343ffa (0.1.0),
    // before saved fallback/tool selections and per-event hook arguments.
    let group = json!({"matcher":".*","hooks":[{"type":"command",
        "command":"'/usr/local/bin/shield' __internal native-hook --project '/srv/acme' --agent claude || exit 2",
        "timeout":10,"statusMessage":"Shield project enforcement"}]});
    let legacy = json!({"binary":"/usr/local/bin/shield","binary_digest":"a".repeat(64),"version":"0.1.0",
        "entry":{"type":"stdio","command":"/usr/local/bin/shield",
            "args":["__internal","mcp","--project","/srv/acme","--agent","claude-code"]},
        "agents":{"claude":{"groups":{"PreToolUse":group,"PostToolUse":group,"PostToolUseFailure":group},"mcp":null}}});
    let meta = json!({"integration":legacy});
    let bytes = meta.to_string();
    let decoded = registration(&meta).unwrap().unwrap();
    assert_eq!(json!(decoded.agents), legacy["agents"]);
    assert_eq!(decoded.entry, legacy["entry"]);
    assert!(decoded.approved_tools.is_none());
    assert!(decoded.connections.is_empty());
    assert!(matches!(
        default_mode(&meta, &Values::default(), "codex").unwrap(),
        DefaultMode::DenyAsks
    ));
    assert_eq!(meta.to_string(), bytes);
    let mut explicit = legacy.clone();
    explicit["agents"]["codex"] = explicit["agents"]["claude"].clone();
    // A legacy record's `ask_fallback` still loads; the policy files decide,
    // and the record is never written with it again.
    explicit["ask_fallback"] = json!({"codex":"allow"});
    let explicit = json!({"integration":explicit});
    let mut allow = Values::default();
    allow
        .default_mode
        .insert("codex".into(), DefaultMode::AllowAsks);
    assert!(matches!(
        default_mode(&explicit, &allow, "codex").unwrap(),
        DefaultMode::AllowAsks
    ));
    let written = json!(registration(&explicit).unwrap());
    assert!(written.get("ask_fallback").is_none());
    assert!(written.get("default_mode").is_none());
    // Legacy interceptor ownership is a different protocol, not native hooks.
    let mut interceptor = legacy;
    interceptor["interceptor"] = json!({"assets":{}});
    assert!(registration(&json!({"integration":interceptor})).is_err());
}

#[test]
fn mcp_setup_targeted_removal_keeps_other_agents_hooks_and_mcp() {
    let (root, context) = fixture();
    let before = meta(&context);
    let initial = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &initial).unwrap();
    let claude_path = root
        .path()
        .join(crate::agents::find("claude").unwrap().spec().hooks_path);
    let claude_before = fs::read(&claude_path).unwrap();
    let before = meta(&context);
    let plan = prepare(
        root.path(),
        &before,
        IntegrationChoice::RemoveAgents(IntegrationChoice::removal_bits(&["codex"]).unwrap()),
    )
    .unwrap()
    .unwrap();
    assert!(plan.desired.as_ref().unwrap().agents.contains_key("claude"));
    assert!(!plan.desired.as_ref().unwrap().agents.contains_key("codex"));
    assert!(
        !plan
            .desired
            .as_ref()
            .unwrap()
            .default_mode
            .contains_key("codex")
    );
    apply(&context, &before, &plan).unwrap();
    assert_eq!(fs::read(&claude_path).unwrap(), claude_before);
    assert!(config(root.path())["mcpServers"].get("shield").is_some());
    let before = meta(&context);
    let plan = prepare(
        root.path(),
        &before,
        IntegrationChoice::RemoveAgents(IntegrationChoice::removal_bits(&["claude"]).unwrap()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        plan.desired
            .as_ref()
            .unwrap()
            .agents
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["agy", "gemini", "opencode"]
    );
    apply(&context, &before, &plan).unwrap();
    assert!(config(root.path())["mcpServers"].get("shield").is_none());
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::remove_all())
        .unwrap()
        .unwrap();
    assert!(plan.desired.is_none());
    apply(&context, &before, &plan).unwrap();
}

#[test]
fn initial_skip_does_not_prepare_or_touch_existing_agent_configuration() {
    let root = assert_fs::TempDir::new().unwrap();
    fs::write(
        root.path().join(".mcp.json"),
        "Acme malformed existing JSON",
    )
    .unwrap();
    assert!(
        prepare_initial(root.path(), IntegrationChoice::Keep)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fs::read_to_string(root.path().join(".mcp.json")).unwrap(),
        "Acme malformed existing JSON"
    );
    assert!(!root.path().join(".shield").exists());
}

#[test]
fn codex_initial_capture_distinguishes_mcp_presence_from_invalid_configuration() {
    let root = assert_fs::TempDir::new().unwrap();
    fs::create_dir(root.path().join(".codex")).unwrap();
    let adapter = agents::find("codex").unwrap();
    let binary = Path::new("/opt/acme/shield");
    let owned = adapter.mcp_entry(binary, root.path(), &crate::review::mcp::default_approved());
    let expected = adapter.merge_mcp(None, None, Some(&owned)).unwrap();
    for (source, present) in [
        (String::new(), Some(false)),
        (
            "theme = 'acme'\n[mcp_servers.other]\ncommand = 'acme'\n".into(),
            Some(false),
        ),
        (expected, Some(true)),
        ("[mcp_servers".into(), None),
        ("mcp_servers = []\n".into(), None),
        ("[mcp_servers]\nshield = 'invalid'\n".into(), None),
    ] {
        fs::write(root.path().join(".codex/config.toml"), &source).unwrap();
        let probe = adapter.has_mcp_entry(&source);
        let captured = native::capture_matching(root.path(), "codex", binary, false);
        if let Some(present) = present {
            assert_eq!(probe.unwrap(), present);
            assert_eq!(captured.unwrap().is_some(), present);
        } else {
            assert!(probe.is_err());
            assert!(captured.is_err());
        }
        assert_eq!(
            fs::read_to_string(root.path().join(".codex/config.toml")).unwrap(),
            source
        );
    }
    // Presence alone never adopts a table that differs from the generated entry.
    let edited = "[mcp_servers.shield]\ncommand = 'acme-edited'\n";
    fs::write(root.path().join(".codex/config.toml"), edited).unwrap();
    assert!(adapter.has_mcp_entry(edited).unwrap());
    assert!(native::capture_matching(root.path(), "codex", binary, false).is_err());
    assert_eq!(
        fs::read_to_string(root.path().join(".codex/config.toml")).unwrap(),
        edited
    );
    assert!(!root.path().join(".shield").exists());
}

#[test]
fn claude_mcp_presence_validates_the_shared_json_shape() {
    let adapter = agents::find("claude").unwrap();
    assert!(!adapter.has_mcp_entry("{}").unwrap());
    assert!(
        !adapter
            .has_mcp_entry(r#"{"mcpServers":{"other":{}}}"#)
            .unwrap()
    );
    assert!(
        adapter
            .has_mcp_entry(r#"{"mcpServers":{"shield":{}}}"#)
            .unwrap()
    );
    for source in ["not JSON", "[]", r#"{"mcpServers":[]}"#] {
        assert!(adapter.has_mcp_entry(source).is_err());
    }
}

#[test]
fn initial_review_reclaims_only_exact_generated_entries_without_writes() {
    let root = assert_fs::TempDir::new().unwrap();
    let original = prepare(root.path(), &json!({}), IntegrationChoice::all())
        .unwrap()
        .unwrap();
    for change in &original.files {
        let path = root.path().join(&change.path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, change.after.as_ref().unwrap()).unwrap();
    }
    fs::write(root.path().join(".mcp.json"), &original.after).unwrap();
    assert!(prepare(root.path(), &json!({}), IntegrationChoice::all()).is_err());
    let captured = prepare_initial(root.path(), IntegrationChoice::all())
        .unwrap()
        .unwrap();
    assert_eq!(
        captured.previous.as_ref().unwrap().agents.len(),
        crate::agents::ADAPTERS
            .iter()
            .filter(|adapter| IntegrationChoice::all().contains(adapter.spec().id))
            .count()
    );
    assert_eq!(
        fs::read_to_string(root.path().join(".mcp.json")).unwrap(),
        original.after
    );
    assert!(!root.path().join(".shield").exists());
    let path = root.path().join(".claude/settings.local.json");
    let mut changed: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    changed["hooks"]["PreToolUse"][0]["hooks"][0]["command"] = json!("acme edited command");
    let bytes = changed.to_string();
    fs::write(&path, &bytes).unwrap();
    assert!(prepare_initial(root.path(), IntegrationChoice::all()).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), bytes);
    assert!(!root.path().join(".shield").exists());
}

pub(super) fn fixture() -> (assert_fs::TempDir, Context) {
    let root = assert_fs::TempDir::new().unwrap();
    // Setup writes default modes into the policy files.
    fs::create_dir(root.path().join(".shield")).unwrap();
    fs::write(
        root.path().join(".shield/config.yml"),
        "schema_version: 1\npacks: []\n",
    )
    .unwrap();
    let candidates = BTreeMap::from([(
        "project".into(),
        json!(Bundle::capture(r#"{"schema_version":1,"packs":[]}"#, &[], None).unwrap()),
    )]);
    let evaluator = Evaluator::new(review::snapshots(&candidates).unwrap()).unwrap();
    Store::initialize_active(
        root.path(),
        candidates,
        evaluator.revision(),
        json!({"sources":{},"default":null,"installed":[],"projection":null}),
    )
    .unwrap();
    let context = review::open(root.path()).unwrap();
    (root, context)
}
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

fn cloud_fixture(local: bool) -> (assert_fs::TempDir, Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let connection = json!({"transport":{"type":"http","url":"https://cloud.example.com/mcp"},"agents":{"claude":"acme","codex":"acme"}});
    let config=json!({"schema_version":1,"packs":[],"mcp":if local {json!({})} else {json!({"cloud":connection})}}).to_string();
    let local_config = local
        .then(|| json!({"schema_version":1,"packs":[],"mcp":{"cloud":connection}}).to_string());
    let bundle =
        Bundle::capture_layers(&config, local_config.as_deref(), &[], None, None, &[]).unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    (root, context)
}

#[test]
fn hand_edited_mcp_connections_are_reported_and_mcp_setup_writes_them() {
    let (root, context) = cloud_fixture(false);
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    let diagnostics = |context: &Context| {
        status(
            context,
            &crate::review::project::checkpoint(context).unwrap(),
        )["diagnostics"]
            .to_string()
    };
    let stale = "project MCP binding needs reviewed setup";
    assert!(!diagnostics(&context).contains(stale));
    // A person edits the connection in the policy files.
    let config = root.path().join(".shield/config.yml");
    let text = fs::read_to_string(&config).unwrap();
    assert!(text.contains("cloud.example.com"));
    fs::write(
        &config,
        text.replace("cloud.example.com", "next.example.com"),
    )
    .unwrap();
    // Status never compiles the edited files, so it cannot compare them yet.
    let report = status(
        &context,
        &crate::review::project::checkpoint(&context).unwrap(),
    );
    assert!(
        report.to_string().contains(r#""availability":"unchecked""#),
        "{report}"
    );
    assert!(!diagnostics(&context).contains(stale));
    // Once a request compiles their plan, status reports the stale binding.
    crate::review::files::load(root.path()).unwrap();
    assert!(diagnostics(&context).contains(stale));
    let before = meta(&context);
    let repair = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &repair).unwrap();
    for agent in ["claude", "codex"] {
        crate::review::integrations::verify_mcp_connection(
            root.path(),
            agent,
            "acme",
            &crate::mcp_connections::Transport::Http {
                url: "https://next.example.com/mcp".into(),
            },
        )
        .unwrap();
    }
    assert!(!diagnostics(&context).contains(stale));
}

#[test]
fn doctor_distinguishes_missing_outdated_and_edited_entries() {
    let (root, context) = cloud_fixture(false);
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    let entry = root.path().join(".mcp.json");
    let reviewed = fs::read_to_string(&entry).unwrap();
    let doctor = || {
        crate::review::files::load(root.path()).unwrap();
        let doctor = crate::review::project::doctor(&context).unwrap();
        let state = |agent: &str| {
            let rows = doctor["coverage"]["mcp_connections"].as_array().unwrap();
            let row = rows.iter().find(|row| row["agent"] == agent).unwrap();
            row["configuration"].as_str().unwrap().to_owned()
        };
        (state("claude"), state("codex"), doctor.clone())
    };
    let current = "matches reviewed settings";

    let mut removed: Value = serde_json::from_str(&reviewed).unwrap();
    removed["mcpServers"]
        .as_object_mut()
        .unwrap()
        .remove("acme");
    fs::write(&entry, removed.to_string()).unwrap();
    let (claude, codex, report) = doctor();
    assert_eq!((claude.as_str(), codex.as_str()), ("missing", current));
    assert_eq!(report["next"]["tool"], "mcp_setup", "{report}");

    let mut edited: Value = serde_json::from_str(&reviewed).unwrap();
    edited["mcpServers"]["acme"]["url"] = json!("https://private.example.com/mcp");
    fs::write(&entry, edited.to_string()).unwrap();
    let (claude, codex, report) = doctor();
    assert_eq!((claude.as_str(), codex.as_str()), ("edited", current));
    // Setup would refuse, so doctor names the entry instead of setup.
    assert!(report["next"].is_null(), "{report}");
    let summary = report["summary"].as_str().unwrap();
    assert!(
        summary.contains("'acme' in .mcp.json") && summary.contains("(different url)"),
        "{report}"
    );
    assert!(!report.to_string().contains("private.example.com"));

    // An entry setup cannot decode blocks it the same way.
    let mut unsupported: Value = serde_json::from_str(&reviewed).unwrap();
    unsupported["mcpServers"]["acme"]["headers"] = json!({"Authorization":"private-value"});
    fs::write(&entry, unsupported.to_string()).unwrap();
    let (claude, _, report) = doctor();
    assert_eq!(claude, "unreadable entry");
    assert!(report["next"].is_null(), "{report}");
    assert!(!report.to_string().contains("private-value"));

    // The file still holds what Shield wrote; only the policy moved on.
    fs::write(&entry, &reviewed).unwrap();
    let config = root.path().join(".shield/config.yml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace("cloud.example.com", "next.example.com"),
    )
    .unwrap();
    let (claude, codex, report) = doctor();
    assert_eq!((claude.as_str(), codex.as_str()), ("outdated", "outdated"));
    assert_eq!(report["next"]["tool"], "mcp_setup", "{report}");
}

#[test]
fn mcp_connections_setup_repair_and_removal_preserve_manual_servers() {
    let (root, context) = cloud_fixture(false);
    fs::write(
        root.path().join(".mcp.json"),
        json!({"mcpServers":{"manual":{"type":"http","url":"https://manual.example.com/mcp"}}})
            .to_string(),
    )
    .unwrap();
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    assert!(plan.after.contains("cloud.example.com"));
    apply(&context, &before, &plan).unwrap();
    let original = fs::read_to_string(root.path().join(".codex/config.toml")).unwrap();
    assert!(original.contains("[mcp_servers.acme]"));
    for agent in ["claude", "codex"] {
        crate::review::integrations::verify_mcp_connection(
            root.path(),
            agent,
            "acme",
            &crate::mcp_connections::Transport::Http {
                url: "https://cloud.example.com/mcp".into(),
            },
        )
        .unwrap();
    }
    let before = meta(&context);
    let repair = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &repair).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join(".codex/config.toml")).unwrap(),
        original
    );
    let before = meta(&context);
    let removal = prepare(root.path(), &before, IntegrationChoice::remove_all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &removal).unwrap();
    assert!(config(root.path())["mcpServers"].get("acme").is_none());
    assert_eq!(
        config(root.path())["mcpServers"]["manual"]["url"],
        "https://manual.example.com/mcp"
    );
    assert!(
        !fs::read_to_string(root.path().join(".codex/config.toml"))
            .unwrap()
            .contains("mcp_servers.acme")
    );
}

#[cfg(not(windows))]
#[test]
fn mcp_connections_hub_setup_repairs_bindings_and_retains_handover_ownership() {
    for handover in [false, true] {
        let (root, context) = cloud_fixture(false);
        let state = crate::review::project::load(&context).unwrap();
        let policy_revision = state.policy_revision.clone();
        let report = crate::review::integrations::status(&context, &state);
        assert_eq!(
            report["diagnostics"],
            json!(["project MCP binding needs reviewed setup"])
        );
        assert_eq!(report["mcp_connections"].as_array().unwrap().len(), 2);
        fs::create_dir_all(root.path().join(".hub")).unwrap();
        fs::write(root.path().join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        if handover {
            let before = meta(&context);
            // Transfer only the adapters the default Hub definition publishes.
            // Optional plugins need a separate explicit selection.
            let direct = IntegrationChoice::Agents(
                IntegrationChoice::bits(&["claude", "codex", "gemini", "agy"]).unwrap(),
            );
            let plan = prepare(root.path(), &before, direct).unwrap().unwrap();
            apply(&context, &before, &plan).unwrap();
        }
        let choice = IntegrationChoice::Agents(IntegrationChoice::bits(&["hub"]).unwrap());
        for repair in [false, true] {
            if repair {
                fs::write(root.path().join(".mcp.json"), "{\"mcpServers\":{}}").unwrap();
                let doctor = crate::review::project::doctor(&context).unwrap();
                assert_eq!(doctor["repair_needed"], true, "{doctor}");
                assert_eq!(
                    doctor["repair_route"], "shield mcp setup --agent hub",
                    "{doctor}"
                );
                let preview = workflow::review(&context, Some(choice), true, false).unwrap();
                assert!(
                    preview["files"].as_array().unwrap().iter().any(|file| {
                        file["path"] == ".mcp.json" && file["before"] != file["after"]
                    }),
                    "{preview}"
                );
            }
            let before = meta(&context);
            let plan = prepare(root.path(), &before, choice)
                .unwrap_or_else(|error| panic!("handover={handover} repair={repair}: {error}"))
                .unwrap();
            apply(&context, &before, &plan).unwrap();
            let state = crate::review::project::load(&context).unwrap();
            let report = crate::review::integrations::status(&context, &state);
            assert_eq!(report["repair_needed"], false, "{report}");
            let doctor = crate::review::project::doctor(&context).unwrap();
            assert_eq!(doctor["repair_needed"], false, "{doctor}");
            assert_eq!(doctor["checks"], json!([]), "{doctor}");
            assert_eq!(
                crate::review::project::load(&context)
                    .unwrap()
                    .policy_revision,
                policy_revision
            );
            for agent in ["claude", "codex"] {
                assert!(!meta(&context)["integration"]["connections"][agent]["entries"].is_null());
            }
        }
        let before = meta(&context);
        let plan = prepare(
            root.path(),
            &before,
            IntegrationChoice::RemoveAgents(IntegrationChoice::bits(&["hub"]).unwrap()),
        )
        .unwrap()
        .unwrap();
        apply(&context, &before, &plan).unwrap();
        assert!(config(root.path())["mcpServers"].get("acme").is_none());
    }
}

#[test]
fn mcp_connections_local_settings_refuse_before_any_host_write() {
    let (root, context) = cloud_fixture(true);
    assert!(prepare(root.path(), &meta(&context), IntegrationChoice::all()).is_err());
    assert!(!root.path().join(".mcp.json").exists());
    assert!(!root.path().join(".codex/config.toml").exists());
    assert!(!root.path().join(".claude/settings.local.json").exists());
}

fn private_stdio_fixture() -> (assert_fs::TempDir, Context) {
    let root = assert_fs::TempDir::new().unwrap();
    fixture_git(root.path(), &["init", "-q"]);
    let connection = json!({"transport":{"type":"stdio","command":"/acme/private/bin/connector","args":["--profile","acme-personal"],"env":{"ACME_REGION":"acme-private-region"}},"agents":{"claude":"acme","codex":"acme"}});
    let local = json!({"schema_version":1,"packs":[],"mcp":{"cloud":connection}}).to_string();
    let bundle = Bundle::capture_layers(
        "schema_version: 1\npacks: []\n",
        Some(&local),
        &[],
        None,
        None,
        &[],
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle);
    (root, context)
}

fn fixture_git(root: &Path, args: &[&str]) {
    let output = crate::test_support::git()
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
}

#[test]
fn mcp_connections_private_stdio_uses_random_indirection_without_local_values() {
    let (root, context) = private_stdio_fixture();
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    let output = json!({"shared":plan.after,"files":plan.files}).to_string();
    for private in [
        "/acme/private/bin/connector",
        "acme-personal",
        "acme-private-region",
    ] {
        assert!(!output.contains(private), "{private}");
    }
    let token = plan.desired.as_ref().unwrap().connections["claude"]["launches"]["cloud"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let digest =
        plan.desired.as_ref().unwrap().connections["claude"]["launches"]["cloud"]["digest"]
            .as_str()
            .unwrap();
    assert!(!output.contains(digest));
    assert!(!output.contains("cloud"));
    assert!(plan.after.contains(&token));
    assert!(!plan.after.contains("--digest"));
    assert!(plan.after.contains("mcp-connect"));
    apply(&context, &before, &plan).unwrap();
    let snapshot = crate::runtime::Project::open(root.path())
        .unwrap()
        .snapshot()
        .unwrap();
    let connection = &snapshot.mcp_connections()["cloud"];
    for agent in ["claude", "codex"] {
        let expected =
            crate::review::integrations::mcp_projection(root.path(), agent, "cloud", connection)
                .unwrap();
        crate::review::integrations::verify_mcp_connection(root.path(), agent, "acme", &expected)
            .unwrap();
    }
    let (id, binding) =
        crate::review::integrations::resolve_mcp_token(root.path(), &token).unwrap();
    assert_eq!(id, "cloud");
    assert!(binding.matches(connection));
    assert!(crate::review::integrations::resolve_mcp_token(root.path(), &"0".repeat(64)).is_err());
    let repeated = prepare(root.path(), &meta(&context), IntegrationChoice::all())
        .unwrap()
        .unwrap();
    assert_eq!(repeated.after, plan.after);
    let codex_token =
        plan.desired.as_ref().unwrap().connections["codex"]["launches"]["cloud"]["token"]
            .as_str()
            .unwrap();
    let before = meta(&context);
    let removal = prepare(
        root.path(),
        &before,
        IntegrationChoice::RemoveAgents(IntegrationChoice::removal_bits(&["claude"]).unwrap()),
    )
    .unwrap()
    .unwrap();
    apply(&context, &before, &removal).unwrap();
    assert!(crate::review::integrations::resolve_mcp_token(root.path(), &token).is_err());
    assert!(crate::review::integrations::resolve_mcp_token(root.path(), codex_token).is_ok());
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::remove_all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    assert!(config(root.path())["mcpServers"].get("acme").is_none());
    assert!(crate::review::integrations::resolve_mcp_token(root.path(), &token).is_err());
}

#[test]
fn mcp_connections_private_projection_supports_tracked_destinations_without_private_values() {
    for path in [
        ".mcp.json",
        ".codex/config.toml",
        ".claude/settings.local.json",
    ] {
        let (root, context) = private_stdio_fixture();
        fs::create_dir_all(root.path().join(".codex")).unwrap();
        fs::create_dir_all(root.path().join(".claude")).unwrap();
        fs::write(
            root.path().join(path),
            if path.ends_with("json") {
                "{}\n"
            } else {
                "# manual\n"
            },
        )
        .unwrap();
        fixture_git(root.path(), &["add", "-f", "--", path]);
        // Neither tracking nor ignore patterns determine launcher privacy.
        fs::write(
            root.path().join(".gitignore"),
            ".mcp.json\n.codex/config.toml\n.claude/settings.local.json\n",
        )
        .unwrap();
        let index = fs::read(root.path().join(".git/index")).unwrap();
        let before = meta(&context);
        let plan = prepare(root.path(), &before, IntegrationChoice::all())
            .unwrap()
            .unwrap();
        let shown = crate::review::integrations::setup::preview(root.path(), Some(&plan));
        assert!(
            shown["host_path_warning"]
                .as_str()
                .unwrap()
                .contains("machine-specific")
        );
        apply(&context, &before, &plan).unwrap();
        assert_private_host_output(root.path());
        assert_eq!(fs::read(root.path().join(".git/index")).unwrap(), index);
    }
}

#[test]
fn mcp_connections_private_projection_allows_tracking_changes_during_confirmation() {
    for path in [
        ".mcp.json",
        ".codex/config.toml",
        ".claude/settings.local.json",
    ] {
        let (root, context) = private_stdio_fixture();
        fs::create_dir_all(root.path().join(".codex")).unwrap();
        fs::create_dir_all(root.path().join(".claude")).unwrap();
        fs::write(
            root.path().join(path),
            if path.ends_with("json") {
                "{}\n"
            } else {
                "# manual\n"
            },
        )
        .unwrap();
        let before = meta(&context);
        let plan = prepare(root.path(), &before, IntegrationChoice::all())
            .unwrap()
            .unwrap();
        fixture_git(root.path(), &["add", "-f", "--", path]);
        let index = fs::read(root.path().join(".git/index")).unwrap();
        apply(&context, &before, &plan).unwrap();
        assert_private_host_output(root.path());
        assert_eq!(fs::read(root.path().join(".git/index")).unwrap(), index);
    }
}

#[test]
fn mcp_connections_private_projection_refuses_missing_bindings_before_writes() {
    let (root, context) = private_stdio_fixture();
    let before = meta(&context);
    let mut plan = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    let owned = plan
        .desired
        .as_mut()
        .unwrap()
        .connections
        .get_mut("claude")
        .unwrap();
    owned.as_object_mut().unwrap().remove("launches");
    assert!(apply(&context, &before, &plan).is_err());
    assert!(!root.path().join(".mcp.json").exists());
    assert_eq!(meta(&context), before);
}

fn assert_private_host_output(root: &Path) {
    for path in [
        ".mcp.json",
        ".codex/config.toml",
        ".claude/settings.local.json",
    ] {
        let output = fs::read_to_string(root.join(path)).unwrap();
        for private in [
            "/acme/private/bin/connector",
            "acme-personal",
            "acme-private-region",
        ] {
            assert!(!output.contains(private), "private value in {path}");
        }
    }
}

#[test]
fn mcp_connections_private_projection_needs_no_repository_or_repository_metadata() {
    for invalid_metadata in [false, true] {
        let (root, context) = private_stdio_fixture();
        fs::remove_dir_all(root.path().join(".git")).unwrap();
        if invalid_metadata {
            fs::write(root.path().join(".git"), "gitdir: /acme/missing-metadata\n").unwrap();
        }
        let before = meta(&context);
        let plan = prepare(root.path(), &before, IntegrationChoice::all())
            .unwrap()
            .unwrap();
        apply(&context, &before, &plan).unwrap();
        assert_private_host_output(root.path());
        let repair = prepare(root.path(), &meta(&context), IntegrationChoice::all())
            .unwrap()
            .unwrap();
        apply(&context, &meta(&context), &repair).unwrap();
        assert_eq!(repair.after, plan.after);
        let snapshot = crate::runtime::Project::open(root.path())
            .unwrap()
            .snapshot()
            .unwrap();
        for agent in ["claude", "codex"] {
            let expected = crate::review::integrations::mcp_projection(
                root.path(),
                agent,
                "cloud",
                &snapshot.mcp_connections()["cloud"],
            )
            .unwrap();
            crate::review::integrations::verify_mcp_connection(
                root.path(),
                agent,
                "acme",
                &expected,
            )
            .unwrap();
        }
    }
}

#[test]
fn mcp_connections_owned_drift_conflicts_without_overwriting() {
    let (root, context) = cloud_fixture(false);
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    let path = root.path().join(".mcp.json");
    let changed = fs::read_to_string(&path)
        .unwrap()
        .replace("cloud.example.com", "other.example.com");
    fs::write(&path, &changed).unwrap();
    assert!(prepare(root.path(), &meta(&context), IntegrationChoice::all()).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), changed);
}
fn config(root: &Path) -> Value {
    serde_json::from_str(&read_file(root).unwrap().unwrap()).unwrap()
}
fn install(context: &Context) -> Plan {
    let before = meta(context);
    let plan = prepare(
        Path::new(&context.project_root),
        &before,
        IntegrationChoice::agent("claude"),
    )
    .unwrap()
    .unwrap();
    apply(context, &before, &plan).unwrap();
    plan
}

#[test]
fn codex_repairs_missing_permission_registration_and_removes_only_owned_groups() {
    let (root, context) = fixture();
    let initial = prepare(
        root.path(),
        &meta(&context),
        IntegrationChoice::agent("codex"),
    )
    .unwrap()
    .unwrap();
    apply(&context, &meta(&context), &initial).unwrap();
    // Repair a saved registration missing one event, preserving user hooks.
    let mut saved = registration(&meta(&context)).unwrap().unwrap();
    let installed = saved.agents.get_mut("codex").unwrap();
    let permission = installed.groups.remove("PermissionRequest").unwrap();
    let user = json!({"matcher":"Bash","hooks":[{"type":"command","command":"echo Acme permission hook"}]});
    let config = json!({"hooks":{"PreToolUse":[installed.groups["PreToolUse"]],"PostToolUse":[installed.groups["PostToolUse"]],"PermissionRequest":[user]}});
    fs::write(root.path().join(".codex/hooks.json"), config.to_string()).unwrap();
    let old = json!({"integration":saved,"integration_pending":null});
    let upgraded = prepare(root.path(), &old, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    let change = upgraded
        .files
        .iter()
        .find(|c| c.path == ".codex/hooks.json")
        .unwrap();
    let after: Value = serde_json::from_str(change.after.as_ref().unwrap()).unwrap();
    assert_eq!(
        after["hooks"]["PermissionRequest"],
        json!([user, permission])
    );
    let installation = upgraded
        .desired
        .as_ref()
        .unwrap()
        .agents
        .get("codex")
        .unwrap();
    let codec = crate::agents::find("codex").unwrap();
    let removed = codec
        .merge_hooks(
            Some(&after.to_string()),
            &installation.groups,
            &crate::agents::setup::HookGroups::new(),
        )
        .unwrap();
    let removed: Value = serde_json::from_str(&removed).unwrap();
    assert_eq!(removed, json!({"hooks":{"PermissionRequest":[user]}}));
    let mut edited = after;
    edited["hooks"]["PermissionRequest"][1]["hooks"][0]["command"] = json!("echo changed");
    assert!(
        codec
            .merge_hooks(
                Some(&edited.to_string()),
                &installation.groups,
                &installation.groups
            )
            .is_err()
    );
}

#[test]
fn registration_is_repeatable_and_removal_preserves_unrelated_content_and_policy() {
    let (root, context) = fixture();
    fs::write(
        root.path().join(".mcp.json"),
        r#"{"mcpServers":{"acme":{"command":"acme"}},"custom":{"keep":true}}"#,
    )
    .unwrap();
    let before = crate::review::project::load(&context).unwrap();
    install(&context);
    let bytes = read_file(root.path()).unwrap();
    install(&context);
    assert_eq!(read_file(root.path()).unwrap(), bytes);
    assert_eq!(
        config(root.path())["mcpServers"].as_object().unwrap().len(),
        2
    );
    let mut changed = config(root.path());
    changed["custom"]["later"] = json!(true);
    fs::write(root.path().join(".mcp.json"), changed.to_string()).unwrap();
    let current = meta(&context);
    let removed = prepare(root.path(), &current, IntegrationChoice::remove_all())
        .unwrap()
        .unwrap();
    apply(&context, &current, &removed).unwrap();
    assert_eq!(
        config(root.path())["mcpServers"],
        json!({"acme":{"command":"acme"}})
    );
    assert_eq!(
        config(root.path())["custom"],
        json!({"keep":true,"later":true})
    );
    let after = crate::review::project::load(&context).unwrap();
    assert_eq!(before.candidates, after.candidates);
    assert_eq!(before.policy_revision, after.policy_revision);
    assert!(meta(&context)["integration"].is_null());
}

#[cfg(unix)]
#[test]
fn setup_keeps_existing_file_permissions_and_creates_ordinary_files() {
    use std::os::unix::fs::PermissionsExt;
    let (root, context) = fixture();
    let mode = |name: &str| {
        fs::metadata(root.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    fs::write(root.path().join(".mcp.json"), "{}").unwrap();
    fs::set_permissions(
        root.path().join(".mcp.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fs::create_dir_all(root.path().join(".codex")).unwrap();
    fs::write(root.path().join(".codex/config.toml"), "model = 'acme'\n").unwrap();
    fs::set_permissions(
        root.path().join(".codex/config.toml"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    for choice in [
        IntegrationChoice::agent("claude"),
        IntegrationChoice::agent("codex"),
    ] {
        let before = meta(&context);
        let plan = prepare(root.path(), &before, choice).unwrap().unwrap();
        apply(&context, &before, &plan).unwrap();
    }
    assert_eq!(mode(".mcp.json"), 0o644);
    assert_eq!(mode(".codex/config.toml"), 0o600);
    // New files get the same permissions as any file the user creates.
    fs::write(root.path().join("acme-ordinary.txt"), "").unwrap();
    for created in [".claude/settings.local.json", ".codex/hooks.json"] {
        assert_eq!(mode(created), mode("acme-ordinary.txt"), "{created}");
    }
}

#[test]
fn native_agents_coexist_preserve_user_configuration_and_remove_only_owned_entries() {
    let (root, context) = fixture();
    fs::create_dir_all(root.path().join(".codex/rules")).unwrap();
    fs::create_dir_all(root.path().join(".claude")).unwrap();
    fs::write(
        root.path().join(".codex/rules/default.rules"),
        "Acme user rules\n",
    )
    .unwrap();
    let codex = "# Acme configuration\nmodel = 'acme'\n[mcp_servers.acme]\ncommand = 'acme'\n";
    fs::write(root.path().join(".codex/config.toml"), codex).unwrap();
    let user = json!({"hooks":{"PreToolUse":[{"matcher":"Acme","hooks":[{"type":"command","command":"acme"}]}]},"enabledPlugins":{"acme":true},"custom":42,"permissions":{"allow":["Read"],"deny":["Read(.env)"]},"enabledMcpjsonServers":["other"]});
    fs::write(
        root.path().join(".claude/settings.local.json"),
        user.to_string(),
    )
    .unwrap();
    for choice in [
        IntegrationChoice::agent("codex"),
        IntegrationChoice::agent("claude"),
        IntegrationChoice::agent("codex"),
        IntegrationChoice::agent("claude"),
    ] {
        let before = meta(&context);
        let plan = prepare(root.path(), &before, choice).unwrap().unwrap();
        apply(&context, &before, &plan).unwrap();
    }
    let report = status(&context, &crate::review::project::load(&context).unwrap());
    assert_eq!(report["repair_needed"], false, "{report}");
    assert_eq!(
        report["installed_integrations"].as_array().unwrap().len(),
        2
    );
    assert_eq!(report["live_host_verification"], "unverified");
    let settings: Value = serde_json::from_str(
        &fs::read_to_string(root.path().join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings["hooks"]["PreToolUse"].as_array().unwrap().len(), 2);
    assert_eq!(settings["enabledPlugins"], user["enabledPlugins"]);
    let mut allow = vec!["Read".to_owned()];
    allow.extend(
        crate::review::mcp::default_approved()
            .iter()
            .map(|tool| format!("mcp__shield__{tool}")),
    );
    assert_eq!(settings["permissions"]["allow"], json!(allow));
    assert_eq!(
        settings["enabledMcpjsonServers"],
        json!(["other", "shield"])
    );
    let before = meta(&context);
    assert!(
        prepare(root.path(), &before, IntegrationChoice::Keep)
            .unwrap()
            .is_none()
    );
    let plan = prepare(root.path(), &before, IntegrationChoice::remove_all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    let remaining: Value = serde_json::from_str(
        &fs::read_to_string(root.path().join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(remaining, user);
    let remaining = fs::read_to_string(root.path().join(".codex/config.toml")).unwrap();
    assert!(remaining.contains("# Acme configuration"));
    assert!(remaining.contains("command = 'acme'"));
    assert!(!remaining.contains("mcp_servers.shield"));
    assert_eq!(
        fs::read_to_string(root.path().join(".codex/rules/default.rules")).unwrap(),
        "Acme user rules\n"
    );
}

#[test]
fn native_conflicts_and_missing_groups_require_reviewed_repair() {
    let (root, context) = fixture();
    install(&context);
    let settings = root.path().join(".claude/settings.local.json");
    let mut config: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    let original = config.clone();
    config["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"] = json!(30);
    fs::write(&settings, config.to_string()).unwrap();
    assert!(
        prepare(
            root.path(),
            &meta(&context),
            IntegrationChoice::agent("claude")
        )
        .is_err()
    );
    assert!(
        prepare(
            root.path(),
            &meta(&context),
            IntegrationChoice::remove_all()
        )
        .is_err()
    );
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(&settings).unwrap()).unwrap(),
        config
    );
    fs::write(&settings, original.to_string()).unwrap();
    fs::remove_file(&settings).unwrap();
    assert_eq!(
        status(&context, &crate::review::project::load(&context).unwrap())["repair_needed"],
        true
    );
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::agent("claude"))
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    assert_eq!(
        status(&context, &crate::review::project::load(&context).unwrap())["repair_needed"],
        false
    );
}

#[test]
fn native_project_registration_is_isolated_and_symlink_parents_refuse() {
    let (first, a) = fixture();
    let (second, b) = fixture();
    install(&a);
    install(&b);
    let first_bytes = fs::read(first.path().join(".claude/settings.local.json")).unwrap();
    let second_bytes = fs::read(second.path().join(".claude/settings.local.json")).unwrap();
    assert_eq!(
        first_bytes, second_bytes,
        "owned launchers are portable across project roots"
    );
    assert_ne!(
        a.project_id, b.project_id,
        "runtime enrollment identity remains isolated"
    );
    let before = meta(&a);
    apply(
        &a,
        &before,
        &prepare(first.path(), &before, IntegrationChoice::remove_all())
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        fs::read(second.path().join(".claude/settings.local.json")).unwrap(),
        second_bytes
    );
    #[cfg(unix)]
    {
        fs::create_dir(first.path().join("acme")).unwrap();
        std::os::unix::fs::symlink(first.path().join("acme"), first.path().join(".codex")).unwrap();
        assert!(prepare(first.path(), &meta(&a), IntegrationChoice::agent("codex")).is_err());
    }
}

#[test]
fn native_setup_preserves_unowned_plugin_files_and_settings() {
    let (root, context) = fixture();
    let path = ".claude/skills/shield/hooks/register.mjs";
    fs::create_dir_all(root.path().join(".claude/skills/shield/hooks")).unwrap();
    fs::write(root.path().join(path), "Acme plugin asset").unwrap();
    fs::write(
        root.path().join(".claude/settings.local.json"),
        r#"{"enabledPlugins":{"shield@skills-dir":true,"acme":true}}"#,
    )
    .unwrap();
    install(&context);
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join(path)).unwrap(),
        "Acme plugin asset"
    );
    let config: Value = serde_json::from_str(
        &fs::read_to_string(root.path().join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        config["enabledPlugins"],
        json!({"shield@skills-dir":true,"acme":true})
    );
    assert_eq!(config["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
    assert_eq!(
        status(&context, &crate::review::project::load(&context).unwrap())["live_host_verification"],
        "unverified"
    );
    assert!(meta(&context)["integration_verification"].is_null());
    assert_eq!(
        meta(&context)["integration"]["agents"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn unsupported_ownership_and_repair_paths_refuse_without_writing() {
    let (root, context) = fixture();
    let plan = install(&context);
    let before = meta(&context);
    let settings = fs::read(root.path().join(".claude/settings.local.json")).unwrap();
    let mut unsupported = before.clone();
    unsupported["integration"]["interceptor"] = json!({"assets":{}});
    assert!(prepare(root.path(), &unsupported, IntegrationChoice::agent("codex")).is_err());

    let mut pending = plan;
    pending.files = vec![files::Change {
        path: ".claude/skills/shield/hooks/register.mjs".into(),
        before: None,
        after: Some("unowned file".into()),
    }];
    unsupported = before.clone();
    unsupported["integration_pending"] = json!(pending);
    assert!(prepare(root.path(), &unsupported, IntegrationChoice::Keep).is_err());
    assert_eq!(meta(&context), before);
    assert_eq!(
        fs::read(root.path().join(".claude/settings.local.json")).unwrap(),
        settings
    );
    assert!(!root.path().join(".claude/skills/shield").exists());
}

#[test]
fn invalid_or_unowned_settings_refuse_before_writing() {
    let (root, context) = fixture();
    for bytes in [
        "broken",
        "[]",
        r#"{"mcpServers":[]}"#,
        r#"{"mcpServers":{},"mcpServers":{}}"#,
        r#"{"mcpServers":{"shield":{"command":"acme"}}}"#,
    ] {
        fs::write(root.path().join(".mcp.json"), bytes).unwrap();
        let before = meta(&context);
        assert!(prepare(root.path(), &before, IntegrationChoice::agent("claude")).is_err());
        assert_eq!(read_file(root.path()).unwrap().as_deref(), Some(bytes));
        assert_eq!(meta(&context), before);
    }
}

#[test]
fn keep_and_removal_without_ownership_create_no_host_configuration() {
    let (root, context) = fixture();
    let before = meta(&context);
    for choice in [IntegrationChoice::Keep, IntegrationChoice::remove_all()] {
        assert!(prepare(root.path(), &before, choice).unwrap().is_none());
        assert!(!root.path().join(".mcp.json").exists());
    }
    assert_eq!(meta(&context), before);
}

#[test]
fn concurrent_file_and_ownership_changes_require_fresh_confirmation() {
    let (root, context) = fixture();
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::agent("claude"))
        .unwrap()
        .unwrap();
    fs::write(root.path().join(".mcp.json"), r#"{"custom":true}"#).unwrap();
    assert!(apply(&context, &before, &plan).is_err());
    assert_eq!(config(root.path()), json!({"custom":true}));
    assert!(pending(&meta(&context)).unwrap().is_none());
    let plan = prepare(root.path(), &before, IntegrationChoice::agent("claude"))
        .unwrap()
        .unwrap();
    Store::open(root.path())
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            state.operator["integration_pending"] = json!(plan);
            Ok(json!({}))
        })
        .unwrap();
    assert!(apply(&context, &before, &plan).is_err());
}

#[test]
fn confirmed_plans_resume_before_and_after_file_publication() {
    for already_written in [false, true] {
        let (root, context) = fixture();
        let before = meta(&context);
        let plan = prepare(root.path(), &before, IntegrationChoice::agent("claude"))
            .unwrap()
            .unwrap();
        Store::open(root.path())
            .unwrap()
            .update(&context, &|| Ok(()), |state| {
                state.operator["integration_pending"] = json!(plan);
                Ok(json!({}))
            })
            .unwrap();
        if already_written {
            publish(root.path(), &plan).unwrap();
        }
        let current = meta(&context);
        assert_eq!(
            status(&context, &crate::review::project::load(&context).unwrap())["repair_needed"],
            true
        );
        let resumed = prepare(root.path(), &current, IntegrationChoice::Keep)
            .unwrap()
            .unwrap();
        apply(&context, &current, &resumed).unwrap();
        assert_eq!(
            status(&context, &crate::review::project::load(&context).unwrap())["repair_needed"],
            false
        );
        assert!(pending(&meta(&context)).unwrap().is_none());
        assert_eq!(
            config(root.path())["mcpServers"]["shield"],
            plan.desired.unwrap().entry
        );
    }
}

#[test]
fn failed_publication_retains_confirmed_plan_for_reviewed_retry() {
    let (root, context) = fixture();
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::agent("claude"))
        .unwrap()
        .unwrap();
    let collision = root
        .path()
        .join(format!(".shield-mcp-{}.tmp", std::process::id()));
    fs::write(&collision, "Acme owned collision").unwrap();
    assert!(apply(&context, &before, &plan).is_err());
    assert!(!root.path().join(".mcp.json").exists());
    assert_eq!(
        fs::read_to_string(&collision).unwrap(),
        "Acme owned collision"
    );
    let current = meta(&context);
    assert!(pending(&current).unwrap().is_some());
    fs::remove_file(&collision).unwrap();
    let resumed = prepare(root.path(), &current, IntegrationChoice::Keep)
        .unwrap()
        .unwrap();
    apply(&context, &current, &resumed).unwrap();
    assert!(pending(&meta(&context)).unwrap().is_none());
    assert!(root.path().join(".mcp.json").is_file());
}

#[test]
fn manual_edits_during_recovery_and_owned_entry_changes_are_preserved() {
    let (root, context) = fixture();
    let installed = install(&context);
    let mut changed = config(root.path());
    changed["mcpServers"]["shield"]["command"] = json!("acme-custom");
    fs::write(root.path().join(".mcp.json"), changed.to_string()).unwrap();
    assert!(
        prepare(
            root.path(),
            &meta(&context),
            IntegrationChoice::remove_all()
        )
        .is_err()
    );
    assert_eq!(
        status(&context, &crate::review::project::load(&context).unwrap())["repair_needed"],
        true
    );
    Store::open(root.path())
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            state.operator["integration_pending"] = json!(installed);
            Ok(json!({}))
        })
        .unwrap();
    assert!(prepare(root.path(), &meta(&context), IntegrationChoice::Keep).is_err());
    assert_eq!(config(root.path()), changed);
}

#[test]
fn installed_binary_upgrade_preserves_integration_without_rewriting_project_state() {
    let (root, context) = fixture();
    install(&context);
    Store::open(root.path())
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            state.operator["integration"]["version"] = json!("0.0.0");
            state.operator["integration"]["binary_digest"] = json!("0".repeat(64));
            Ok(json!({}))
        })
        .unwrap();
    let before = fs::read(root.path().join(".shield/state/state.json")).unwrap();
    let files = read_file(root.path()).unwrap();
    let doctor = crate::review::project::doctor(&context).unwrap();
    assert_eq!(doctor["repair_needed"], false, "{doctor}");
    assert_eq!(doctor["checks"], json!([]), "{doctor}");
    assert_eq!(
        before,
        fs::read(root.path().join(".shield/state/state.json")).unwrap()
    );
    assert_eq!(files, read_file(root.path()).unwrap());
}

#[test]
fn diagnostic_reads_detect_missing_binary_and_do_not_mutate_state_or_files() {
    let (root, context) = fixture();
    install(&context);
    Store::open(root.path())
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            state.operator["integration"]["binary"] = json!(root.path().join("missing-shield"));
            Ok(json!({}))
        })
        .unwrap();
    let before = fs::read(root.path().join(".shield/state/state.json")).unwrap();
    let file = read_file(root.path()).unwrap();
    let report = status(&context, &crate::review::project::load(&context).unwrap());
    assert_eq!(report["registered_integrations"][0]["status"], "degraded");
    assert_eq!(
        crate::review::integrations::integration_state(&report),
        "degraded"
    );
    assert_eq!(report["installed_integrations"][0]["status"], "degraded");
    assert_eq!(
        before,
        fs::read(root.path().join(".shield/state/state.json")).unwrap()
    );
    assert_eq!(file, read_file(root.path()).unwrap());
}

#[test]
#[cfg(unix)]
fn symlinked_and_oversized_configuration_is_never_replaced() {
    let (root, context) = fixture();
    let other = assert_fs::TempDir::new().unwrap();
    let target = other.path().join("config.json");
    fs::write(&target, "{}").unwrap();
    std::os::unix::fs::symlink(&target, root.path().join(".mcp.json")).unwrap();
    assert!(
        prepare(
            root.path(),
            &meta(&context),
            IntegrationChoice::agent("claude")
        )
        .is_err()
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), "{}");
    fs::remove_file(root.path().join(".mcp.json")).unwrap();
    fs::write(
        root.path().join(".mcp.json"),
        " ".repeat(usize::try_from(MAX_CONFIG).unwrap() + 1),
    )
    .unwrap();
    assert!(
        prepare(
            root.path(),
            &meta(&context),
            IntegrationChoice::agent("claude")
        )
        .is_err()
    );
}

#[test]
fn first_codex_setup_reviews_a_default_mode_only_under_legacy_policy() {
    for (schema, expected) in [
        (1, json!({"codex":{"before":null,"after":"allow-asks"}})),
        (2, json!({})),
    ] {
        let (root, context) = fixture();
        fs::write(
            root.path().join(".shield/config.yml"),
            format!("schema_version: {schema}\npacks: []\n"),
        )
        .unwrap();
        assert!(registration(&meta(&context)).unwrap().is_none());
        let review = workflow::review(
            &context,
            Some(IntegrationChoice::agent("codex")),
            true,
            false,
        )
        .unwrap();
        assert_eq!(review["default_modes"], expected);
    }
}

#[test]
fn default_mode_is_preserved_by_agent_repair_and_validated_under_current_activation() {
    let (root, context) = fixture();
    configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    configure_fixture(
        root.path(),
        IntegrationChoice::agent("claude"),
        DefaultMode::DenyAsks,
    );
    assert_eq!(
        default_mode_in(&context, "codex").unwrap(),
        DefaultMode::AllowAsks
    );
    let mut settings = NativeSettings::open(root.path(), &context.project_id).unwrap();
    assert!(
        settings
            .with_default_mode("codex", |s| s == Some(DefaultMode::AllowAsks))
            .unwrap()
    );
    let report = status(&context, &crate::review::project::load(&context).unwrap());
    assert!(
        report["installed_integrations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["agent"] == "codex"
                && r["default_mode"] == "allow-asks"
                && r["native_approval"] == false)
    );
}

#[test]
fn retained_policy_proposal_cannot_restore_a_superseded_default_mode() {
    let (root, context) = fixture();
    configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    let mut mcp_context = context.clone();
    mcp_context.surface = "mcp".into();
    mcp_context.agent = Some("codex".into());
    mcp_context.connection_id = Some("fallback-review".into());
    let connection = review::mcp::Connection::new("fallback-review".into());
    let propose = |id: &str| {
        review::mcp::call(
            &mcp_context,
            &connection,
            "policy_propose",
            &json!({
                "change":{"kind":"rule_add","rule":{
                    "id":id,"decision":"allow","conditions":{
                        "domain":"argv","executable":"acme","arguments":{"kind":"any"}
                    }
                }},"idempotency_key":id
            }),
            &|| Ok(()),
        )
    };
    let proposed = propose("before-fallback-change");
    assert!(proposed["error"].is_null(), "{proposed}");
    let original = crate::review::project::load(&context).unwrap();
    configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::DenyAsks,
    );
    let current = crate::review::project::load(&context).unwrap();
    assert_eq!(current.policy_revision, original.policy_revision);
    let state_path = root.path().join(".shield/state/state.json");
    let before = fs::read(&state_path).unwrap();
    let applied = review::mcp::call(
        &mcp_context,
        &connection,
        "policy_apply",
        &proposed["data"]["apply_arguments"],
        &|| Ok(()),
    );
    assert_eq!(applied["error"]["code"], "stale_revision", "{applied}");
    assert!(matches!(
        super::super::commit_proposal_fixture(
            &context,
            proposed["data"]["proposal_id"].as_str().unwrap()
        ),
        Err(Error::StaleSnapshot)
    ));
    // The refusal only closes the proposal as stale; settings and policy stay.
    let before: Value = serde_json::from_slice(&before).unwrap();
    let after: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert_eq!(after["operator"], before["operator"]);
    assert_eq!(after["policy_revision"], before["policy_revision"]);
    let row = after["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["proposal_id"] == proposed["data"]["proposal_id"])
        .unwrap();
    assert_eq!(row["status"], "stale");
    assert_eq!(
        default_mode_in(&context, "codex").unwrap(),
        DefaultMode::DenyAsks
    );
}

#[test]
fn interrupted_default_mode_revocation_blocks_until_confirmed_repair_finishes() {
    let (root, context) = fixture();
    configure_fixture(
        root.path(),
        IntegrationChoice::agent("codex"),
        DefaultMode::AllowAsks,
    );
    let before = meta(&context);
    let revision = crate::review::project::load(&context)
        .unwrap()
        .policy_revision;
    let mut plan = prepare(root.path(), &before, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    plan.desired
        .as_mut()
        .unwrap()
        .default_mode
        .insert("codex".into(), DefaultMode::DenyAsks);
    // As an interrupted setup leaves it: the plan pending and its
    // revocation already in the policy files.
    Store::open(root.path())
        .unwrap()
        .update(&context, &|| Ok(()), |state| {
            state.operator["integration_pending"] = json!(plan);
            crate::review::settings::write(
                &context,
                &crate::review::settings::default_modes(BTreeMap::from([(
                    "codex".into(),
                    DefaultMode::DenyAsks,
                )])),
            )?;
            Ok(json!({}))
        })
        .unwrap();
    assert!(
        NativeSettings::open(root.path(), &context.project_id)
            .unwrap()
            .with_default_mode("codex", |s| { s == Some(DefaultMode::DenyAsks) })
            .unwrap()
    );
    let report = status(&context, &crate::review::project::load(&context).unwrap());
    assert_eq!(report["repair_needed"], true);
    assert_eq!(
        report["installed_integrations"][0]["default_mode"],
        "deny-asks"
    );
    let current = meta(&context);
    let resumed = prepare(root.path(), &current, IntegrationChoice::Keep)
        .unwrap()
        .unwrap();
    apply(&context, &current, &resumed).unwrap();
    assert_eq!(
        default_mode_in(&context, "codex").unwrap(),
        DefaultMode::DenyAsks
    );
    assert_eq!(
        crate::review::project::load(&context)
            .unwrap()
            .policy_revision,
        revision
    );
}

#[test]
fn setup_review_summarizes_agents_and_never_repeats_file_contents() {
    let root = assert_fs::TempDir::new().unwrap();
    fs::create_dir_all(root.path().join(".codex")).unwrap();
    fs::write(
        root.path().join(".codex/config.toml"),
        "model = \"acme-model\"\n",
    )
    .unwrap();
    let plan = prepare(root.path(), &json!({}), IntegrationChoice::all())
        .unwrap()
        .unwrap();
    let text = super::super::presentation::review(&workflow::preview(root.path(), Some(&plan)));
    assert!(text.contains("Claude Code added · hooks"), "{text}");
    assert!(text.contains("Codex       added · hooks"), "{text}");
    assert!(
        text.contains(".claude/settings.local.json  created"),
        "{text}"
    );
    assert!(
        text.contains(".codex/config.toml           updated"),
        "{text}"
    );
    // Neither user settings, Shield's entries nor raw JSON fields are repeated.
    for raw in [
        "model = ",
        "mcp_servers",
        "\\n",
        "groups",
        "before:",
        "after:",
    ] {
        assert!(!text.contains(raw), "{raw}: {text}");
    }
}

#[test]
fn codex_prefix_rules_follow_the_active_policy_and_the_agent() {
    let (root, context) = fixture();
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    let path = root.path().join(".codex/rules/shield.rules");
    let activate = |decision: &str| {
        let state = crate::review::project::load(&context).unwrap();
        let rules = json!({"schema_version":1,"kind":"custom",
            "capabilities":["agent-outputs-v1","argument-rules-v1","structured-rules-v1"],
            "rules":[{"id":"logs","decision":decision,"agents":{"codex":{"prefixes":[["acme","logs"]]}},
                "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["logs"]}}}]})
        .to_string();
        let candidate =
            crate::review::packs::rebuild(&state.candidates["project"], &mut [], &[], Some(&rules))
                .unwrap();
        crate::review::files::write::commit_fixture(
            &context,
            &state,
            candidate,
            crate::review::project::metadata(&state),
            None,
        )
        .unwrap()
    };
    let repair =
        || crate::review::project::status(&context).unwrap()["coverage"]["repair_needed"].clone();
    let resync = || {
        prefix_rules::sync(
            root.path(),
            &meta(&context),
            &prefix_rules::active(root.path()).unwrap(),
            crate::review::mode::current(root.path()).unwrap(),
        )
    };

    let receipt = activate("allow");
    assert_eq!(receipt["repair_needed"], false, "{receipt}");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("# Generated by Shield"), "{text}");
    assert!(text.contains(r#"pattern = ["acme", "logs"]"#), "{text}");
    assert!(text.contains("custom logs"), "{text}");
    assert_eq!(repair(), false);

    // Pausing clears derived host permissions while retaining registration.
    // Setup and policy publication must not restore them until resumed.
    let toggle = |enabled| {
        crate::review::mode::Prepared::new(&context, enabled)
            .unwrap()
            .commit(&context, &|| Ok(()))
            .unwrap()
    };
    assert_eq!(toggle(false)["enforcement"], "disabled");
    assert!(!path.exists());
    resync().unwrap();
    assert!(!path.exists());
    assert_eq!(activate("allow")["repair_needed"], false);
    assert!(!path.exists());
    assert_eq!(repair(), false);
    assert_eq!(toggle(true)["enforcement"], "enabled");
    assert_eq!(fs::read_to_string(&path).unwrap(), text);

    // A hand edit is drift that setup repairs.
    fs::write(&path, format!("{text}prefix_rule(pattern = [\"rm\"])\n")).unwrap();
    assert_eq!(repair(), true);
    resync().unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);

    // A rule that no longer allows leaves no prefix.
    activate("ask");
    assert!(!path.exists());

    // A file Shield did not write is never replaced.
    fs::write(&path, "Acme user rules\n").unwrap();
    let receipt = activate("allow");
    assert_eq!(receipt["repair_needed"], true);
    // Both the receipt and status say to move the file, not to repair it.
    assert!(
        receipt["setup_error"]
            .as_str()
            .is_some_and(|e| e.contains("not Shield's; move it aside")),
        "{receipt}"
    );
    let status = crate::review::project::status(&context).unwrap();
    assert!(
        status["coverage"]["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d.as_str().is_some_and(|d| d.contains("move it aside"))),
        "{status}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "Acme user rules\n");
    assert!(resync().is_err());
    fs::remove_file(&path).unwrap();
    resync().unwrap();
    assert!(path.exists());

    // Removing the agent removes its prefix rules.
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::remove_all())
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    resync().unwrap();
    assert!(!path.exists());
}

#[test]
fn reviews_list_the_codex_prefixes_a_change_adds_or_removes() {
    let (root, context) = fixture();
    let candidate = |state: &crate::review::model::State, decision: &str| {
        let rules = json!({"schema_version":1,"kind":"custom",
            "capabilities":["agent-outputs-v1","argument-rules-v1","structured-rules-v1"],
            "rules":[{"id":"logs","decision":decision,"agents":{"codex":{"prefixes":[["acme","logs"]]}},
                "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["logs"]}}}]})
        .to_string();
        crate::review::packs::rebuild(&state.candidates["project"], &mut [], &[], Some(&rules))
            .unwrap()
    };
    let review = |state: &crate::review::model::State, candidate: &Value| {
        super::super::presentation::review(
            &crate::review::publication::change_review(
                &context,
                state,
                candidate,
                &crate::review::project::metadata(state),
            )
            .unwrap(),
        )
    };

    // A policy review names each prefix a change adds, with its rule.
    let current = crate::review::project::load(&context).unwrap();
    let allow = candidate(&current, "allow");
    let text = review(&current, &allow);
    assert!(
        text.contains("Codex runs these outside its sandbox without asking (.codex/rules/shield.rules):\n    acme logs (custom logs)"),
        "{text}"
    );
    crate::review::files::write::commit_fixture(
        &context,
        &current,
        allow,
        crate::review::project::metadata(&current),
        None,
    )
    .unwrap();

    // Setup shows the prefix rules file it writes for the active policy.
    let before = meta(&context);
    let plan = prepare(root.path(), &before, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    let mut preview = workflow::preview(root.path(), Some(&plan));
    prefix_rules::preview(
        root.path(),
        &mut preview,
        plan.desired.as_ref(),
        &prefix_rules::active(root.path()).unwrap(),
        crate::review::mode::current(root.path()).unwrap(),
    );
    let text = super::super::presentation::review(&preview);
    assert!(text.contains("acme logs (custom logs)"), "{text}");
    assert!(
        text.contains(".codex/rules/shield.rules  created    Codex prefix rules"),
        "{text}"
    );

    // A change that stops allowing removes the prefix, and says so.
    let current = crate::review::project::load(&context).unwrap();
    let text = review(&current, &candidate(&current, "ask"));
    assert!(
        text.contains("Codex stops running these outside its sandbox (.codex/rules/shield.rules):\n    acme logs (custom logs)"),
        "{text}"
    );
    // Changes that leave prefixes alone add nothing to the review.
    let text = review(&current, &current.candidates["project"]);
    assert!(!text.contains("Codex"), "{text}");
}
#[test]
fn project_setup_fresh_mutation_requires_an_operator_terminal() {
    let root = assert_fs::TempDir::new().unwrap();
    let agents = ["claude".into()];
    let result = super::project_setup(
        root.path(),
        super::ProjectSetup {
            agents: &agents,
            baseline: false,
            remove: false,
            dry_run: false,
            json_mode: true,
            cache_dir: None,
        },
    );
    assert!(matches!(
        result,
        Err(Error::Invalid(
            "JSON is read-only; run this command interactively"
        ))
    ));
    assert!(!root.path().join(".shield").exists());
}

#[test]
fn project_setup_dry_run_and_remove_preview_without_mutating() {
    let preview_setup = |root: &Path, agents: &[String], remove: bool, json_mode: bool| {
        super::project_setup(
            root,
            super::ProjectSetup {
                agents,
                baseline: false,
                remove,
                dry_run: true,
                json_mode,
                cache_dir: None,
            },
        )
    };

    let fresh = assert_fs::TempDir::new().unwrap();
    let claude = ["claude".into()];
    let preview = preview_setup(fresh.path(), &claude, false, true).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["operation"], "initialize project");
    assert!(!fresh.path().join(".shield").exists());

    assert!(matches!(
        preview_setup(fresh.path(), &claude, true, true),
        Err(Error::Invalid("no Shield project found; nothing to remove"))
    ));

    let (root, context) = fixture();
    let before = meta(&context);
    let install_preview = preview_setup(root.path(), &claude, false, false).unwrap();
    assert_eq!(install_preview["dry_run"], true);
    let rendered = crate::review::operator::presentation::review(&install_preview);
    assert!(rendered.contains(".mcp.json"), "{rendered}");
    assert_eq!(meta(&context), before);

    super::configure_fixture(
        root.path(),
        IntegrationChoice::agent("claude"),
        DefaultMode::DenyAsks,
    );
    let saved = meta(&context);
    let unchanged_preview = preview_setup(root.path(), &claude, false, true).unwrap();
    assert_eq!(unchanged_preview["dry_run"], true);
    assert_eq!(unchanged_preview["setup_status"], "unchanged");

    let remove_preview = preview_setup(root.path(), &claude, true, true).unwrap();
    assert_eq!(remove_preview["dry_run"], true);
    assert_eq!(remove_preview["agents"][0]["change"], "removed");
    assert_eq!(meta(&context), saved);

    let box_agent = ["box".into()];
    assert!(preview_setup(root.path(), &box_agent, false, true).is_err());

    assert_eq!(agents::label("copilot-cli"), "GitHub Copilot CLI");
    assert_eq!(agents::label("opencode"), "OpenCode");
    assert_eq!(agents::label("cursor"), "Cursor");
    assert_eq!(agents::label("copilot-vscode"), "GitHub Copilot in VS Code");
}

#[test]
fn mcp_only_surfaces_install_report_honestly_detect_drift_and_remove_cleanly() {
    let (root, context) = fixture();

    // Pre-populate a commented JSONC file for copilot-vscode with a sibling server.
    let vscode_path = root.path().join(".vscode/mcp.json");
    fs::create_dir_all(vscode_path.parent().unwrap()).unwrap();
    fs::write(
        &vscode_path,
        "// Team VS Code servers\n{\n  \"servers\": {\n    \"other\": { \"type\": \"stdio\", \"command\": \"other\" }\n  }\n}\n",
    )
    .unwrap();

    // Install cursor + copilot-vscode (both MCP-only).
    let before = meta(&context);
    let choice =
        IntegrationChoice::Agents(IntegrationChoice::bits(&["cursor", "copilot-vscode"]).unwrap());
    let plan = prepare(root.path(), &before, choice).unwrap().unwrap();
    let review = super::workflow::preview(root.path(), Some(&plan));
    let rendered = crate::review::operator::presentation::review(&review);
    assert!(
        rendered.contains("MCP only; no native hook enforcement"),
        "{rendered}"
    );
    assert!(rendered.contains(".cursor/mcp.json"), "{rendered}");
    assert!(rendered.contains(".vscode/mcp.json"), "{rendered}");
    apply(&context, &before, &plan).unwrap();

    // Verify files written on disk.
    let cursor_doc: Value =
        serde_json::from_str(&fs::read_to_string(root.path().join(".cursor/mcp.json")).unwrap())
            .unwrap();
    assert_eq!(cursor_doc["mcpServers"]["shield"]["command"], "shield");
    let vscode_text = fs::read_to_string(&vscode_path).unwrap();
    assert!(vscode_text.contains("// Team VS Code servers"));
    assert!(vscode_text.contains("\"other\""));
    assert!(vscode_text.contains("\"shield\""));

    // Status must report mcp-only honestly without claiming native hook enforcement.
    let status = review::project::status(&context).unwrap();
    assert_eq!(status["integration_state"], "mcp-only");
    assert_eq!(status["repair_needed"], false);
    assert_eq!(status["enforcement_evidence"]["published_hooks"], "absent");
    assert_eq!(status["coverage"]["installed_integrations"], json!([]));
    let mcp_only = status["coverage"]["mcp_only_integrations"]
        .as_array()
        .unwrap();
    assert_eq!(mcp_only.len(), 2);
    assert!(
        mcp_only
            .iter()
            .all(|row| row["owned"] == true && row["status"] == "mcp-only")
    );
    assert!(
        status["summary"]
            .as_str()
            .unwrap()
            .contains("no native hook enforcement"),
        "{}",
        status["summary"]
    );

    // Manual edit triggers degraded status and blocks unowned overwrite.
    let cursor_before_tamper = fs::read_to_string(root.path().join(".cursor/mcp.json")).unwrap();
    fs::write(
        root.path().join(".cursor/mcp.json"),
        "{\n  \"mcpServers\": {\n    \"shield\": { \"command\": \"tampered\" }\n  }\n}\n",
    )
    .unwrap();
    let degraded = review::project::status(&context).unwrap();
    assert_eq!(degraded["integration_state"], "degraded");
    assert_eq!(degraded["repair_needed"], true);
    let saved = meta(&context);
    assert!(prepare(root.path(), &saved, IntegrationChoice::agent("cursor")).is_err());

    // Restore original cursor file, then remove both surfaces.
    fs::write(root.path().join(".cursor/mcp.json"), cursor_before_tamper).unwrap();
    let remove_choice = IntegrationChoice::RemoveAgents(
        IntegrationChoice::removal_bits(&["cursor", "copilot-vscode"]).unwrap(),
    );
    let removal = prepare(root.path(), &saved, remove_choice)
        .unwrap()
        .unwrap();
    assert!(removal.desired.is_none());
    apply(&context, &saved, &removal).unwrap();
    assert!(
        !root.path().join(".cursor/mcp.json").exists(),
        "empty JSON MCP file should be deleted on removal"
    );
    let vscode_after = fs::read_to_string(&vscode_path).unwrap();
    assert!(vscode_after.contains("// Team VS Code servers"));
    assert!(vscode_after.contains("\"other\""));
    assert!(!vscode_after.contains("\"shield\""));
}

#[test]
fn mcp_only_coexists_with_native_adapters_refuses_non_project_surfaces_and_hub_mix() {
    let (root, context) = fixture();

    // Non-project surfaces return agent-kit's exact project-scope refusal without writing.
    let before = meta(&context);
    for id in ["windsurf", "cline", "cline-cli", "augment", "goose"] {
        let err = prepare(root.path(), &before, IntegrationChoice::agent(id))
            .err()
            .expect("should refuse non-project surface");
        let expected = canonic_agent_kit::surface(id)
            .unwrap()
            .file(canonic_agent_kit::Scope::Project)
            .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(actual) if actual == expected),
            "{id}: unexpected error {err}"
        );
    }

    // Hub cannot be combined with an MCP-only surface.
    let hub_mix = IntegrationChoice::Agents(IntegrationChoice::bits(&["hub", "cursor"]).unwrap());
    assert!(prepare(root.path(), &before, hub_mix).is_err());

    // Mixed native (claude) + MCP-only (cursor) keeps hook enforcement honest.
    let mixed = IntegrationChoice::Agents(IntegrationChoice::bits(&["claude", "cursor"]).unwrap());
    let plan = prepare(root.path(), &before, mixed).unwrap().unwrap();
    apply(&context, &before, &plan).unwrap();

    let status = review::project::status(&context).unwrap();
    assert_eq!(status["integration_state"], "installed");
    assert_eq!(
        status["enforcement_evidence"]["published_hooks"],
        "configured"
    );
    assert_eq!(
        status["coverage"]["installed_integrations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        status["coverage"]["installed_integrations"][0]["agent"],
        "claude"
    );
    assert_eq!(
        status["coverage"]["mcp_only_integrations"][0]["agent"],
        "cursor"
    );

    // Removing claude leaves cursor intact in mcp-only state.
    let before = meta(&context);
    let remove_claude =
        IntegrationChoice::RemoveAgents(IntegrationChoice::removal_bits(&["claude"]).unwrap());
    let plan = prepare(root.path(), &before, remove_claude)
        .unwrap()
        .unwrap();
    apply(&context, &before, &plan).unwrap();
    let status = review::project::status(&context).unwrap();
    assert_eq!(status["integration_state"], "mcp-only");
    assert_eq!(status["enforcement_evidence"]["published_hooks"], "absent");
    assert!(root.path().join(".cursor/mcp.json").exists());

    // Picker exposes hub + all 20 surfaces on install and hides non-project surfaces on remove.
    let choices = super::workflow::setup_choices(root.path(), &meta(&context), false).unwrap();
    assert_eq!(choices.len(), 1 + canonic_agent_kit::SURFACES.len());
    for id in ["windsurf", "cline", "cline-cli", "augment", "goose"] {
        let choice = choices.iter().find(|c| c.id == id).expect(id);
        assert!(
            choice.disabled.is_some(),
            "{id} should be disabled in picker"
        );
    }
    let cursor = choices.iter().find(|c| c.id == "cursor").unwrap();
    assert!(cursor.disabled.is_none());
    assert_eq!(cursor.detail, "Configured - MCP only, no hooks");
    let remove_choices =
        super::workflow::setup_choices(root.path(), &meta(&context), true).unwrap();
    for id in ["windsurf", "cline", "cline-cli", "augment", "goose"] {
        assert!(
            remove_choices.iter().all(|c| c.id != id),
            "{id} should not appear in remove picker"
        );
    }

    // Switching from an MCP-only surface to Hub returns an actionable direct-removal error.
    fs::create_dir_all(root.path().join(".hub")).unwrap();
    fs::write(root.path().join(".hub/config.yml"), "version: 1\n").unwrap();
    let hub_err = prepare(
        root.path(),
        &meta(&context),
        IntegrationChoice::agent("hub"),
    )
    .err()
    .expect("switching cursor -> hub should refuse with direct removal guidance")
    .to_string();
    let expected = if cfg!(windows) {
        "the Hub integration needs POSIX hook commands"
    } else {
        "Remove direct MCP-only registrations"
    };
    assert!(hub_err.contains(expected), "{hub_err}");
}
