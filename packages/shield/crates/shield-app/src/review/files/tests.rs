use super::*;
use assert_fs::prelude::*;

const CONFIG: &str = "schema_version: 1\npacks: []\nrules: rules.yml\n";
const RULES: &str =
    "schema_version: 1\nkind: custom\ncapabilities: [structured-rules-v1]\nrules: []\n";

fn project() -> assert_fs::TempDir {
    let root = assert_fs::TempDir::new().expect("fixture");
    root.child(".shield/config.yml")
        .write_str(CONFIG)
        .expect("config");
    root.child(".shield/rules.yml")
        .write_str(RULES)
        .expect("rules");
    root
}

#[test]
fn an_edit_to_the_files_is_the_next_policy() {
    let root = project();
    let first = load(root.path()).expect("policy");
    let again = load(root.path()).expect("cached policy");
    assert_eq!(first.digest, again.digest);
    assert_eq!(first.evaluator.revision(), again.evaluator.revision());

    root.child(".shield/rules.yml")
        .write_str(&format!("# Acme rules.\n{RULES}"))
        .expect("edit");
    let edited = load(root.path()).expect("edited policy");
    assert_ne!(edited.digest, first.digest);
    let bundle = serde_json::json!(capture(root.path()).expect("capture"));
    assert_eq!(bundle["rules"], format!("# Acme rules.\n{RULES}"));
}

#[test]
fn a_local_layer_joins_the_shared_files() {
    let root = project();
    let shared = load(root.path()).expect("policy");
    root.child(".shield/config.local.yml")
        .write_str(&format!(
            "schema_version: 1\npacks: []\naccess_paths:\n  read:\n  - {}\n",
            crate::test_support::absolute("/srv/acme")
        ))
        .expect("local");
    let local = load(root.path()).expect("local policy");
    assert_ne!(shared.evaluator.revision(), local.evaluator.revision());
}

#[test]
fn invalid_files_are_an_error_not_an_empty_policy() {
    let root = project();
    root.child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: [\n")
        .expect("broken");
    assert!(load(root.path()).is_err());
}

#[test]
fn external_policy_conflict_names_the_file_and_line_without_the_directory() {
    use serde_json::json;

    let (checkout, _) = crate::review::tests::enrolled();
    let external = assert_fs::TempDir::new().unwrap();
    let config = external.child("acme-private-policy/config.yml");
    config.write_str(CONFIG).unwrap();
    let rules = external.child("acme-private-policy/rules.yml");
    rules
        .write_str(&format!(
            "# Acme policy\n<<<<<<< HEAD\n{RULES}=======\n{RULES}>>>>>>> acme-test\n"
        ))
        .unwrap();
    crate::layout::bind_for_test(config.path(), crate::layout::Base::Invocation);

    let root = checkout.path();
    let request = json!({"hook_event_name":"PreToolUse","session_id":"acme-session",
        "tool_use_id":"acme-tool","cwd":root,"tool_name":"mcp__acme__docs_search","tool_input":{}});
    let refused = crate::agents::translate_event(
        root,
        crate::agents::find("claude").unwrap(),
        request.to_string().as_bytes(),
        crate::agents::Event::Before,
        &crate::diagnostics::Log::disabled(),
    );
    assert_eq!(
        refused["hookSpecificOutput"]["permissionDecision"], "deny",
        "{refused}"
    );
    let shown = refused.to_string();
    assert!(shown.contains("rules.yml (line 2)"), "{refused}");
    assert!(!shown.contains("acme-private-policy"), "{refused}");

    rules.write_str(RULES).unwrap();
    let history = crate::review::history_events(root).unwrap();
    let detail = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["details"]["code"] == "policy-files-invalid")
        .and_then(|event| event["details"]["refusal"]["message"].as_str())
        .expect("stored policy refusal");
    assert!(detail.contains("rules.yml (line 2)"), "{detail}");
    assert!(!detail.contains("acme-private-policy"), "{detail}");
}

#[test]
fn nested_policy_io_keeps_the_fixed_kind_without_the_os_message() {
    let cause = std::io::Error::new(
        std::io::ErrorKind::StorageFull,
        "filesystem refused /srv/acme-private-policy/rules.yml",
    );
    let error = crate::runtime::Error::from(Error::PolicyFiles(Error::Io(cause).into()));
    let crate::runtime::Error::PolicyFiles(message) = error else {
        panic!("policy I/O must keep the policy recovery route");
    };
    assert!(message.contains("read the policy files: the disk is full"));
    assert!(message.contains("Free disk space"));
    assert!(!message.contains("acme-private-policy"), "{message}");
}

#[test]
fn proposals_build_on_edited_files_and_keep_the_edit() {
    let (root, context) = crate::review::tests::enrolled();
    // A person adds a rule by editing the files.
    let rules = r#"{"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"person","decision":"allow","reason":"Acme person","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["person"]}}}]}"#;
    root.child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .expect("config");
    root.child(".shield/rules.yml")
        .write_str(rules)
        .expect("rules");
    let state = crate::review::project::load(&context).expect("state");
    assert!(
        state.candidates["project"]["rules"]
            .as_str()
            .is_some_and(|rules| rules.contains("person"))
    );
    // An agent's proposal starts from the edited files and keeps the edit.
    let proposal =
        crate::review::tests::propose(&context, &crate::review::tests::input("agent"), &|| Ok(()))
            .expect("proposal");
    crate::review::operator::commit_proposal_fixture(
        &context,
        proposal["proposal_id"].as_str().expect("id"),
    )
    .expect("commit");
    let after = fs::read_to_string(root.path().join(".shield/rules.yml")).expect("rules");
    assert!(
        after.contains("person") && after.contains("agent"),
        "{after}"
    );
}

#[test]
fn following_policy_files_reuses_the_content_key_read() {
    let (root, context) = crate::review::tests::enrolled();
    let state = super::super::storage::Store::open(root.path()).unwrap();
    let mut state = state.read_checkpoint().unwrap();
    let config = crate::layout::config_file(root.path());
    let text = fs::read_to_string(&config).unwrap();
    // A new byte identity forces a first follow even if enrollment warmed the
    // process cache. The edit changes no permissions.
    fs::write(config, format!("# Acme policy\n{text}")).unwrap();
    let logs = assert_fs::TempDir::new().unwrap();
    let log = std::sync::Arc::new(crate::diagnostics::Log::create(logs.path()).unwrap());

    for (reads, validations) in [(2, 2), (1, 0)] {
        let trace = log.request("command", "follow policy", None, None).unwrap();
        {
            let _scope = trace.enter();
            sync(&context, &mut state).unwrap();
            assert_eq!(trace.recorded_count("policy.file_source_reads"), reads);
            assert_eq!(
                trace.recorded_count("policy.source_captures")
                    + trace.recorded_count("policy.source_capture_reuses"),
                validations
            );
        }
        trace.finish("success");
    }
    let active = load(root.path()).unwrap();
    assert_eq!(state.policy_revision, active.evaluator.revision());
}

#[test]
fn rules_that_config_yml_does_not_name_are_reported_not_ignored() {
    let root = project();
    root.child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: []\n")
        .expect("config");
    // The empty rules.yml Shield writes is fine.
    load(root.path()).expect("empty rules");
    root.child(".shield/rules.yml")
        .write_str("schema_version: 1\nkind: custom\ncapabilities: [structured-rules-v1, argument-rules-v1]\nrules:\n- id: acme\n  decision: allow\n  conditions: {domain: argv, executable: acme, arguments: {kind: any}}\n")
        .expect("hand-written rule");
    let Err(error) = load(root.path()) else {
        panic!("an ignored rule must be reported");
    };
    assert!(error.to_string().contains("rules: rules.yml"), "{error}");
}

#[test]
fn followed_edits_are_not_pending_but_live_proposals_are() {
    let (root, context) = crate::review::tests::enrolled();
    root.child(".shield/config.yml")
        .write_str(CONFIG)
        .expect("config");
    root.child(".shield/rules.yml")
        .write_str(&format!("# Acme edit\n{RULES}"))
        .expect("rules");
    // An ordinary write follows the edited files.
    crate::review::storage::Store::open(root.path())
        .expect("store")
        .update(&context, &|| Ok(()), |_| Ok(serde_json::json!({})))
        .expect("follow");
    let status = crate::review::project::status(&context).expect("status");
    assert_eq!(status["pending_change"], false, "{status}");
    crate::review::tests::propose(&context, &crate::review::tests::input("agent"), &|| Ok(()))
        .expect("proposal");
    let status = crate::review::project::status(&context).expect("status");
    assert_eq!(status["pending_change"], true, "{status}");
}

#[test]
fn files_that_cannot_be_followed_are_an_error_not_the_older_copy() {
    let (root, context) = crate::review::tests::enrolled();
    root.child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: [\n")
        .expect("broken");
    assert!(matches!(
        crate::review::project::load(&context),
        Err(Error::PolicyFiles(_))
    ));
    // Status stays available as the route to diagnose and fix them.
    let status = crate::review::project::status(&context).expect("status");
    assert!(status["policy_files"]["error"].is_string(), "{status}");
    assert_eq!(
        status["policy_files"]["file"], ".shield/config.yml",
        "{status}"
    );
    let doctor = crate::review::project::doctor(&context).unwrap();
    assert_eq!(doctor["repair_needed"], true, "{doctor}");
}

#[test]
fn invalid_local_capabilities_name_the_file_layer_rule_and_repair() {
    let (root, context) = crate::review::tests::enrolled();
    root.child(".shield/config.yml").write_str(CONFIG).unwrap();
    root.child(".shield/rules.yml").write_str(RULES).unwrap();
    root.child(".shield/config.local.yml")
        .write_str("schema_version: 1\nrules: personal.yml\n")
        .unwrap();
    root.child(".shield/personal.yml")
        .write_str(
            &serde_json::json!({"schema_version":1,"kind":"custom",
        "capabilities":["structured-rules-v1"],"rules":[{"id":"acme-personal","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}}]})
            .to_string(),
        )
        .unwrap();
    let report = crate::review::project::doctor(&context).unwrap();
    assert_eq!(report["repair_needed"], true, "{report}");
    assert_eq!(
        report["policy_files"]["file"], ".shield/personal.yml",
        "{report}"
    );
    assert_eq!(report["policy_files"]["layer"], "local", "{report}");
    assert_eq!(report["policy_files"]["code"], "invalid_file", "{report}");
    assert!(
        report["summary"]
            .as_str()
            .unwrap()
            .contains(".shield/personal.yml"),
        "{report}"
    );
    assert!(
        !report["summary"].as_str().unwrap().contains("<invalid id>"),
        "{report}"
    );
    assert!(
        report["next_action"]
            .as_str()
            .unwrap()
            .contains("policy file"),
        "{report}"
    );
    let error = report["policy_files"]["error"].as_str().unwrap();
    for text in ["acme-personal", "argument-rules-v1"] {
        assert!(error.contains(text), "{error}");
    }
    assert!(
        report["repair_route"]
            .as_str()
            .unwrap()
            .contains(".shield/personal.yml"),
        "{report}"
    );
}

#[test]
fn a_checkout_without_runtime_state_can_diagnose_invalid_local_files() {
    let root = project();
    root.child(".shield/config.yml")
        .write_str("schema_version: 2\nrules: rules.yml\n")
        .unwrap();
    root.child(".shield/config.local.yml")
        .write_str("schema_version: [\n")
        .unwrap();
    let report = crate::review::project::source_status(root.path(), true);
    assert_eq!(report["runtime_state"], "absent", "{report}");
    assert_eq!(report["repair_needed"], true, "{report}");
    assert_eq!(
        report["policy_files"]["file"], ".shield/config.local.yml",
        "{report}"
    );
    assert_eq!(report["policy_files"]["code"], "invalid_file", "{report}");
    assert!(
        report["repair_route"]
            .as_str()
            .unwrap()
            .contains("config.local.yml"),
        "{report}"
    );
    assert!(!crate::layout::state(root.path()).exists());
}

#[test]
fn status_reports_malformed_custom_rules_like_requests_do() {
    for rules in [
        // Not YAML.
        "schema_version: 1\nkind: custom\nrules: [ {broken\n",
        // YAML, but a rule without a decision.
        "schema_version: 1\nkind: custom\ncapabilities: [structured-rules-v1]\nrules:\n- id: acme\n  conditions: {domain: argv, executable: acme}\n",
    ] {
        let (root, context) = crate::review::tests::enrolled();
        root.child(".shield/config.yml")
            .write_str(CONFIG)
            .expect("config");
        root.child(".shield/rules.yml")
            .write_str(rules)
            .expect("rules");
        assert!(load(root.path()).is_err(), "{rules}");
        let status = crate::review::project::status(&context).expect("status");
        assert!(status["policy_files"]["error"].is_string(), "{status}");
        assert!(status["policy_files"]["digest"].is_null(), "{status}");
    }
    // Valid files report their digest, from a cached plan or validation alone.
    let root = project();
    let cache = super::super::cache::default_directory().expect("cache");
    let uncompiled = check(root.path(), Some(&cache)).expect("validated");
    let policy = load(root.path()).expect("policy");
    assert_eq!(uncompiled, policy.digest);
    assert_eq!(
        check(root.path(), Some(&cache)).expect("cached"),
        policy.digest
    );
}

#[test]
fn a_schema_mismatch_reaches_doctor_and_load_with_its_file_rule_and_position() {
    let header = "schema_version: 1\nkind: custom\ncapabilities: [structured-rules-v1]\nrules:\n";
    let conditions = "  conditions: {domain: argv, executable: acme, arguments: {kind: any}}\n";
    let good = format!("- id: good\n  decision: allow\n{conditions}");
    for (rules, rule, detail) in [
        (
            format!("schema_version: 1\nrules:\n{good}"),
            None,
            "missing field `kind` (line 1, column 1)",
        ),
        (
            format!("{header}{good}- id: acme-second\n{conditions}"),
            Some("acme-second"),
            "missing field `decision` (line 8, column 3)",
        ),
        (
            format!(
                "{header}{good}- id: acme-second\n  decision: allow\n  secret: 1\n{conditions}"
            ),
            Some("acme-second"),
            "unknown field (line 10, column 3)",
        ),
        (
            format!(
                "{header}{good}- id: acme-second\n  decision: allow\n  conditions: {{domain: argv, executable: acme, arguments: {{kind: exact, values: [1]}}}}\n"
            ),
            Some("acme-second"),
            "unsupported value in the rule (line 8, column 3)",
        ),
    ] {
        let (root, context) = crate::review::tests::enrolled();
        root.child(".shield/config.yml").write_str(CONFIG).unwrap();
        root.child(".shield/rules.yml").write_str(&rules).unwrap();
        let named = rule.map_or_else(String::new, |rule| format!(", rule {rule}"));
        let expected =
            format!(".shield/rules.yml (project layer){named}: invalid policy document: {detail}");
        let report = crate::review::project::doctor(&context).unwrap();
        assert_eq!(report["policy_files"]["error"], expected, "{report}");
        let Err(Error::PolicyFiles(load)) = crate::review::project::load(&context) else {
            panic!("{rules}");
        };
        assert_eq!(load.to_string(), expected);
    }
}

#[test]
fn a_local_mismatch_keeps_its_own_file_and_position() {
    let (root, context) = crate::review::tests::enrolled();
    root.child(".shield/config.yml").write_str(CONFIG).unwrap();
    root.child(".shield/rules.yml").write_str(RULES).unwrap();
    root.child(".shield/config.local.yml")
        .write_str("schema_version: 1\nrules: personal.yml\n")
        .unwrap();
    root.child(".shield/personal.yml")
        .write_str("schema_version: 1\nkind: custom\ncapabilities: []\n")
        .unwrap();
    let report = crate::review::project::doctor(&context).unwrap();
    assert_eq!(
        report["policy_files"]["error"],
        ".shield/personal.yml (local layer): invalid policy document: missing field `rules` (line 1, column 1)",
        "{report}"
    );
    root.child(".shield/config.local.yml")
        .write_str("schema_version: 1\nacme: 1\n")
        .unwrap();
    let report = crate::review::project::doctor(&context).unwrap();
    assert_eq!(
        report["policy_files"]["error"],
        ".shield/config.local.yml (local layer): invalid policy document: unknown field (line 2, column 1)",
        "{report}"
    );
}

#[test]
fn malformed_shared_lists_and_invalid_packs_keep_their_own_recovery() {
    for packs in [serde_json::json!({}), serde_json::Value::Null] {
        let root = project();
        root.child(".shield/config.yml")
            .write_str(&serde_json::json!({"schema_version":2,"packs":packs}).to_string())
            .unwrap();
        root.child(".shield/config.local.yml")
            .write_str("schema_version: 2\nrules: rules.yml\n")
            .unwrap();
        let report = crate::review::project::source_status(root.path(), true);
        assert_eq!(
            report["policy_files"]["file"], ".shield/config.yml",
            "{report}"
        );
        assert_eq!(report["policy_files"]["layer"], "project", "{report}");
    }
    for immutable in [false, true] {
        let root = project();
        let bytes = "schema_version: [\n";
        let path = if immutable {
            format!("cache/{}.yml", crate::policy::fingerprint(bytes.as_bytes()))
        } else {
            "tools.yml".into()
        };
        root.child(".shield/config.yml").write_str(&serde_json::json!({"schema_version":2,"packs":[{"id":"acme/tools","version":"1.0.0","path":path}]}).to_string()).unwrap();
        root.child(format!(".shield/{path}"))
            .write_str(bytes)
            .unwrap();
        let report = crate::review::project::source_status(root.path(), true);
        assert_eq!(report["policy_files"]["code"], "invalid_pack", "{report}");
        assert_eq!(report["policy_files"]["pack"], "acme/tools", "{report}");
        assert_eq!(
            report["policy_files"]["immutable_artifact"], immutable,
            "{report}"
        );
        let route = report["repair_route"].as_str().unwrap();
        let next = report["next_action"].as_str().unwrap();
        if immutable {
            assert!(
                route.contains("configuration selection") && next.contains("cached artifact"),
                "{report}"
            );
        } else {
            assert!(
                route.contains("Repair .shield/tools.yml") && next.contains("policy file"),
                "{report}"
            );
            assert!(!next.contains("cached artifact"), "{report}");
        }
    }
}

#[test]
fn format_and_profile_selection_recovery_survives_file_diagnosis() {
    let root = project();
    for failure in [
        crate::policy::Error::Format {
            what: "pack",
            found: 1,
        },
        crate::policy::Error::Contract(crate::configuration::PROFILE_SELECTIONS),
    ] {
        let located = locate(
            root.path(),
            &root.path().join(".shield/config.yml"),
            Error::Policy(failure),
        );
        assert!(located.pack_format().is_some(), "{located}");
    }
}

#[test]
fn enrolled_policy_without_packs_loads_and_prepares_a_rule_proposal() {
    for local in [None, Some("schema_version: 2\nenforcement: enabled\n")] {
        let (root, context) = crate::review::tests::enrolled();
        root.child(".shield/config.yml")
            .write_str("schema_version: 2\n")
            .unwrap();
        root.child(".shield/rules.yml").write_str(RULES).unwrap();
        if let Some(local) = local {
            root.child(".shield/config.local.yml")
                .write_str(local)
                .unwrap();
        }
        crate::review::project::load(&context).unwrap();
        let proposed = crate::review::tests::propose(
            &context,
            &crate::review::tests::input("omitted-packs"),
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(proposed["status"], "pending", "{proposed}");
    }
}

#[cfg(unix)]
#[test]
fn shared_or_linked_plans_are_refused() {
    use std::os::unix::fs::PermissionsExt;
    let root = project();
    let policy = load(root.path()).expect("policy");
    let cache = super::super::cache::default_directory().expect("cache");
    let path = plan_path(&cache, &policy.digest);
    assert!(read_plan(&path, &policy.digest).is_some());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("share");
    assert!(read_plan(&path, &policy.digest).is_none());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private");
    let elsewhere = cache.join("elsewhere.bin");
    fs::rename(&path, &elsewhere).expect("move");
    std::os::unix::fs::symlink(&elsewhere, &path).expect("link");
    assert!(read_plan(&path, &policy.digest).is_none());
}

#[test]
fn a_corrupt_cached_plan_is_compiled_again() {
    let root = project();
    let policy = load(root.path()).expect("policy");
    let cache = super::super::cache::default_directory().expect("cache");
    let path = plan_path(&cache, &policy.digest);
    fs::write(&path, b"not a plan").expect("corrupt");
    let directory = assert_fs::TempDir::new().unwrap();
    let log = std::sync::Arc::new(crate::diagnostics::Log::create(directory.path()).unwrap());
    let trace = log.request("test", "load", None, None).unwrap();
    let reloaded = {
        let _scope = trace.enter();
        load(root.path()).expect("recompiled")
    };
    trace.finish("success");
    assert_eq!(trace.recorded_count("cache.plan_bytes_read"), 10);
    assert!(
        log.records().iter().any(|row| {
            row["event"] == "request_span" && row["fields"]["stage"] == "cache.load"
        })
    );
    assert_eq!(policy.evaluator.revision(), reloaded.evaluator.revision());
    assert!(
        read_plan(&path, &policy.digest).is_some(),
        "the recompiled plan replaced the corrupt one"
    );
}

#[test]
fn a_plan_copied_under_another_key_is_refused_and_recompiled() {
    let allowing = project();
    let rules = r#"{"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"run","decision":"allow","reason":"Acme","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}}]}"#;
    allowing
        .child(".shield/rules.yml")
        .write_str(rules)
        .expect("rules");
    let other = load(allowing.path()).expect("allowing policy");
    let root = project();
    let policy = load(root.path()).expect("policy");
    let cache = super::super::cache::default_directory().expect("cache");
    // Another project's valid plan, put where this project's plan belongs.
    fs::copy(
        plan_path(&cache, &other.digest),
        plan_path(&cache, &policy.digest),
    )
    .expect("swap");
    assert!(read_plan(&plan_path(&cache, &policy.digest), &policy.digest).is_none());
    let reloaded = load(root.path()).expect("recompiled");
    assert_eq!(policy.evaluator.revision(), reloaded.evaluator.revision());
    assert_ne!(other.evaluator.revision(), reloaded.evaluator.revision());
}

#[test]
fn plans_live_in_the_configured_cache_which_the_guard_protects() {
    let (root, context) = crate::review::tests::enrolled();
    let custom = assert_fs::TempDir::new().expect("cache");
    let custom = custom
        .path()
        .canonicalize()
        .expect("canonical")
        .join("shield");
    crate::review::storage::Store::open(root.path())
        .expect("store")
        .update(&context, &|| Ok(()), |state| {
            state.operator["compiled_cache_root"] = serde_json::json!(custom);
            Ok(serde_json::json!({}))
        })
        .expect("configure");
    let policy = load(root.path()).expect("policy");
    assert!(plan_path(&custom, &policy.digest).is_file());
    assert_eq!(
        crate::review::compiled_cache_root(root.path()).expect("cache root"),
        Some(custom)
    );
}
