use super::*;
use crate::{
    configuration::Bundle,
    mcp_connections::launcher::Binding,
    review::{self, integrations, model::State},
};
use std::collections::BTreeMap;

mod claude_permissions;
mod codex_permissions;
mod portability;

fn bundle(local: bool, operation: &str) -> Bundle {
    let mut cloud = json!({"transport":{"type":"stdio","command":"acme-connector","args":[operation]},"agents":{"claude":"acme_cloud","codex":"acme_cloud"}});
    if operation == "disabled" {
        cloud["enabled"] = json!(false);
    }
    if operation == "alias" {
        cloud["agents"] = json!({"claude":"acme_next","codex":"acme_next"});
    }
    let mut connections = json!({"neighbor":{"transport":{"type":"stdio","command":"acme-neighbor"},"agents":{"claude":"acme_neighbor","codex":"acme_neighbor"}}});
    if operation != "removed" {
        connections["cloud"] = cloud;
    }
    let source = json!({"schema_version":1,"packs":[],"mcp":connections}).to_string();
    if local {
        Bundle::capture_layers(
            "schema_version: 1\npacks: []\n",
            Some(&source),
            &[],
            None,
            None,
            &[],
        )
        .unwrap()
    } else {
        Bundle::capture(&source, &[], None).unwrap()
    }
}

fn state(context: &Context) -> State {
    review::project::load(context).unwrap()
}

fn connections(state: &State) -> Connections {
    let mcp = &state.candidates["project"]["lock"]["mcp"];
    if mcp.is_null() {
        return Connections::new();
    }
    serde_json::from_value(mcp.clone()).unwrap()
}

fn fixture(local: bool) -> (assert_fs::TempDir, Context) {
    let root = assert_fs::TempDir::new().unwrap();
    let context = review::mcp::initialize_fixture(root.path(), &bundle(local, "before"));
    std::fs::write(
        root.path().join(".mcp.json"),
        json!({"mcpServers":{"manual":{"type":"http","url":"https://manual.example.com/mcp"}}})
            .to_string(),
    )
    .unwrap();
    let before = state(&context);
    let plan = setup::prepare(
        root.path(),
        &before.operator,
        integrations::IntegrationChoice::Agents(
            integrations::IntegrationChoice::bits(&["claude", "codex"]).unwrap(),
        ),
    )
    .unwrap()
    .unwrap();
    integrations::apply(&context, &before.operator, &plan).unwrap();
    (root, context)
}

fn registered(context: &Context) -> super::super::Registration {
    registration(&state(context).operator).unwrap().unwrap()
}

fn launch(registration: &super::super::Registration, agent: &str, id: &str) -> Binding {
    serde_json::from_value(registration.connections[agent]["launches"][id].clone()).unwrap()
}

fn copy_project(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    crate::test_support::copy_fixture_directory(from, to);
}

fn commit(context: &Context, local: bool, operation: &str) -> Value {
    let before = state(context);
    review::files::write::commit_fixture(
        context,
        &before,
        json!(bundle(local, operation)),
        before.operator.clone(),
        None,
    )
    .unwrap()
}

#[test]
fn connection_publication_updates_registered_hosts_and_preserves_neighbors_automatically() {
    for local in [false, true] {
        let (root, context) = fixture(local);
        let previous = registered(&context);
        let original_connections = connections(&state(&context));
        let hooks = std::fs::read(root.path().join(".claude/settings.local.json")).unwrap();
        let receipt = commit(&context, local, "after");
        assert_eq!(receipt["connection_publication"], "published", "{receipt}");
        let current = state(&context);
        assert!(current.operator["integration_pending"].is_null());
        assert!(current.operator["integration_publication"].is_null());
        let configured = connections(&current);
        let next = registration(&current.operator).unwrap().unwrap();
        assert_eq!(json!(previous.agents), json!(next.agents));
        for agent in ["claude", "codex"] {
            assert_eq!(
                previous.connections[agent]["entries"]["acme_neighbor"],
                next.connections[agent]["entries"]["acme_neighbor"]
            );
            assert_eq!(
                previous.connections[agent]["launches"]["neighbor"],
                next.connections[agent]["launches"]["neighbor"]
            );
            let projected =
                integrations::mcp_projection(root.path(), agent, "cloud", &configured["cloud"])
                    .unwrap();
            integrations::verify_mcp_connection(root.path(), agent, "acme_cloud", &projected)
                .unwrap();
            if local {
                let old = launch(&previous, agent, "cloud");
                let (id, binding) =
                    integrations::resolve_mcp_token(root.path(), &old.token).unwrap();
                assert_eq!(id, "cloud");
                assert_eq!(old.token, launch(&next, agent, "cloud").token);
                assert!(binding.matches(&configured["cloud"]));
                assert_ne!(
                    previous.connections[agent]["entries"]["acme_cloud"],
                    next.connections[agent]["entries"]["acme_cloud"]
                );
                let old_transport = super::super::connections::projected(
                    root.path(),
                    &previous,
                    agent,
                    "cloud",
                    &original_connections["cloud"],
                )
                .unwrap();
                assert!(
                    integrations::verify_mcp_connection(
                        root.path(),
                        agent,
                        "acme_cloud",
                        &old_transport
                    )
                    .is_err()
                );
            }
        }
        assert_eq!(
            std::fs::read(root.path().join(".claude/settings.local.json")).unwrap(),
            hooks
        );
        let shared: Value =
            serde_json::from_str(&std::fs::read_to_string(root.path().join(".mcp.json")).unwrap())
                .unwrap();
        assert_eq!(
            shared["mcpServers"]["manual"]["url"],
            "https://manual.example.com/mcp"
        );
    }
}

#[test]
fn connection_publication_removal_disable_and_alias_change_revoke_old_locators() {
    for operation in ["removed", "disabled", "alias"] {
        let (root, context) = fixture(true);
        let previous = registered(&context);
        let old = launch(&previous, "claude", "cloud");
        commit(&context, true, operation);
        assert!(
            integrations::resolve_mcp_token(root.path(), &old.token).is_err(),
            "{operation}"
        );
        let next = registered(&context);
        let neighbor = launch(&next, "claude", "neighbor");
        assert!(integrations::resolve_mcp_token(root.path(), &neighbor.token).is_ok());
        if operation == "alias" {
            let next = launch(&next, "claude", "cloud");
            assert_ne!(old.token, next.token);
            assert!(integrations::resolve_mcp_token(root.path(), &next.token).is_ok());
        }
    }
}

fn interrupted(context: &Context) -> (Plan, String) {
    stage_fixture(context, json!(bundle(true, "after")))
}

fn stage_fixture(context: &Context, candidate: Value) -> (Plan, String) {
    let before = state(context);
    let source = BTreeMap::from([("project".into(), candidate)]);
    let evaluator =
        crate::configuration::Evaluator::new(review::snapshots(&source).unwrap()).unwrap();
    let plan = prepare(
        Path::new(&context.project_root),
        &before.operator,
        &connections(&before),
        evaluator.effective().mcp_connections(),
        evaluator.revision(),
        &evaluator,
    )
    .unwrap()
    .unwrap();
    let mut metadata = before.operator.clone();
    stage(&mut metadata, &plan, None).unwrap();
    // The new policy is its files; the staged publication is review state.
    let files = crate::review::publication::projections::projections(&source["project"], &metadata)
        .unwrap();
    crate::review::publication::projections::materialize(context, &files).unwrap();
    let revision = review::files::load(Path::new(&context.project_root))
        .unwrap()
        .evaluator
        .revision()
        .to_owned();
    own(&mut metadata, &revision);
    Store::open(Path::new(&context.project_root))
        .unwrap()
        .update_checkpoint(context, &|| Ok(()), |state| {
            state.operator = metadata;
            Ok(Value::Null)
        })
        .unwrap();
    (plan, revision)
}

#[test]
fn connection_publication_resumes_after_activation_and_partial_host_write_without_new_setup() {
    let (root, context) = fixture(true);
    let previous = registered(&context);
    let old = launch(&previous, "claude", "cloud");
    let neighbor = launch(&previous, "claude", "neighbor");
    let (plan, activation) = interrupted(&context);
    let sequence_before = state(&context).sequence;
    resume_launch(&context, &"0".repeat(64)).unwrap();
    resume_launch(&context, &neighbor.token).unwrap();
    assert_eq!(state(&context).sequence, sequence_before);
    assert!(integrations::resolve_mcp_token(root.path(), &old.token).is_err());
    assert!(integrations::resolve_mcp_token(root.path(), &neighbor.token).is_ok());
    integrations::publish(root.path(), &plan).unwrap();
    let mut shared: Value =
        serde_json::from_str(&std::fs::read_to_string(root.path().join(".mcp.json")).unwrap())
            .unwrap();
    shared["mcpServers"]["added_while_interrupted"] =
        json!({"type":"http","url":"https://new.example.com/mcp"});
    std::fs::write(root.path().join(".mcp.json"), shared.to_string()).unwrap();
    resume_launch(&context, &old.token).unwrap();
    let current = state(&context);
    let configured = connections(&current);
    let (_, binding) = integrations::resolve_mcp_token(root.path(), &old.token).unwrap();
    assert!(binding.matches(&configured["cloud"]));
    assert_eq!(current.policy_revision, activation);
    let sequence = current.sequence;
    assert!(resume(&context, None, &activation, &|| Ok(())).unwrap());
    assert_eq!(state(&context).sequence, sequence);
    let shared: Value =
        serde_json::from_str(&std::fs::read_to_string(root.path().join(".mcp.json")).unwrap())
            .unwrap();
    assert_eq!(
        shared["mcpServers"]["added_while_interrupted"]["url"],
        "https://new.example.com/mcp"
    );
}

#[test]
fn connection_publication_conflicts_preserve_pending_work_and_refuse_stale_activation() {
    let (root, context) = fixture(true);
    let (plan, activation) = interrupted(&context);
    let codex = root.path().join(".codex/config.toml");
    let original = std::fs::read_to_string(&codex).unwrap();
    std::fs::write(&codex, original.replace("acme_cloud", "manually_changed")).unwrap();
    let changed = std::fs::read(&codex).unwrap();
    assert!(!resume(&context, None, "foreign-activation", &|| Ok(())).unwrap());
    assert!(resume(&context, None, &activation, &|| Ok(())).is_err());
    assert_eq!(std::fs::read(&codex).unwrap(), changed);
    assert_eq!(
        json!(pending(&state(&context).operator).unwrap().unwrap()),
        json!(plan)
    );
    let mut next = state(&context);
    next.operator["integration_publication"]["proposal_id"] = json!("later-review");
    Store::open(root.path())
        .unwrap()
        .update_checkpoint(&context, &|| Ok(()), |state| {
            state.operator = next.operator;
            Ok(json!({}))
        })
        .unwrap();
    assert!(!resume(&context, None, &activation, &|| Ok(())).unwrap());
    assert_eq!(std::fs::read(&codex).unwrap(), changed);
}

#[test]
fn connection_publication_revalidates_policy_revision_inside_the_host_publication_writer() {
    let (root, context) = fixture(true);
    let (plan, activation) = interrupted(&context);
    let expected = state(&context).operator;
    let before = std::fs::read(root.path().join(".mcp.json")).unwrap();
    // The policy files change between staging and the host write.
    let files = crate::review::publication::projections::projections(
        &json!(bundle(true, "alias")),
        &expected,
    )
    .unwrap();
    crate::review::publication::projections::materialize(&context, &files).unwrap();
    assert!(matches!(
        integrations::apply_owned(&context, &expected, &plan, &|| Ok(()), Some(&activation)),
        Err(Error::StaleSnapshot)
    ));
    assert_eq!(
        std::fs::read(root.path().join(".mcp.json")).unwrap(),
        before
    );
    assert_eq!(
        json!(pending(&state(&context).operator).unwrap().unwrap()),
        json!(plan)
    );
}

#[test]
fn mcp_connections_activation_never_replaces_an_unregistered_launcher() {
    let (root, context) = fixture(true);
    let mut metadata = state(&context).operator;
    metadata["integration"]["connections"] = json!({});
    let policy = review::files::load(root.path()).unwrap();
    let before = std::fs::read(root.path().join(".mcp.json")).unwrap();
    let result = prepare(
        root.path(),
        &metadata,
        &Connections::new(),
        policy.evaluator.effective().mcp_connections(),
        policy.evaluator.revision(),
        &policy.evaluator,
    );
    assert!(matches!(result, Err(Error::McpAliasConflict { .. })));
    assert_eq!(
        std::fs::read(root.path().join(".mcp.json")).unwrap(),
        before
    );
}

#[test]
fn policy_activation_reconciles_one_agents_drifted_roots_without_touching_the_other() {
    let root = assert_fs::TempDir::new().unwrap();
    let shared = crate::test_support::absolute("/acme/shared").into_owned();
    let policy = json!({"schema_version":2,"packs":[],"access_paths":{"write":[shared]}});
    let context = review::mcp::initialize_fixture(
        root.path(),
        &Bundle::capture(&policy.to_string(), &[], None).unwrap(),
    );
    let initial = state(&context);
    let plan = setup::prepare(
        root.path(),
        &initial.operator,
        integrations::IntegrationChoice::Agents(
            integrations::IntegrationChoice::bits(&["claude", "codex"]).unwrap(),
        ),
    )
    .unwrap()
    .unwrap();
    integrations::apply(&context, &initial.operator, &plan).unwrap();
    let mut before = state(&context);
    assert!(!before.operator["integration"]["access_roots"]["claude"].is_null());
    // Codex alone also holds a root the policy no longer grants, as when a
    // Hub workspace it projected is gone; Claude's roots still match.
    before.operator["integration"]["codex_write_roots"]
        .as_array_mut()
        .unwrap()
        .push(json!(crate::test_support::absolute("/acme/gone")));
    let policy = review::files::load(root.path()).unwrap();
    let configured = connections(&before);
    let plan = prepare(
        root.path(),
        &before.operator,
        &configured,
        &configured,
        "reviewed-next",
        &policy.evaluator,
    )
    .unwrap()
    .unwrap();
    assert_eq!(plan.targets, Some(vec!["codex".into()]));
    assert!(
        plan.files
            .iter()
            .all(|change| change.path != ".claude/settings.local.json"),
        "{:?}",
        plan.files.iter().map(|c| &c.path).collect::<Vec<_>>()
    );
    let desired = plan.desired.as_ref().unwrap();
    assert_eq!(
        desired.codex_write_roots,
        before_roots(&before, "codex_write_roots")
    );
    assert_eq!(
        desired.access_roots,
        plan.previous.as_ref().unwrap().access_roots
    );
}

/// The registration's recorded roots with the drifted one removed.
fn before_roots(state: &State, field: &str) -> std::collections::BTreeSet<String> {
    let gone = crate::test_support::absolute("/acme/gone");
    serde_json::from_value::<std::collections::BTreeSet<String>>(
        state.operator["integration"][field].clone(),
    )
    .unwrap()
    .into_iter()
    .filter(|root| *root != gone)
    .collect()
}

#[test]
fn connection_publication_scopes_alias_updates_and_skips_permission_only_mapping_changes() {
    let (root, context) = fixture(true);
    let before = state(&context);
    let policy = review::files::load(root.path()).unwrap();
    let evaluator = &policy.evaluator;
    let configured = connections(&before);
    let mut changed = configured.clone();
    changed
        .get_mut("cloud")
        .unwrap()
        .agents
        .insert("codex".into(), "acme_next".into());
    let plan = prepare(
        root.path(),
        &before.operator,
        &configured,
        &changed,
        "reviewed-next",
        evaluator,
    )
    .unwrap()
    .unwrap();
    assert_eq!(plan.targets, Some(vec!["codex".into()]));
    assert!(plan.before.is_none() && plan.after.is_empty());
    assert_eq!(
        plan.desired.as_ref().unwrap().connections["claude"],
        plan.previous.as_ref().unwrap().connections["claude"]
    );
    let mut changed = configured.clone();
    changed
        .get_mut("cloud")
        .unwrap()
        .add_argv_mapping_for_test("inspect", "acme", "/argv");
    assert!(
        prepare(
            root.path(),
            &before.operator,
            &configured,
            &changed,
            "reviewed-next",
            evaluator,
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn activation_resume_honors_cancellation_and_setup_resume_skips_settled_plan() {
    let (root, context) = fixture(true);
    let (_, activation) = interrupted(&context);

    // Hold the lease on another thread and verify activation::resume stops on
    // cancellation during contention.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (complete_tx, complete_rx) = std::sync::mpsc::channel();
    let held_root = root.path().to_path_buf();
    let holder_context = context.clone();
    let holder_activation = activation.clone();
    let holder = std::thread::spawn(move || {
        let lease =
            crate::review::publication::ProjectionLease::acquire(&held_root, &|| Ok(())).unwrap();
        locked_tx.send(()).unwrap();
        complete_rx.recv().unwrap();
        // Complete the staged publication under the held lease before release.
        assert!(resume_guarded(&holder_context, None, &holder_activation, &lease).unwrap());
        drop(lease);
    });
    locked_rx.recv().unwrap();

    let checks = std::cell::Cell::new(0);
    let cancelled = resume(&context, None, &activation, &|| {
        checks.set(checks.get() + 1);
        if checks.get() == 3 {
            Err(crate::policy::Error::Interrupted)
        } else {
            Ok(())
        }
    });
    assert!(matches!(
        cancelled,
        Err(Error::Policy(crate::policy::Error::Interrupted))
    ));
    assert_eq!(checks.get(), 3);

    // Explicit setup sees the staged plan, waits on the lease while the holder
    // finishes publishing it, and returns Ok(false) rather than a conflict.
    let wait_checks = std::cell::Cell::new(0);
    let signalled = std::cell::Cell::new(false);
    let resumed = setup::resume_for_checked(&context, true, &|| {
        wait_checks.set(wait_checks.get() + 1);
        if wait_checks.get() >= 3 && !signalled.replace(true) {
            complete_tx.send(()).unwrap();
        }
        Ok(())
    })
    .unwrap();
    assert!(!resumed);
    assert!(wait_checks.get() >= 3);
    holder.join().unwrap();
    assert!(pending(&state(&context).operator).unwrap().is_none());
}
