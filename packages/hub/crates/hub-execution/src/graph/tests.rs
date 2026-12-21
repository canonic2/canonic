//! Ownership and dependency behavior without processes or a user profile.

use super::*;
use canonic_hub_configuration::graph::Graph;
use canonic_hub_configuration::model::Recipe;
use serde_json::json;

fn selection(roots: &[&str]) -> Selection {
    let recipe: Recipe = serde_json::from_value(json!({"version":2,"services":{
        "database":{"kind":"process","command":["database"],"ready":{"exec":{"command":["check"]}}},
        "web":{"kind":"process","command":["web"],"depends_on":{"setup":"completed"}}
    },"commands":{
        "setup":{"command":["setup"],"depends_on":{"database":"ready"}},
        "test":{"command":["test"],"depends_on":{"web":"ready"}}
    }}))
    .unwrap();
    // The web root can run unchecked, but a consumer must explicitly check it.
    let mut recipe = recipe;
    recipe.services.get_mut("web").unwrap().ready =
        Some(serde_json::from_value(json!({"exec":{"command":["check"]}})).unwrap());
    Graph::validate(&recipe)
        .unwrap()
        .select(
            &roots.iter().map(|root| (*root).into()).collect::<Vec<_>>(),
            false,
        )
        .unwrap()
}

/// An execution record as format-19 state written before agent kinds were
/// recorded holds it: a running MCP agent terminal admitted as `exec`.
const EARLIER_EXECUTION: &str = r#"{"id":"0123456789abcdef0123456789abcdef","operation_id":"fedcba9876543210fedcba9876543210","workspace_id":"acme","manager_id":"manager","request_digest":"digest","detached":false,"phase":"running","roots":{"command":"00112233445566778899aabbccddeeff"},"nodes":["00112233445566778899aabbccddeeff"],"service_references":[],"references_released":false,"reason":null,"failure":null,"command_kind":"exec"}"#;

#[test]
fn earlier_execution_records_load_unchanged_as_non_agent_executions() {
    let execution: Execution = serde_json::from_str(EARLIER_EXECUTION).unwrap();
    assert_eq!(execution.agent_kind, None);
    assert_eq!(execution.phase, ExecutionPhase::Running);
    // The same bytes, so saved checksums and journal digests still verify.
    assert_eq!(
        serde_json::to_string(&execution).unwrap(),
        EARLIER_EXECUTION
    );
    let recorded = Execution {
        agent_kind: Some("claude".into()),
        ..execution
    };
    let encoded = serde_json::to_value(&recorded).unwrap();
    assert_eq!(encoded["agent_kind"], "claude");
    assert_eq!(
        serde_json::from_value::<Execution>(encoded).unwrap(),
        recorded
    );
}

#[test]
fn compose_repairs_borrow_an_unready_group_and_retain_it_until_completion() {
    let mut book = admit(&Book::default(), "first", "workspace", &["database"]).unwrap();
    book.observe("first:database", InstancePhase::Ready, None, None, vec![])
        .unwrap();
    book.advance();
    book.observe(
        "first:database",
        InstancePhase::Degraded,
        None,
        None,
        vec![],
    )
    .unwrap();
    book.advance();
    let input = CommandAdmission {
        id: "repair",
        operation_id: "repair:operation",
        workspace: "workspace",
        manager: "manager",
        request_digest: "repair",
        generation: "repair:command",
        kind: "compose",
        timeout_ms: 1000,
        binding: Some("first"),
        agent_kind: None,
    };
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Waiting);
    book = book.admit_command(&input).unwrap();
    assert_eq!(
        book.instances["repair:command"].dependencies["first:database"],
        Condition::Started
    );
    assert!(book.runnable().contains(&"repair:command".into()));
    book.cancel("first", "explicit stop").unwrap();
    book.advance();
    assert!(
        book.unreferenced_services().is_empty(),
        "the repair owns remote completion"
    );
    book.observe(
        "repair:command",
        InstancePhase::Stopped,
        Some(0),
        None,
        vec![],
    )
    .unwrap();
    book.advance();
    assert_eq!(book.unreferenced_services(), vec!["first:database"]);
    let wrong_workspace = CommandAdmission {
        workspace: "other",
        ..input
    };
    assert_eq!(
        book.check_command(&wrong_workspace).unwrap_err().code,
        "request_conflict"
    );
}

#[test]
fn readiness_recovery_waits_and_blocks_bound_exec_until_the_same_service_is_ready() {
    let mut book = admit(&Book::default(), "first", "workspace", &["database"]).unwrap();
    let input = CommandAdmission {
        id: "borrower",
        operation_id: "borrower:startup",
        workspace: "workspace",
        manager: "manager",
        request_digest: "borrow",
        generation: "borrower:command",
        kind: "exec",
        timeout_ms: 1000,
        binding: Some("first"),
        agent_kind: None,
    };
    book.observe("first:database", InstancePhase::Ready, None, None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Running);
    assert!(book.check_command(&input).is_ok());
    let references = book.executions["first"].service_references.clone();
    book.observe(
        "first:database",
        InstancePhase::Starting,
        None,
        None,
        vec![],
    )
    .unwrap();
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Waiting);
    assert_eq!(
        book.check_command(&input).unwrap_err().code,
        "execution_not_ready"
    );
    assert_eq!(book.executions["first"].service_references, references);
    assert!(book.executions["first"].failure.is_none());
    book.observe("first:database", InstancePhase::Ready, None, None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Running);
    assert!(book.check_command(&input).is_ok());
}

#[test]
fn ad_hoc_admission_refuses_invalid_bindings_and_exhausted_capacity_without_changes() {
    let input = CommandAdmission {
        id: "exec",
        operation_id: "exec",
        workspace: "workspace",
        manager: "manager",
        request_digest: "digest",
        generation: "command",
        kind: "exec",
        timeout_ms: 1000,
        binding: None,
        agent_kind: None,
    };
    let mut book = Book::default();
    assert_eq!(book.check_command(&input).unwrap(), Some(BTreeSet::new()));
    assert_eq!(book, Book::default(), "preflight acquires no references");
    book.draining_workspaces.insert("workspace".into());
    assert_eq!(
        book.admit_command(&input).unwrap_err().code,
        "workspace_draining"
    );
    book.draining_workspaces.clear();
    assert_eq!(
        book.admit_command(&CommandAdmission {
            kind: "unknown",
            ..input
        })
        .unwrap_err()
        .code,
        "execution_plan"
    );
    assert_eq!(
        book.admit_command(&CommandAdmission {
            binding: Some("absent"),
            ..input
        })
        .unwrap_err()
        .code,
        "execution_missing"
    );
    let template = book.admit_command(&input).unwrap();
    assert_eq!(template.check_command(&input).unwrap(), None);
    assert_eq!(
        template
            .check_command(&CommandAdmission {
                request_digest: "changed",
                ..input
            })
            .unwrap_err()
            .code,
        "request_conflict"
    );
    for n in 0..MAX_EXECUTIONS {
        let mut execution = template.executions["exec"].clone();
        execution.id = format!("execution-{n}");
        book.executions.insert(execution.id.clone(), execution);
    }
    let before = book.clone();
    let refused = book.admit_command(&input).unwrap_err();
    assert_eq!(refused.code, "execution_capacity");
    assert_eq!(
        refused.context["executions"][0],
        json!({"execution_id":"execution-0","workspace_id":"workspace","kind":"exec","phase":"accepted","detached":false})
    );
    assert_eq!(book, before);
    // Terminal executions hold no slot.
    book.executions.get_mut("execution-0").unwrap().phase = ExecutionPhase::Cancelled;
    assert_eq!(book.check_command(&input).unwrap(), Some(BTreeSet::new()));
    book.executions.clear();
    for n in 0..MAX_INSTANCES {
        let mut instance = template.instances["command"].clone();
        instance.id = format!("instance-{n}");
        book.instances.insert(instance.id.clone(), instance);
    }
    assert_eq!(
        book.admit_command(&input).unwrap_err().code,
        "instance_capacity"
    );
}

#[test]
#[ignore = "bounded command-preflight timing comparison; no runtime resources"]
fn command_preflight_measurement() {
    let input = CommandAdmission {
        id: "exec",
        operation_id: "operation",
        workspace: "workspace",
        manager: "manager",
        request_digest: "digest",
        generation: "command",
        kind: "exec",
        timeout_ms: 1000,
        binding: None,
        agent_kind: None,
    };
    let template = Book::default().admit_command(&input).unwrap();
    let mut book = Book::default();
    for n in 0..512 {
        let id = format!("archived-{n}");
        let node = format!("node-{n}");
        let mut execution = template.executions["exec"].clone();
        execution.id.clone_from(&id);
        execution.phase = ExecutionPhase::Succeeded;
        execution.references_released = true;
        execution.roots = BTreeMap::from([("command".into(), node.clone())]);
        execution.nodes = BTreeSet::from([node.clone()]);
        let mut instance = template.instances["command"].clone();
        instance.id.clone_from(&node);
        instance.creator_execution = id.clone();
        instance.phase = InstancePhase::Stopped;
        book.executions.insert(id, execution);
        book.instances.insert(node, instance);
    }
    let before = book.clone();
    for sample in 0..3 {
        let started = std::time::Instant::now();
        for _ in 0..64 {
            let references = book.check_command(&input).unwrap().unwrap();
            assert!(references.is_empty());
        }
        println!(
            "command-preflight sample={sample} iterations=64 retained=512 total_ms={:.3}",
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
    assert_eq!(book, before);
}

#[test]
fn observations_cannot_fabricate_cleanup_or_revive_stopping_instances() {
    let mut book = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    assert_eq!(
        book.claim_launch("absent").unwrap_err().code,
        "instance_not_runnable"
    );
    assert_eq!(
        book.observe("first:web", InstancePhase::Stopped, None, None, vec![])
            .unwrap_err()
            .code,
        "initialization_cleanup_pending"
    );
    assert_eq!(
        book.observe(
            "first:setup",
            InstancePhase::Stopped,
            Some(0),
            None,
            vec!["uncertain".into()]
        )
        .unwrap_err()
        .code,
        "cleanup_unverified"
    );
    book.instances.get_mut("first:setup").unwrap().phase = InstancePhase::Stopping;
    book.observe("first:setup", InstancePhase::Running, None, None, vec![])
        .unwrap();
    assert_eq!(book.instances["first:setup"].phase, InstancePhase::Stopping);
    book.observe("first:setup", InstancePhase::Stopped, Some(0), None, vec![])
        .unwrap();
    assert_eq!(
        book.observe("first:setup", InstancePhase::Running, None, None, vec![])
            .unwrap_err()
            .code,
        "stale_generation"
    );
}

fn admit(book: &Book, id: &str, workspace: &str, roots: &[&str]) -> Result<Book> {
    let selection = selection(roots);
    let fingerprints = selection
        .nodes
        .keys()
        .map(|name| (name.clone(), format!("frozen:{name}")))
        .collect();
    let generations = selection
        .nodes
        .keys()
        .map(|name| (name.clone(), format!("{id}:{name}")))
        .collect();
    book.admit(&Admission {
        id,
        operation_id: &format!("{id}:startup"),
        workspace,
        manager: "manager",
        request_digest: id,
        detached: false,
        selection: &selection,
        fingerprints: &fingerprints,
        generations: &generations,
    })
}

#[test]
fn compatible_consumers_share_services_and_initialization_but_have_distinct_owners() {
    let first = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    let both = admit(&first, "second", "workspace", &["web"]).unwrap();
    assert_eq!(both.instances.len(), 3);
    assert_eq!(both.executions.len(), 2);
    assert_eq!(
        both.executions["first"].roots,
        both.executions["second"].roots
    );
    assert_eq!(
        both.executions["second"].nodes,
        BTreeSet::from(["first:web".into()])
    );
    assert!(both.owners("first:database").contains(&"first:web".into()));
    assert!(both.owners("first:database").contains(&"second".into()));
}

#[test]
fn explicitly_invoked_initialization_is_fresh_even_when_the_service_is_reused() {
    let first = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    let both = admit(&first, "second", "workspace", &["web", "setup"]).unwrap();
    assert_eq!(both.instances.len(), 4);
    assert_eq!(both.executions["second"].roots["setup"], "second:setup");
    assert_eq!(
        both.instances["first:web"]
            .dependencies
            .keys()
            .collect::<Vec<_>>(),
        [&"first:setup".to_owned()]
    );
}

#[test]
fn separate_workspaces_never_share_a_service_instance() {
    let first = admit(&Book::default(), "first", "one", &["web"]).unwrap();
    let both = admit(&first, "second", "two", &["web"]).unwrap();
    assert_eq!(both.instances.len(), 6);
    assert_ne!(
        both.executions["first"].roots,
        both.executions["second"].roots
    );
}

#[test]
fn a_stopped_portless_dependency_cannot_be_replaced_under_a_reused_consumer() {
    let mut book = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    book.instances.get_mut("first:database").unwrap().phase = InstancePhase::Stopped;
    book.instances.get_mut("first:web").unwrap().phase = InstancePhase::Ready;
    let before = serde_json::to_value(&book).unwrap();
    let error = admit(&book, "second", "workspace", &["web", "database"]).unwrap_err();
    assert_eq!(error.code, "service_conflict");
    assert_eq!(error.context["reason"], "dependency_unavailable");
    assert_eq!(error.context["blocking_generation_id"], "first:database");
    assert_eq!(error.context["blocking_phase"], "stopped");
    assert_eq!(serde_json::to_value(&book).unwrap(), before);
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Stopping);
    assert!(
        book.executions["first"]
            .failure
            .as_ref()
            .unwrap()
            .contains("database")
    );
}

#[test]
fn execution_instance_and_finite_launch_bounds_refuse_without_partial_acquisition() {
    let mut profile = Book::default();
    for number in 0..MAX_EXECUTIONS {
        profile = admit(
            &profile,
            &format!("execution-{number}"),
            &format!("workspace-{number}"),
            &["database"],
        )
        .unwrap();
    }
    let refused = admit(&profile, "overflow", "another-workspace", &["database"]).unwrap_err();
    assert_eq!(refused.code, "execution_capacity");
    let holders = refused.context["executions"].as_array().unwrap();
    assert_eq!(holders.len(), MAX_EXECUTIONS);
    assert_eq!(
        holders[7],
        json!({"execution_id":"execution-7","workspace_id":"workspace-7","kind":"run","phase":"accepted","detached":false})
    );

    let services: BTreeMap<_, _> = (0..128).map(|number| (format!("service-{number}"), json!({"kind":"process","command":["service"],"depends_on":BTreeMap::from([(format!("command-{number}"), "completed")])}))).collect();
    let commands: BTreeMap<_, _> = (0..128)
        .map(|number| (format!("command-{number}"), json!({"command":["command"]})))
        .collect();
    let recipe: Recipe =
        serde_json::from_value(json!({"version":2,"services":services,"commands":commands}))
            .unwrap();
    let selection = Graph::validate(&recipe)
        .unwrap()
        .select(&recipe.services.keys().cloned().collect::<Vec<_>>(), true)
        .unwrap();
    let fingerprints = selection
        .nodes
        .keys()
        .map(|name| (name.clone(), name.clone()))
        .collect();
    let generations = selection
        .nodes
        .keys()
        .map(|name| (name.clone(), format!("first:{name}")))
        .collect();
    let input = Admission {
        id: "first",
        operation_id: "startup",
        workspace: "workspace",
        manager: "manager",
        request_digest: "digest",
        detached: true,
        selection: &selection,
        fingerprints: &fingerprints,
        generations: &generations,
    };
    let mut full = Book::default().admit(&input).unwrap();
    assert_eq!(full.instances.len(), MAX_INSTANCES);
    let before = serde_json::to_value(&full).unwrap();
    let second_generations = selection
        .nodes
        .keys()
        .map(|name| (name.clone(), format!("second:{name}")))
        .collect();
    let second = Admission {
        id: "second",
        operation_id: "second-startup",
        workspace: "other-workspace",
        generations: &second_generations,
        ..input
    };
    assert_eq!(full.admit(&second).unwrap_err().code, "instance_capacity");
    assert_eq!(serde_json::to_value(&full).unwrap(), before);
    let runnable = full.runnable();
    assert_eq!(runnable.len(), 128);
    for generation in &runnable[..8] {
        full.claim_launch(generation).unwrap();
    }
    assert_eq!(
        full.claim_launch(&runnable[8]).unwrap_err().code,
        "command_capacity"
    );
}

#[test]
fn request_retry_is_idempotent_and_changed_arguments_do_not_mutate_state() {
    let first = admit(&Book::default(), "first", "one", &["web"]).unwrap();
    let retried = admit(&first, "first", "one", &["web"]).unwrap();
    assert_eq!(
        serde_json::to_value(&first).unwrap(),
        serde_json::to_value(&retried).unwrap()
    );
    assert_eq!(
        admit(&first, "first", "two", &["web"]).unwrap_err().code,
        "request_conflict"
    );
    assert_eq!(first.instances.len(), 3);
}

#[test]
fn stopped_or_foreign_or_unresolved_services_cannot_be_silently_replaced() {
    for phase in [InstancePhase::Stopping, InstancePhase::RecoveryRequired] {
        let mut first = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
        first.instances.get_mut("first:web").unwrap().phase = phase;
        let error = admit(&first, "second", "workspace", &["web"]).unwrap_err();
        assert_eq!(error.code, "service_conflict");
        assert_eq!(error.context["reason"], "service_phase");
        assert_eq!(error.context["blocking_phase"], json!(phase));
        assert!(error.message.contains("first"));
    }
    let mut first = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    first.instances.get_mut("first:web").unwrap().manager_id = "old-manager".into();
    let error = admit(&first, "second", "workspace", &["web"]).unwrap_err();
    assert_eq!(error.context["reason"], "manager_changed");
    first.instances.get_mut("first:web").unwrap().manager_id = "manager".into();
    first.instances.get_mut("first:web").unwrap().fingerprint = "changed".into();
    let error = admit(&first, "second", "workspace", &["web"]).unwrap_err();
    assert_eq!(error.context["reason"], "inputs_changed");
}

#[test]
fn dependency_launch_waits_for_readiness_and_verified_finite_cleanup() {
    let mut book = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    assert_eq!(book.runnable(), ["first:database"]);
    book.instances.get_mut("first:database").unwrap().phase = InstancePhase::Ready;
    assert_eq!(book.runnable(), ["first:setup"]);
    let setup = book.instances.get_mut("first:setup").unwrap();
    setup.phase = InstancePhase::Stopped;
    setup.exit_code = Some(0);
    setup
        .cleanup_errors
        .push("process_cleanup_unverified".into());
    assert_eq!(book.runnable(), Vec::<String>::new());
    book.instances
        .get_mut("first:setup")
        .unwrap()
        .cleanup_errors
        .clear();
    assert_eq!(book.runnable(), ["first:web"]);
}

#[test]
fn dependent_receipts_retain_dependencies_until_cleanup_is_verified() {
    let mut book = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    book.executions
        .get_mut("first")
        .unwrap()
        .references_released = true;
    assert_eq!(book.unreferenced_services(), ["first:web"]);
    book.instances.get_mut("first:web").unwrap().phase = InstancePhase::RecoveryRequired;
    assert_eq!(book.unreferenced_services(), Vec::<String>::new());
    book.instances.get_mut("first:web").unwrap().phase = InstancePhase::Stopped;
    assert_eq!(book.unreferenced_services(), ["first:database"]);
}

#[test]
fn cancelling_one_owner_does_not_cancel_shared_initialization_or_services() {
    let first = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    let mut book = admit(&first, "second", "workspace", &["web"]).unwrap();
    book.cancel("first", "interrupt").unwrap();
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Cancelled);
    assert_eq!(book.commands_to_cancel(), Vec::<String>::new());
    assert_eq!(book.unreferenced_services(), Vec::<String>::new());
    assert_eq!(book.runnable(), ["first:database"]);
    book.cancel("second", "user_stop").unwrap();
    book.advance();
    assert_eq!(book.commands_to_cancel(), ["first:setup"]);
    // The surviving owner does not own the shared initialization command in
    // its execution node list; service references retain it through cleanup.
    assert_eq!(book.unreferenced_services(), ["first:web"]);
}

#[test]
fn failed_root_cancels_its_unit_without_releasing_another_owners_services() {
    let first = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    let mut book = admit(&first, "second", "workspace", &["test"]).unwrap();
    book.observe("second:test", InstancePhase::Stopped, Some(7), None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.executions["second"].phase, ExecutionPhase::Failed);
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Waiting);
    assert_eq!(book.unreferenced_services(), Vec::<String>::new());
    assert_eq!(
        book.executions["second"].failure.as_deref(),
        Some("command_exit:7")
    );
}

#[test]
fn ending_a_command_whose_work_completed_succeeds_whatever_its_exit_code() {
    for (reason, phase, failure) in [
        ("completed", ExecutionPhase::Succeeded, None),
        (
            "user_stop",
            ExecutionPhase::Cancelled,
            Some("command_exit:143"),
        ),
    ] {
        let mut book = admit(&Book::default(), "first", "workspace", &["test"]).unwrap();
        book.cancel("first", reason).unwrap();
        // The first recorded reason stands.
        book.cancel("first", "client_disconnected").unwrap();
        book.observe(
            "first:test",
            InstancePhase::Stopped,
            Some(143),
            None,
            vec![],
        )
        .unwrap();
        for dependency in ["first:setup", "first:web", "first:database"] {
            book.observe(dependency, InstancePhase::Stopped, None, None, vec![])
                .unwrap();
        }
        book.advance();
        assert_eq!(book.executions["first"].phase, phase);
        assert_eq!(book.instances["first:test"].failure.as_deref(), failure);
    }
}

#[test]
fn cancellation_prevents_pending_launch_and_waits_for_its_finite_cleanup() {
    let mut book = admit(&Book::default(), "first", "workspace", &["setup"]).unwrap();
    book.cancel("first", "client_disconnected").unwrap();
    assert_eq!(book.runnable(), Vec::<String>::new());
    book.advance();
    assert!(!book.executions["first"].references_released);
    book.observe("first:setup", InstancePhase::Stopped, None, None, vec![])
        .unwrap();
    book.advance();
    assert!(book.executions["first"].references_released);
    assert_eq!(book.unreferenced_services(), ["first:database"]);
    book.observe("first:database", InstancePhase::Stopped, None, None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Cancelled);
}

#[test]
fn cleanup_uncertainty_preserves_dependency_references_and_never_reports_success() {
    let mut book = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    book.cancel("first", "user_stop").unwrap();
    book.observe("first:setup", InstancePhase::Stopped, Some(0), None, vec![])
        .unwrap();
    book.advance();
    book.observe(
        "first:web",
        InstancePhase::RecoveryRequired,
        None,
        None,
        vec!["process_escape_unresolved".into()],
    )
    .unwrap();
    book.advance();
    assert_eq!(
        book.executions["first"].phase,
        ExecutionPhase::RecoveryRequired
    );
    assert_eq!(book.unreferenced_services(), Vec::<String>::new());
    assert!(book.owners("first:database").contains(&"first:web".into()));
}

fn command_recovery_fixture(shared: bool) -> Book {
    let mut book = admit(&Book::default(), "first", "workspace", &["test"]).unwrap();
    book.observe("first:database", InstancePhase::Ready, None, None, vec![])
        .unwrap();
    book.observe("first:setup", InstancePhase::Stopped, Some(0), None, vec![])
        .unwrap();
    book.observe("first:web", InstancePhase::Ready, None, None, vec![])
        .unwrap();
    if shared {
        book = admit(&book, "second", "workspace", &["web"]).unwrap();
    }
    book.observe(
        "first:test",
        InstancePhase::RecoveryRequired,
        Some(7),
        Some("test: process_escaped".into()),
        vec!["process_escape_unresolved".into()],
    )
    .unwrap();
    book.advance();
    assert_eq!(
        book.executions["first"].phase,
        ExecutionPhase::RecoveryRequired
    );
    assert!(!book.executions["first"].references_released);
    assert!(book.owners("first:web").contains(&"first".into()));
    assert_eq!(book.unreferenced_services(), Vec::<String>::new());
    book
}

#[test]
fn recovered_command_releases_services_in_dependent_first_order() {
    let mut book = command_recovery_fixture(false);
    book.observe("first:test", InstancePhase::Stopped, Some(7), None, vec![])
        .unwrap();
    book.advance();
    assert!(book.executions["first"].references_released);
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Stopping);
    assert_eq!(book.unreferenced_services(), ["first:web"]);
    book.observe("first:web", InstancePhase::Stopped, None, None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.unreferenced_services(), ["first:database"]);
    book.observe("first:database", InstancePhase::Stopped, None, None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Failed);
    assert_eq!(
        book.executions["first"].failure.as_deref(),
        Some("test: process_escaped")
    );
}

#[test]
fn recovered_command_releases_only_its_own_shared_service_holds() {
    let mut book = command_recovery_fixture(true);
    book.observe("first:test", InstancePhase::Stopped, Some(7), None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Failed);
    assert!(book.executions["first"].references_released);
    assert_eq!(book.executions["second"].phase, ExecutionPhase::Running);
    assert_eq!(book.owners("first:web"), ["second"]);
    assert_eq!(book.unreferenced_services(), Vec::<String>::new());
}

#[test]
fn shared_initialization_failure_reaches_all_waiting_owners() {
    let first = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    let mut book = admit(&first, "second", "workspace", &["web"]).unwrap();
    book.observe("first:setup", InstancePhase::Stopped, Some(3), None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(
        book.executions["first"].failure.as_deref(),
        Some("command_exit:3")
    );
    assert_eq!(
        book.executions["second"].failure.as_deref(),
        Some("command_exit:3")
    );
    assert_eq!(book.runnable(), Vec::<String>::new());
}

#[test]
fn workspace_wide_stop_fences_new_admission_until_cleanup_finishes() {
    let mut book = admit(&Book::default(), "first", "workspace", &["database"]).unwrap();
    assert_eq!(book.cancel_workspace("workspace").unwrap(), ["first"]);
    assert_eq!(
        admit(&book, "second", "workspace", &["database"])
            .unwrap_err()
            .code,
        "workspace_draining"
    );
    book.advance();
    book.observe("first:database", InstancePhase::Stopped, None, None, vec![])
        .unwrap();
    book.advance();
    assert!(admit(&book, "second", "workspace", &["database"]).is_ok());
}

#[test]
fn ad_hoc_execution_borrows_independent_references_without_reviving_services() {
    let mut book = admit(&Book::default(), "first", "workspace", &["web"]).unwrap();
    book.observe("first:database", InstancePhase::Ready, None, None, vec![])
        .unwrap();
    book.observe("first:setup", InstancePhase::Stopped, Some(0), None, vec![])
        .unwrap();
    book.observe("first:web", InstancePhase::Ready, None, None, vec![])
        .unwrap();
    book.advance();
    let input = CommandAdmission {
        id: "borrower",
        operation_id: "borrower:startup",
        workspace: "workspace",
        manager: "manager",
        request_digest: "borrow",
        generation: "borrower:command",
        kind: "exec",
        timeout_ms: 1000,
        binding: Some("first"),
        agent_kind: None,
    };
    let before = book.clone();
    assert_eq!(
        book.check_command(&input).unwrap(),
        Some(book.executions["first"].service_references.clone())
    );
    assert_eq!(book, before);
    let mut stale = book.clone();
    stale.instances.get_mut("first:web").unwrap().phase = InstancePhase::Stopping;
    assert_eq!(
        stale.admit_command(&input).unwrap_err().code,
        "execution_not_ready"
    );
    let mut book = book.admit_command(&input).unwrap();
    book.cancel("first", "interrupt").unwrap();
    book.advance();
    assert_eq!(book.executions["first"].phase, ExecutionPhase::Cancelled);
    assert_eq!(book.unreferenced_services(), Vec::<String>::new());
    assert_eq!(book.runnable(), ["borrower:command"]);
    book.observe(
        "borrower:command",
        InstancePhase::Stopped,
        Some(0),
        None,
        vec![],
    )
    .unwrap();
    book.advance();
    assert_eq!(book.unreferenced_services(), ["first:web"]);
    book.observe("first:web", InstancePhase::Stopped, None, None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.unreferenced_services(), ["first:database"]);
    book.observe("first:database", InstancePhase::Stopped, None, None, vec![])
        .unwrap();
    book.advance();
    assert_eq!(book.executions["borrower"].phase, ExecutionPhase::Succeeded);
}

#[test]
fn portless_ad_hoc_commands_do_not_acquire_implicit_service_owners() {
    let book = admit(&Book::default(), "first", "workspace", &["database"]).unwrap();
    let input = CommandAdmission {
        id: "command",
        operation_id: "command:startup",
        workspace: "workspace",
        manager: "manager",
        request_digest: "command",
        generation: "command:node",
        kind: "exec",
        timeout_ms: 1000,
        binding: None,
        agent_kind: None,
    };
    let book = book.admit_command(&input).unwrap();
    assert!(book.executions["command"].service_references.is_empty());
    assert!(book.instances["command:node"].dependencies.is_empty());
    assert!(!book.owners("first:database").contains(&"command".into()));
    let input = CommandAdmission {
        binding: Some("first"),
        ..input
    };
    // An existing command request keeps its frozen arguments; a different
    // request digest is needed to ask for a different binding.
    let input = CommandAdmission {
        id: "new-command",
        generation: "new-node",
        request_digest: "different",
        ..input
    };
    assert_eq!(
        book.admit_command(&input).unwrap_err().code,
        "execution_not_ready"
    );
}
