//! The per-user record of the checkouts Hub created for a project.
//!
//! A repository can commit any file below a checkout, including Hub's own
//! `.hub/local/` records, and every clone of it receives them. This record
//! lives in the project's endpoint folder under `~/.hub/`, which no
//! repository writes, so it is what tells Hub and Shield that Hub itself
//! created a checkout from this project. It is derived from the registry:
//! each writer rewrites it when it opens the project state and after a commit
//! that changes a workspace, whenever its content changed.

use super::model::Registry;
#[cfg(unix)]
use super::{Result, model::Workspace, project};
#[cfg(unix)]
use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

/// The record's file in the project's endpoint folder.
#[cfg(unix)]
const FILE: &str = "workspaces.json";
#[cfg(unix)]
const VERSION: u32 = 1;

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    version: u32,
    /// The canonical project root.
    project: PathBuf,
    root_id: String,
    workspaces: Vec<ListedCheckout>,
    /// Known identities that did not match a live checkout on publication.
    /// They prevent re-attestation and are invisible to registry consumers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    retained_bindings: Vec<ListedCheckout>,
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ListedCheckout {
    id: String,
    /// The canonical checkout folder.
    checkout: PathBuf,
    /// Identity observed alongside a live provider receipt. Older records
    /// remain readable, but cannot authorize a Shield location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<Binding>,
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Binding {
    device: u64,
    inode: u64,
    birth: std::num::NonZeroU64,
    gitfiles: Vec<PathBuf>,
}

#[cfg(unix)]
impl Binding {
    fn same_directory(&self, other: &Self) -> bool {
        (self.device, self.inode, self.birth) == (other.device, other.inode, other.birth)
    }
}

#[cfg(unix)]
fn binding(checkout: &Path, workspace: &Workspace) -> Option<Binding> {
    use std::os::unix::fs::MetadataExt;
    let metadata = checkout.symlink_metadata().ok()?;
    if !metadata.is_dir() {
        return None;
    }
    let gitfiles = if let Some(receipt) = &workspace.gate_receipt {
        receipt.checkout_gitfiles()?
    } else {
        vec![PathBuf::from(".git")]
    };
    Some(Binding {
        device: metadata.dev(),
        inode: metadata.ino(),
        birth: super::model::Identity::birth_of(metadata.created().ok()?)?,
        gitfiles,
    })
}

/// Whether Hub created `workspace`'s checkout: a Git or Gate checkout made for
/// a selected source, not an attached folder, and not removed. The project
/// root itself is never such a checkout; callers compare the folders.
#[cfg(unix)]
fn created(state: &Registry, workspace: &Workspace) -> bool {
    workspace.removal.is_none()
        && (workspace.gate_receipt.is_some() || workspace.git_receipt.is_some())
        && state
            .operations
            .get(&workspace.operation_id)
            .and_then(|operation| operation.arguments.as_ref())
            .is_some_and(|attach| attach.selection.is_some())
}

/// The record of `state` for the project holding the state folder `root`, or
/// `None` for a state folder outside any project. The registry is project
/// state a repository can commit, so it only proposes checkouts: one is listed
/// when `previous`, the record stored for this project, already lists it, or
/// when its Git or Gate checkout matches Hub's provider receipt, which no
/// committed file can produce.
#[cfg(unix)]
fn record(
    root: &Path,
    root_id: &str,
    state: &Registry,
    previous: Option<&Record>,
) -> Option<Record> {
    if !root.ends_with(project::STATE) {
        return None;
    }
    let root = project::root_of(root);
    let project = root.canonicalize().ok()?;
    let previous =
        previous.filter(|previous| previous.project == project && previous.root_id == root_id);
    let mut retained_bindings = Vec::new();
    let workspaces = state
        .workspaces
        .values()
        .filter(|workspace| created(state, workspace))
        .filter_map(|workspace| {
            let saved = previous.and_then(|previous| {
                previous
                    .workspaces
                    .iter()
                    .chain(&previous.retained_bindings)
                    .find(|entry| entry.id == workspace.id)
            });
            let bound = saved.filter(|entry| entry.binding.is_some());
            // A checkout not yet on disk is listed once it is. A stored
            // location relative to the project resolves against it.
            let Ok(path) = root.join(&workspace.checkout.path).canonicalize() else {
                retained_bindings.extend(bound.cloned());
                return None;
            };
            let mut checkout = ListedCheckout {
                id: workspace.id.clone(),
                checkout: path,
                binding: None,
            };
            if checkout.checkout == project {
                return None;
            }
            let listed = saved.is_some_and(|entry| entry.checkout == checkout.checkout);
            // Observe the identity before and after verification, so a
            // replacement during the check binds nothing.
            let observed = binding(&checkout.checkout, workspace);
            if let Some(saved) = bound
                && let Some(previous_binding) = &saved.binding
            {
                if !observed
                    .as_ref()
                    .is_some_and(|binding| previous_binding.same_directory(binding))
                {
                    // A missing or different directory cannot replace an old
                    // attestation, even on a later registry write.
                    retained_bindings.push(saved.clone());
                    return None;
                }
                if saved.checkout == checkout.checkout && observed == saved.binding {
                    return Some(saved.clone());
                }
            }
            if listed && observed.is_none() {
                return Some(checkout);
            }
            let verified = state
                .operations
                .get(&workspace.operation_id)
                .is_some_and(|operation| {
                    crate::execution::coordination::verify_checkout(workspace, operation).is_ok()
                });
            if verified {
                checkout.binding = observed.filter(|before| {
                    binding(&checkout.checkout, workspace).as_ref() == Some(before)
                });
            }
            if checkout.binding.is_none() && bound.is_some() {
                retained_bindings.extend(bound.cloned());
                return None;
            }
            if !verified && !listed {
                return None;
            }
            Some(checkout)
        })
        .collect();
    Some(Record {
        version: VERSION,
        project,
        root_id: root_id.to_owned(),
        workspaces,
        retained_bindings,
    })
}

/// Rewrites the record of the state folder `root` when the stored one differs
/// or is missing, not private, or not a single link. Best effort: a record
/// that could not be written leaves new checkouts unlisted until the next
/// write.
#[cfg(unix)]
pub(crate) fn publish(root: &Path, root_id: &str, state: &Registry) {
    let stored = stored(root);
    let Some(current) = record(root, root_id, state, stored.as_ref()) else {
        return;
    };
    if stored.as_ref() == Some(&current) {
        return;
    }
    if let Err(error) = write(root, &current) {
        eprintln!("hub: the per-user workspace record was not updated: {error}");
    }
}

/// Hub keeps no endpoint folder, and so no record, on other platforms.
#[cfg(not(unix))]
pub(crate) fn publish(_: &Path, _: &str, _: &Registry) {}

#[cfg(unix)]
fn write(root: &Path, record: &Record) -> Result<()> {
    // The private folder that holds the writer's kernel lease.
    let folder = super::manager::admission::endpoint_root(root)?;
    let path = folder.path().join(FILE);
    // A file in Hub's private folder that isn't a private regular file is
    // replaced rather than left to block the write.
    if path.symlink_metadata().is_ok() && super::storage::regular(&path).is_err() {
        std::fs::remove_file(&path)?;
    }
    super::storage::atomic(&path, &super::storage::encode(record)?)
}

/// The record stored for the state folder `root`; a file Shield would not
/// accept, or any other problem, reads as none.
#[cfg(unix)]
fn stored(root: &Path) -> Option<Record> {
    use std::os::unix::fs::MetadataExt;
    let path = project::endpoints(root).ok()?.join(FILE);
    if path.symlink_metadata().ok()?.nlink() != 1 {
        return None;
    }
    let bytes = super::storage::read(&path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether the per-user record of the project at `project` lists `checkout`.
#[cfg(unix)]
pub(crate) fn listed(project: &Path, checkout: &Path) -> bool {
    let (Ok(project), Ok(checkout)) = (project.canonicalize(), checkout.canonicalize()) else {
        return false;
    };
    stored(&project.join(project::STATE)).is_some_and(|record| {
        record.version == VERSION
            && record.project == project
            && record
                .workspaces
                .iter()
                .any(|listed| listed.checkout == checkout)
    })
}

#[cfg(not(unix))]
pub(crate) fn listed(_: &Path, _: &Path) -> bool {
    false
}

/// The previously registered project paths and root IDs visible to this user.
/// A locator can survive removal, so consumers must verify the current state.
#[cfg(unix)]
pub(crate) fn registered_projects() -> Result<Vec<(String, PathBuf)>> {
    let directory = project::endpoint_directory()?;
    match std::fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        _ => super::storage::private_directory(&directory)?,
    }
    let mut projects = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if super::storage::private_directory(&path).is_err() {
            continue;
        }
        let Some(record) = super::storage::read(&path.join(FILE))
            .ok()
            .and_then(|bytes| super::storage::decode::<Record>(&bytes).ok())
        else {
            continue;
        };
        let root = record.project.join(project::STATE);
        if record.version == VERSION
            && record.project.is_absolute()
            && super::model::valid_id(&record.root_id)
            && project::endpoints(&root).is_ok_and(|expected| expected == path)
        {
            projects.push((record.root_id, root));
        }
    }
    projects.sort_unstable();
    Ok(projects)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_record_lists_only_checkouts_hub_created() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap().join("acme");
        let checkout = project.with_file_name("acme-feature");
        for folder in [&project, &checkout] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let root = project.join(project::STATE);
        let mut state = Registry::default();
        assert_eq!(
            record(&root, "r", &state, None).unwrap().workspaces,
            Vec::<ListedCheckout>::new()
        );
        assert!(
            record(temp.path(), "r", &state, None).is_none(),
            "no project"
        );
        let workspace: Workspace = serde_json::from_value(serde_json::json!({
            "id": "w", "project_id": "p", "name": "feature",
            "checkout": {"path": checkout}, "provider": "git", "state": "stopped",
            "operation_id": "o", "data_id": "d", "data_receipt": null, "created_at": 0,
        }))
        .unwrap();
        state.workspaces.insert("w".into(), workspace.clone());
        // A folder without Hub's checkout receipt or selection is attached.
        assert!(!created(&state, &workspace));
        // Even a record that listed it doesn't keep a folder Hub didn't create.
        let previous = Record {
            version: VERSION,
            project: project.clone(),
            root_id: "r".into(),
            workspaces: vec![ListedCheckout {
                id: "w".into(),
                checkout: checkout.clone(),
                binding: None,
            }],
            retained_bindings: Vec::new(),
        };
        assert_eq!(
            record(&root, "r", &state, Some(&previous))
                .unwrap()
                .workspaces,
            Vec::<ListedCheckout>::new()
        );
    }
}
