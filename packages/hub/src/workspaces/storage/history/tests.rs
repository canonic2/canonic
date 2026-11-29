//! History segments: durable appends, torn tails, replaced copies, rewrites
//! and overlays that keep the registry's own records.

use super::*;
use crate::workspaces::model::id;

fn operation(id: &str, workspace: &str, detail: &str) -> Operation {
    serde_json::from_value(serde_json::json!({
        "id": id, "workspace_id": workspace, "generation_id": id, "manager_id": id,
        "phase": "succeeded", "cancellation_requested": false, "detail": detail,
        "runtime_command": "stop_executions"
    }))
    .unwrap()
}

fn stop(id: &str, workspace: &str, finished: u64, detail: &str) -> Bundle {
    Bundle {
        id: id.to_owned(),
        finished,
        stop: Some(Vec::new()),
        operations: BTreeMap::from([(id.to_owned(), operation(id, workspace, detail))]),
        aliases: BTreeMap::from([(id.to_owned(), id.to_owned())]),
        ..Bundle::default()
    }
}

#[test]
fn segments_append_durably_ignore_a_torn_tail_and_keep_the_latest_copy() {
    let temp = tempfile::tempdir().unwrap();
    let (root, project) = (temp.path().join("state"), temp.path().join("project"));
    std::fs::create_dir_all(&root).unwrap();
    let workspace = id().unwrap();
    let (first, second) = (id().unwrap(), id().unwrap());
    assert_eq!(
        load(&root, &project, &workspace).unwrap(),
        [] as [Bundle; 0]
    );
    append(
        &root,
        &project,
        &workspace,
        &[stop(&first, &workspace, 1, "a")],
    )
    .unwrap();
    // A crash cut the next append short; the next append starts afresh.
    let path = segment(&root, &workspace).unwrap();
    let mut file = options().append(true).open(&path).unwrap();
    file.write_all(b"{\"id\":\"torn").unwrap();
    drop(file);
    assert_eq!(load(&root, &project, &workspace).unwrap().len(), 1);
    append(
        &root,
        &project,
        &workspace,
        &[
            stop(&second, &workspace, 2, "b"),
            stop(&first, &workspace, 1, "c"),
        ],
    )
    .unwrap();
    let loaded = load(&root, &project, &workspace).unwrap();
    assert_eq!(
        loaded.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
        [first.as_str(), second.as_str()]
    );
    assert_eq!(
        loaded[0].operations[&first].detail.as_deref(),
        Some("c"),
        "a later copy replaces the earlier one"
    );
    rewrite(&root, &project, &workspace, &loaded[1..]).unwrap();
    assert_eq!(load(&root, &project, &workspace).unwrap(), loaded[1..]);
    rewrite(&root, &project, &workspace, &[]).unwrap();
    assert!(!path.exists());
}

#[test]
fn a_segment_beyond_the_state_input_limit_stays_readable_appendable_and_compactable() {
    let temp = tempfile::tempdir().unwrap();
    let (root, project) = (temp.path().join("state"), temp.path().join("project"));
    std::fs::create_dir_all(&root).unwrap();
    let workspace = id().unwrap();
    let kept = id().unwrap();
    append(
        &root,
        &project,
        &workspace,
        &[stop(&kept, &workspace, 1, "kept")],
    )
    .unwrap();
    // Bundles retention has dropped, together past the 64 MiB input limit.
    let path = segment(&root, &workspace).unwrap();
    let mut file = options().append(true).open(&path).unwrap();
    let padding = "x".repeat(1024 * 1024);
    for _ in 0..66 {
        writeln!(
            file,
            "{{\"id\":\"{}\",\"pad\":\"{padding}\"}}",
            id().unwrap()
        )
        .unwrap();
    }
    file.write_all(b"{\"id\":\"torn").unwrap();
    drop(file);
    assert!(std::fs::metadata(&path).unwrap().len() > 64 * 1024 * 1024);
    let later = id().unwrap();
    append(
        &root,
        &project,
        &workspace,
        &[stop(&later, &workspace, 2, "later")],
    )
    .unwrap();
    let mut state = Registry::default();
    for bundle in [
        stop(&kept, &workspace, 1, ""),
        stop(&later, &workspace, 2, ""),
    ] {
        for (id, entry) in bundle.refs(&workspace) {
            state.history.insert(id, entry);
        }
    }
    let retained = retained(&state, &root, &workspace).unwrap();
    assert_eq!(
        retained.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
        [kept.as_str(), later.as_str()]
    );
    compact(&state, &root, &workspace).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() < 64 * 1024);
    assert_eq!(
        super::retained(&state, &root, &workspace).unwrap(),
        retained
    );
}

#[cfg(unix)]
#[test]
fn appends_refuse_a_linked_or_shared_segment_without_writing_through_it() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let (root, project) = (temp.path().join("state"), temp.path().join("project"));
    std::fs::create_dir_all(&root).unwrap();
    let workspace = id().unwrap();
    let bundle = stop(&id().unwrap(), &workspace, 1, "a");
    append(&root, &project, &workspace, std::slice::from_ref(&bundle)).unwrap();
    let path = segment(&root, &workspace).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let size = std::fs::metadata(&path).unwrap().len();
    assert!(append(&root, &project, &workspace, std::slice::from_ref(&bundle)).is_err());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size);
    std::fs::remove_file(&path).unwrap();
    let elsewhere = temp.path().join("elsewhere");
    std::fs::write(&elsewhere, "").unwrap();
    std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert!(append(&root, &project, &workspace, std::slice::from_ref(&bundle)).is_err());
    assert_eq!(std::fs::read(&elsewhere).unwrap(), b"");
}

#[test]
fn an_overlay_adds_history_without_replacing_registry_records() {
    let workspace = id().unwrap();
    let (kept, moved) = (id().unwrap(), id().unwrap());
    let mut state = Registry::default();
    state
        .operations
        .insert(kept.clone(), operation(&kept, &workspace, "registry"));
    let bundles = [
        stop(&kept, &workspace, 1, "history"),
        stop(&moved, &workspace, 2, "history"),
    ];
    let view = overlay(&state, &bundles);
    assert_eq!(view.operations[&kept].detail.as_deref(), Some("registry"));
    assert_eq!(view.operations[&moved].detail.as_deref(), Some("history"));
    assert_eq!(view.requests[&moved], moved);
    assert_eq!(view.stop_finished[&moved], 2);
    assert!(
        !state.operations.contains_key(&moved),
        "the registry is unchanged"
    );
    let refs = bundles[1].refs(&workspace);
    assert_eq!(refs[&moved].kind, HistoryKind::Stop);
    assert_eq!(refs[&moved].finished, 2);
}
