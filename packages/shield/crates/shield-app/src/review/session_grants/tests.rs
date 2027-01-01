//! Session authorization through real protected storage, scopes and native matching.
use super::*;
mod maintenance;
mod reconsideration;

pub(crate) fn fixture() -> (assert_fs::TempDir, Context, String) {
    fixture_with_rules(None)
}

pub(crate) fn fixture_for_agent(agent: &str) -> (assert_fs::TempDir, Context, String) {
    let (root, mut context, reference) = fixture();
    if agent == "codex" {
        return (root, context, reference);
    }
    context.agent = Some(agent.into());
    if ["gemini", "agy"].contains(&agent) {
        store(&context)
            .unwrap()
            .update_checkpoint(&context, &|| Ok(()), |state| {
                state.operator["integration"]["agents"][agent] =
                    json!({"groups":{},"mcp":null,"settings":null});
                Ok(json!({}))
            })
            .unwrap();
    }
    context.surface = "hook".into();
    let mut receipt = json!({"code":"policy-allow","decision":"allow","disposition":"allowed"});
    handoff(&context, &mut receipt, None).unwrap();
    let reference = receipt["session_context"]["session_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    context.surface = "mcp".into();
    (root, context, reference)
}

fn fixture_with_rules(rules: Option<&str>) -> (assert_fs::TempDir, Context, String) {
    let root = assert_fs::TempDir::new().unwrap();
    let bundle = crate::configuration::Bundle::capture(
        if rules.is_some() {
            "schema_version: 1\npacks: []\nrules: rules.yml\n"
        } else {
            "schema_version: 1\npacks: []\n"
        },
        &[],
        rules,
    )
    .unwrap();
    let mut context = super::super::mcp::initialize_fixture(root.path(), &bundle);
    context.agent = Some("codex".into());
    context.session_id = Some("acme-session".into());
    context.source = "host".into();
    context.surface = "hook".into();
    store(&context).unwrap().update_checkpoint(&context,&||Ok(()),|state| {
        state.operator["integration"]=json!({"binary":"/fixture/shield","binary_digest":"a".repeat(64),"version":"0.20.0","entry":{},"agents":{},"ask_fallback":{},"box_definition":{"shared":"hooks:\n  - agents: [claude, codex]\n","local":"fixture"}});
        Ok(json!({}))
    }).unwrap();
    let mut receipt = json!({"code":"policy-allow","decision":"allow","disposition":"allowed"});
    handoff(
        &context,
        &mut receipt,
        Some(&json!({"command":"acme read"})),
    )
    .unwrap();
    let reference = receipt["session_context"]["session_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    context.surface = "mcp".into();
    context.connection_id = Some("acme-connection".into());
    (root, context, reference)
}

#[test]
fn explicit_mode_store_reclaims_abandoned_conversations() {
    use super::super::session_modes::{self, Mode};

    let (root, context, _) = fixture();
    std::fs::write(
        crate::layout::config_file(root.path()),
        "schema_version: 2\npacks: []\n",
    )
    .unwrap();
    let store = store(&context).unwrap();
    let key = session_key("codex", context.session_id.as_deref().unwrap());
    store
        .update_checkpoint(&context, &|| Ok(()), |state| {
            let mut abandoned = state.session_grants.contexts.remove(&key).unwrap();
            abandoned.created = super::super::clock::now_ms()? - RETAIN;
            for index in 0..256 {
                abandoned.session_id = format!("acme-abandoned-{index}");
                abandoned.reference = format!("session-abandoned-{index}");
                let key = session_key(&abandoned.agent, &abandoned.session_id);
                state
                    .session_grants
                    .contexts
                    .insert(key.clone(), abandoned.clone());
                state.session_grants.modes.insert(
                    key,
                    ModeRecord {
                        session: abandoned.clone(),
                        mode: Mode::DenyAsks,
                        revision: format!("session-mode-{index}"),
                    },
                );
            }
            Ok(Value::Null)
        })
        .unwrap();

    let reference = capture_reference(&context).unwrap().unwrap();
    let applied = session_modes::set(
        &context,
        &json!({"session_ref": reference, "mode": "deny-asks"}),
        false,
    )
    .unwrap();
    assert_eq!(applied["mode"], "deny-asks");
    let checkpoint = store.read_checkpoint().unwrap();
    assert_eq!(checkpoint.session_grants.modes.len(), 1);
    assert_eq!(checkpoint.session_grants.modes[&key].mode, Mode::DenyAsks);
}

#[test]
fn explicit_mode_is_valid_only_for_its_live_conversation_reference() {
    use super::super::session_modes::Mode;

    let (_root, context, _) = fixture();
    let mut state = store(&context).unwrap().read_checkpoint().unwrap();
    let session_id = context.session_id.as_deref().unwrap();
    let key = session_key("codex", session_id);
    let session = state.session_grants.contexts[&key].clone();
    state.session_grants.modes.insert(
        key.clone(),
        ModeRecord {
            session,
            mode: Mode::AllowAsks,
            revision: "session-mode-original".into(),
        },
    );
    let read_mode = |state: &State| {
        NativeSession::from_host(state, "codex", session_id, "fixture-base")
            .unwrap()
            .binding
            .mode()
    };
    assert_eq!(read_mode(&state), Mode::AllowAsks);
    state.session_grants.contexts.get_mut(&key).unwrap().created =
        super::super::clock::now_ms().unwrap() - RETAIN;
    assert_eq!(read_mode(&state), Mode::Default);

    // Capturing the same host ID after its reference expired starts a new binding.
    let session = state.session_grants.contexts.get_mut(&key).unwrap();
    session.created = super::super::clock::now_ms().unwrap();
    session.reference = "session-recaptured".into();
    assert_eq!(read_mode(&state), Mode::Default);
}

#[test]
fn native_session_check_ignores_advisory_reference_creation_while_enforcing_mode_and_grant_changes()
{
    use super::super::session_modes::{self, Mode};

    let (root, mut context, _) = fixture();
    std::fs::write(
        crate::layout::config_file(root.path()),
        "schema_version: 2\npacks: []\n",
    )
    .unwrap();
    let store = store(&context).unwrap();
    let base = super::super::files::plan_key(root.path()).unwrap();
    let session_id = "parallel-new-session";
    context.session_id = Some(session_id.into());
    let key = session_key("codex", session_id);

    let before = store.read_checkpoint().unwrap();
    assert!(!before.session_grants.contexts.contains_key(&key));
    let initial = NativeSession::from_host(&before, "codex", session_id, &base).unwrap();
    assert!(initial.reference.is_none());
    assert_eq!(initial.binding.mode(), Mode::Default);

    // A parallel hook creating the advisory conversation reference changes no
    // policy, grant or mode, so the earlier binding must stay valid.
    let mut hook = context.clone();
    hook.surface = "hook".into();
    let captured = capture_reference(&hook).unwrap().unwrap();
    let after_capture = store.read_checkpoint().unwrap();
    initial.binding.check(&after_capture, &base).unwrap();
    let reloaded = NativeSession::from_host(&after_capture, "codex", session_id, &base).unwrap();
    assert_eq!(reloaded.reference.as_deref(), Some(captured.as_str()));
    assert!(reloaded.binding == initial.binding);

    // A real session-mode transition invalidates the earlier binding.
    session_modes::set(
        &context,
        &json!({"session_ref": captured, "mode": "deny-asks"}),
        false,
    )
    .unwrap();
    let mut after_mode = store.read_checkpoint().unwrap();
    assert!(matches!(
        initial.binding.check(&after_mode, &base),
        Err(Error::StaleSnapshot)
    ));
    let with_mode = NativeSession::from_host(&after_mode, "codex", session_id, &base).unwrap();
    assert_eq!(with_mode.binding.mode(), Mode::DenyAsks);

    // Expiring or replacing the conversation reference that owns an active mode
    // still invalidates that mode binding.
    let mut expired = store.read_checkpoint().unwrap();
    expired
        .session_grants
        .contexts
        .get_mut(&key)
        .unwrap()
        .created = super::super::clock::now_ms().unwrap() - RETAIN;
    assert!(matches!(
        with_mode.binding.check(&expired, &base),
        Err(Error::StaleSnapshot)
    ));
    after_mode
        .session_grants
        .contexts
        .get_mut(&key)
        .unwrap()
        .reference = "session-recaptured".into();
    assert!(matches!(
        with_mode.binding.check(&after_mode, &base),
        Err(Error::StaleSnapshot)
    ));

    // Issuing a temporary session policy batch invalidates the earlier binding.
    let change = json!({"kind":"rule_add","rule":{"id":"session-web","decision":"allow",
        "conditions":{"domain":"web","action":"search","query":{"exact":"Acme"}}}});
    let proposed = propose(
        &context,
        &json!({"session_ref": captured, "change": change}),
    )
    .unwrap();
    apply(&context, &proposed["apply_arguments"], true).unwrap();
    let after_grant = store.read_checkpoint().unwrap();
    assert!(matches!(
        with_mode.binding.check(&after_grant, &base),
        Err(Error::StaleSnapshot)
    ));
}

fn scope() -> Value {
    json!([{"conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"options","prefix":["merge"],"flags":["--squash"],"values":[{"name":"--repo","match":{"exact":"github.example.com/acme/app"},"repeat":"forbid"},{"name":"--head","match":{"regex":"[a-f0-9]{40}"},"repeat":"forbid"}],"require_all":["--squash","--repo","--head"],"operands":{"min":1,"max":1,"match":{"regex":"[1-9][0-9]*"}}},"cwd":{"within":{"root":"project"}}}}])
}

#[test]
fn explicit_policy_retires_pending_reusable_grants_and_new_offers() {
    let (root, context, reference) = fixture();
    let offer = json!({"session_ref":reference,"idempotency_key":"fixture","scope":scope()});
    let pending = propose(&context, &offer).unwrap();
    let args = &pending["apply_arguments"];
    assert!(confirmation(&context, args).unwrap().is_some());
    std::fs::write(
        crate::layout::config_file(root.path()),
        "schema_version: 2\npacks: []\n",
    )
    .unwrap();
    assert!(matches!(propose(&context, &offer), Err(Error::Invalid(_))));
    assert!(matches!(
        confirmation(&context, args),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        apply(&context, args, true),
        Err(Error::Invalid(_))
    ));
    let record = show(&context, &json!({"proposal_id":pending["proposal_id"]})).unwrap();
    assert_eq!(record["proposal_status"], "pending");
    assert_eq!(record["apply_arguments"], Value::Null);
    assert_eq!(show(&context, &json!({})).unwrap()["supported"], true);
}

#[test]
fn explicit_session_policy_refuses_conflicting_batches_and_stale_or_foreign_acceptance() {
    let (root, context, reference) = fixture();
    let config = crate::layout::config_file(root.path());
    std::fs::write(&config, "schema_version: 2\npacks: []\n").unwrap();
    let change = json!({"kind":"rule_add","rule":{"id":"local-web","decision":"allow",
        "conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["docs.example.com"]}}}});
    let without_host = Context {
        session_id: None,
        ..context.clone()
    };
    assert!(propose(&without_host, &json!({"change":change})).is_err());
    for args in [
        json!({"change":change,"changes":[change]}),
        json!({"changes":[]}),
        json!({"change":change,"scope":scope()}),
        json!({"change":change,"override_denies":[]}),
        json!({"change":change,"duration_seconds":59}),
        json!({"changes":[change,change]}),
    ] {
        assert!(propose(&context, &args).is_err(), "{args}");
    }
    assert_eq!(show(&context, &json!({})).unwrap()["total"], 0);
    let proposed = propose(
        &without_host,
        &json!({"change":change,"session_ref":reference}),
    )
    .unwrap();
    let args = &proposed["apply_arguments"];
    let foreign = Context {
        session_id: Some("other-session".into()),
        ..context.clone()
    };
    assert!(confirmation(&foreign, args).is_err());
    assert!(apply(&foreign, args, true).is_err());
    assert!(
        apply(
            &context,
            &json!({"proposal_id":proposed["proposal_id"],"candidate_digest":"different"}),
            true
        )
        .is_err()
    );
    decline(&context, args).unwrap();
    assert!(apply(&context, args, true).is_err());
    assert_eq!(
        propose(&context, &json!({"change":change})).unwrap()["proposal_status"],
        "declined"
    );
    let new = json!({"kind":"rule_add","rule":{"id":"other-web","decision":"allow","conditions":{"domain":"web","action":"search","query":{"exact":"Acme"}}}});
    let proposal = propose(&context, &json!({"change":new})).unwrap();
    std::fs::write(
        &config,
        "schema_version: 2\npacks: []\naccess_paths: {read: [.] }\n",
    )
    .unwrap();
    assert!(matches!(
        apply(&context, &proposal["apply_arguments"], true),
        Err(Error::StaleSnapshot)
    ));
    assert_eq!(
        show(&context, &json!({"proposal_id":proposal["proposal_id"]})).unwrap()["proposal_status"],
        "stale"
    );
}

#[test]
fn explicit_session_policy_expiry_and_end_clear_effective_authority() {
    let (root, context, reference) = fixture();
    let root = root.path();
    std::fs::write(
        crate::layout::config_file(root),
        "schema_version: 2\npacks: []\n",
    )
    .unwrap();
    let change = json!({"kind":"rule_add","rule":{"id":"web-search","decision":"allow",
        "conditions":{"domain":"web","action":"search","query":{"exact":"Acme"}}}});
    let first = propose(&context, &json!({"change":change})).unwrap();
    let first_issued = apply(&context, &first["apply_arguments"], true).unwrap();
    let store = store(&context).unwrap();
    let mut state = store.read_checkpoint().unwrap();
    let base = crate::review::files::plan_key(root).unwrap();
    let key = hash(&json!(["codex", "acme-session"]));
    assert!(
        policy::check_slot(
            &state,
            &Authority::with_base(&state, Some(base.clone())),
            &key,
            first_issued["issued_at_ms"].as_u64().unwrap(),
            None,
        )
        .is_err()
    );
    let expiry = first_issued["expires_at_ms"].as_u64().unwrap();
    compact(&mut state, expiry);
    assert_eq!(
        state.session_grants.records[first["proposal_id"].as_str().unwrap()]
            .terminal_reason
            .as_deref(),
        Some("expired")
    );
    assert!(
        policy::check_slot(
            &state,
            &Authority::with_base(&state, Some(base)),
            &key,
            expiry,
            None,
        )
        .is_ok()
    );
    crate::review::proposal_lifecycle::end_session(root, "codex", "acme-session").unwrap();
    assert_eq!(
        show(&context, &json!({"grant_id":first_issued["grant_id"]})).unwrap()["grant_terminal_reason"],
        "session_ended"
    );
    assert!(propose(&context, &json!({"change":change,"session_ref":reference})).is_err());
}

#[test]
fn explicit_grant_inspection_requires_a_conversation_binding() {
    let (root, context, reference) = fixture();
    std::fs::write(
        crate::layout::config_file(root.path()),
        "schema_version: 2\npacks: []\n",
    )
    .unwrap();
    let change = json!({"kind":"rule_add","rule":{"id":"docs-search","decision":"allow",
        "conditions":{"domain":"web","action":"search","query":{"exact":"Acme"}}}});
    let offered = propose(&context, &json!({"change":change})).unwrap();
    let issued = apply(&context, &offered["apply_arguments"], true).unwrap();
    let unbound = Context {
        session_id: None,
        ..context.clone()
    };
    let other = Context {
        session_id: Some("other-session".into()),
        ..context.clone()
    };
    let operator = Context {
        surface: "cli".into(),
        ..unbound.clone()
    };
    let by_id = json!({"grant_id":issued["grant_id"]});

    for caller in [&unbound, &other] {
        assert_eq!(show(caller, &json!({})).unwrap()["total"], 0);
    }
    assert!(matches!(show(&other, &by_id), Err(Error::Missing)));
    // A caller without a conversation learns that, not that the grant is gone.
    assert!(matches!(
        show(&unbound, &by_id),
        Err(Error::Invalid(UNIDENTIFIED))
    ));
    let by_reference = json!({"session_ref":reference});
    for (caller, selection, binding) in [
        (&unbound, &json!({}), "unavailable"),
        (&unbound, &by_reference, "session_ref"),
        (&context, &json!({}), "host-reported"),
    ] {
        let shown = show(caller, selection).unwrap();
        assert_eq!(shown["session_binding"], binding, "{shown}");
        assert_eq!(
            shown["next_action"].is_null(),
            binding != "unavailable",
            "{shown}"
        );
    }
    assert!(show(&operator, &json!({})).unwrap()["next_action"].is_null());
    assert_eq!(
        show(&operator, &by_id).unwrap()["grant_id"],
        issued["grant_id"]
    );
    assert_eq!(
        show(&context, &by_id).unwrap()["grant_id"],
        issued["grant_id"]
    );
    let known_reference = json!({"session_ref":reference,"grant_id":issued["grant_id"]});
    assert_eq!(
        show(&unbound, &known_reference).unwrap()["grant_id"],
        issued["grant_id"]
    );
    assert!(matches!(
        show(&other, &known_reference),
        Err(Error::Missing)
    ));
}

#[test]
fn grant_inspection_tells_an_unknown_conversation_from_one_without_grants() {
    let (root, context, reference) = fixture();
    let unbound = Context {
        session_id: None,
        ..context.clone()
    };
    let known = json!({"session_ref":reference});
    let unknown = json!({"session_ref":"session-acme-unknown"});
    let assert_unknown = |selection: &Value| {
        let shown = show(&unbound, selection).unwrap();
        assert_eq!(shown["session_binding"], "unavailable", "{shown}");
        assert!(UNKNOWN_REFERENCE.ends_with(shown["next_action"].as_str().unwrap()));
    };
    for (version, lists_every_grant) in [(1, true), (2, false)] {
        std::fs::write(
            crate::layout::config_file(root.path()),
            format!("schema_version: {version}\npacks: []\n"),
        )
        .unwrap();
        // Legacy grants are listed to every caller, so nothing is missing.
        let listed = show(&unbound, &json!({})).unwrap();
        assert_eq!(
            listed["next_action"].is_null(),
            lists_every_grant,
            "{listed}"
        );
        let shown = show(&unbound, &known).unwrap();
        assert_eq!(shown["session_binding"], "session_ref", "{shown}");
        assert!(shown["next_action"].is_null(), "{shown}");
        assert_unknown(&unknown);
        assert!(matches!(
            show(
                &unbound,
                &json!({"session_ref":"session-acme-unknown","grant_id":"acme-grant"})
            ),
            Err(Error::Invalid(UNKNOWN_REFERENCE))
        ));
    }
    store(&context)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            for session in state.session_grants.contexts.values_mut() {
                session.created = 0;
            }
            Ok(json!({}))
        })
        .unwrap();
    assert_unknown(&known);
}

#[test]
fn an_identified_conversation_without_an_enrolled_agent_is_not_called_unidentified() {
    let (_root, context, _) = fixture();
    let unenrolled = Context {
        agent: Some("gemini".into()),
        ..context.clone()
    };
    assert!(matches!(
        policy_reference(&unenrolled, &json!({})),
        Err(Error::Invalid(UNRECORDED))
    ));
    let unidentified = Context {
        session_id: None,
        ..context
    };
    assert!(matches!(
        policy_reference(&unidentified, &json!({})),
        Err(Error::Invalid(UNIDENTIFIED))
    ));
}

#[test]
fn explicit_grant_survives_temporarily_unavailable_policy_files() {
    let (root, context, _) = fixture();
    let config = crate::layout::config_file(root.path());
    let valid = "schema_version: 2\npacks: []\n";
    std::fs::write(&config, valid).unwrap();
    let change = json!({"kind":"rule_add","rule":{"id":"docs-search","decision":"allow",
        "conditions":{"domain":"web","action":"search","query":{"exact":"Acme"}}}});
    let offered = propose(&context, &json!({"change":change})).unwrap();
    let issued = apply(&context, &offered["apply_arguments"], true).unwrap();
    let by_id = json!({"grant_id":issued["grant_id"]});
    let store = store(&context).unwrap();

    std::fs::write(&config, "schema_version: [\n").unwrap();
    assert_eq!(show(&context, &by_id).unwrap()["grant_status"], "suspended");
    store
        .update_authorization(&context, |_| Ok(Value::Null))
        .unwrap();

    std::fs::write(&config, valid).unwrap();
    assert_eq!(show(&context, &by_id).unwrap()["grant_status"], "active");

    std::fs::write(
        &config,
        "schema_version: 2\npacks: []\naccess_paths: {read: [.] }\n",
    )
    .unwrap();
    store
        .update_authorization(&context, |_| Ok(Value::Null))
        .unwrap();
    std::fs::write(&config, valid).unwrap();
    assert_eq!(
        show(&context, &by_id).unwrap()["grant_terminal_reason"],
        "stale"
    );
}

/// An unreadable policy file makes a pending proposal `unavailable` only for
/// the moment; its guidance keeps the approval route, which rechecks policy.
#[test]
fn unreadable_policy_keeps_a_pending_proposal_approvable() {
    let (root, context, _) = fixture();
    let config = crate::layout::config_file(root.path());
    std::fs::write(&config, "schema_version: 2\npacks: []\n").unwrap();
    let change = json!({"kind":"rule_add","rule":{"id":"docs-search","decision":"allow",
        "conditions":{"domain":"web","action":"search","query":{"exact":"Acme"}}}});
    let offered = propose(&context, &json!({"change":change})).unwrap();
    // The first proposal has no stored batch to take its policy base from.
    assert_eq!(offered["proposal_status"], "pending", "{offered}");
    let next = offered["next_action"].as_str().unwrap();
    assert!(next.contains("session_grant_approve"), "{next}");
    assert!(!next.contains("could not read"), "{next}");
    std::fs::write(&config, "schema_version: [\n").unwrap();
    // A view that captures its own authority finds the policy unreadable.
    let state = store(&context).unwrap().read_checkpoint().unwrap();
    let row = &state.session_grants.records[offered["proposal_id"].as_str().unwrap()];
    let shown = view::public(row, &state, super::super::clock::now_ms().unwrap());
    assert_eq!(shown["proposal_status"], "unavailable", "{shown}");
    assert_eq!(shown["apply_arguments"], offered["apply_arguments"]);
    let next = shown["next_action"].as_str().unwrap();
    assert!(next.contains("could not read the policy files"), "{next}");
    assert!(next.contains("session_grant_approve rechecks"), "{next}");
}

#[test]
fn legacy_session_end_keeps_the_reference_for_resume() {
    let (root, context, reference) = fixture();
    let declined = proposal(&context, &reference);
    decline(&context, &declined["apply_arguments"]).unwrap();
    crate::review::proposal_lifecycle::end_session(root.path(), "codex", "acme-session").unwrap();

    assert_eq!(
        conversation(&context, &reference).unwrap(),
        ("codex".into(), "acme-session".into())
    );
    let reconsidered = reconsider(
        &context,
        &json!({
            "proposal_id":declined["proposal_id"], "candidate_digest":declined["candidate_digest"],
            "idempotency_key":"resume-declined"
        }),
    )
    .unwrap();
    assert_eq!(reconsidered["session_ref"], reference);
}

fn proposal(context: &Context, reference: &str) -> Value {
    propose(
        context,
        &json!({"session_ref":reference,"idempotency_key":"batch-1","scope":scope()}),
    )
    .unwrap()
}

fn receipt(context: &Context, arguments: Vec<String>) -> Value {
    let arguments = Value::Array(arguments.into_iter().map(Value::String).collect());
    let state = store(context).unwrap().read_checkpoint().unwrap();
    json!({"identity":{"activation_id":state.policy_revision,"policy_revision":state.policy_revision},
        "code":"approval-required","decision":"ask","disposition":"approval_required",
        "_observation":{"evaluation":{"evaluation":{"matches":[]}}},
        "_shell_analysis":{"coverage":"single-literal-invocation","operations":[{"source_unit":0,"span":{"start":0,"end":10},"coverage":"literal-argv","decision":"ask","request":{"executable":"acme","arguments":arguments,"cwd":context.project_root,"project":context.project_root},"evaluation":{"decision":"ask","evaluation":{"matches":[]}}}]}})
}
fn arguments(pr: &str) -> Vec<String> {
    [
        "merge",
        pr,
        "--repo",
        "github.example.com/acme/app",
        "--squash",
        "--head",
        &"a".repeat(40),
    ]
    .map(str::to_owned)
    .to_vec()
}

#[test]
fn repeated_exact_git_grants_reuse_preparation_without_subprocesses() {
    use clap::Parser as _;
    let (root, context, reference) = fixture();
    let initialized = crate::test_support::git()
        .args(["init", "-q"])
        .current_dir(root.path())
        .output()
        .unwrap();
    assert!(initialized.status.success());
    let args = json!({"session_ref":reference,"idempotency_key":"git-repeat",
        "scope":[{"conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["merge","HEAD"]},"cwd":{"exact":{"root":"project"}}}}]});
    let logs = assert_fs::TempDir::new().unwrap();
    let cli = crate::cli::Cli::parse_from([
        "shield",
        "--debug-log-dir",
        logs.path().to_str().unwrap(),
        "status",
    ]);
    let log = std::sync::Arc::new(crate::diagnostics::Log::open(&cli));
    let trace = log.request("command", "git-grant", None, None).unwrap();
    let scope = trace.enter();
    let first = propose(&context, &args).unwrap();
    assert!(trace.recorded_count("git.inspection_processes") > 0);
    drop(scope);
    trace.finish("success");
    for key in ["git-repeat", "git-equivalent"] {
        let mut repeated_args = args.clone();
        repeated_args["idempotency_key"] = json!(key);
        let trace = log.request("command", "git-grant", None, None).unwrap();
        let scope = trace.enter();
        let repeated = propose(&context, &repeated_args).unwrap();
        assert_eq!(repeated["proposal_id"], first["proposal_id"]);
        assert_eq!(repeated["scope_checks"], first["scope_checks"]);
        assert_eq!(trace.recorded_count("session_grants.git_preparations"), 0);
        assert_eq!(trace.recorded_count("git.inspection_processes"), 0);
        drop(scope);
        trace.finish("success");
    }
}

#[test]
fn exact_git_grants_expose_protected_file_checks_before_approval() {
    let (_root, context, reference) = fixture();
    let selectors: Vec<_> = ["status", "pull"]
        .into_iter()
        .map(|command| json!({
            "conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":[command]},
                "cwd":{"exact":{"root":"project"}}}
        }))
        .collect();
    let proposed = propose(
        &context,
        &json!({"session_ref":reference,"idempotency_key":"git-preparation","scope":selectors}),
    )
    .unwrap();
    assert_eq!(
        proposed["scope_checks"][0]["status"], "clear_at_preparation",
        "{proposed}"
    );
    assert_eq!(proposed["scope_checks"][1]["alternative"], 2);
    assert_eq!(
        proposed["scope_checks"][1]["status"],
        "one_time_approval_required"
    );
    assert!(
        proposed["review"]
            .as_str()
            .unwrap()
            .contains("request_approve")
    );
    let question = confirmation(&context, &proposed["apply_arguments"])
        .unwrap()
        .unwrap();
    assert!(question.contains("cannot cover it"));
    let state = store(&context).unwrap().read_checkpoint().unwrap();
    let row = state
        .session_grants
        .records
        .get(proposed["proposal_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(row.digest(), proposed["candidate_digest"]);
    assert_eq!(
        show(&context, &json!({"proposal_id":row.id})).unwrap()["scope_checks"],
        proposed["scope_checks"]
    );
}

#[test]
fn a_copied_session_grant_serves_the_same_conversation_and_each_folder_revokes_its_own() {
    let (original, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    let granted = apply(&context, &proposed["apply_arguments"], true).unwrap();
    let before = std::fs::read(original.path().join(".shield/state/state.json")).unwrap();
    let copy = assert_fs::TempDir::new().unwrap();
    crate::test_support::copy_fixture_directory(original.path(), copy.path());
    let opened = super::super::open(copy.path()).unwrap();
    let mut child = context.clone();
    child.project_id = opened.project_id;
    child.project_root = opened.project_root;
    assert_eq!(child.project_id, context.project_id);
    // Session grants are keyed by the host conversation, which a copy shares.
    let mut request = receipt(&child, arguments("42"));
    handoff(&child, &mut request, Some(&json!({"command":"acme merge"}))).unwrap();
    assert_eq!(
        request["authorization"]["grants"][0]["grant_id"],
        granted["grant_id"]
    );
    revoke(&child, &json!({"grant_id":granted["grant_id"]}), false).unwrap();
    let mut revoked = receipt(&child, arguments("42"));
    handoff(&child, &mut revoked, Some(&json!({"command":"acme merge"}))).unwrap();
    assert!(revoked["authorization"].is_null());
    // Revoking in the copy changes only the copy's state.
    assert_eq!(
        std::fs::read(original.path().join(".shield/state/state.json")).unwrap(),
        before
    );
    let mut request = receipt(&context, arguments("42"));
    handoff(
        &context,
        &mut request,
        Some(&json!({"command":"acme merge"})),
    )
    .unwrap();
    assert_eq!(
        request["authorization"]["grants"][0]["grant_id"],
        granted["grant_id"]
    );
    assert_eq!(request["disposition"], "allowed");
}

#[test]
fn session_grants_runtime_controls_do_not_disable_matching() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    apply(&context, &proposed["apply_arguments"], true).unwrap();
    for field in [
        "timeout",
        "timeout_ms",
        "yield_time_ms",
        "max_output_tokens",
    ] {
        let mut input = json!({"command":"acme merge"});
        input[field] = json!(1000);
        let mut request = receipt(&context, arguments("42"));
        handoff(&context, &mut request, Some(&input)).unwrap();
        assert_eq!(
            request["authorization"]["kind"], "session_grant",
            "{field}: {request}"
        );
    }
    for (field, value) in [
        ("env", json!({"ACME":"other"})),
        ("shell", json!("other-shell")),
        ("run_in_background", json!(true)),
        ("login", json!(true)),
        ("tty", json!(true)),
        ("sandbox_permissions", json!("require_escalated")),
    ] {
        let mut input = json!({"command":"acme merge"});
        input[field] = value;
        let mut request = receipt(&context, arguments("42"));
        handoff(&context, &mut request, Some(&input)).unwrap();
        assert!(request["authorization"].is_null());
    }
}

#[test]
fn session_grants_reject_open_operand_grammars() {
    let (_root, context, reference) = fixture();
    for arguments in [
        json!({"kind":"options","prefix":["push"],"operands":true}),
        json!({"kind":"options","prefix":["push"],"parse":"stop_at_operand","operands":{"match":{"regex":".*"},"min":0,"max":3}}),
    ] {
        assert!(
            propose(
                &context,
                &json!({"session_ref":reference,"idempotency_key":"open",
            "scope":[{"conditions":{"domain":"argv","executable":"git","arguments":arguments,
                "cwd":{"within":{"root":"project"}}}}]})
            )
            .is_err()
        );
    }
}

#[test]
fn session_capture_is_best_effort_and_existing_context_needs_no_lock() {
    let (root, mut context, reference) = fixture();
    context.surface = "hook".into();
    let mut blocked = receipt(&context, arguments("42"));
    let lock = root.path().join(".shield/state/state.lock");
    std::fs::write(&lock, "fixture writer").unwrap();
    let mut allowed = json!({"code":"policy-allow","decision":"allow","disposition":"allowed"});
    handoff(&context, &mut allowed, None).unwrap();
    assert_eq!(allowed["session_context"]["session_ref"], reference);
    let mut fresh = context.clone();
    fresh.session_id = Some("new-session".into());
    let mut uncaptured = json!({"code":"policy-allow","decision":"allow","disposition":"allowed"});
    handoff(&fresh, &mut uncaptured, None).unwrap();
    assert!(uncaptured["session_context"].is_null());
    assert_eq!(uncaptured["disposition"], "allowed");
    assert!(
        handoff(
            &context,
            &mut blocked,
            Some(&json!({"command":"acme merge"}))
        )
        .is_err()
    );
    assert!(blocked["authorization"].is_null());
    assert_eq!(blocked["decision"], "ask");
    std::fs::remove_file(lock).unwrap();
}

#[test]
fn fresh_session_context_capture_does_not_prepare_policy_or_issue_authorization() {
    let rules = crate::policy::rules::document(&[]).unwrap().to_string();
    let (root, mut context, _) = fixture_with_rules(Some(&rules));
    context.surface = "hook".into();
    context.session_id = Some("acme-fresh-conversation".into());
    // The request was already decided. Advisory context capture must neither
    // reload policy artifacts nor hold the writer while preparing them.
    std::fs::remove_file(root.path().join(".shield/rules.yml")).unwrap();
    let mut allowed = json!({"code":"policy-allow","decision":"allow","disposition":"allowed"});
    handoff(&context, &mut allowed, None).unwrap();
    assert!(
        allowed["session_context"]["session_ref"].is_string(),
        "{allowed}"
    );
    assert_eq!(allowed["decision"], "allow");
    assert!(allowed["authorization"].is_null());
    let checkpoint = store(&context).unwrap().read_checkpoint().unwrap();
    assert!(checkpoint.session_grants.records.is_empty());
}

#[test]
fn operator_can_prepare_a_recorded_session_without_impersonating_the_agent() {
    let (_root, context, reference) = fixture();
    let mut operator = context.clone();
    operator.surface = "cli".into();
    operator.agent = None;
    operator.session_id = None;
    let prepared = proposal(&operator, &reference);
    assert_eq!(prepared["target"]["agent"], "codex");
    assert!(prepared["grant_id"].is_null());
    assert!(matches!(
        apply(&operator, &prepared["apply_arguments"], false),
        Err(Error::ApprovalRequired)
    ));
    let mut foreign = context.clone();
    foreign.agent = Some("claude-code".into());
    assert!(matches!(
        propose(
            &foreign,
            &json!({"session_ref":reference,"idempotency_key":"foreign","scope":scope()})
        ),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn reusable_grant_requires_confirmation_and_covers_only_closed_family() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    let args = &proposed["apply_arguments"];
    assert!(matches!(
        apply(&context, args, false),
        Err(Error::ApprovalRequired)
    ));
    let question = confirmation(&context, args).unwrap().unwrap();
    assert!(
        question.contains("Unlimited matching uses")
            && question.contains("github.example.com/acme/app")
    );
    let granted = apply(&context, args, true).unwrap();
    for pr in ["42", "43", "42"] {
        let mut request = receipt(&context, arguments(pr));
        handoff(
            &context,
            &mut request,
            Some(&json!({"command":"acme merge"})),
        )
        .unwrap();
        assert_eq!(request["disposition"], "allowed", "{request}");
        assert_eq!(request["decision"], "ask");
        assert_eq!(request["authorization"]["kind"], "session_grant");
    }
    for arguments in [
        arguments("x"),
        vec!["merge".into()],
        {
            let mut args = arguments("42");
            args.push("--admin".into());
            args
        },
        {
            let mut args = arguments("42");
            args[3] = "github.example.com/acme/other".into();
            args
        },
    ] {
        let mut request = receipt(&context, arguments);
        handoff(
            &context,
            &mut request,
            Some(&json!({"command":"acme merge"})),
        )
        .unwrap();
        assert_eq!(request["disposition"], "approval_required", "{request}");
    }
    assert_eq!(
        apply(&context, args, true).unwrap()["expires_at_ms"],
        granted["expires_at_ms"]
    );
    assert!(confirmation(&context, args).unwrap().is_none());
}

#[test]
fn revocation_replay_and_decline_never_restore_authority() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    let args = &proposed["apply_arguments"];
    let granted = apply(&context, args, true).unwrap();
    revoke(&context, &json!({"grant_id":granted["grant_id"]}), false).unwrap();
    assert_eq!(
        apply(&context, args, true).unwrap()["grant_status"],
        "revoked"
    );
    let mut request = receipt(&context, arguments("42"));
    handoff(
        &context,
        &mut request,
        Some(&json!({"command":"acme merge"})),
    )
    .unwrap();
    assert_eq!(request["disposition"], "approval_required");
    let proposed = propose(
        &context,
        &json!({"session_ref":reference,"idempotency_key":"batch-2","scope":scope()}),
    )
    .unwrap();
    decline(&context, &proposed["apply_arguments"]).unwrap();
    assert!(matches!(
        apply(&context, &proposed["apply_arguments"], true),
        Err(Error::StaleSnapshot)
    ));
}

#[test]
fn session_isolation_execution_options_and_compound_requests_keep_boundaries() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    apply(&context, &proposed["apply_arguments"], true).unwrap();
    let mut foreign = context.clone();
    foreign.session_id = Some("other-session".into());
    let mut request = receipt(&context, arguments("42"));
    handoff(
        &foreign,
        &mut request,
        Some(&json!({"command":"acme merge"})),
    )
    .unwrap();
    assert_eq!(request["disposition"], "approval_required");
    let mut request = receipt(&context, arguments("42"));
    handoff(
        &context,
        &mut request,
        Some(&json!({"command":"acme merge","run_in_background":true})),
    )
    .unwrap();
    assert_eq!(request["disposition"], "approval_required");
    let mut request = receipt(&context, arguments("42"));
    request["_shell_analysis"]["coverage"] = json!("structured-literal-operations");
    let extra = json!({"coverage":"literal-argv","decision":"ask","request":{"executable":"acme","arguments":["delete"],"cwd":context.project_root,"project":context.project_root},"evaluation":{"decision":"ask","evaluation":{"matches":[]}}});
    request["_shell_analysis"]["operations"]
        .as_array_mut()
        .unwrap()
        .push(extra);
    handoff(
        &context,
        &mut request,
        Some(&json!({"command":"acme merge && acme delete"})),
    )
    .unwrap();
    assert_eq!(request["disposition"], "approval_required");
}

#[test]
fn idempotency_scope_validation_and_foreign_revocation_are_enforced() {
    let (_root, context, reference) = fixture();
    let first = proposal(&context, &reference);
    assert_eq!(
        proposal(&context, &reference)["proposal_id"],
        first["proposal_id"]
    );
    assert!(propose(&context,&json!({"session_ref":reference,"idempotency_key":"batch-1","duration_seconds":60,"scope":scope()})).is_err());
    let mut bad = scope();
    bad[0]["conditions"]["arguments"] = json!({"kind":"any"});
    assert!(scope::prepare(&bad).is_err());
    let mut bad = scope();
    bad[0]["conditions"]["cwd"] = json!({"within":{"root":"absolute","path":"/"}});
    assert!(scope::prepare(&bad).is_err());
    let mut other = context.clone();
    other.connection_id = Some("other-connection".into());
    other.session_id = None;
    assert!(revoke(&other, &json!({"proposal_id":first["proposal_id"]}), false).is_err());
    other.session_id = Some("foreign-session".into());
    assert!(
        propose(
            &other,
            &json!({"session_ref":reference,"idempotency_key":"foreign","scope":scope()})
        )
        .is_err()
    );
    assert!(propose(&context,&json!({"session_ref":reference,"session_id":"invented","idempotency_key":"raw","scope":scope()})).is_err());
}

#[test]
fn pinned_build_requires_matching_bytes_arguments_and_cwd() {
    let (root, context, _) = fixture();
    let path = root.path().canonicalize().unwrap().join("acme");
    std::fs::write(&path, "approved").unwrap();
    let mut request = crate::policy::Request {
        executable: path.to_str().unwrap().into(),
        arguments: vec!["disconnect".into(), "device-1".into(), "/tmp/run-1".into()],
        cwd: context.project_root.clone(),
        project: context.project_root.clone(),
    };
    let selectors = json!([{
        "executable_blake3":blake3::hash(b"approved").to_hex().to_string(),
        "conditions":{"domain":"argv","executable":request.executable,
            "arguments":{"kind":"exact","values":request.arguments},
            "cwd":{"exact":{"root":"project"}}}
    }]);
    let prepared = scope::prepare(&selectors).unwrap();
    let matches = |r: &crate::policy::Request| scope::matches(&prepared, r, &[]).unwrap();
    assert!(matches(&request));
    for index in 0..3 {
        let old = std::mem::replace(&mut request.arguments[index], "changed".into());
        assert!(!matches(&request));
        request.arguments[index] = old;
    }
    request.cwd.push_str("/other");
    assert!(!matches(&request));
    request.cwd = context.project_root;
    std::fs::write(&path, "replaced").unwrap();
    assert!(!matches(&request));
}

#[test]
fn scope_alternatives_are_independent_and_long_option_abbreviations_are_refused() {
    let (_root, context, _reference) = fixture();
    let mut alternatives = scope();
    alternatives[0]["requirements"] = json!({"cwd":{"exact":{"root":"project","path":"other"}}});
    alternatives
        .as_array_mut()
        .unwrap()
        .push(scope()[0].clone());
    let request = crate::policy::Request {
        executable: "acme".into(),
        arguments: arguments("42"),
        cwd: context.project_root.clone(),
        project: context.project_root.clone(),
    };
    assert!(scope::matches(&scope::prepare(&alternatives).unwrap(), &request, &[]).unwrap());
    let mut invalid = scope();
    invalid[0]["conditions"]["arguments"]["long_abbreviations"] = json!(true);
    assert!(scope::prepare(&invalid).is_err());
    let mut explicit = scope();
    explicit[0]["conditions"]["arguments"]["unknown_options"] = json!("refuse");
    assert!(scope::prepare(&explicit).is_ok());
}

#[test]
fn session_grants_bounded_history_keeps_grant_links_and_marks_missing_details() {
    let authorization = json!({"kind":"session_grant","grants":[{"grant_id":"session-grant-acme-1","approval_id":"approval-acme-2","operation_refs":(0..256).map(|i|format!("shell:0:{i}-{}",i+1)).collect::<Vec<_>>(),"override_denies":[]}]});
    let event = json!({"kind":"decision","details":{"authorization":authorization,"evaluation":{"decision":"ask","reason":"x".repeat(12_000)},"disposition":"allowed"}});
    let bounded = super::super::storage::history::bound_event(event);
    assert!(crate::json::fits(&bounded, 8192));
    assert_eq!(bounded["details"]["authorization"]["kind"], "session_grant");
    assert_eq!(
        bounded["details"]["authorization"]["grants"][0]["grant_id"],
        "session-grant-acme-1"
    );
    assert_eq!(bounded["truncated"], true);
}

#[test]
fn published_mcp_catalog_admits_the_session_workflow() {
    let (_root, context, reference) = fixture();
    let catalog = crate::mcp::catalog(Some("codex")).unwrap();
    assert!(catalog.get("session_grant_apply").is_none());
    for name in [
        "session_grant_show",
        "session_grant_propose",
        "session_grant_reconsider",
        "session_grant_approve",
        "session_grant_revoke",
    ] {
        assert!(catalog.get(name).is_some(), "{name}");
    }
    let connection = super::super::mcp::Connection::enrolled(&context).unwrap();
    let proposed = super::super::mcp::call_with_confirmation(
        &context,
        &connection,
        "session_grant_propose",
        &json!({"session_ref":reference,"idempotency_key":"wire-1","scope":scope()}),
        &|| Ok(()),
        false,
    );
    assert!(proposed["error"].is_null(), "{proposed}");
    let denied = super::super::mcp::call_with_confirmation(
        &context,
        &connection,
        "session_grant_approve",
        &proposed["data"]["apply_arguments"],
        &|| Ok(()),
        false,
    );
    assert_eq!(denied["error"]["code"], "operator_review_required");
}

#[test]
fn session_grants_do_not_cross_a_nested_review_enrollment_without_config() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    apply(&context, &proposed["apply_arguments"], true).unwrap();
    let child = Path::new(&context.project_root).join("child");
    std::fs::create_dir_all(child.join(".shield/state")).unwrap();
    let mut request = receipt(&context, arguments("42"));
    request["_shell_analysis"]["operations"][0]["request"]["cwd"] = json!(child);
    handoff(
        &context,
        &mut request,
        Some(&json!({"command":"acme merge"})),
    )
    .unwrap();
    assert!(request["authorization"].is_null());
}

#[test]
fn native_hooks_reuse_session_grants_for_both_hosts_and_permission_request() {
    // Codex runs PowerShell on Windows, where `acme` is outside the literal
    // native allowlist; Claude exercises the same grant there.
    let agents: &[&str] = if cfg!(windows) {
        &["claude"]
    } else {
        &["codex", "claude"]
    };
    for &agent in agents {
        let (_root, mut context, reference) = fixture();
        let reference = if agent == "claude" {
            context.agent = Some(agent.into());
            let mut value = json!({"code":"policy-allow"});
            handoff(&context, &mut value, None).unwrap();
            value["session_context"]["session_ref"]
                .as_str()
                .unwrap()
                .to_owned()
        } else {
            reference
        };
        let proposed = proposal(&context, &reference);
        apply(&context, &proposed["apply_arguments"], true).unwrap();
        for (event, name) in [
            (crate::agents::Event::Before, "PreToolUse"),
            (crate::agents::Event::Permission, "PermissionRequest"),
        ] {
            if agent == "claude" && event == crate::agents::Event::Permission {
                continue;
            }
            let command = format!(
                "acme merge 42 --repo github.example.com/acme/app --squash --head {}",
                "a".repeat(40)
            );
            // Exercise vendor argument shapes through normalization and policy,
            // rather than feeding an already-normalized handoff receipt.
            let input = if agent == "claude" {
                json!({"command":command,"description":"Merge the reviewed Acme change","timeout":120_000})
            } else {
                json!({"command":command,"workdir":context.project_root,"description":"Merge the reviewed Acme change",
                    "timeout_ms":120_000,"yield_time_ms":1000,"max_output_tokens":2000})
            };
            let host = json!({"hook_event_name":name,"tool_name":"Bash","tool_use_id":"acme-call","session_id":"acme-session","cwd":context.project_root,
                "tool_input":input});
            let reply = crate::agents::translate_event(
                Path::new(&context.project_root),
                crate::agents::find(agent).unwrap(),
                &serde_json::to_vec(&host).unwrap(),
                event,
                &crate::diagnostics::Log::disabled(),
            );
            if agent == "codex" && event == crate::agents::Event::Permission {
                assert_eq!(
                    reply["hookSpecificOutput"]["decision"]["behavior"], "allow",
                    "{reply}"
                );
            } else if agent == "codex" {
                assert!(reply.to_string().contains("session grant"), "{reply}");
                assert!(
                    reply["hookSpecificOutput"]["permissionDecision"].is_null(),
                    "{reply}"
                );
            } else {
                assert_eq!(
                    reply["hookSpecificOutput"]["permissionDecision"], "allow",
                    "{reply}"
                );
            }
        }
        let history = super::super::history::inspect(
            &context,
            &super::super::history::Query {
                authorization_kind: Some("session_grant"),
                ..Default::default()
            },
        )
        .unwrap();
        let entries = history["entries"].as_array().unwrap();
        assert!(
            !entries.is_empty(),
            "{history}; unfiltered: {}",
            super::super::history::inspect(&context, &super::super::history::Query::default())
                .unwrap()
        );
        for entry in entries {
            assert_eq!(entry["approved"], false);
            assert_eq!(entry["evaluation"]["decision"], "ask");
            assert_eq!(
                entry["authorization"]["grants"][0]["grant_id"],
                apply(&context, &proposed["apply_arguments"], true).unwrap()["grant_id"]
            );
        }
    }
}

#[test]
fn registration_changes_permanently_invalidate_grants() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    apply(&context, &proposed["apply_arguments"], true).unwrap();
    let original = store(&context).unwrap().read_checkpoint().unwrap();
    store(&context)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            state.operator["integration"]["binary"] = json!("/fixture/replaced-shield");
            Ok(json!({}))
        })
        .unwrap();
    store(&context)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            state.policy_revision = original.policy_revision.clone();
            state.operator = original.operator.clone();
            Ok(json!({}))
        })
        .unwrap();
    let value = show(&context, &json!({"proposal_id":proposed["proposal_id"]})).unwrap();
    assert_eq!(value["grant_status"], "stale", "{value}");
}

#[test]
fn pack_deny_references_bind_registry_identity_rather_than_display_alias() {
    let reference = json!({"rule_ref":{"scope":"pack","pack_selector":"acme-selector","rule_id":"merge"},"branch":"met","rule_digest":"a".repeat(64)});
    let rules = json!({"rules":[{"rule_ref":reference["rule_ref"],"source":{"id":"acme/git","source_identity":"registry-identity","source_alias":"friendly"},"decision":"deny","rule_digest":reference["rule_digest"],"reason":"Review merges."}]});
    let evidence = scope::overrides(&json!([reference]), &rules).unwrap();
    let decision = |source| json!({"matches":[{"source":source,"rule_id":"merge","decision":"deny","branch":"met","applied":true}]});
    assert!(scope::covered_denies(
        &evidence,
        &decision("registry-identity/acme/git")
    ));
    assert!(!scope::covered_denies(
        &evidence,
        &decision("friendly/acme/git")
    ));
}

#[test]
fn equivalent_offers_do_not_duplicate_forms_or_reopen_declines() {
    let (_root, context, reference) = fixture();
    let first = proposal(&context, &reference);
    let args = json!({"session_ref":reference,"idempotency_key":"another-key","scope":scope()});
    assert_eq!(
        propose(&context, &args).unwrap()["proposal_id"],
        first["proposal_id"]
    );
    decline(&context, &first["apply_arguments"]).unwrap();
    assert_eq!(
        propose(&context, &args).unwrap()["proposal_status"],
        "declined"
    );
}

#[test]
fn grants_do_not_depend_on_optional_history() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    apply(&context, &proposed["apply_arguments"], true).unwrap();
    crate::review::settings::history_fixture(&context, false);
    store(&context)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            state.events.clear();
            Ok(json!({}))
        })
        .unwrap();
    let mut value = receipt(&context, arguments("42"));
    handoff(&context, &mut value, Some(&json!({"command":"acme merge"}))).unwrap();
    assert_eq!(value["authorization"]["kind"], "session_grant");
}

#[test]
fn explicit_deny_override_covers_only_the_named_current_rule() {
    let rules=json!({"schema_version":1,"kind":"custom","capabilities":["structured-rules-v1","argument-rules-v1"],"rules":[
        {"id":"acme-merge","decision":"deny","reason":"Merges require review.","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}}
    ]}).to_string();
    let (_root, context, reference) = fixture_with_rules(Some(&rules));
    let ordinary = proposal(&context, &reference);
    assert_eq!(ordinary["coverage"], "ask_only");
    assert!(
        ordinary["next_action"]
            .as_str()
            .unwrap()
            .contains("Ask only")
    );
    apply(&context, &ordinary["apply_arguments"], true).unwrap();
    let listed = super::super::inspection::rules(&context, None).unwrap();
    let rule = &listed["rules"][0];
    let proposed=propose(&context,&json!({"session_ref":reference,"idempotency_key":"override","scope":scope(),"override_denies":[{"rule_ref":rule["rule_ref"],"branch":"met","rule_digest":rule["rule_digest"]}]})).unwrap();
    assert_eq!(proposed["coverage"], "named_deny_overrides");
    assert!(
        confirmation(&context, &proposed["apply_arguments"])
            .unwrap()
            .unwrap()
            .contains("Merges require review.")
    );
    let denied = |source: &str, id: &str, branch: &str| {
        let mut value = receipt(&context, arguments("42"));
        value["decision"] = json!("deny");
        value["code"] = json!("policy-deny");
        value["_shell_analysis"]["operations"][0]["decision"] = json!("deny");
        value["_shell_analysis"]["operations"][0]["evaluation"]["evaluation"]["matches"] = json!([{"source":source,"rule_id":id,"decision":"deny","applied":true,"branch":branch}]);
        value
    };
    let mut value = denied("custom", "acme-merge", "met");
    handoff(&context, &mut value, Some(&json!({"command":"acme merge"}))).unwrap();
    assert_ne!(value["disposition"], "allowed");
    assert_eq!(value["session_context"]["session_ref"], reference);
    assert_eq!(value["session_context"]["offer_hint"], false);
    assert!(value["session_context"].get("next_action").is_none());
    apply(&context, &proposed["apply_arguments"], true).unwrap();
    let mut value = denied("custom", "acme-merge", "met");
    handoff(&context, &mut value, Some(&json!({"command":"acme merge"}))).unwrap();
    assert_eq!(value["disposition"], "allowed", "{value}");
    assert_eq!(value["decision"], "deny");
    for (source, id, branch) in [
        ("custom", "other-rule", "met"),
        ("other", "acme-merge", "met"),
        ("custom", "acme-merge", "unmet"),
    ] {
        let mut value = denied(source, id, branch);
        handoff(&context, &mut value, Some(&json!({"command":"acme merge"}))).unwrap();
        assert_ne!(value["disposition"], "allowed");
    }
}

#[test]
fn session_grant_advice_distinguishes_eligible_ask_from_remapped_or_mixed_requests() {
    let (_root, context, _) = fixture();
    let original = json!({"command":"acme merge"});
    let mut value = receipt(&context, arguments("42"));
    handoff(&context, &mut value, Some(&original)).unwrap();
    assert_eq!(value["session_context"]["offer_hint"], true);
    assert!(
        value["session_context"]["next_action"]
            .as_str()
            .unwrap()
            .contains("Ask only")
    );

    for field in ["remapped", "mixed"] {
        let mut value = receipt(&context, arguments("42"));
        let operations = value["_shell_analysis"]["operations"]
            .as_array_mut()
            .unwrap();
        if field == "remapped" {
            operations[0]["policy_request"] = json!({"kind":"file"});
        } else {
            let mut denied = operations[0].clone();
            denied["decision"] = json!("deny");
            operations.push(denied);
        }
        handoff(&context, &mut value, Some(&original)).unwrap();
        assert_eq!(value["session_context"]["offer_hint"], false, "{field}");
        assert!(
            value["session_context"].get("next_action").is_none(),
            "{field}"
        );
    }
}

#[test]
fn failed_requirements_and_protected_state_cannot_use_session_grants() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    apply(&context, &proposed["apply_arguments"], true).unwrap();
    for field in [
        "fixed_protection",
        "_outside_grant_boundary",
        "policy_change",
        "requirements",
        "partial",
    ] {
        let mut value = receipt(&context, arguments("42"));
        match field {
            "fixed_protection" => value["fixed_protection"] = json!(true),
            "_outside_grant_boundary" => value["_outside_grant_boundary"] = json!(true),
            "policy_change" => value["policy_change"] = json!(true),
            "requirements" => {
                value["_shell_analysis"]["operations"][0]["evaluation"]["evaluation"]["requirement_checks"] =
                    json!([{"status":"unmet"}]);
            }
            _ => value["_shell_analysis"]["coverage"] = json!("partial"),
        }
        handoff(&context, &mut value, Some(&json!({"command":"acme merge"}))).unwrap();
        assert_ne!(value["disposition"], "allowed", "{field}");
        assert_eq!(value["session_context"]["offer_hint"], false, "{field}");
    }
}

#[test]
fn an_offer_waits_for_its_answer_until_its_session_ends() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    assert!(
        proposed.get("proposal_expires_at_ms").is_none(),
        "{proposed}"
    );
    let created = proposed["created_at_ms"].as_u64().unwrap();
    // Two days pass without an answer: the offer stays open and is kept.
    store(&context)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            compact(state, created + 2 * RETAIN);
            Ok(json!({}))
        })
        .unwrap();
    let shown = show(&context, &json!({"proposal_id":proposed["proposal_id"]})).unwrap();
    assert_eq!(shown["proposal_status"], "pending", "{shown}");
    // The session ending withdraws it; an answer then issues nothing.
    let (agent, session) = (
        &proposed["target"]["agent"],
        &proposed["target"]["session_id"],
    );
    crate::review::proposal_lifecycle::end_session(
        Path::new(&context.project_root),
        agent.as_str().unwrap(),
        session.as_str().unwrap(),
    )
    .unwrap();
    let shown = show(&context, &json!({"proposal_id":proposed["proposal_id"]})).unwrap();
    assert_eq!(shown["proposal_status"], "withdrawn", "{shown}");
    assert!(apply(&context, &proposed["apply_arguments"], true).is_err());
}

#[test]
fn a_full_offer_store_withdraws_the_oldest_open_offer_own_session_first() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    let mut state = store(&context).unwrap().read_checkpoint().unwrap();
    let first = state.session_grants.records[proposed["proposal_id"].as_str().unwrap()].clone();
    // 64 open offers, most from sessions that ended without `SessionEnd`.
    for n in 1..64 {
        let mut row = first.clone();
        row.id = format!("session-proposal-copy-{n}");
        row.created = first.created + n;
        row.session.session_id = format!("ended-session-{n}");
        state.session_grants.records.insert(row.id.clone(), row);
    }
    let status = |state: &State, id: &str| state.session_grants.records[id].status.clone();
    let authority = Authority::capture(&state);
    let now = first.created + 64;
    let mut own = first.session.clone();
    own.session_id = "ended-session-5".into();
    make_room(&mut state, &authority, &own, now).unwrap();
    assert_eq!(status(&state, "session-proposal-copy-5"), "withdrawn");
    assert_eq!(status(&state, &first.id), "pending");
    // A session without an open offer of its own withdraws the oldest one.
    let mut refill = first.clone();
    refill.id = "session-proposal-refill".into();
    refill.created = now;
    state
        .session_grants
        .records
        .insert(refill.id.clone(), refill);
    let mut stranger = first.session.clone();
    stranger.session_id = "new-session".into();
    make_room(&mut state, &authority, &stranger, now).unwrap();
    assert_eq!(status(&state, &first.id), "withdrawn");
    // Below the limit nothing is withdrawn.
    make_room(&mut state, &authority, &stranger, now).unwrap();
    assert_eq!(status(&state, "session-proposal-copy-1"), "pending");
}

#[test]
fn expiry_is_terminal_and_retained_receipts_are_reclaimed() {
    let (_root, context, reference) = fixture();
    let proposed = proposal(&context, &reference);
    let granted = apply(&context, &proposed["apply_arguments"], true).unwrap();
    let expires = granted["expires_at_ms"].as_u64().unwrap();
    store(&context)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            compact(state, expires);
            Ok(json!({}))
        })
        .unwrap();
    assert_eq!(
        apply(&context, &proposed["apply_arguments"], true).unwrap()["grant_status"],
        "expired"
    );
    let mut value = receipt(&context, arguments("42"));
    handoff(&context, &mut value, Some(&json!({"command":"acme merge"}))).unwrap();
    assert_ne!(value["disposition"], "allowed");
    store(&context)
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            compact(state, expires + RETAIN);
            Ok(json!({}))
        })
        .unwrap();
    assert!(show(&context, &json!({"grant_id":granted["grant_id"]})).is_err());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises without-env, with-env, approval form, wrong-value, extra-var, and replaced-binary cases"
)]
fn legacy_pinned_build_grant_requires_matching_command_environment() {
    let (root, context, reference) = fixture();
    let project = root.path().canonicalize().unwrap();
    let binary = project.join("target/debug/acme");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, b"approved-legacy-build").unwrap();
    let digest = blake3::hash(b"approved-legacy-build").to_hex().to_string();
    let binary_str = binary.to_str().unwrap().to_owned();
    let quoted = format!("'{}'", binary_str.replace('\'', "'\\''"));
    let args = vec![
        "--json".to_owned(),
        "suite".to_owned(),
        "run".to_owned(),
        "--root".to_owned(),
        "/tmp/acme-project".to_owned(),
    ];
    let make_scope = |with_env: bool| {
        let mut entry = json!({
            "executable_blake3": digest,
            "conditions": {
                "domain": "argv",
                "executable": binary_str,
                "arguments": {"kind": "exact", "values": args},
                "cwd": {"exact": {"root": "project"}}
            }
        });
        if with_env {
            entry["requirements"] =
                json!({"command_environment": {"ACME_DATA_ROOT": {"exact": "/tmp/acme-qa"}}});
        }
        json!([entry])
    };
    let snapshot = crate::configuration::Candidate::from_yaml("schema_version: 1\npacks: []\n")
        .unwrap()
        .capture(&[], None)
        .unwrap();
    let evaluator =
        crate::configuration::Evaluator::new(vec![(crate::policy::Scope::Project, snapshot)])
            .unwrap();
    let run = |source: &str| {
        let analysis = crate::shell::analyze(
            source,
            crate::shell::Dialect::Bash,
            &context.project_root,
            &context.project_root,
            &evaluator,
        )
        .unwrap();
        let mut value = json!({
            "decision": "ask",
            "code": "approval-required",
            "disposition": "blocked",
            "_session_mode": "default",
            "_shell_analysis": analysis,
            "_observation": {"evaluation": {"decision": "ask", "matches": []}}
        });
        handoff(&context, &mut value, Some(&json!({"command": source}))).unwrap();
        value
    };
    let cmd_env = format!(
        "env ACME_DATA_ROOT=/tmp/acme-qa {quoted} --json suite run --root /tmp/acme-project"
    );
    let cmd_prefix =
        format!("ACME_DATA_ROOT=/tmp/acme-qa {quoted} --json suite run --root /tmp/acme-project");
    let cmd_plain = format!("{quoted} --json suite run --root /tmp/acme-project");
    // A grant without command_environment does not cover env assignments.
    let no_env = propose(
        &context,
        &json!({"session_ref": reference, "idempotency_key": "no-env", "scope": make_scope(false)}),
    )
    .unwrap();
    let no_env_grant = apply(&context, &no_env["apply_arguments"], true).unwrap();
    for cmd in [&cmd_env, &cmd_prefix] {
        assert_ne!(run(cmd)["disposition"], "allowed", "{cmd}");
    }
    revoke(
        &context,
        &json!({"grant_id": no_env_grant["grant_id"]}),
        true,
    )
    .unwrap();

    // A grant with command_environment + executable_blake3 covers both shell forms and plain argv.
    let with_env = propose(
        &context,
        &json!({"session_ref": reference, "idempotency_key": "with-env", "scope": make_scope(true)}),
    )
    .unwrap();
    let form = confirmation(&context, &with_env["apply_arguments"])
        .unwrap()
        .unwrap();
    assert!(
        form.contains(&digest) && form.contains("ACME_DATA_ROOT") && form.contains("/tmp/acme-qa"),
        "{form}"
    );
    apply(&context, &with_env["apply_arguments"], true).unwrap();
    for cmd in [&cmd_env, &cmd_prefix, &cmd_plain] {
        assert_eq!(run(cmd)["disposition"], "allowed", "{cmd}");
    }
    for cmd in [
        format!("env ACME_DATA_ROOT=/tmp/other {quoted} --json suite run --root /tmp/acme-project"),
        format!(
            "env ACME_DATA_ROOT=/tmp/acme-qa EXTRA=1 {quoted} --json suite run --root /tmp/acme-project"
        ),
        format!(
            "ACME_DATA_ROOT=/tmp/acme-qa EXTRA=1 {quoted} --json suite run --root /tmp/acme-project"
        ),
        format!(
            "ACME_DATA_ROOT=/tmp/acme-qa {quoted} --json suite run --root /tmp/acme-project && echo ok"
        ),
    ] {
        assert_ne!(run(&cmd)["disposition"], "allowed", "{cmd}");
    }
    std::fs::write(&binary, b"replaced-legacy-build").unwrap();
    for cmd in [&cmd_env, &cmd_prefix] {
        assert_ne!(run(cmd)["disposition"], "allowed", "{cmd}");
    }
}
