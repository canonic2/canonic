//! Pending setup reconciles only the confirmed native fragments.
use super::*;

fn interrupt(context: &Context, plan: &Plan) {
    Store::open(Path::new(&context.project_root))
        .unwrap()
        .update(context, &|| Ok(()), |state| {
            state.operator["integration_pending"] = json!(plan);
            Ok(json!({}))
        })
        .unwrap();
}

#[test]
fn interrupted_setup_preserves_unrelated_settings_before_and_after_publication() {
    for written in [false, true] {
        let (root, context) = fixture();
        let plan = prepare(
            root.path(),
            &meta(&context),
            IntegrationChoice::agent("claude"),
        )
        .unwrap()
        .unwrap();
        interrupt(&context, &plan);
        if written {
            publish(root.path(), &plan).unwrap();
            files::publish(root.path(), &plan.files).unwrap();
        }
        let mut shared = read_file(root.path()).unwrap().map_or_else(
            || json!({}),
            |source| serde_json::from_str::<Value>(&source).unwrap(),
        );
        if shared["mcpServers"].is_null() {
            shared["mcpServers"] = json!({});
        }
        shared["mcpServers"]["acme"] = json!({"command":"acme-server"});
        shared["unrelated"] = json!({"enabled":true});
        fs::write(root.path().join(".mcp.json"), shared.to_string()).unwrap();
        let settings_path = root.path().join(".claude/settings.local.json");
        fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
        let mut settings = fs::read_to_string(&settings_path).ok().map_or_else(
            || json!({}),
            |source| serde_json::from_str::<Value>(&source).unwrap(),
        );
        settings["env"] = json!({"ACME_SETTING":"preserved"});
        if settings["hooks"].is_null() {
            settings["hooks"] = json!({});
        }
        if settings["hooks"]["PreToolUse"].is_null() {
            settings["hooks"]["PreToolUse"] = json!([]);
        }
        let foreign = json!({"matcher":"Read","hooks":[{"type":"command","command":"acme-hook"}]});
        settings["hooks"]["PreToolUse"]
            .as_array_mut()
            .unwrap()
            .push(foreign.clone());
        let shared_callback = json!({"type":"command","command":"acme-shared-hook"});
        if written {
            settings["hooks"]["PreToolUse"][0]["hooks"]
                .as_array_mut()
                .unwrap()
                .push(shared_callback.clone());
        }
        fs::write(&settings_path, settings.to_string()).unwrap();
        let current = meta(&context);
        let resumed = prepare(root.path(), &current, IntegrationChoice::Keep)
            .unwrap()
            .unwrap();
        apply(&context, &current, &resumed).unwrap();
        assert!(pending(&meta(&context)).unwrap().is_none());
        assert_eq!(
            config(root.path())["mcpServers"]["acme"],
            shared["mcpServers"]["acme"]
        );
        assert_eq!(config(root.path())["unrelated"], shared["unrelated"]);
        let settings: Value =
            serde_json::from_str(&fs::read_to_string(settings_path).unwrap()).unwrap();
        assert_eq!(settings["env"], json!({"ACME_SETTING":"preserved"}));
        assert!(
            settings["hooks"]["PreToolUse"]
                .as_array()
                .unwrap()
                .contains(&foreign)
        );
        if written {
            assert!(
                settings["hooks"]["PreToolUse"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|group| group["hooks"]
                        .as_array()
                        .is_some_and(|rows| rows.contains(&shared_callback)))
            );
        }
        assert_eq!(
            status(&context, &crate::review::project::load(&context).unwrap())["repair_needed"],
            false
        );
    }
}

#[test]
fn interrupted_setup_with_a_stale_policy_can_restart_without_replaying_grants() {
    let (root, context) = fixture();
    let config = root.path().join(".shield/config.yml");
    let grant = crate::test_support::absolute("/acme/obsolete");
    let source = json!({"schema_version":2,"packs":[],"access_paths":{"write":[grant]}});
    fs::write(&config, source.to_string()).unwrap();
    let codex = IntegrationChoice::agent("codex");
    let plan = prepare(root.path(), &meta(&context), codex)
        .unwrap()
        .unwrap();
    assert!(!plan.desired.as_ref().unwrap().codex_write_roots.is_empty());
    let store = Store::open(root.path()).unwrap();
    store
        .update(&context, &|| Ok(()), |state| {
            review::integrations::activation::stage(&mut state.operator, &plan, None)?;
            Ok(json!({}))
        })
        .unwrap();
    // Older publications have a plan revision but no activation owner.
    // A preview must not promise a review that cannot be committed.
    let preview = review::mcp::call(
        &context,
        &review::mcp::Connection::new("acme".into()),
        "mcp_setup",
        &json!({"pending":"review","dry_run":true}),
        &|| Ok(()),
    );
    assert_eq!(preview["error"]["code"], "stale_revision", "{preview}");
    assert_eq!(preview["error"]["operator_route"], "mcp_setup");
    assert!(
        preview["error"]["message"]
            .as_str()
            .unwrap()
            .contains("pending: cancel")
    );
    store
        .update(&context, &|| Ok(()), |state| {
            review::integrations::activation::own(&mut state.operator, &state.policy_revision);
            Ok(json!({}))
        })
        .unwrap();
    fs::write(&config, "schema_version: 2\npacks: []\n").unwrap();
    let before = meta(&context);
    assert!(matches!(
        review::integrations::setup::resume_confirmed(&context),
        Err(Error::StaleSnapshot)
    ));
    assert!(matches!(
        workflow::interrupted_plan(&context, |_, choices| {
            assert_eq!(
                choices.iter().map(|c| c.0).collect::<Vec<_>>(),
                ["leave", "restart", "cancel"]
            );
            Ok("leave".into())
        }),
        Err(Error::Cancelled)
    ));
    let (cancel_only, restart) =
        workflow::interrupted_plan(&context, |_, _| Ok("cancel".into())).unwrap();
    assert!(!restart);
    assert_eq!(cancel_only.review_ref()["pending"], "cancel");
    let (cancel, restart) =
        workflow::interrupted_plan(&context, |_, _| Ok("restart".into())).unwrap();
    assert!(restart);
    assert_eq!(cancel.review_ref()["pending"], "cancel");
    assert_eq!(meta(&context), before);
    assert!(!root.path().join(".codex/config.toml").exists());

    let receipt = cancel.commit(&context, &|| Ok(())).unwrap();
    assert_eq!(receipt["pending_resolution"], "cancel");
    let current = meta(&context);
    assert!(pending(&current).unwrap().is_none(), "{receipt}");
    assert!(current["integration_publication"].is_null());
    let fresh = prepare(root.path(), &current, codex).unwrap().unwrap();
    apply(&context, &current, &fresh).unwrap();
    let installed = fs::read_to_string(root.path().join(".codex/config.toml")).unwrap();
    assert!(!installed.contains("obsolete"));
    assert!(
        registration(&meta(&context))
            .unwrap()
            .unwrap()
            .covers("codex")
    );
}

#[test]
fn interrupted_setup_conflict_keeps_every_file_and_pending_review() {
    let (root, context) = fixture();
    let plan = prepare(
        root.path(),
        &meta(&context),
        IntegrationChoice::agent("claude"),
    )
    .unwrap()
    .unwrap();
    interrupt(&context, &plan);
    fs::write(
        root.path().join(".mcp.json"),
        r#"{"mcpServers":{"shield":{"command":"acme-custom"}}}"#,
    )
    .unwrap();
    let current = meta(&context);
    let before = read_file(root.path()).unwrap();
    assert!(prepare(root.path(), &current, IntegrationChoice::Keep).is_err());
    assert!(apply(&context, &current, &plan).is_err());
    let (review, restart) = workflow::interrupted_plan(&context, |_, choices| {
        assert!(choices.iter().any(|choice| choice.0 == "review"));
        Ok("review".into())
    })
    .unwrap();
    assert!(!restart);
    assert_eq!(review.review_ref()["pending"], "review");
    assert_eq!(read_file(root.path()).unwrap(), before);
    assert_eq!(meta(&context), current);
    assert!(!root.path().join(".claude/settings.local.json").exists());
}

#[test]
fn interrupted_setup_json_mutation_refuses_before_preparing_recovery() {
    let (_root, context) = fixture();
    assert!(matches!(
        recover(
            &context,
            crate::review::integrations::recovery::Action::Cancel,
            true,
            false
        ),
        Err(Error::ApprovalRequired)
    ));
}
