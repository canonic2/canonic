//! The per-user record of a project's checkouts: those Hub created, and the
//! worktrees of the project its user attached.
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
    /// Attached checkouts that are linked worktrees of the project. They are
    /// members of the project, but Hub did not create them, so [`listed`],
    /// which vouches for a checkout's configuration, leaves them out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attached: Vec<ListedCheckout>,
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
impl Record {
    /// Every checkout that is a member of the project.
    fn checkouts(&self) -> impl Iterator<Item = &ListedCheckout> {
        self.workspaces.iter().chain(&self.attached)
    }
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
        && selected(state, workspace)
}

/// Whether Hub was asked to create `workspace`'s checkout from a source,
/// prepared or not, rather than to attach a folder.
#[cfg(unix)]
fn selected(state: &Registry, workspace: &Workspace) -> bool {
    state
        .operations
        .get(&workspace.operation_id)
        .and_then(|operation| operation.arguments.as_ref())
        .is_some_and(|attach| attach.selection.is_some())
}

/// The entry of an attached `workspace` whose checkout is a linked worktree of
/// the canonical `project`, as each repository's own worktree administration
/// shows now. Any other attached folder has none. The proof is read again on
/// every publication, so no earlier record is needed.
#[cfg(unix)]
fn attached(root: &Path, project: &Path, workspace: &Workspace) -> Option<ListedCheckout> {
    if workspace.removal.is_some() {
        return None;
    }
    let checkout = root.join(&workspace.checkout.path).canonicalize().ok()?;
    if checkout == project {
        return None;
    }
    // Observe the identity before and after verification, so a replacement
    // during the check binds nothing.
    let observed = binding(&checkout, workspace)?;
    let verified = !observed.gitfiles.is_empty()
        && observed
            .gitfiles
            .iter()
            .all(|gitfile| crate::checkout::git::is_linked_worktree(project, &checkout, gitfile));
    (verified && binding(&checkout, workspace).as_ref() == Some(&observed)).then(|| {
        ListedCheckout {
            id: workspace.id.clone(),
            checkout,
            binding: Some(observed),
        }
    })
}

/// Whether the attached `workspace` is, now, a linked worktree of the project
/// holding the state folder `root`.
#[cfg(unix)]
pub(super) fn is_attached_worktree(root: &Path, workspace: &Workspace) -> bool {
    let root = project::root_of(root);
    root.canonicalize()
        .is_ok_and(|project| attached(root, &project, workspace).is_some())
}

/// Hub verifies no attached worktree on other platforms.
#[cfg(not(unix))]
pub(super) fn is_attached_worktree(_: &Path, _: &super::model::Workspace) -> bool {
    false
}

/// The record of `state` for the project holding the state folder `root`, or
/// `None` for a state folder outside any project. The registry is project
/// state a repository can commit, so it only proposes checkouts: one is listed
/// when `previous`, the record stored for this project, already lists it, or
/// when its Git or Gate checkout matches Hub's provider receipt, which no
/// committed file can produce. An attached folder is listed apart from those,
/// and only as a linked worktree of the project.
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
    let attached = state
        .workspaces
        .values()
        .filter(|workspace| !selected(state, workspace))
        .filter_map(|workspace| attached(root, &project, workspace))
        .collect();
    Some(Record {
        version: VERSION,
        project,
        root_id: root_id.to_owned(),
        workspaces,
        attached,
        retained_bindings,
    })
}

/// Whether `workspace_id` currently has an active (non-terminal) cleanup
/// operation that deletes its checkout. Settled `RecoveryRequired` operations
/// are excluded so surviving checkouts still receive membership refreshes.
#[cfg(unix)]
fn deleting_checkout(state: &Registry, workspace_id: &str) -> bool {
    state.operations.live().any(|(_, op)| {
        op.workspace_id == workspace_id
            && !op.phase.terminal()
            && op
                .cleanup
                .as_ref()
                .is_some_and(|cleanup| cleanup.delete_checkout)
    })
}

/// Whether `workspace`'s checkout is still kept: neither marked deleted nor
/// targeted by an active checkout-deleting cleanup operation.
#[cfg(unix)]
fn keeps_checkout(state: &Registry, workspace: &Workspace) -> bool {
    workspace
        .removal
        .as_ref()
        .is_none_or(|retired| retired.checkout != "deleted")
        && !deleting_checkout(state, &workspace.id)
}

#[cfg(unix)]
fn is_removing_or_deleted_in(state: &Registry, project: &Path, checkout: &Path) -> bool {
    let canonical_checkout = checkout.canonicalize().ok();
    let target = canonical_checkout.as_deref().unwrap_or(checkout);
    for workspace in state.workspaces.values() {
        let recorded = project.join(&workspace.checkout.path);
        let same = recorded == checkout
            || recorded == target
            || recorded
                .canonicalize()
                .is_ok_and(|resolved| resolved == target);
        if same && keeps_checkout(state, workspace) {
            return false;
        }
    }
    true
}

/// Whether `checkout` in `project` is currently undergoing checkout deletion,
/// has already had its checkout deleted, or no longer belongs to any workspace
/// in the project's registry. Returns `false` for active workspaces, tombstones
/// that kept their checkout, or when state cannot be read.
#[cfg(unix)]
pub(crate) fn is_removing_or_deleted(project: &Path, checkout: &Path) -> bool {
    let state_root = project.join(project::STATE);
    if !state_root.join("format.json").exists() {
        return false;
    }
    let Ok(state) = super::storage::Store::snapshot(&state_root) else {
        return false;
    };
    is_removing_or_deleted_in(&state, project, checkout)
}

/// Filters a project's queued checkouts against one registry snapshot,
/// precomputing the set of kept checkout paths once so eligibility scales with
/// `O(W + C log W)` rather than `O(C * W)` canonicalizations.
#[cfg(unix)]
pub(crate) fn filter_eligible(
    project: &Path,
    checkouts: &std::collections::BTreeSet<PathBuf>,
) -> Vec<PathBuf> {
    let state_root = project.join(project::STATE);
    let snapshot = state_root
        .join("format.json")
        .exists()
        .then(|| super::storage::Store::snapshot(&state_root).ok())
        .flatten();
    let kept: Option<std::collections::BTreeSet<PathBuf>> = snapshot.as_ref().map(|state| {
        let mut paths = std::collections::BTreeSet::new();
        for workspace in state.workspaces.values() {
            if !keeps_checkout(state, workspace) {
                continue;
            }
            let recorded = project.join(&workspace.checkout.path);
            if let Ok(resolved) = recorded.canonicalize() {
                paths.insert(resolved);
            }
            paths.insert(recorded);
        }
        paths
    });
    checkouts
        .iter()
        .filter(|checkout| {
            if !checkout.is_dir() {
                return false;
            }
            if checkout.as_path() == project {
                return true;
            }
            let Some(kept) = &kept else {
                return true;
            };
            kept.contains(checkout.as_path())
                || checkout
                    .canonicalize()
                    .is_ok_and(|resolved| kept.contains(&resolved))
        })
        .cloned()
        .collect()
}

/// Queues a directory-access refresh for `workspace_id`'s checkout after a
/// checkout-deleting cleanup fails, is cancelled, or needs recovery, so a
/// checkout skipped during sibling deletions drops any stale sibling grants.
#[cfg(unix)]
pub(crate) fn refresh_checkout(root: &Path, state: &Registry, workspace_id: &str) {
    let Some(workspace) = state.workspaces.get(workspace_id) else {
        return;
    };
    if !keeps_checkout(state, workspace) {
        return;
    }
    let project_root = project::root_of(root);
    let checkout = project_root.join(&workspace.checkout.path);
    if !checkout.is_dir() {
        return;
    }
    crate::integrations::agent_config::directory_access::reconcile_in_background(
        project_root.to_owned(),
        vec![checkout],
    );
}

#[cfg(not(unix))]
pub(crate) fn refresh_checkout(_: &Path, _: &Registry, _: &str) {}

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
        return;
    }
    // Membership changed: bring each surviving member's directory access up to
    // date, and withdraw Hub's grants from departed checkouts that were kept.
    // Checkouts undergoing deletion, already deleted, or replaced are skipped.
    // Attached checkouts are borrowed, so Hub writes no settings in them.
    let mut members = vec![current.project.clone()];
    for listed in &current.workspaces {
        if !deleting_checkout(state, &listed.id) {
            members.push(listed.checkout.clone());
        }
    }
    if let Some(previous) = stored.as_ref() {
        for listed in &previous.workspaces {
            if current
                .retained_bindings
                .iter()
                .any(|entry| entry.id == listed.id)
            {
                continue;
            }
            if state
                .workspaces
                .get(&listed.id)
                .is_some_and(|workspace| keeps_checkout(state, workspace))
            {
                members.push(listed.checkout.clone());
            }
        }
    }
    // Off the caller's store lock: Shield's setup in a member can take a while.
    crate::integrations::agent_config::directory_access::reconcile_in_background(
        current.project,
        members,
    );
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

/// Whether the per-user record of the project at `project` lists `checkout`
/// as one Hub created. An attached worktree is not.
#[cfg(unix)]
pub(crate) fn listed(project: &Path, checkout: &Path) -> bool {
    recorded(project, checkout, |record| &record.workspaces)
}

#[cfg(not(unix))]
pub(crate) fn listed(_: &Path, _: &Path) -> bool {
    false
}

/// Whether that record lists `checkout` as an attached worktree of the project.
#[cfg(unix)]
pub(super) fn listed_attached(project: &Path, checkout: &Path) -> bool {
    recorded(project, checkout, |record| &record.attached)
}

#[cfg(not(unix))]
pub(super) fn listed_attached(_: &Path, _: &Path) -> bool {
    false
}

#[cfg(unix)]
fn recorded(
    project: &Path,
    checkout: &Path,
    entries: impl FnOnce(&Record) -> &[ListedCheckout],
) -> bool {
    let (Ok(project), Ok(checkout)) = (project.canonicalize(), checkout.canonicalize()) else {
        return false;
    };
    stored(&project.join(project::STATE)).is_some_and(|record| {
        record.version == VERSION
            && record.project == project
            && entries(&record)
                .iter()
                .any(|listed| listed.checkout == checkout)
    })
}

/// The folders an agent working in `checkout` may use beside it: the project
/// root and the project's other checkouts this user's record lists whose
/// live folder still matches its recorded identity. The checkout itself,
/// folders inside it and folders holding it (other than the project root)
/// are left out; folders inside another listed folder are covered by it.
#[cfg(unix)]
pub(crate) fn members(project: &Path, checkout: &Path) -> Vec<PathBuf> {
    let (Ok(project), Ok(checkout)) = (project.canonicalize(), checkout.canonicalize()) else {
        return Vec::new();
    };
    stored(&project.join(project::STATE))
        .map_or_default(|record| members_of(&record, &project, &checkout))
}

/// [`members`] from `record`, for canonical `project` and `checkout`.
#[cfg(unix)]
fn members_of(record: &Record, project: &Path, checkout: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    if record.version != VERSION || record.project != project {
        return Vec::new();
    }
    // A listed checkout counts only while it is the directory Hub recorded
    // (device, inode and birth time) and its workspace link still names this
    // project (by its root id) and this workspace. The caller is held to the
    // same check as every member, so a folder that replaced a listed checkout
    // gets no grants either. The grant names folders, so the folder's
    // identity is what counts; Git metadata inside it is not checked.
    let live = |listed: &&ListedCheckout| {
        listed.binding.as_ref().is_some_and(|binding| {
            listed.checkout.symlink_metadata().is_ok_and(|metadata| {
                metadata.is_dir()
                    && (metadata.dev(), metadata.ino()) == (binding.device, binding.inode)
                    && metadata
                        .created()
                        .ok()
                        .and_then(super::model::Identity::birth_of)
                        == Some(binding.birth)
            })
        }) && project::follow(&listed.checkout).is_ok_and(|location| {
            location.root == project
                && location
                    .linked_checkout
                    .is_some_and(|link| link.workspace_id == listed.id)
        })
    };
    if checkout != project
        && !record
            .checkouts()
            .any(|listed| listed.checkout == checkout && live(&listed))
    {
        return Vec::new();
    }
    let folders = record
        .checkouts()
        .filter(live)
        .map(|listed| listed.checkout.clone())
        .chain(std::iter::once(project.to_path_buf()))
        .filter(|folder| {
            !folder.starts_with(checkout) && (*folder == project || !checkout.starts_with(folder))
        });
    canonic_agent_kit::access::collapse(folders)
}

#[cfg(not(unix))]
pub(crate) fn members(_: &Path, _: &Path) -> Vec<std::path::PathBuf> {
    Vec::new()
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
            attached: Vec::new(),
            retained_bindings: Vec::new(),
        };
        assert_eq!(
            record(&root, "r", &state, Some(&previous))
                .unwrap()
                .workspaces,
            Vec::<ListedCheckout>::new()
        );
    }

    /// A listed checkout at `path`, linked to `project` with its root ID.
    fn listed_at(project: &Path, root_id: &str, path: &Path) -> ListedCheckout {
        use std::os::unix::fs::MetadataExt;
        let name = path.file_name().expect("a named checkout").len();
        let id = format!("{name:032x}");
        project::link(
            path,
            &project::Location::at(project.to_path_buf()),
            root_id,
            &id,
        )
        .expect("link the checkout");
        let metadata = path.symlink_metadata().expect("checkout metadata");
        ListedCheckout {
            id,
            checkout: path.to_path_buf(),
            binding: Some(Binding {
                device: metadata.dev(),
                inode: metadata.ino(),
                birth: super::super::model::Identity::birth_of(
                    metadata.created().expect("a creation time"),
                )
                .expect("a birth identity"),
                gitfiles: vec![PathBuf::from(".git")],
            }),
        }
    }

    #[test]
    fn members_are_the_project_and_live_siblings_collapsed_under_parents() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("acme");
        let feature = base.join("acme-feature");
        let review = base.join("acme-review");
        // A checkout inside the project, and one inside another checkout.
        let nested = project.join(".worktrees/nested");
        let inner = review.join("inner");
        let replaced = base.join("acme-replaced");
        let unlisted = base.join("acme-attached");
        let reborn = base.join("acme-reborn");
        let unlinked = base.join("acme-unlinked");
        let relinked = base.join("acme-relinked");
        for folder in [
            &nested, &feature, &inner, &replaced, &unlisted, &reborn, &unlinked, &relinked,
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let root_id = super::super::storage::test_root_id(&project.join(project::STATE)).unwrap();
        let listed = |path: &Path| listed_at(&project, &root_id, path);
        let mut stale = listed(&replaced);
        stale.binding.as_mut().unwrap().inode += 1;
        let mut born_again = listed(&reborn);
        born_again.binding.as_mut().unwrap().birth =
            std::num::NonZeroU64::new(born_again.binding.as_ref().unwrap().birth.get() + 1)
                .unwrap();
        let link_gone = listed(&unlinked);
        std::fs::remove_file(unlinked.join(".hub/local/workspace.json")).unwrap();
        // The folder is the recorded directory, but its link now names
        // another workspace of the project.
        let claimed_elsewhere = listed(&relinked);
        project::unlink(&relinked, &claimed_elsewhere.id).unwrap();
        project::link(
            &relinked,
            &project::Location::at(project.clone()),
            &root_id,
            &"f".repeat(32),
        )
        .unwrap();
        let record = Record {
            version: VERSION,
            project: project.clone(),
            root_id: root_id.clone(),
            workspaces: vec![
                listed(&feature),
                listed(&review),
                listed(&inner),
                listed(&nested),
                stale,
                born_again,
                link_gone,
                claimed_elsewhere,
            ],
            attached: Vec::new(),
            retained_bindings: Vec::new(),
        };
        // From the project: its checkouts, nested ones covered by it, and a
        // folder whose identity changed left out.
        assert_eq!(
            members_of(&record, &project, &project),
            [feature.clone(), review.clone()]
        );
        // From a workspace: the project root and the siblings.
        assert_eq!(
            members_of(&record, &project, &feature),
            [project.clone(), review.clone()]
        );
        // From a checkout inside the project: the root holding it, kept.
        assert_eq!(
            members_of(&record, &project, &nested),
            [project.clone(), feature.clone(), review.clone()]
        );
        // From a checkout inside another: never the checkout holding it.
        assert_eq!(
            members_of(&record, &project, &inner),
            [project.clone(), feature.clone()]
        );
        // A folder the record doesn't list has no members, and neither does
        // a listed one that no longer is the recorded directory or whose
        // workspace link is gone or names another workspace: the caller is
        // verified like any member.
        for caller in [&unlisted, &replaced, &reborn, &unlinked, &relinked] {
            assert_eq!(
                members_of(&record, &project, caller),
                Vec::<PathBuf>::new(),
                "{caller:?}"
            );
        }
        // An attached worktree is a member from every side.
        let with_attached = Record {
            attached: vec![listed(&unlisted)],
            ..record.clone()
        };
        assert_eq!(
            members_of(&with_attached, &project, &project),
            [unlisted.clone(), feature.clone(), review.clone()]
        );
        assert_eq!(
            members_of(&with_attached, &project, &unlisted),
            [project.clone(), feature.clone(), review.clone()]
        );
        // Nor does a record for another project.
        assert_eq!(
            members_of(&record, &feature, &feature),
            Vec::<PathBuf>::new()
        );
    }

    fn insert_cleanup_op(
        state: &mut Registry,
        project: &Path,
        ws_id: &str,
        phase: super::super::model::Phase,
        delete_checkout: bool,
        tombstone: Option<&str>,
    ) {
        let op_id = super::super::model::id().expect("operation id");
        let reg_id = state.workspaces[ws_id].operation_id.clone();
        let arguments = state.operations[&reg_id].arguments.clone();
        let cleanup = super::super::model::Cleanup {
            kind: if delete_checkout { "cleanup" } else { "remove" }.into(),
            delete_checkout,
            discard_changes: false,
            digest: delete_checkout.then(|| "0".repeat(64)),
            inventory: delete_checkout.then(|| project.join(project::STATE).join("inventory.json")),
            results: std::collections::BTreeMap::new(),
        };
        let op = super::super::model::Operation {
            id: op_id.clone(),
            workspace_id: ws_id.to_owned(),
            generation_id: op_id.clone(),
            manager_id: op_id.clone(),
            arguments,
            phase,
            cancellation_requested: false,
            detail: None,
            message: None,
            failure_context: std::collections::BTreeMap::new(),
            checkout_hooks: None,
            checkout_agent_setup: None,
            checkout_agent_setup_reason: None,
            runtime_id: None,
            runtime_command: None,
            root_workspace: None,
            cleanup: Some(cleanup),
        };
        state.operations.insert(op_id.clone(), op);
        state.requests.insert(op_id.clone(), op_id.clone());
        if let Some(checkout_state) = tombstone {
            state.workspaces.get_mut(ws_id).expect("workspace").removal =
                Some(super::super::model::Tombstone {
                    operation_id: op_id,
                    removed_at: 1,
                    checkout: checkout_state.into(),
                });
        }
    }

    fn seed_checkout_lifecycle_fixture(
        project: &Path,
        base: &Path,
    ) -> (std::sync::Arc<super::super::engine::Engine>, [String; 5]) {
        let engine = std::sync::Arc::new(
            super::super::engine::Engine::open(&project.join(project::STATE)).expect("open engine"),
        );
        let names = ["active", "removing", "deleted", "retained", "recovering"];
        let ids: [String; 5] = names.map(|name| {
            let path = base.join(format!("acme-{name}"));
            let req = super::super::model::id().expect("request id");
            let (op, _) = engine
                .reserve(name.into(), project, &path, &req)
                .expect("reserve workspace");
            engine
                .work(&op.id, &op.generation_id, false)
                .expect("complete attach");
            op.workspace_id
        });
        {
            let mut store = engine.store.lock().expect("lock store");
            store
                .update(|state| {
                    use super::super::model::Phase;
                    insert_cleanup_op(state, project, &ids[1], Phase::EffectPending, true, None);
                    insert_cleanup_op(
                        state,
                        project,
                        &ids[2],
                        Phase::Succeeded,
                        true,
                        Some("deleted"),
                    );
                    insert_cleanup_op(
                        state,
                        project,
                        &ids[3],
                        Phase::Succeeded,
                        false,
                        Some("retained"),
                    );
                    insert_cleanup_op(state, project, &ids[4], Phase::RecoveryRequired, true, None);
                    Ok(())
                })
                .expect("seed lifecycle operations");
        }
        (engine, ids)
    }

    #[test]
    fn removing_and_deleted_checkouts_are_detected_while_active_and_retained_stay_eligible() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("acme");
        let active = base.join("acme-active");
        let removing = base.join("acme-removing");
        let deleted = base.join("acme-deleted");
        let retained = base.join("acme-retained");
        let recovering = base.join("acme-recovering");
        let forgotten = base.join("acme-forgotten");
        for folder in [
            &project,
            &active,
            &removing,
            &deleted,
            &retained,
            &recovering,
            &forgotten,
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let (engine, ids) = seed_checkout_lifecycle_fixture(&project, &base);
        {
            let store = engine.store.lock().unwrap();
            assert!(!deleting_checkout(&store.state, &ids[0]));
            assert!(deleting_checkout(&store.state, &ids[1]));
            assert!(!deleting_checkout(&store.state, &ids[4]));
        }
        super::super::engine::release(engine);

        assert!(!is_removing_or_deleted(&project, &active));
        assert!(!is_removing_or_deleted(&project, &retained));
        assert!(!is_removing_or_deleted(&project, &recovering));
        assert!(is_removing_or_deleted(&project, &removing));
        assert!(is_removing_or_deleted(&project, &deleted));
        assert!(is_removing_or_deleted(&project, &forgotten));
        let all = std::collections::BTreeSet::from([
            project.clone(),
            active.clone(),
            retained.clone(),
            recovering.clone(),
            removing,
            deleted,
            forgotten,
        ]);
        assert_eq!(
            filter_eligible(&project, &all),
            vec![project, active, recovering, retained]
        );
        crate::integrations::agent_config::directory_access::finish_background();
    }
}
