use super::*;
use crate::{
    configuration::Bundle,
    review::{
        self,
        integrations::{self, IntegrationChoice, setup},
    },
};
use serde_json::json;
use std::collections::BTreeMap;

fn roots(names: &[&str]) -> Roots {
    names.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn codex_write_roots_preserve_host_entries_and_legacy_markers() {
    let host = crate::test_support::absolute("/acme/host");
    let shield = crate::test_support::absolute("/acme/shield");
    let source = format!(
        "# canonic:begin sandbox_workspace_write (generated from .canonic/policies/fs.yml; edits here are replaced)\n[sandbox_workspace_write]\nwritable_roots = [{host:?}]\nnetwork_access = false\n[other]\nsetting = true\n# canonic:end sandbox_workspace_write\n"
    );
    let selected = roots(&[&host, &shield]);
    let (installed, owned) = merge(Some(&source), &Roots::new(), &selected).unwrap();
    assert_eq!(owned, roots(&[&shield]));
    let (again, same) = merge(installed.as_deref(), &owned, &selected).unwrap();
    assert_eq!(installed, again);
    assert_eq!(owned, same);
    let (removed, empty) = merge(again.as_deref(), &owned, &Roots::new()).unwrap();
    let removed = removed.unwrap();
    assert!(empty.is_empty());
    assert!(removed.contains("network_access = false") && removed.contains("setting = true"));
    assert!(removed.contains("canonic:begin") && removed.contains("canonic:end"));
    assert!(holds(Some(&removed), &roots(&[&host])).unwrap());
    assert!(!holds(Some(&removed), &roots(&[&shield])).unwrap());
}

#[test]
fn codex_write_roots_reject_malformed_settings_and_receipts() {
    let selected = roots(&[&crate::test_support::absolute("/acme/write")]);
    for source in [
        "invalid = [",
        "sandbox_workspace_write = false",
        "[sandbox_workspace_write]\nwritable_roots = false",
        "[sandbox_workspace_write]\nwritable_roots = [1]",
    ] {
        assert!(merge(Some(source), &Roots::new(), &selected).is_err());
    }
    let project = assert_fs::TempDir::new().unwrap();
    let mut registered = setup::desired(project.path()).unwrap();
    registered.codex_write_roots = roots(&["../escape"]);
    assert!(owned(Some(&registered)).is_err());
}

#[test]
fn codex_write_roots_preserve_duplicate_and_inline_host_entries() {
    let shield = crate::test_support::absolute("/acme/shield");
    let source = format!(
        "sandbox_workspace_write = {{ writable_roots = [{shield:?}, {shield:?}], network_access = false }}\n"
    );
    let (removed, owned) = merge(Some(&source), &roots(&[&shield]), &Roots::new()).unwrap();
    assert!(owned.is_empty());
    let doc = document(removed.as_deref()).unwrap();
    assert_eq!(list(&doc).unwrap().unwrap().len(), 1);
    assert_eq!(doc[TABLE]["network_access"].as_bool(), Some(false));
}

#[test]
fn codex_write_roots_cancel_cannot_restore_withdrawn_grants() {
    let project = assert_fs::TempDir::new().unwrap();
    let shield = crate::test_support::absolute("/acme/shield");
    let previous = setup::desired(project.path()).unwrap();
    let mut metadata = json!({"integration": previous});
    metadata["integration"]["codex_write_roots"] = json!([shield]);
    let previous = integrations::registration(&metadata).unwrap().unwrap();
    let plan = Plan {
        targets: Some(vec!["codex".into()]),
        scope_reason: None,
        policy_revision: None,
        prefix_review: None,
        before: None,
        after: "{}".into(),
        desired: Some(setup::desired(project.path()).unwrap()),
        previous: Some(previous),
        files: vec![],
        handed_over: vec![],
        claude_mcp_bindings: BTreeMap::new(),
        codex_mcp_bindings: BTreeMap::new(),
    };
    let source = format!("[sandbox_workspace_write]\nwritable_roots = [{shield:?}]\n");
    let file = files::Change {
        path: CONFIG.into(),
        before: Some(source.clone()),
        after: None,
    };
    let (cancelled, remaining, _) = recover(&plan, &file, Some(&source), false).unwrap();
    assert!(!holds(cancelled.as_deref(), &roots(&[&shield])).unwrap());
    assert!(remaining.is_empty());
}

#[test]
fn codex_write_roots_add_to_inline_table_without_array_and_read_old_receipt() {
    let root = crate::test_support::absolute("/acme/write");
    let (source, owned) = merge(
        Some("sandbox_workspace_write = { network_access = false }\n"),
        &Roots::new(),
        &roots(&[&root]),
    )
    .unwrap();
    assert_eq!(owned, roots(&[&root]));
    assert!(holds(source.as_deref(), &owned).unwrap());
    assert_eq!(
        document(source.as_deref()).unwrap()[TABLE]["network_access"].as_bool(),
        Some(false)
    );
    let project = assert_fs::TempDir::new().unwrap();
    let mut old = json!({"integration": setup::desired(project.path()).unwrap()});
    old["integration"]
        .as_object_mut()
        .unwrap()
        .remove("codex_write_roots");
    assert!(
        integrations::registration(&old)
            .unwrap()
            .unwrap()
            .codex_write_roots
            .is_empty()
    );
}

fn root_plan(project: &Path, before: &str, previous: &Roots, desired: &Roots) -> Plan {
    let mut previous_registration = setup::desired(project).unwrap();
    previous_registration.codex_write_roots = previous.clone();
    let mut desired_registration = previous_registration.clone();
    let (after, ownership) = merge(Some(before), previous, desired).unwrap();
    desired_registration.codex_write_roots = ownership;
    Plan {
        targets: Some(vec!["codex".into()]),
        scope_reason: None,
        policy_revision: None,
        prefix_review: None,
        before: None,
        after: "{}".into(),
        previous: Some(previous_registration),
        desired: Some(desired_registration),
        files: vec![files::Change {
            path: CONFIG.into(),
            before: Some(before.into()),
            after,
        }],
        handed_over: vec![],
        claude_mcp_bindings: BTreeMap::new(),
        codex_mcp_bindings: BTreeMap::new(),
    }
}

#[test]
fn codex_write_roots_retry_refuses_unproven_additions_with_either_marker() {
    let project = assert_fs::TempDir::new().unwrap();
    let added = crate::test_support::absolute("/acme/write");
    let plan = root_plan(
        project.path(),
        "model = 'acme'\n",
        &Roots::new(),
        &roots(&[&added]),
    );
    std::fs::create_dir(project.path().join(".codex")).unwrap();
    std::fs::write(
        project.path().join(CONFIG),
        plan.files[0].before.as_ref().unwrap(),
    )
    .unwrap();
    // Current-before must remain valid on the first invocation and a safe retry.
    for started in [false, true] {
        files::validate_native_publication(project.path(), &plan, started, false).unwrap();
    }
    files::publish_plan(project.path(), &plan).unwrap();
    files::validate_native_publication(project.path(), &plan, true, true).unwrap();
    for started in [false, true] {
        assert!(files::validate_native_publication(project.path(), &plan, started, false).is_err());
    }
    let edited =
        format!("model = 'user'\n[sandbox_workspace_write]\nwritable_roots = [{added:?}]\n");
    std::fs::write(project.path().join(CONFIG), &edited).unwrap();
    assert!(files::publish_plan(project.path(), &plan).is_err());
    for started in [false, true] {
        assert!(files::validate_native_publication(project.path(), &plan, started, false).is_err());
    }
    let (reviewed, ownership, _) = recover(&plan, &plan.files[0], Some(&edited), true).unwrap();
    assert!(ownership.is_empty());
    assert!(holds(reviewed.as_deref(), &roots(&[&added])).unwrap());
    assert!(reviewed.unwrap().contains("model = 'user'"));
}

#[test]
fn codex_write_roots_recovery_preserves_current_user_roots_and_settings() {
    let project = assert_fs::TempDir::new().unwrap();
    let host = crate::test_support::absolute("/acme/host");
    let user = crate::test_support::absolute("/acme/user");
    let withdrawn = crate::test_support::absolute("/acme/withdrawn");
    let retained = crate::test_support::absolute("/acme/retained");
    let added = crate::test_support::absolute("/acme/added");
    let before = format!(
        "model = 'acme'\n[sandbox_workspace_write]\nwritable_roots = [{host:?}, {withdrawn:?}, {retained:?}]\n"
    );
    let plan = root_plan(
        project.path(),
        &before,
        &roots(&[&withdrawn, &retained]),
        &roots(&[&retained, &added]),
    );
    // User removed host/retained and added user/added independently. Neither
    // recovery path may claim the same-valued pending addition.
    let current = format!(
        "model = 'user'\n[sandbox_workspace_write]\nnetwork_access = false\nwritable_roots = [{user:?}, {added:?}, {withdrawn:?}]\n"
    );
    for review in [false, true] {
        let (after, ownership, _) = recover(&plan, &plan.files[0], Some(&current), review).unwrap();
        assert!(holds(after.as_deref(), &roots(&[&user, &added])).unwrap());
        assert!(!holds(after.as_deref(), &roots(&[&host])).unwrap());
        assert!(!holds(after.as_deref(), &roots(&[&withdrawn])).unwrap());
        assert_eq!(
            ownership,
            if review {
                roots(&[&retained])
            } else {
                Roots::new()
            }
        );
        assert_eq!(
            holds(after.as_deref(), &roots(&[&retained])).unwrap(),
            review
        );
        let after = after.unwrap();
        assert!(after.contains("model = 'user'"));
        assert!(after.contains("network_access = false"));
    }
}

fn bundle(shared: &str, local: &str) -> Bundle {
    Bundle::capture_layers(
        &json!({"schema_version":2,"packs":[],"access_paths":{"write":[".",shared],"read":[crate::test_support::absolute("/acme/read")]}}).to_string(),
        Some(&json!({"schema_version":2,"access_paths":{"write":[local]}}).to_string()),
        &[], None, None, &[]).unwrap()
}

fn policy_root(path: &str) -> String {
    // Publication uses native separators; `absolute` only supplies a drive on Windows.
    crate::location::lexical_path(Path::new(crate::test_support::absolute(path).as_ref()))
        .to_str()
        .unwrap()
        .to_owned()
}

// Hub publication requires POSIX hooks; Windows uses direct Codex setup.
#[cfg(not(windows))]
#[test]
fn codex_write_roots_handover_preserves_coverage_until_hub_detach() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path();
    let shared = policy_root("/acme/shared");
    let local = policy_root("/acme/local");
    let host = crate::test_support::absolute("/acme/host");
    let context = review::mcp::initialize_fixture(root, &bundle(&shared, &local));
    std::fs::create_dir(root.join(".codex")).unwrap();
    std::fs::write(
        root.join(CONFIG),
        format!("[sandbox_workspace_write]\nwritable_roots = [{host:?}]\n"),
    )
    .unwrap();
    std::fs::create_dir(root.join(".hub")).unwrap();
    std::fs::write(root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let store = review::storage::Store::open(root).unwrap();
    for agent in ["codex", "hub"] {
        let state = store.read_following_files().unwrap();
        let plan = setup::prepare(root, &state.operator, IntegrationChoice::agent(agent))
            .unwrap()
            .unwrap();
        if agent == "hub" {
            assert!(plan.handed_over.iter().any(|agent| agent == "codex"));
            assert!(plan.desired.as_ref().unwrap().native_covers("codex"));
            assert!(!plan.desired.as_ref().unwrap().codex_write_roots.is_empty());
        }
        integrations::apply(&context, &state.operator, &plan).unwrap();
    }
    let source = std::fs::read_to_string(root.join(CONFIG)).unwrap();
    assert!(holds(Some(&source), &roots(&[&host])).unwrap());
    assert!(holds(Some(&source), &roots(&[&shared, &local])).unwrap());
    let state = store.read_following_files().unwrap();
    let detach = setup::prepare(
        root,
        &state.operator,
        IntegrationChoice::RemoveAgents(IntegrationChoice::bits(&["hub"]).unwrap()),
    )
    .unwrap()
    .unwrap();
    integrations::apply(&context, &state.operator, &detach).unwrap();
    let source = std::fs::read_to_string(root.join(CONFIG)).unwrap();
    assert!(holds(Some(&source), &roots(&[&host])).unwrap());
    assert!(!holds(Some(&source), &roots(&[&shared])).unwrap());
    assert!(!holds(Some(&source), &roots(&[&local])).unwrap());
}

#[cfg(windows)]
#[test]
fn codex_write_roots_hub_handover_refusal_preserves_direct_registration() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path();
    let shared = policy_root("/acme/shared");
    let local = policy_root("/acme/local");
    let context = review::mcp::initialize_fixture(root, &bundle(&shared, &local));
    std::fs::create_dir(root.join(".hub")).unwrap();
    std::fs::write(root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let store = review::storage::Store::open(root).unwrap();
    let state = store.read_following_files().unwrap();
    let plan = setup::prepare(root, &state.operator, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    integrations::apply(&context, &state.operator, &plan).unwrap();
    let before = std::fs::read_to_string(root.join(CONFIG)).unwrap();
    assert!(holds(Some(&before), &roots(&[&shared, &local])).unwrap());
    let state = store.read_following_files().unwrap();
    assert!(matches!(
        setup::prepare(root, &state.operator, IntegrationChoice::agent("hub")),
        Err(Error::Invalid(
            "the Hub integration needs POSIX hook commands and is not available on Windows; set up claude or codex directly"
        ))
    ));
    assert_eq!(before, std::fs::read_to_string(root.join(CONFIG)).unwrap());
    assert_eq!(
        state.operator,
        store.read_following_files().unwrap().operator
    );
}

#[test]
fn codex_write_roots_follow_shared_local_activation_upkeep_disable_and_detach() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path().canonicalize().unwrap();
    let shared = policy_root("/acme/shared");
    let local = policy_root("/acme/local");
    let next = policy_root("/acme/next");
    let context = review::mcp::initialize_fixture(&root, &bundle(&shared, &local));
    std::fs::create_dir(root.join(".codex")).unwrap();
    let host = crate::test_support::absolute("/acme/host");
    std::fs::write(root.join(CONFIG), format!("# user settings\nmodel = 'acme'\n[sandbox_workspace_write]\nwritable_roots = [{host:?}]\nnetwork_access = false\n")).unwrap();
    let store = review::storage::Store::open(&root).unwrap();
    let state = store.read_following_files().unwrap();
    let plan = setup::prepare(&root, &state.operator, IntegrationChoice::agent("codex"))
        .unwrap()
        .unwrap();
    integrations::apply(&context, &state.operator, &plan).unwrap();
    let read = || std::fs::read_to_string(root.join(CONFIG)).unwrap();
    let expected = roots(&[root.to_str().unwrap(), &shared, &local]);
    assert!(holds(Some(&read()), &expected).unwrap());
    assert!(!holds(Some(&read()), &roots(&[&policy_root("/acme/read")])).unwrap());
    let before = read();
    integrations::agent_outputs::resume(&context, None).unwrap();
    integrations::agent_outputs::resume(&context, None).unwrap();
    assert_eq!(before, read());
    let state = store.read_following_files().unwrap();
    review::files::write::commit_fixture(
        &context,
        &state,
        json!(bundle(&shared, &next)),
        state.operator.clone(),
        None,
    )
    .unwrap();
    assert!(!holds(Some(&read()), &roots(&[&local])).unwrap());
    assert!(holds(Some(&read()), &roots(&[&next])).unwrap());
    review::mode::Prepared::new(&context, false)
        .unwrap()
        .commit(&context, &|| Ok(()))
        .unwrap();
    assert!(!holds(Some(&read()), &roots(&[&shared])).unwrap());
    integrations::agent_outputs::resume(&context, None).unwrap();
    assert!(
        integrations::registration(&store.read_checkpoint().unwrap().operator)
            .unwrap()
            .unwrap()
            .codex_write_roots
            .is_empty()
    );
    review::mode::Prepared::new(&context, true)
        .unwrap()
        .commit(&context, &|| Ok(()))
        .unwrap();
    assert!(holds(Some(&read()), &roots(&[&shared, &next])).unwrap());
    let state = store.read_following_files().unwrap();
    let plan = setup::prepare(
        &root,
        &state.operator,
        IntegrationChoice::RemoveAgents(IntegrationChoice::bits(&["codex"]).unwrap()),
    )
    .unwrap()
    .unwrap();
    integrations::apply(&context, &state.operator, &plan).unwrap();
    assert!(!holds(Some(&read()), &roots(&[&shared])).unwrap());
    assert!(holds(Some(&read()), &roots(&[&host])).unwrap());
    assert!(read().contains("network_access = false"));
    assert!(read().contains("model = 'acme'"));
}
