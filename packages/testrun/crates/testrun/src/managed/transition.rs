//! Settlement of what a lost manager left: records of this record layout
//! whose device actor is gone, such as a simulator or emulator a crashed or
//! killed manager booted. Running actors and leases held elsewhere are left
//! alone. What cannot be settled stays a reported blocker: records and lock
//! anchors are never deleted on the assumption that they are free.
use super::{Caller, Kind, service::Service, storage};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// Reconcile this layout's records whose device actor is gone and report
/// what remains, replacing the earlier report.
pub(super) async fn settle(service: Arc<Service>) {
    let mut blockers = Vec::new();
    for directory in unfinished(&service.root) {
        let caller = Caller::new(Some(service.clone()), service.root.clone(), Kind::Cli);
        if let Err(error) = caller.settle_stopped(&directory).await {
            blockers.push(json!({
                "kind":"lost_manager","directory":directory,"cause":error,
                "recoveryAction":"testrun manager retry","expiry":{"unknown":true},
            }));
        }
    }
    service.set_lost(blockers);
}

/// Pools of this layout with at least one actor whose cleanup needs attention.
fn unfinished_pools(root: &Path) -> impl Iterator<Item = PathBuf> {
    let prefix = format!("v{}-", super::WIRE);
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .take(4096)
        .flatten()
        .filter_map(move |entry| {
            if !entry.file_name().to_string_lossy().starts_with(&prefix) {
                return None;
            }
            let pool = entry.path();
            if crate::artifacts::check_private_directory(&pool).is_err() {
                return None;
            }
            for parent in
                std::iter::once(pool.clone()).chain(super::selection::target_directories(&pool))
            {
                let Ok(owners) = std::fs::read_dir(&parent) else {
                    continue;
                };
                for owner in owners.take(4096).flatten() {
                    if !owner.file_name().to_string_lossy().starts_with("o-") {
                        continue;
                    }
                    let actor = owner.path();
                    if incomplete(&actor) {
                        return Some(pool);
                    }
                }
            }
            None
        })
}

fn incomplete(actor: &Path) -> bool {
    // Discovery reads the scanned actor's own cleanup marker. Settlement
    // validates the owner record and lease before doing further work.
    storage::read::<Value>(&actor.join("owner.json"))
        .is_ok_and(|record| record.is_some_and(|record| record["directory"].is_string()))
        && storage::read::<Value>(&actor.join("cleanup.json"))
            .ok()
            .flatten()
            .is_none_or(|cleanup| cleanup["complete"] != true)
}

/// Records directories with unfinished cleanup, as recovery after a manager
/// loss finds them.
pub(super) fn unfinished(root: &Path) -> Vec<PathBuf> {
    unfinished_pools(root).collect()
}

/// Whether durable records show cleanup that recovery may settle: the rule
/// for starting an absent manager for a recovery request.
pub(crate) fn recovery_needed(root: &Path) -> bool {
    unfinished_pools(root).next().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(root: &Path, protocol: u32, cleanup: Option<bool>) -> PathBuf {
        let directory = root
            .join(format!("v{protocol}-acme"))
            .join(format!("o-{}", uuid::Uuid::new_v4().simple()));
        storage::directory(directory.parent().unwrap()).unwrap();
        storage::directory(&directory).unwrap();
        storage::write(
            &directory.join("owner.json"),
            &json!({"version":protocol,"task":"acme-task","target":format!("android:Acme-{}", uuid::Uuid::new_v4()),"epoch":"acme-epoch","directory":directory,"setup":false,"created":1}),
        )
        .unwrap();
        if let Some(complete) = cleanup {
            storage::write(
                &directory.join("cleanup.json"),
                &json!({"complete":complete}),
            )
            .unwrap();
        }
        directory
    }

    #[test]
    fn recovery_is_needed_only_for_unfinished_cleanup_of_this_layout() {
        let root = super::super::tests::root();
        let state = root.path().join("state");
        storage::directory(&state).unwrap();
        assert!(!recovery_needed(&state));
        owner(&state, super::super::WIRE, Some(true));
        assert!(!recovery_needed(&state));
        // Records of retired layouts are history, not recovery work.
        owner(&state, 3, None);
        assert!(!recovery_needed(&state));
        owner(&state, super::super::WIRE, None);
        assert!(recovery_needed(&state));
    }

    #[cfg(unix)]
    #[test]
    fn saved_actor_alias_recovery_uses_cleanup_in_the_scanned_pool() {
        let fixture = super::super::tests::root();
        let workspace = fixture.path().canonicalize().unwrap();
        let root = workspace.join("state");
        storage::directory(&root).unwrap();
        let foreign = workspace.join("foreign");
        storage::directory(&foreign).unwrap();
        let protocol = super::super::WIRE;
        let actor = owner(&root, protocol, Some(true));
        let foreign_actor = owner(&foreign, protocol, Some(false));
        let alias = workspace.join("alias");
        std::os::unix::fs::symlink(&workspace, &alias).unwrap();
        std::os::unix::fs::symlink(
            foreign_actor.parent().unwrap(),
            root.join(format!("v{protocol}-redirected")),
        )
        .unwrap();
        let record_path = actor.join("owner.json");
        let mut record: Value = storage::read(&record_path).unwrap().unwrap();
        record["directory"] = json!(alias.join(actor.strip_prefix(&workspace).unwrap()));
        storage::write(&record_path, &record).unwrap();
        assert!(!recovery_needed(&root));

        record["directory"] = json!(foreign_actor);
        storage::write(&record_path, &record).unwrap();
        assert!(!recovery_needed(&root));

        record["directory"] = json!(alias.join(actor.strip_prefix(&workspace).unwrap()));
        storage::write(&record_path, &record).unwrap();
        storage::write(&actor.join("cleanup.json"), &json!({"complete":false})).unwrap();
        assert_eq!(unfinished(&root), [actor.parent().unwrap()]);
        assert!(recovery_needed(&root));
    }
}
