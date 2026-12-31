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
    // Membership changed: bring each member's directory access up to date,
    // and withdraw Hub's grants from checkouts the record no longer lists.
    // Attached checkouts are borrowed, so Hub writes no settings in them.
    let listed = |record: &Record| -> Vec<PathBuf> {
        record
            .workspaces
            .iter()
            .map(|l| l.checkout.clone())
            .collect()
    };
    let mut members = vec![current.project.clone()];
    members.extend(listed(&current));
    for checkout in stored.as_ref().map_or_default(listed) {
        if !members.contains(&checkout) {
            members.push(checkout);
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
}
