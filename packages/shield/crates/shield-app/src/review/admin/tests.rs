//! Administrative review freezes inputs and rejects stale or foreign commits.
use super::*;
use crate::review::{self, storage::Store};
use assert_fs::prelude::*;

fn enrolled() -> (assert_fs::TempDir, Context) {
    let root = assert_fs::TempDir::new().unwrap();
    // Settings commands write the policy files, so the project has them.
    root.child(".shield/config.yml")
        .write_str("schema_version: 1\npacks: []\n")
        .unwrap();
    let bundle =
        crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let candidates = std::collections::BTreeMap::from([("project".into(), json!(bundle))]);
    let revision = crate::configuration::Evaluator::new(review::snapshots(&candidates).unwrap())
        .unwrap()
        .revision()
        .to_owned();
    Store::initialize_active(
        root.path(),
        candidates,
        &revision,
        json!({"sources":{},"default":null,"installed":[],"projection":null}),
    )
    .unwrap();
    let mut context = review::open(root.path()).unwrap();
    context.surface = "mcp".into();
    context.agent = Some("acme-agent".into());
    context.session_id = Some("acme-session".into());
    (root, context)
}

#[test]
fn ordinary_setup_repairs_native_hooks_and_preserves_disabled_enforcement() {
    let (root, context) = enrolled();
    let run = |name, arguments: Value| prepare(&context, name, &arguments, &|| Ok(())).unwrap();
    let plan = run("setup", json!({"agents":["claude"]}));
    assert!(plan.committed_result().is_none());
    assert_eq!(
        plan.commit(&context, &|| Ok(())).unwrap()["setup_status"],
        "configured"
    );
    let disabled = run("disable", json!({}))
        .commit(&context, &|| Ok(()))
        .unwrap();
    assert_eq!(disabled["enforcement"], "disabled");
    let hooks = root.path().join(".claude/settings.local.json");
    let policy = std::fs::read(root.path().join(".shield/config.yml")).unwrap();
    let recorded_hooks = std::fs::read(&hooks).unwrap();
    let repeat = run("setup", json!({})).committed_result().unwrap();
    assert_eq!(repeat["setup_status"], "unchanged");
    assert_eq!(repeat["next"]["tool"], "enable");
    assert_eq!(std::fs::read(&hooks).unwrap(), recorded_hooks);
    std::fs::remove_file(&hooks).unwrap();
    let repair = run("setup", json!({}));
    assert!(repair.committed_result().is_none());
    assert!(!hooks.exists());
    assert_eq!(
        repair.commit(&context, &|| Ok(())).unwrap()["enforcement"],
        "disabled"
    );
    assert_eq!(std::fs::read(&hooks).unwrap(), recorded_hooks);
    assert_eq!(
        std::fs::read(root.path().join(".shield/config.yml")).unwrap(),
        policy
    );
}

#[test]
fn ordinary_setup_resumes_the_same_confirmed_publication() {
    let (root, context) = enrolled();
    let plan = prepare(&context, "setup", &json!({"agents":["claude"]}), &|| Ok(())).unwrap();
    let blocked = root.child(format!(".claude/.shield-{}.tmp", std::process::id()));
    blocked.write_str("occupied").unwrap();
    let receipt = plan.commit(&context, &|| Ok(())).unwrap();
    assert!(receipt["setup_error"].is_string(), "{receipt}");
    std::fs::remove_file(blocked.path()).unwrap();
    assert!(review::mcp::resume_setup(&context, "setup", &json!({})).unwrap());
    let value = prepare(&context, "setup", &json!({}), &|| Ok(()))
        .unwrap()
        .committed_result()
        .unwrap();
    assert_eq!(value["setup_status"], "unchanged");
    assert!(root.path().join(".claude/settings.local.json").exists());
}

#[test]
fn parity_admin_administration_preparation_is_inactive_and_cannot_self_confirm() {
    let (_root, context) = enrolled();
    let limit = || {
        project::checkpoint(&context)
            .unwrap()
            .settings
            .history_limit
    };
    let before = limit();
    let plan = prepare(&context, "history_configure", &json!({"limit":7}), &|| {
        Ok(())
    })
    .unwrap();
    assert_eq!(limit(), before);
    assert!(
        prepare(
            &context,
            "history_configure",
            &json!({"limit":7,"confirmed":true}),
            &|| Ok(())
        )
        .is_err()
    );
    plan.commit(&context, &|| Ok(())).unwrap();
    assert_eq!(limit(), 7);
}

#[test]
fn parity_admin_retired_protection_tool_is_not_an_administrative_operation() {
    let (_root, context) = enrolled();
    assert!(
        prepare(
            &context,
            "protection_set",
            &json!({"agent_settings_read":"allow"}),
            &|| Ok(())
        )
        .is_err()
    );
}

#[test]
fn parity_admin_administrative_reviews_reject_stale_and_foreign_confirmation() {
    let (root, context) = enrolled();
    let first = prepare(&context, "history_configure", &json!({"limit":30}), &|| {
        Ok(())
    })
    .unwrap();
    let second = prepare(&context, "history_configure", &json!({"limit":40}), &|| {
        Ok(())
    })
    .unwrap();
    second.commit(&context, &|| Ok(())).unwrap();
    assert!(matches!(
        first.commit(&context, &|| Ok(())),
        Err(Error::StaleSnapshot)
    ));
    let plan = prepare(&context, "history_configure", &json!({"limit":10}), &|| {
        Ok(())
    })
    .unwrap();
    let mut foreign = context.clone();
    foreign.session_id = Some("another-session".into());
    assert!(matches!(
        plan.commit(&foreign, &|| Ok(())),
        Err(Error::StaleSnapshot)
    ));
    assert_ne!(
        project::checkpoint(&context)
            .unwrap()
            .settings
            .history_limit,
        10
    );
    assert!(root.path().exists());
}

#[test]
fn parity_admin_history_purge_preserves_authority_and_invalidates_prior_review() {
    let (_root, context) = enrolled();
    let stale = prepare(&context, "history_configure", &json!({"limit":20}), &|| {
        Ok(())
    })
    .unwrap();
    let before = project::checkpoint(&context).unwrap();
    let plan = prepare(
        &context,
        "history_configure",
        &json!({"enabled":false,"limit":10,"purge":true}),
        &|| Ok(()),
    )
    .unwrap();
    plan.commit(&context, &|| Ok(())).unwrap();
    let after = project::checkpoint(&context).unwrap();
    assert!(!after.settings.history_enabled);
    assert_eq!(after.settings.history_limit, 10);
    assert_ne!(before.history_generation, after.history_generation);
    assert_eq!(before.policy_revision, after.policy_revision);
    assert!(matches!(
        stale.commit(&context, &|| Ok(())),
        Err(Error::StaleSnapshot)
    ));
    for limit in [0, 10001] {
        assert!(
            prepare(
                &context,
                "history_configure",
                &json!({"limit":limit}),
                &|| Ok(())
            )
            .is_err()
        );
    }
}

#[test]
fn registry_replacement_freezes_both_sources_preserves_default_and_refuses_stale_commit() {
    let (_root, context) = enrolled();
    let original = assert_fs::TempDir::new().unwrap();
    let replacement = assert_fs::TempDir::new().unwrap();
    for directory in [&original, &replacement] {
        directory
            .child("catalog.json")
            .write_str(&json!({"schema_version":1,"packs":[]}).to_string())
            .unwrap();
    }
    prepare(
        &context,
        "registry_add",
        &json!({"name":"acme","location":original.path()}),
        &|| Ok(()),
    )
    .unwrap()
    .commit(&context, &|| Ok(()))
    .unwrap();
    prepare(
        &context,
        "registry_default",
        &json!({"name":"acme"}),
        &|| Ok(()),
    )
    .unwrap()
    .commit(&context, &|| Ok(()))
    .unwrap();
    let before = project::checkpoint(&context).unwrap();
    let arguments = json!({"name":"acme","location":replacement.path()});
    let declined = prepare(&context, "registry_add", &arguments, &|| Ok(())).unwrap();
    let old = json!(before.settings.registries.sources["acme"]);
    let review = declined.review();
    assert_eq!(review["change"], "replace");
    assert_eq!(review["previous_source"], old);
    assert_ne!(review["source"]["identity"], old["identity"]);
    drop(declined);
    let unchanged = project::checkpoint(&context).unwrap();
    assert_eq!(unchanged.operator, before.operator);
    assert_eq!(unchanged.settings, before.settings);
    let plan = prepare(&context, "registry_add", &arguments, &|| Ok(())).unwrap();
    let stale = prepare(&context, "registry_add", &arguments, &|| Ok(())).unwrap();
    let expected = plan.review()["source"].clone();
    // Acceptance publishes the discovered source without fetching it again.
    replacement
        .child("catalog.json")
        .write_str("unavailable after review")
        .unwrap();
    let receipt = plan.commit(&context, &|| Ok(())).unwrap();
    assert_eq!(receipt["change"], "replace");
    let after = project::checkpoint(&context).unwrap();
    assert_eq!(json!(after.settings.registries.sources["acme"]), expected);
    assert_eq!(after.settings.registries.default.as_deref(), Some("acme"));
    assert_eq!(after.operator["installed"], before.operator["installed"]);
    // Registries are a setting in the policy files: they change the files,
    // never the policy.
    assert_eq!(after.policy_revision, before.policy_revision);
    assert!(stale.commit(&context, &|| Ok(())).is_err());
}

#[test]
fn parity_admin_project_registry_add_default_remove_share_exact_trust_review() {
    let (_root, context) = enrolled();
    let source = assert_fs::TempDir::new().unwrap();
    source
        .child("catalog.json")
        .write_str(&json!({"schema_version":1,"packs":[]}).to_string())
        .unwrap();
    let plan = prepare(
        &context,
        "registry_add",
        &json!({"name":"acme","location":source.path()}),
        &|| Ok(()),
    )
    .unwrap();
    assert!(
        !project::checkpoint(&context)
            .unwrap()
            .settings
            .registries
            .sources
            .contains_key("acme")
    );
    assert_eq!(plan.review()["scope"], "project");
    plan.commit(&context, &|| Ok(())).unwrap();
    prepare(
        &context,
        "registry_default",
        &json!({"name":"acme"}),
        &|| Ok(()),
    )
    .unwrap()
    .commit(&context, &|| Ok(()))
    .unwrap();
    assert_eq!(
        project::checkpoint(&context)
            .unwrap()
            .settings
            .registries
            .default
            .as_deref(),
        Some("acme")
    );
    prepare(
        &context,
        "registry_remove",
        &json!({"name":"acme"}),
        &|| Ok(()),
    )
    .unwrap()
    .commit(&context, &|| Ok(()))
    .unwrap();
    assert!(
        !project::checkpoint(&context)
            .unwrap()
            .settings
            .registries
            .sources
            .contains_key("acme")
    );
    assert!(
        prepare(
            &context,
            "registry_remove",
            &json!({"name":"main"}),
            &|| Ok(())
        )
        .is_err()
    );
}

#[test]
fn parity_admin_proposal_rejection_is_inactive_until_exact_review_commits() {
    let (_root, context) = enrolled();
    let proposal =
        review::tests::propose(&context, &review::tests::input("acme-reject"), &|| Ok(())).unwrap();
    let id = proposal["proposal_id"].as_str().unwrap();
    let plan = prepare(
        &context,
        "policy_reject",
        &json!({"proposal_id":id,"reason":"Keep current policy"}),
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(
        project::checkpoint(&context)
            .unwrap()
            .proposals
            .iter()
            .find(|p| p.id == id)
            .unwrap()
            .status,
        "pending"
    );
    assert_eq!(
        plan.commit(&context, &|| Ok(())).unwrap()["status"],
        "rejected"
    );
    assert!(
        prepare(
            &context,
            "policy_reject",
            &json!({"proposal_id":id}),
            &|| Ok(())
        )
        .is_err()
    );
}

#[test]
fn parity_admin_enrolled_setup_dry_run_and_removal_prepare_without_writing_agent_files() {
    let (root, context) = enrolled();
    let args = json!({"agents":["claude"],"dry_run":true});
    let plan = prepare(&context, "mcp_setup", &args, &|| Ok(())).unwrap();
    assert!(plan.dry_run());
    assert_eq!(plan.review()["dry_run"], true);
    plan.commit(&context, &|| Ok(())).unwrap();
    assert!(!root.path().join(".mcp.json").exists());
    let plan = prepare(
        &context,
        "mcp_setup",
        &json!({"agents":["claude"]}),
        &|| Ok(()),
    )
    .unwrap();
    plan.commit(&context, &|| Ok(())).unwrap();
    assert!(root.path().join(".mcp.json").exists());
    let plan = prepare(
        &context,
        "mcp_setup",
        &json!({"agents":["claude"],"remove":true}),
        &|| Ok(()),
    )
    .unwrap();
    plan.commit(&context, &|| Ok(())).unwrap();
    assert!(
        integrations::registration(&project::metadata(&project::checkpoint(&context).unwrap()))
            .unwrap()
            .is_none()
    );
    assert!(
        prepare(
            &context,
            "mcp_setup",
            &json!({"agents":["claude"],"scope":"user"}),
            &|| Ok(())
        )
        .is_err()
    );
}

#[test]
fn parity_admin_interrupted_same_project_setup_keeps_mcp_recovery() {
    let (root, context) = enrolled();
    let plan = prepare(
        &context,
        "mcp_setup",
        &json!({"agents":["claude"],"repair":true}),
        &|| Ok(()),
    )
    .unwrap();
    root.child(format!(".claude/.shield-{}.tmp", std::process::id()))
        .write_str("occupied")
        .unwrap();
    let receipt = plan.commit(&context, &|| Ok(())).unwrap();
    assert!(receipt["setup_error"].is_string());
    assert_eq!(receipt["repair_route"], "mcp_setup");
    assert_eq!(receipt["repair_arguments"], json!({"pending":"review"}));
    assert_eq!(
        receipt["pending_setup"]["cancel"],
        json!({"tool":"mcp_setup","arguments":{"pending":"cancel"}})
    );
    assert!(receipt["operator_recovery"].is_null());
}

#[test]
fn parity_admin_interrupted_cross_project_setup_hands_off_target_recovery() {
    use clap::Parser as _;
    for action in ["review", "cancel"] {
        let (source, context) = enrolled();
        let (target, target_context) = enrolled();
        let source_checkpoint = source.path().join(".shield/state/state.json");
        let before_source = std::fs::read(&source_checkpoint).unwrap();
        let before_policy = project::checkpoint(&target_context)
            .unwrap()
            .policy_revision;
        let plan = prepare(
            &context,
            "mcp_setup",
            &json!({
                "project":target.path(),"agents":["claude"],"repair":true
            }),
            &|| Ok(()),
        )
        .unwrap();
        // A real publication failure after recording the confirmed plan and
        // publishing .mcp.json: the hook writer cannot claim its temporary file.
        let occupied = target.child(format!(".claude/.shield-{}.tmp", std::process::id()));
        occupied
            .write_str("occupied by the interrupted writer")
            .unwrap();
        let receipt = plan.commit(&context, &|| Ok(())).unwrap();
        assert!(receipt["setup_error"].is_string(), "{receipt}");
        assert!(target.path().join(".mcp.json").exists());
        assert!(
            integrations::pending(&project::metadata(
                &project::checkpoint(&target_context).unwrap()
            ))
            .unwrap()
            .is_some()
        );
        assert_eq!(receipt["repair_route"], "operator_cli", "{receipt}");
        assert!(receipt["repair_arguments"].is_null());
        assert!(receipt["pending_setup"].is_null());
        assert_eq!(
            receipt["operator_recovery"]["project"],
            target_context.project_root
        );
        assert_eq!(
            receipt["operator_recovery"]["project_id"],
            target_context.project_id
        );
        let handoff = &receipt["operator_recovery"][action];
        assert_eq!(handoff["command"], "shield");
        assert_eq!(
            handoff["arguments"],
            json!([
                "--project",
                target_context.project_root,
                "mcp",
                "setup",
                "--pending",
                action
            ])
        );
        let mut argv = vec!["shield".to_owned()];
        argv.extend(
            handoff["arguments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap().to_owned()),
        );
        let cli = crate::cli::Cli::try_parse_from(argv).unwrap();
        assert_eq!(
            cli.project.as_deref(),
            Some(Path::new(&target_context.project_root))
        );
        assert_eq!(std::fs::read(&source_checkpoint).unwrap(), before_source);

        std::fs::remove_file(occupied.path()).unwrap();
        let recovery = integrations::recovery::prepare(
            target.path(),
            &project::metadata(&project::checkpoint(&target_context).unwrap()),
            if action == "review" {
                integrations::recovery::Action::Review
            } else {
                integrations::recovery::Action::Cancel
            },
        )
        .unwrap();
        recovery.commit(&target_context, &|| Ok(())).unwrap();
        let state = project::checkpoint(&target_context).unwrap();
        assert!(
            integrations::pending(&project::metadata(&state))
                .unwrap()
                .is_none()
        );
        assert_eq!(state.policy_revision, before_policy);
        assert_eq!(std::fs::read(&source_checkpoint).unwrap(), before_source);
    }
}

#[test]
fn parity_admin_explicit_project_repair_is_bound_to_caller_and_target() {
    let (source, context) = enrolled();
    let (target, target_context) = enrolled();
    let args = json!({"project":target.path(),"agents":["claude"],"repair":true});
    let preview = prepare(
        &context,
        "mcp_setup",
        &json!({"dry_run":true, "project":target.path(),"agents":["claude"],"repair":true}),
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(
        preview.public_review()["project"],
        target_context.project_root
    );
    assert!(!target.path().join(".mcp.json").exists());
    let plan = prepare(&context, "mcp_setup", &args, &|| Ok(())).unwrap();
    assert!(matches!(
        plan.commit(&target_context, &|| Ok(())),
        Err(Error::StaleSnapshot)
    ));
    let plan = prepare(&context, "mcp_setup", &args, &|| Ok(())).unwrap();
    plan.commit(&context, &|| Ok(())).unwrap();
    assert!(target.path().join(".mcp.json").exists());
    assert!(!source.path().join(".mcp.json").exists());
    assert_eq!(
        context.project_root,
        source.path().canonicalize().unwrap().to_str().unwrap()
    );
    for invalid in [
        json!({"project":target.path(),"agents":["claude"]}),
        json!({"project":target.path(),"agents":["claude"],"repair":true,"remove":true}),
        json!({"project":"relative","agents":["claude"],"repair":true}),
        json!({"project":target.path(),"repair":true}),
    ] {
        assert!(prepare(&context, "mcp_setup", &invalid, &|| Ok(())).is_err());
    }
    let plan = prepare(&context, "mcp_setup", &args, &|| Ok(())).unwrap();
    target
        .child(".mcp.json")
        .write_str("{\"changed\":true}\n")
        .unwrap();
    assert!(plan.commit(&context, &|| Ok(())).is_err());
    assert_eq!(
        std::fs::read_to_string(target.path().join(".mcp.json")).unwrap(),
        "{\"changed\":true}\n"
    );
    let absent = assert_fs::TempDir::new().unwrap();
    assert!(
        prepare(
            &context,
            "mcp_setup",
            &json!({"project":absent.path(),"agents":["claude"],"repair":true}),
            &|| Ok(())
        )
        .is_err()
    );
    assert!(
        prepare(
            &context,
            "history_configure",
            &json!({"project":target.path(),"limit":10}),
            &|| Ok(())
        )
        .is_err()
    );
}

// The Hub integration is not available on Windows.
#[cfg(unix)]
#[test]
fn parity_admin_hub_managed_hook_repair_preserves_publication_ownership() {
    let (root, context) = enrolled();
    root.child(".hub/config.yml")
        .write_str("schema_version: 1\n")
        .unwrap();
    prepare(
        &context,
        "mcp_setup",
        &json!({"agents":["hub"]}),
        &|| Ok(()),
    )
    .unwrap()
    .commit(&context, &|| Ok(()))
    .unwrap();
    let before = project::metadata(&project::checkpoint(&context).unwrap());
    let error = prepare(
        &context,
        "mcp_setup",
        &json!({"agents":["claude","codex"],"repair":true}),
        &|| Ok(()),
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("Hub setup"), "{error}");
    assert!(error.to_string().contains("repair_hooks"), "{error}");
    assert_eq!(
        project::metadata(&project::checkpoint(&context).unwrap()),
        before
    );
    assert!(!root.path().join(".codex/hooks.json").exists());
    assert!(!root.path().join(".claude/settings.local.json").exists());
}

/// Hub publishes the hooks, but the generated files are Shield's to repair: the
/// same call an agent makes for a direct installation must not send it to Hub.
#[cfg(unix)]
#[test]
fn hub_managed_repair_restores_drifted_shield_files_from_any_checkout() {
    let (_source, caller) = enrolled();
    for agents in [json!(["claude", "codex"]), json!(["hub"])] {
        for cross_project in [false, true] {
            let (root, context) = enrolled();
            root.child(".hub/config.yml")
                .write_str("schema_version: 1\n")
                .unwrap();
            prepare(
                &context,
                "mcp_setup",
                &json!({"agents":["hub"]}),
                &|| Ok(()),
            )
            .unwrap()
            .commit(&context, &|| Ok(()))
            .unwrap();
            let owned = root.path().join(integrations::host_definition::HUB.path);
            let expected = std::fs::read_to_string(&owned).unwrap();
            std::fs::remove_file(&owned).unwrap();

            let mut args = json!({"agents":agents,"repair":true});
            let context = if cross_project {
                args["project"] = json!(context.project_root);
                &caller
            } else {
                &context
            };
            let plan = prepare(context, "mcp_setup", &args, &|| Ok(())).unwrap();
            assert!(plan.needs_review());
            assert!(!owned.exists(), "preparation must not publish");
            plan.commit(context, &|| Ok(())).unwrap();
            assert_eq!(std::fs::read_to_string(&owned).unwrap(), expected);
            assert!(!root.path().join(".codex/hooks.json").exists());

            // Once Shield's files are current, only Hub has work left.
            let error = prepare(context, "mcp_setup", &args, &|| Ok(()))
                .err()
                .unwrap();
            assert!(error.to_string().contains("Hub setup"), "{error}");
        }
    }
    let error = prepare(
        &caller,
        "mcp_setup",
        &json!({"agents":["hub"],"repair":true}),
        &|| Ok(()),
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("does not manage"), "{error}");
}

#[test]
fn parity_admin_mcp_setup_dry_run_does_not_disclose_protected_credentials() {
    let (root, context) = enrolled();
    let sentinel = "acme-protected-credential-sentinel";
    let shared =
        json!({"mcpServers":{"acme":{"command":"acme","env":{"ACME_TOKEN":sentinel}}}}).to_string();
    let settings = json!({"env":{"ACME_TOKEN":sentinel}}).to_string();
    root.child(".mcp.json").write_str(&shared).unwrap();
    root.child(".claude/settings.json")
        .write_str(&settings)
        .unwrap();
    let args = json!({"agents":["claude"],"dry_run":true});
    let plan = prepare(&context, "mcp_setup", &args, &|| Ok(())).unwrap();
    assert!(plan.review().to_string().contains(sentinel));
    assert!(!plan.public_review().to_string().contains(sentinel));
    let connection = review::mcp::Connection::new("acme-preview".into());
    let response = review::mcp::call(&context, &connection, "mcp_setup", &args, &|| Ok(()));
    assert!(response["error"].is_null(), "{response}");
    assert!(!response.to_string().contains(sentinel));
    assert_eq!(
        std::fs::read_to_string(root.path().join(".mcp.json")).unwrap(),
        shared
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join(".claude/settings.json")).unwrap(),
        settings
    );
    assert!(
        response["data"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|file| file.get("before").is_none() && file.get("after").is_none())
    );
    assert!(response["data"].get("connections").is_none());
}

#[test]
fn administrative_review_operator_handoff_preserves_the_selected_repair() {
    use clap::Parser as _;
    let (root, context) = enrolled();
    let args = json!({"agents":["codex"],"repair":true,"project":root.path()});
    let unsummarized = json!({"operation":"set up agent integrations","connection_changes":[{
        "agent":"codex","id":"acme","change":"Update",
        "after":{"source":"local","settings":{"type":"stdio","command":"acme-private-launcher"}}
    }]});
    let refusal = review::operator::administrative_review(&unsummarized, &context.project_root)
        .form()
        .unwrap_err();
    let result = review::mcp::admin_form_error(&context, "mcp_setup", &args, &refusal.into());
    assert_eq!(
        result["error"]["code"],
        "confirmation_review_requires_details"
    );
    assert!(!result.to_string().contains("acme-private-launcher"));
    let handoff = &result["error"]["operator_action"];
    let command = std::iter::once(handoff["command"].as_str().unwrap()).chain(
        handoff["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap()),
    );
    let cli = crate::cli::Cli::try_parse_from(command).unwrap();
    assert_eq!(cli.project.as_deref(), Some(root.path()));
    let crate::cli::PublicCommand::Mcp(crate::cli::public::Mcp {
        command: crate::cli::public::McpCommand::Setup(setup),
    }) = cli.command
    else {
        panic!("registration repair route")
    };
    assert!(setup.repair);
    assert!(!setup.dry_run);
    assert_eq!(setup.agents, ["codex"]);
}
