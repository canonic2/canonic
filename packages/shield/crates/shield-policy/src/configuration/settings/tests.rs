use super::*;

fn layer(yaml: &str) -> Layer {
    crate::policy::parse(yaml).expect("settings layer")
}

#[test]
fn the_local_layer_wins_leaf_by_leaf() {
    let shared = layer(
        "schema_version: 1\npacks: []\nenforcement: disabled\nprotection: {agent_settings_read: allow}\nhistory: {enabled: false, limit: 200}\ndefault_mode: {codex: allow-asks, opencode: allow-asks}\n",
    );
    let local = layer(
        "schema_version: 1\nenforcement: enabled\nprotection: {agent_settings_change: allow}\nhistory: {limit: 300}\ndefault_mode: {codex: deny-asks}\n",
    );
    let values = shared.under(&local).values();
    assert_eq!(values.enforcement, Enforcement::Enabled);
    assert!(values.retired_protection);
    assert!(!values.history_enabled);
    assert_eq!(values.history_limit, 300);
    assert_eq!(values.default_mode("codex"), DefaultMode::DenyAsks);
    assert_eq!(values.default_mode("opencode"), DefaultMode::AllowAsks);
    // An agent no layer names starts in deny-asks.
    assert_eq!(values.default_mode("acme"), DefaultMode::DenyAsks);
}

#[test]
fn claude_auto_mode_review_takes_the_local_value_over_the_shared_one() {
    let unset = layer("{}");
    let enabled = layer("claude_auto_mode_review: true\n");
    let disabled = layer("claude_auto_mode_review: false\n");
    let review = |shared: &Layer, local| shared.under(local).values().claude_auto_mode_review;
    assert!(!review(&unset, &unset));
    assert!(review(&enabled, &unset));
    assert!(review(&unset, &enabled));
    assert!(!review(&enabled, &disabled));
    assert!(review(&disabled, &enabled));
}

#[test]
fn tool_approvals_merge_per_tool_and_leave_the_policy_revision_alone() {
    let shared = layer("approvals: {status: ask, doctor: ask}\n");
    let local = layer("approvals: {doctor: allow}\n");
    let values = shared.under(&local).values();
    assert_eq!(values.approvals["status"], Approval::Ask);
    assert_eq!(values.approvals["doctor"], Approval::Allow);
    assert!(
        layer("approvals: {\"bad tool\": ask}\n")
            .validate()
            .is_err()
    );
    assert!(crate::policy::parse::<Layer>("approvals: {status: always}\n").is_err());
    // Like every setting, approvals are not policy.
    let plain = "schema_version: 1\npacks: []\n";
    assert_eq!(
        config_digest(&format!("{plain}history: {{limit: 10}}\n")).unwrap(),
        config_digest(&format!(
            "{plain}history: {{limit: 10}}\napprovals: {{status: ask}}\n"
        ))
        .unwrap()
    );
}

#[test]
fn earlier_releases_keys_read_as_their_current_names() {
    // `enforcement: paused` reads as disabled.
    let values = layer("enforcement: paused\n").values();
    assert_eq!(values.enforcement, Enforcement::Disabled);
    // `ask_fallback` values read as default modes, per layer: a layer's own
    // `default_mode` wins over its `ask_fallback`, and the local layer of
    // either name wins over the shared one.
    let shared = layer(
        "ask_fallback: {codex: allow, opencode: allow}\ndefault_mode: {opencode: deny-asks}\n",
    );
    let values = shared.values();
    assert_eq!(values.default_mode("codex"), DefaultMode::AllowAsks);
    assert_eq!(values.default_mode("opencode"), DefaultMode::DenyAsks);
    assert_eq!(values.renamed_fallbacks, ["codex", "opencode"]);
    let local = layer("ask_fallback: {codex: block}\n");
    let values = shared.under(&local).values();
    assert_eq!(values.default_mode("codex"), DefaultMode::DenyAsks);
    let local = layer("default_mode: {codex: deny-asks}\n");
    assert_eq!(
        layer("ask_fallback: {codex: allow}\n")
            .under(&local)
            .values()
            .default_mode("codex"),
        DefaultMode::DenyAsks
    );
}

#[test]
fn writing_a_default_mode_replaces_the_agents_earlier_key() {
    let mut document = serde_json::json!({"schema_version":1,
        "ask_fallback":{"codex":"allow","opencode":"allow"}});
    let fields = document.as_object_mut().expect("mapping");
    set_into(
        fields,
        &Layer {
            default_mode: BTreeMap::from([("codex".to_owned(), DefaultMode::DenyAsks)]),
            ..Layer::default()
        },
    );
    assert_eq!(
        document,
        serde_json::json!({"schema_version":1,"ask_fallback":{"opencode":"allow"},
            "default_mode":{"codex":"deny-asks"}})
    );
    let fields = document.as_object_mut().expect("mapping");
    set_into(
        fields,
        &Layer {
            default_mode: BTreeMap::from([("opencode".to_owned(), DefaultMode::AllowAsks)]),
            ..Layer::default()
        },
    );
    assert_eq!(
        document,
        serde_json::json!({"schema_version":1,
            "default_mode":{"codex":"deny-asks","opencode":"allow-asks"}})
    );
}

#[test]
fn absent_keys_take_their_defaults() {
    let values = layer("schema_version: 1\npacks: []\n").values();
    assert_eq!(values.enforcement, Enforcement::Enabled);
    assert!(!values.retired_protection);
    assert!(values.history_enabled);
    assert_eq!(values.history_limit, DEFAULT_HISTORY_LIMIT);
    assert!(values.registries.sources.is_empty());
    assert!(!values.claude_auto_mode_review);
}

#[test]
fn local_registries_replace_the_shared_ones_whole() {
    let source = |name: &str| {
        canonic_registry_kit::source::Source::local(std::path::Path::new(
            crate::test_support::absolute(&format!("/srv/{name}")).as_ref(),
        ))
        .expect("source")
    };
    let registries = |names: &[&str], default: Option<&str>| Layer {
        registries: Some(Registrations {
            sources: names.iter().map(|n| ((*n).to_owned(), source(n))).collect(),
            default: default.map(str::to_owned),
        }),
        ..Layer::default()
    };
    let shared = registries(&["acme", "beta"], Some("acme"));
    let local = registries(&["acme"], None);
    let registries = shared.under(&local).values().registries;
    assert_eq!(registries.sources.keys().collect::<Vec<_>>(), ["acme"]);
    assert_eq!(registries.default, None);
}

#[test]
fn changes_name_only_the_settings_that_differ() {
    let files = layer("enforcement: disabled\nhistory: {limit: 200}\n");
    let mut target = files.values();
    assert!(files.changes_to(&target).is_empty());
    target.enforcement = Enforcement::Enabled;
    target
        .default_mode
        .insert("codex".into(), DefaultMode::DenyAsks);
    target.claude_auto_mode_review = true;
    let changes = files.changes_to(&target);
    assert_eq!(changes.enforcement, Some(Enforcement::Enabled));
    assert_eq!(changes.claude_auto_mode_review, Some(true));
    assert_eq!(changes.protection, None);
    // A default mode the target names is written even when it is the
    // default, so a confirmed deny-asks stays confirmed.
    assert_eq!(
        changes.default_mode.get("codex"),
        Some(&DefaultMode::DenyAsks)
    );
    assert_eq!(changes.history, None);
    assert_eq!(files.under(&changes).values(), target);
    assert!(files.under(&changes).changes_to(&target).is_empty());
}

#[test]
fn invalid_values_are_refused() {
    assert!(layer("history: {limit: 0}\n").validate().is_err());
    assert!(layer("history: {limit: 10001}\n").validate().is_err());
    assert!(layer("ask_fallback: {Codex: allow}\n").validate().is_err());
    assert!(
        layer("default_mode: {Codex: allow-asks}\n")
            .validate()
            .is_err()
    );
    assert!(crate::policy::parse::<Layer>("default_mode: {codex: allow-all}\n").is_err());
    assert!(crate::policy::parse::<Layer>("enforcement: off\n").is_err());
    assert!(crate::policy::parse::<Layer>("history: {keep: 1}\n").is_err());
    assert!(crate::policy::parse::<Layer>("claude_auto_mode_review: maybe\n").is_err());
}

#[test]
fn a_retired_claude_ask_fallback_is_read_but_ignored() {
    for value in ["block", "allow"] {
        let layer = layer(&format!(
            "ask_fallback: {{claude: {value}, codex: allow}}\n"
        ));
        layer
            .validate()
            .expect("an earlier release's key still reads");
        let values = layer.values();
        assert!(!values.default_mode.contains_key("claude"), "{value}");
        assert_eq!(values.default_mode("codex"), DefaultMode::AllowAsks);
        assert_eq!(values.retired_fallbacks, ["claude"]);
        // Writing settings back never restores the ignored key.
        let changes = layer.changes_to(&values);
        assert!(!changes.default_mode.contains_key("claude"));
        assert!(changes.ask_fallback.is_empty());
    }
    // Either layer's value still loads as policy files.
    for (shared, local) in [
        ("ask_fallback: {claude: allow}\n", None),
        (
            "",
            Some("schema_version: 1\nask_fallback: {claude: block}\n"),
        ),
    ] {
        let shared = format!("schema_version: 1\npacks: []\n{shared}");
        let merged = crate::configuration::layers::merge(&shared, local).unwrap();
        crate::configuration::Candidate::from_yaml(&merged).unwrap();
    }
}

#[test]
fn a_retired_protection_key_loads_in_either_layer_and_is_never_written() {
    for value in [
        "{agent_settings_read: allow, agent_settings_change: allow}",
        "{agent_settings_change: block}",
        "invalid",
    ] {
        let retired = layer(&format!("protection: {value}\n"));
        retired
            .validate()
            .expect("an earlier release's key still reads");
        let values = retired.values();
        assert!(values.retired_protection, "{value}");
        // Nothing else changes: the key opens and closes nothing.
        assert_eq!(
            Values {
                retired_protection: false,
                ..values.clone()
            },
            Values::default()
        );
        assert!(retired.changes_to(&values).protection.is_none());
        assert!(
            serde_json::to_value(&retired)
                .unwrap()
                .get("protection")
                .is_none()
        );
        for (shared, local) in [
            (format!("protection: {value}\n"), None),
            (
                String::new(),
                Some(format!("schema_version: 1\nprotection: {value}\n")),
            ),
        ] {
            let shared = format!("schema_version: 1\npacks: []\n{shared}");
            let merged = crate::configuration::layers::merge(&shared, local.as_deref()).unwrap();
            crate::configuration::Candidate::from_yaml(&merged).unwrap();
        }
    }
}

#[test]
fn configuration_files_accept_settings_in_either_layer() {
    let shared = "schema_version: 1\npacks: []\nenforcement: disabled\nhistory: {limit: 200}\n";
    let local =
        "schema_version: 1\ndefault_mode: {codex: allow-asks}\nclaude_auto_mode_review: true\n";
    let merged = crate::configuration::layers::merge(shared, Some(local)).expect("merge");
    crate::configuration::Candidate::from_yaml(&merged).expect("valid configuration");
    let (shared_after, local_after) =
        crate::configuration::layers::split(&merged, (Some(shared), Some(local))).expect("split");
    assert_eq!(layer(&shared_after), layer(shared));
    assert_eq!(layer(&local_after.expect("local layer")), layer(local));
    let invalid = "schema_version: 1\npacks: []\nhistory: {limit: 0}\n";
    assert!(crate::configuration::Candidate::from_yaml(invalid).is_err());
}

#[test]
fn settings_are_not_part_of_the_policy_revision() {
    let revision = |shared: &str, local: Option<&str>| {
        let merged = crate::configuration::layers::merge(shared, local).unwrap();
        let candidate = crate::configuration::Candidate::from_yaml(&merged).unwrap();
        candidate.digest
    };
    let plain = "schema_version: 1\npacks: []\n";
    // Files without settings keep the digest of their bytes.
    assert_eq!(
        revision(plain, None),
        crate::policy::fingerprint(plain.as_bytes())
    );
    let disabled = revision(plain, Some("schema_version: 1\nenforcement: disabled\n"));
    let enabled = revision(plain, Some("schema_version: 1\nenforcement: enabled\n"));
    let history = revision(
        plain,
        Some(
            "schema_version: 1\nhistory: {limit: 9}\nprotection: {agent_settings_read: allow}\ndefault_mode: {codex: allow-asks}\nclaude_auto_mode_review: true\n",
        ),
    );
    assert_eq!(disabled, enabled);
    assert_eq!(disabled, history);
    // A local file of settings alone is no policy change at all.
    assert_eq!(disabled, revision(plain, None));
    let shared = revision(
        "schema_version: 1\npacks: []\nenforcement: disabled\n",
        None,
    );
    let shared_enabled = revision("schema_version: 1\npacks: []\nenforcement: enabled\n", None);
    assert_eq!(shared, shared_enabled);
}

#[test]
fn a_settings_only_local_file_survives_a_shared_change() {
    let shared = "schema_version: 1\npacks: []\n";
    let local = "schema_version: 1\nenforcement: disabled\ndefault_mode: {codex: allow-asks}\n";
    let merged = crate::configuration::layers::merge(shared, Some(local)).expect("merge");
    // A change to the shared document, as a pack or rule edit makes.
    let mut edited: Value = crate::policy::parse(&merged).expect("document");
    edited["rules"] = json!("rules.yml");
    let (_, local_after) =
        crate::configuration::layers::split(&edited.to_string(), (Some(shared), Some(local)))
            .expect("split");
    assert_eq!(layer(&local_after.expect("local layer")), layer(local));
}

#[test]
fn reviewer_setting_validates_is_local_only_and_leaves_policy_revision_unchanged() {
    let shared = "schema_version: 2\npacks: []\n";
    let local = "schema_version: 2\nreviewer:\n  agent: claude\n  model: claude-haiku-4-5\n  timeout_seconds: 20\n";
    let merged = crate::configuration::layers::merge(shared, Some(local)).unwrap();
    let with_reviewer = crate::configuration::Candidate::from_yaml(&merged).unwrap();
    let without_reviewer = crate::configuration::Candidate::from_yaml(shared).unwrap();
    assert_eq!(with_reviewer.digest, without_reviewer.digest);

    // Shared config.yml must refuse reviewer so a cloned repo cannot inject one.
    let shared_with_reviewer = "schema_version: 2\npacks: []\nreviewer:\n  agent: claude\n";
    assert!(crate::configuration::Candidate::from_yaml(shared_with_reviewer).is_err());

    // Invalid reviewer fields refuse.
    for bad in [
        "reviewer: {agent: unknown}\n",
        "reviewer: {agent: claude, model: --bad}\n",
        "reviewer: {agent: claude, model: 'has space'}\n",
        "reviewer: {agent: claude, executable: relative/path}\n",
        "reviewer: {agent: claude, timeout_seconds: 0}\n",
        "reviewer: {agent: claude, timeout_seconds: 121}\n",
    ] {
        assert!(
            layer(bad).validate().is_err(),
            "expected invalid reviewer refusal for {bad:?}"
        );
    }
}

#[test]
fn set_into_keeps_other_keys_and_leaves() {
    let mut document =
        serde_json::json!({"schema_version":1,"packs":[],"history":{"enabled":false}});
    let fields = document.as_object_mut().expect("mapping");
    set_into(
        fields,
        &Layer {
            history: Some(History {
                enabled: None,
                limit: Some(200),
            }),
            enforcement: Some(Enforcement::Disabled),
            ..Layer::default()
        },
    );
    assert_eq!(
        document,
        serde_json::json!({"schema_version":1,"packs":[],"enforcement":"disabled",
            "history":{"enabled":false,"limit":200}})
    );
}
