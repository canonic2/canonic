use super::*;
use crate::{
    configuration::Bundle,
    review::{
        self,
        integrations::{self, IntegrationChoice, setup},
    },
};
use serde_json::json;

const CONFIG: &str = super::super::codex_permissions::CONFIG;

fn roots(names: &[&str]) -> Roots {
    names.iter().map(|s| (*s).to_owned()).collect()
}

/// The Codex merge, returning the new file and the roots Shield owns.
fn merge(
    source: Option<&str>,
    previous: &Roots,
    selected: &Roots,
) -> Result<(Option<String>, Roots), Error> {
    let merged = access::merge(destination("codex")?, source, previous, selected)
        .map_err(|_| malformed("codex"))?;
    Ok((merged.source, merged.owned))
}

/// Whether the Codex file holds `owned`; shadows the module's agent form.
fn holds(source: Option<&str>, owned: &Roots) -> Result<bool, Error> {
    super::holds("codex", source, owned)
}

fn holds_codex(source: Option<&str>, owned: &Roots) -> bool {
    holds(source, owned).unwrap()
}

fn listed(source: Option<&str>) -> Vec<String> {
    access::present(destination("codex").unwrap(), source).unwrap()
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
    assert!(holds_codex(Some(&removed), &roots(&[&host])));
    assert!(!holds_codex(Some(&removed), &roots(&[&shield])));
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
    assert_eq!(listed(removed.as_deref()), [shield]);
    assert!(removed.unwrap().contains("network_access = false"));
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
        claude_mcp_bindings: std::collections::BTreeMap::new(),
        codex_mcp_bindings: std::collections::BTreeMap::new(),
    };
    let source = format!("[sandbox_workspace_write]\nwritable_roots = [{shield:?}]\n");
    let (cancelled, remaining) = recover(&plan, "codex", Some(&source), false).unwrap();
    assert!(!holds_codex(cancelled.as_deref(), &roots(&[&shield])));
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
    assert!(holds_codex(source.as_deref(), &owned));
    assert!(source.unwrap().contains("network_access = false"));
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
        claude_mcp_bindings: std::collections::BTreeMap::new(),
        codex_mcp_bindings: std::collections::BTreeMap::new(),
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
    let (reviewed, ownership) = recover(&plan, "codex", Some(&edited), true).unwrap();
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
        let (after, ownership) = recover(&plan, "codex", Some(&current), review).unwrap();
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

#[test]
fn claude_and_gemini_get_write_grants_without_the_project_root_or_read_grants() {
    for agent in ["claude", "gemini"] {
        let project = assert_fs::TempDir::new().unwrap();
        let root = project.path().canonicalize().unwrap();
        let shared = crate::test_support::absolute("/acme/shared").into_owned();
        let local = crate::test_support::absolute("/acme/local").into_owned();
        let inner = crate::test_support::absolute("/acme/shared/inner");
        let user = crate::test_support::absolute("/acme/user");
        let context = review::mcp::initialize_fixture(&root, &bundle(&shared, &local));
        let destination = access::destination(agent).unwrap();
        let path = root.join(destination.file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A user's own entry, and one inside a granted folder, stay theirs.
        let (seeded, _) = access::merge(destination, None, &Roots::new(), &roots(&[&user, &inner]))
            .map(|merged| (merged.source.unwrap(), merged.owned))
            .unwrap();
        std::fs::write(&path, &seeded).unwrap();
        let store = review::storage::Store::open(&root).unwrap();
        let state = store.read_following_files().unwrap();
        let plan = setup::prepare(&root, &state.operator, IntegrationChoice::agent(agent))
            .unwrap()
            .unwrap();
        integrations::apply(&context, &state.operator, &plan).unwrap();
        let read = || std::fs::read_to_string(&path).ok();
        let present = access::present(destination, read().as_deref()).unwrap();
        // Windows writes native separators; compare paths, not spellings.
        let slashed = |path: &str| path.replace('\\', "/");
        let written: Vec<String> = present.iter().map(|entry| slashed(entry)).collect();
        assert!(
            written.contains(&slashed(&shared)) && written.contains(&slashed(&local)),
            "{agent}: {present:?}"
        );
        assert!(
            !present.contains(&root.to_str().unwrap().to_owned()),
            "{agent}"
        );
        assert!(
            !present.iter().any(|entry| entry.contains("/acme/read")),
            "{agent}"
        );
        let registered = integrations::registration(&store.read_checkpoint().unwrap().operator)
            .unwrap()
            .unwrap();
        let recorded: Vec<String> = owned(Some(&registered)).unwrap()[agent]
            .iter()
            .map(|entry| slashed(entry))
            .collect();
        assert_eq!(recorded, [slashed(&local), slashed(&shared)], "{agent}");
        // Detaching withdraws only Shield's entries.
        let state = store.read_following_files().unwrap();
        let detach = setup::prepare(
            &root,
            &state.operator,
            IntegrationChoice::RemoveAgents(IntegrationChoice::bits(&[agent]).unwrap()),
        )
        .unwrap()
        .unwrap();
        integrations::apply(&context, &state.operator, &detach).unwrap();
        let present = access::present(destination, read().as_deref()).unwrap();
        // The seeded order (a sorted set) stays as it was.
        assert_eq!(present, [inner.clone(), user.clone()], "{agent}");
    }
}

#[test]
fn ownership_reads_both_fields_and_refuses_unknown_agents() {
    let project = assert_fs::TempDir::new().unwrap();
    let shared = crate::test_support::absolute("/acme/shared").into_owned();
    let mut registered = setup::desired(project.path()).unwrap();
    record(
        &mut registered,
        Ownership::from([
            ("codex".to_owned(), roots(&[&shared])),
            ("claude".to_owned(), roots(&[&shared])),
        ]),
    );
    // Codex stays in the field earlier releases read.
    assert_eq!(registered.codex_write_roots, roots(&[&shared]));
    assert!(!registered.access_roots.contains_key("codex"));
    let mut metadata = json!({"integration": registered});
    let read = integrations::registration(&metadata).unwrap().unwrap();
    assert_eq!(owned(Some(&read)).unwrap().len(), 2);
    for agent in ["copilot-cli", "codex"] {
        metadata["integration"]["access_roots"][agent] = json!([shared]);
        let read = integrations::registration(&metadata).unwrap().unwrap();
        assert!(owned(Some(&read)).is_err(), "{agent}");
        metadata["integration"]["access_roots"]
            .as_object_mut()
            .unwrap()
            .remove(agent);
    }
}

/// Hub's workspace folders are machine paths: they go only into a settings
/// file Git ignores, while the policy's own write grants are unchanged.
#[test]
fn hub_members_go_only_into_settings_files_git_ignores() {
    let project = PathBuf::from(crate::test_support::absolute("/acme/main").into_owned());
    let granted = PathBuf::from(crate::test_support::absolute("/acme/cache").into_owned());
    let member = PathBuf::from(crate::test_support::absolute("/acme/feature").into_owned());
    let agents: Vec<&Destination> = ["claude", "codex"]
        .into_iter()
        .map(|agent| destination(agent).unwrap())
        .collect();
    let path = |path: &PathBuf| path.to_str().unwrap().to_owned();
    let ignored = roots(&[".claude/settings.local.json"]);
    let ownership = by_agent(
        &agents,
        &project,
        vec![project.clone(), granted.clone()],
        std::slice::from_ref(&member),
        &ignored,
    )
    .unwrap();
    assert_eq!(
        ownership["claude"],
        roots(&[&path(&granted), &path(&member)])
    );
    assert_eq!(
        ownership["codex"],
        roots(&[&path(&project), &path(&granted)])
    );
}

#[cfg(unix)]
fn git(root: &Path, arguments: &[&str]) {
    let status = std::process::Command::new(shield_native::GIT_EXECUTABLE)
        .args(arguments)
        .current_dir(root)
        .status()
        .unwrap();
    assert!(status.success(), "git {arguments:?}");
}

#[cfg(unix)]
#[test]
fn git_decides_which_settings_files_are_ignored() {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path();
    git(root, &["init", "--quiet"]);
    std::fs::write(root.join(".gitignore"), ".claude/settings.local.json\n").unwrap();
    let claude = ".claude/settings.local.json";
    let files = [claude, ".codex/config.toml"];
    let ignored = super::super::prefix_rules::ignored;
    assert_eq!(ignored(root, &files), roots(&[claude]));
    // A tracked file is committed even where an ignore pattern matches it.
    std::fs::create_dir(root.join(".claude")).unwrap();
    std::fs::write(root.join(claude), "{}").unwrap();
    git(root, &["add", "--force", claude]);
    assert!(ignored(root, &files).is_empty());
    // From a folder inside the work tree, paths stay relative to that folder.
    let nested = root.join("acme");
    std::fs::create_dir_all(nested.join(".claude")).unwrap();
    std::fs::write(root.join(".gitignore"), "settings.local.json\n").unwrap();
    assert_eq!(ignored(&nested, &files), roots(&[claude]));
}
