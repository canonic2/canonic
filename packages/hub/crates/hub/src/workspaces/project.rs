//! Project discovery: which project owns the Hub state a command uses.
//!
//! A project keeps its state in `.hub/local/state/`, the way a Git repository
//! keeps `.git`. A workspace checkout other than the project folder holds a
//! link, `.hub/local/workspace.json`, naming its project; discovery walks up
//! from the working directory and stops at the first link or project marker.
//! Manager endpoints live under `~/.hub/projects/`, named by a digest of the
//! canonical state path, because Unix socket paths are short.

use super::{Error, Result, storage};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// Project state, relative to the project root.
pub(crate) const STATE: &str = ".hub/local/state";
/// A workspace link, relative to its checkout.
const LINK: &str = ".hub/local/workspace.json";
const LINK_VERSION: u32 = 1;
/// Where a checkout's agents keep files for others, relative to the checkout.
#[cfg(unix)]
const ARTIFACTS: &str = ".hub/local/artifacts";
/// Characters of the project ID in its endpoint directory name.
#[cfg(unix)]
const ENDPOINT_ID: usize = 16;

/// The project a command uses and where its state lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Location {
    pub(crate) root: PathBuf,
    pub(crate) state: PathBuf,
    pub(crate) linked_checkout: Option<LinkedCheckout>,
}

/// The checkout and workspace ID from the link that selected the project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkedCheckout {
    pub(crate) path: PathBuf,
    pub(crate) workspace_id: String,
}

impl Location {
    pub(crate) fn at(root: PathBuf) -> Self {
        let state = root.join(STATE);
        Self {
            root,
            state,
            linked_checkout: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    version: u32,
    /// The project root relative to the checkout. Earlier links and a Windows
    /// checkout on another drive than its project hold an absolute path.
    project: PathBuf,
    project_id: String,
    workspace_id: String,
}

/// The project for `start`: the nearest folder from it up to the account home
/// with a link, `hub.yml` or `.hub/`. An explicit `--project` outside every
/// project names that folder.
pub(crate) fn locate(start: &Path, explicit: bool) -> Result<Location> {
    discover(canonical(start)?, explicit, false)
}

/// Discover from a canonical start without resolving the same path again.
pub(crate) fn locate_canonical(start: PathBuf, explicit: bool) -> Result<Location> {
    discover(start, explicit, false)
}

/// The project an explicit `start` names itself, for commands that can make it
/// one: a folder inside another project is not that project.
pub(crate) fn exact(start: &Path) -> Result<Location> {
    discover(canonical(start)?, true, true)
}

/// Only checkout creation may establish a new project from a repository.
/// Other commands, including inspection, still require a Hub marker.
pub(crate) fn for_creation(start: &Path, explicit: bool) -> Result<Location> {
    discover(canonical(start)?, explicit, true)
}

/// This process's working directory, which a deleted or replaced checkout
/// leaves without a path.
pub(crate) fn working_directory() -> Result<PathBuf> {
    std::env::current_dir()
        .and_then(|directory| directory.canonicalize())
        .map_err(|cause| {
            Error::new(
                "working_directory_unavailable",
                format!(
                    "the folder Hub runs in was deleted, replaced or is not accessible ({cause}). Pass the project and workspace explicitly, or restart the terminal or agent session that runs Hub from an existing folder"
                ),
            )
        })
}

fn canonical(start: &Path) -> Result<PathBuf> {
    // Only a relative path needs the working directory.
    let start = if start.is_absolute() {
        start.to_owned()
    } else {
        std::path::absolute(working_directory()?.join(start))?
    };
    start.canonicalize().map_err(|_| {
        Error::new(
            "project_selection",
            format!("project directory {} does not exist", start.display()),
        )
    })
}

pub(crate) fn gate_project(path: &Path) -> bool {
    path.join("gate.yml").is_file() || path.join(".config/gate.yml").is_file()
}

fn discover(start: PathBuf, explicit: bool, creating: bool) -> Result<Location> {
    if explicit && creating {
        return if start.join(LINK).exists() {
            follow(&start)
        } else {
            Ok(Location::at(start))
        };
    }
    let home = crate::integrations::mcp_auth::account_home()
        .ok()
        .and_then(|home| home.canonicalize().ok());
    for directory in start.ancestors() {
        if home.as_deref() == Some(directory) {
            break;
        }
        if directory.join(LINK).exists() {
            return follow(directory);
        }
        if (creating && (directory.join(".git").exists() || gate_project(directory)))
            || crate::features::configuration::location::present(directory)
            || directory.join(".hub").is_dir()
            || directory
                .join(crate::integrations::agent_config::layout::GROUPED_CONFIG)
                .exists()
        {
            return Ok(Location::at(directory.to_owned()));
        }
    }
    if explicit {
        return Ok(Location::at(start));
    }
    Err(Error::new(
        "project_required",
        "no Hub project contains this directory. Run hub setup for agents or pass --project PATH",
    ))
}

/// Follows the link in `checkout` to its project, refusing a link whose
/// project is missing or holds other state.
pub(crate) fn follow(checkout: &Path) -> Result<Location> {
    let link: Link = storage::decode(&storage::read(&checkout.join(LINK))?)?;
    if link.version != LINK_VERSION
        || !super::model::valid_id(&link.project_id)
        || !super::model::valid_id(&link.workspace_id)
    {
        return Err(Error::new(
            "corrupt_state",
            "unsupported workspace link; preserve .hub/local/workspace.json for inspection",
        ));
    }
    let recorded = checkout.join(&link.project);
    let missing = |found: &str| {
        let mut error = Error::new(
            "project_missing",
            format!(
                "this checkout's Hub project was not found at {} ({}): {found}. If the project or this checkout moved, move it back, or run hub workspace attach from the project's current folder with this checkout's path. To delete this checkout, use hub workspace remove from the project; use Git or Gate only when the project is gone for good",
                link.project.display(),
                recorded.display()
            ),
        );
        error
            .context
            .insert("project".into(), serde_json::json!(recorded));
        error
            .context
            .insert("link".into(), serde_json::json!(link.project));
        error
            .context
            .insert("workspace_id".into(), serde_json::json!(link.workspace_id));
        error
    };
    let root = recorded
        .canonicalize()
        .map_err(|_| missing("the folder does not exist or cannot be opened"))?;
    let mut location = Location::at(root);
    match storage::root_id(&location.state) {
        Ok(id) if id == link.project_id => {}
        Ok(_) => return Err(missing("the folder holds a different Hub project")),
        // The project is there, in a state format this build can't read. Its
        // recovery is another Hub build, never moving or removing folders.
        Err(error) if error.code == "state_version" => return Err(error),
        Err(_) => {
            return Err(missing(
                "the folder exists but has no readable Hub project state",
            ));
        }
    }
    location.linked_checkout = Some(LinkedCheckout {
        path: checkout.to_owned(),
        workspace_id: link.workspace_id,
    });
    Ok(location)
}

/// Whether this process works in `checkout` itself, rather than in another
/// checkout of its project or in another project.
#[cfg(target_os = "macos")]
pub(crate) fn runs_in(checkout: &Path) -> bool {
    working_directory()
        .and_then(|directory| locate_canonical(directory, false))
        .is_ok_and(|location| {
            let own = location
                .linked_checkout
                .map_or(location.root, |linked| linked.path);
            checkout
                .canonicalize()
                .is_ok_and(|checkout| checkout == own)
        })
}

/// The project root `checkout`'s link names, or `None` when it has no link,
/// as in the project itself. A link whose project is missing refuses.
pub(crate) fn linked(checkout: &Path) -> Result<Option<PathBuf>> {
    if !checkout.join(LINK).exists() {
        return Ok(None);
    }
    follow(checkout).map(|location| Some(location.root))
}

/// Claims `checkout` for `workspace_id` of `project` by writing its link,
/// unless the checkout is the project. The link file is the claim every
/// project sees: a new one is published without replacing a racing writer's,
/// and an existing one is rewritten only for the workspace it already names.
/// Another owner refuses with `checkout_bound`.
pub(crate) fn link(
    checkout: &Path,
    project: &Location,
    project_id: &str,
    workspace_id: &str,
) -> Result<()> {
    if checkout == project.root {
        return Ok(());
    }
    // The link follows the registry's rule: relative inside or beside the
    // project, the project's own path from a far checkout.
    let target = storage::portable(&project.root, checkout)
        .is_relative()
        .then(|| relative(checkout, &project.root))
        .flatten()
        .unwrap_or_else(|| project.root.clone());
    crate::integrations::mcp_project::prepare_local(checkout)
        .map_err(|error| Error::new("workspace_link", error.to_string()))?;
    let bytes = storage::encode(&Link {
        version: LINK_VERSION,
        project: target,
        project_id: project_id.into(),
        workspace_id: workspace_id.into(),
    })?;
    let path = checkout.join(LINK);
    let owned = |owner: Option<(String, String)>| match owner {
        Some((project, workspace)) if project != project_id || workspace != workspace_id => {
            Err(claimed(checkout))
        }
        owner => Ok(owner.is_some()),
    };
    if owned(link_owner(checkout)?)? {
        return storage::atomic(&path, &bytes);
    }
    let pending = path.with_extension(format!("{}.pending", super::model::id()?));
    let mut file = storage::options()
        .write(true)
        .create_new(true)
        .open(&pending)?;
    std::io::Write::write_all(&mut file, &bytes)?;
    storage::sync(&file)?;
    drop(file);
    // A hard link publishes the complete file only where none exists yet.
    let published = std::fs::hard_link(&pending, &path);
    std::fs::remove_file(&pending)?;
    match published {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            owned(link_owner(checkout)?)?;
        }
        Err(error) => return Err(error.into()),
    }
    #[cfg(unix)]
    storage::sync(&std::fs::File::open(checkout.join(".hub/local"))?)?;
    Ok(())
}

fn claimed(checkout: &Path) -> Error {
    let mut error = Error::new(
        "checkout_bound",
        "this checkout is already linked to another Hub workspace or project; remove it there before attaching it here",
    );
    error
        .context
        .insert("checkout".into(), serde_json::json!(checkout));
    error
}

/// The project ID and workspace ID that `checkout`'s link names, if it has one.
pub(crate) fn link_owner(checkout: &Path) -> Result<Option<(String, String)>> {
    let path = checkout.join(LINK);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
        Ok(_) => {
            let link: Link = storage::decode(&storage::read(&path)?)?;
            Ok(Some((link.project_id, link.workspace_id)))
        }
    }
}

/// Refuses a checkout whose link names a project other than `project_root`.
/// A moved checkout's relative link no longer resolves, so its project ID
/// decides then.
#[cfg(any(unix, test))]
pub(crate) fn ensure_unlinked_elsewhere(checkout: &Path, project_root: &Path) -> Result<()> {
    let Ok(bytes) = storage::read(&checkout.join(LINK)) else {
        return Ok(());
    };
    let link: Link = storage::decode(&bytes)?;
    let linked = checkout.join(&link.project);
    let linked = linked.canonicalize().unwrap_or(linked);
    if linked == project_root {
        return Ok(());
    }
    let holds = |root: &Path| {
        storage::root_id(&root.join(STATE)).is_ok_and(|project_id| project_id == link.project_id)
    };
    let message = if holds(&linked) {
        format!(
            "this checkout belongs to the Hub project at {}; remove it there before attaching it here",
            linked.display()
        )
    } else if holds(project_root) {
        return Ok(());
    } else {
        format!(
            "this checkout belongs to another Hub project, which is no longer at {}; remove it from that project's current folder before attaching it here",
            linked.display()
        )
    };
    let mut error = Error::new("checkout_bound", message);
    error
        .context
        .insert("project".into(), serde_json::json!(linked));
    Err(error)
}

/// Creates and returns `checkout`'s artifacts folder. It is part of the
/// checkout, so agents may write there without another grant, and it lasts as
/// long as the checkout does.
#[cfg(unix)]
pub(crate) fn prepare_artifacts(checkout: &Path) -> Result<PathBuf> {
    let folder = Path::new(ARTIFACTS);
    crate::integrations::mcp_project::prepare_local(checkout)
        .and_then(|()| crate::integrations::mcp_project::ensure_directory(checkout, folder))
        .map_err(|error| {
            Error::new(
                "workspace_artifacts",
                format!(
                    "Hub could not prepare {} for the agent's handoff files: {error}. .hub/local must be a folder only you can access, with a .gitignore of *, and artifacts a folder inside it; correct that and start the agent again",
                    checkout.join(folder).display()
                ),
            )
        })?;
    Ok(checkout.join(folder))
}

/// Deletes `checkout`'s link when it names `workspace_id`; a missing link or
/// one naming another workspace is left as it is.
pub(crate) fn unlink(checkout: &Path, workspace_id: &str) -> Result<()> {
    let path = checkout.join(LINK);
    let Ok(bytes) = storage::read(&path) else {
        return Ok(());
    };
    match storage::decode::<Link>(&bytes) {
        Ok(link) if link.workspace_id == workspace_id => {
            std::fs::remove_file(&path)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// The directory holding the manager lease and sockets of the project state at
/// `state`, named by a digest of its canonical path. It exists before the
/// state does, so the first writer and the manager agree on it, and a moved or
/// copied project never shares another folder's manager.
#[cfg(unix)]
pub(crate) fn endpoints(state: &Path) -> Result<PathBuf> {
    // A fixture state folder outside any project keeps its endpoints inside it.
    if !state.ends_with(STATE) {
        return Ok(state.to_owned());
    }
    let parent = state
        .parent()
        .ok_or_else(|| Error::new("project_state", "project state has no parent"))?;
    let canonical = parent
        .canonicalize()
        .unwrap_or_else(|_| parent.to_owned())
        .join(state.file_name().unwrap_or_default());
    let digest = crate::interface::hash::digest(canonical.as_os_str().as_encoded_bytes());
    Ok(endpoint_directory()?.join(&digest[..ENDPOINT_ID]))
}

#[cfg(unix)]
pub(crate) fn endpoint_directory() -> Result<PathBuf> {
    let home = crate::integrations::mcp_auth::Home::locate(
        &crate::integrations::mcp_auth::Overrides::from_environment(),
    )
    .map_err(|error| Error::new("endpoint_root", error.to_string()))?;
    Ok(home.dir().join("projects"))
}

/// The longest socket path Hub binds or connects to, below every supported
/// host's own limit.
#[cfg(unix)]
const SOCKET_LIMIT: usize = 100;

/// Refuses a socket path no manager, guard or terminal can bind.
#[cfg(unix)]
pub(crate) fn check_socket(path: &Path) -> Result<()> {
    if path.as_os_str().len() <= SOCKET_LIMIT {
        return Ok(());
    }
    Err(socket_too_long(path))
}

/// The refusal for `socket`, naming the Hub directory to shorten and a length
/// at which every socket Hub places below it fits.
#[cfg(unix)]
pub(crate) fn socket_too_long(socket: &Path) -> Error {
    let length = socket.as_os_str().len();
    let hub = socket
        .ancestors()
        .find(|ancestor| ancestor.ends_with("projects"))
        .and_then(Path::parent);
    let Some(hub) = hub else {
        return Error::new(
            "socket_path",
            format!(
                "the socket path {} is {length} bytes, over the {SOCKET_LIMIT}-byte limit; use a shorter folder",
                socket.display()
            ),
        );
    };
    // An agent terminal's `a/<32 hex>` is the longest name below an endpoint folder.
    let most = SOCKET_LIMIT - "/projects/".len() - ENDPOINT_ID - "/a/".len() - 32;
    let recovery = if crate::integrations::mcp_auth::Overrides::from_environment()
        .user_dir
        .is_some()
    {
        format!("set HUB_TEST_USER_DIR to a folder of at most {most} bytes")
    } else {
        format!(
            "Hub keeps this folder in the account's home, so use an account whose home path is at most {} bytes",
            most - "/.hub".len()
        )
    };
    Error::new(
        "socket_path",
        format!(
            "the Hub directory {} ({} bytes) makes a socket path of {length} bytes, over the {SOCKET_LIMIT}-byte limit; {recovery}",
            hub.display(),
            hub.as_os_str().len()
        ),
    )
}

/// The project root that holds project state `state`.
pub(crate) fn root_of(state: &Path) -> &Path {
    if state.ends_with(STATE) {
        state.ancestors().nth(3).unwrap_or(state)
    } else {
        state
    }
}

/// A terminal command that runs `arguments` against the project holding `state`.
pub(crate) fn command(state: &Path, arguments: &str) -> String {
    format!(
        "hub --project {} {arguments}",
        crate::interface::output::shell_quote(&root_of(state).to_string_lossy())
    )
}

/// Refuses an attachment whose project or checkout overlaps project state
/// `state`, or whose project is not the one holding that state.
pub(crate) fn ensure_registrable(
    state: &Path,
    project: &super::model::Binding,
    checkout: &super::model::Binding,
) -> Result<()> {
    if [project, checkout]
        .iter()
        .any(|binding| overlaps_state(state, &binding.path))
    {
        return Err(Error::new(
            "path_overlap",
            "project and checkout must be outside the project's .hub/local",
        ));
    }
    if state.ends_with(STATE) && project.path != root_of(state) {
        return Err(Error::new(
            "project_selection",
            "workspaces register in the project that holds this state",
        ));
    }
    Ok(())
}

/// Whether a source, checkout or destination at `path` would overlap the
/// project state at `state`: inside the project's private `.hub/local/`, or a
/// folder that contains the state other than the project itself.
pub(crate) fn overlaps_state(state: &Path, path: &Path) -> bool {
    let project = root_of(state);
    path.starts_with(project.join(".hub/local"))
        || path.starts_with(state)
        || (state.starts_with(path) && path != project)
}

/// `target` relative to `from`. Every pair of absolute Unix paths has one; on
/// Windows, paths on different drives have none.
pub(crate) fn relative(from: &Path, target: &Path) -> Option<PathBuf> {
    if !from.is_absolute() || !target.is_absolute() {
        return None;
    }
    let from: Vec<_> = from.components().collect();
    let target: Vec<_> = target.components().collect();
    let common = from.iter().zip(&target).take_while(|(a, b)| a == b).count();
    if common == 0
        || from[common..]
            .iter()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let mut path = PathBuf::new();
    for _ in common..from.len() {
        path.push(Component::ParentDir);
    }
    for part in &target[common..] {
        path.push(part.as_os_str());
    }
    if path.as_os_str().is_empty() {
        path.push(".");
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_checkouts_record_the_project_relative_to_themselves() {
        let root = if cfg!(windows) {
            Path::new(r"C:\")
        } else {
            Path::new("/")
        };
        assert_eq!(
            relative(&root.join("acme/.gate/worktrees/a"), &root.join("acme")),
            Some(PathBuf::from("../../.."))
        );
        assert_eq!(
            relative(&root.join("acme-a"), &root.join("acme")),
            Some(PathBuf::from("../acme"))
        );
        assert_eq!(
            relative(
                &root.join("Volumes/work/feature"),
                &root.join("Users/acme/project")
            ),
            Some(PathBuf::from("../../../Users/acme/project"))
        );
    }

    #[test]
    fn moving_only_the_checkout_names_the_relative_link_it_cannot_resolve() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("acme");
        let checkout = base.join("acme-feature");
        std::fs::create_dir(&project).unwrap();
        std::fs::create_dir(&checkout).unwrap();
        let root_id = storage::test_root_id(&project.join(STATE)).unwrap();
        link(
            &checkout,
            &Location::at(project.clone()),
            &root_id,
            &"1".repeat(32),
        )
        .unwrap();
        let recorded: Link =
            storage::decode(&storage::read(&checkout.join(LINK)).unwrap()).unwrap();
        assert_eq!(recorded.project, Path::new("../acme"));
        let moved = base.join("elsewhere/acme-feature");
        std::fs::create_dir(moved.parent().unwrap()).unwrap();
        std::fs::rename(&checkout, &moved).unwrap();
        let error = locate(&moved, false).unwrap_err();
        let expected = Path::new("..").join("acme");
        assert_eq!(error.code, "project_missing");
        assert_eq!(error.context["link"], expected.to_string_lossy().as_ref());
        assert!(
            error
                .message
                .contains(&format!("not found at {}", expected.display()))
        );
    }

    #[test]
    fn a_link_to_a_project_in_a_newer_state_format_reports_the_format() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap().join("acme");
        let checkout = project.join(".gate/worktrees/feature");
        std::fs::create_dir_all(&checkout).unwrap();
        let location = Location::at(project);
        let root_id = storage::test_root_id(&location.state).unwrap();
        link(&checkout, &location, &root_id, &"1".repeat(32)).unwrap();
        let marker = location.state.join("format.json");
        let mut format: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
        format["version"] = (storage::STATE_VERSION + 1).into();
        std::fs::write(&marker, serde_json::to_vec(&format).unwrap()).unwrap();
        let error = locate(&checkout, false).unwrap_err();
        assert_eq!(error.code, "state_version");
        assert_eq!(error.context["reason"], "newer_format");
        // Another project's state at the recorded path is still a missing one.
        format["version"] = storage::STATE_VERSION.into();
        format["root_id"] = "2".repeat(32).into();
        std::fs::write(&marker, serde_json::to_vec(&format).unwrap()).unwrap();
        assert_eq!(
            locate(&checkout, false).unwrap_err().code,
            "project_missing"
        );
    }

    #[test]
    fn sibling_and_nested_links_follow_a_group_move_without_rewriting() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let group = base.join("original");
        let project = group.join("acme");
        let sibling = group.join("acme-feature");
        let nested = project.join(".gate/worktrees/feature");
        for directory in [&project, &sibling, &nested] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let location = Location::at(project.clone());
        let root_id = storage::test_root_id(&location.state).unwrap();
        for checkout in [&sibling, &nested] {
            link(checkout, &location, &root_id, &"1".repeat(32)).unwrap();
        }
        let bytes = [&sibling, &nested].map(|checkout| std::fs::read(checkout.join(LINK)).unwrap());
        let moved = base.join("moved");
        std::fs::rename(&group, &moved).unwrap();
        for (checkout, before) in [
            moved.join("acme-feature"),
            moved.join("acme/.gate/worktrees/feature"),
        ]
        .into_iter()
        .zip(bytes)
        {
            assert_eq!(locate(&checkout, false).unwrap().root, moved.join("acme"));
            assert_eq!(std::fs::read(checkout.join(LINK)).unwrap(), before);
        }
    }

    #[test]
    fn a_far_checkout_links_its_project_by_path_as_the_registry_records_it() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("work/acme");
        let checkout = base.join("scratch/acme");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&checkout).unwrap();
        assert!(storage::portable(&project, &checkout).is_absolute());
        let root_id = storage::test_root_id(&project.join(STATE)).unwrap();
        link(
            &checkout,
            &Location::at(project.clone()),
            &root_id,
            &"1".repeat(32),
        )
        .unwrap();
        let recorded: Link =
            storage::decode(&storage::read(&checkout.join(LINK)).unwrap()).unwrap();
        assert_eq!(recorded.project, project);
        // Moving only the checkout keeps it linked to the project.
        let moved = base.join("elsewhere");
        std::fs::rename(&checkout, &moved).unwrap();
        assert_eq!(locate(&moved, false).unwrap().root, project);
    }

    #[test]
    fn creation_can_start_at_the_nearest_repository_without_a_project_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let repo = root.join("acme");
        let child = repo.join("src");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir(repo.join(".config")).unwrap();
        std::fs::write(repo.join(".config/gate.yml"), "").unwrap();
        assert_eq!(for_creation(&child, false).unwrap().root, repo);
        assert_eq!(locate(&child, false).unwrap_err().code, "project_required");
        std::fs::write(root.join("hub.yml"), "version: 2\n").unwrap();
        std::fs::write(child.join(".git"), "gitdir: ../worktree").unwrap();
        assert_eq!(for_creation(&child, false).unwrap().root, child);
        assert_eq!(for_creation(&root, true).unwrap().root, root);
        assert!(!repo.join(".hub").exists());
    }

    #[test]
    fn discovery_prefers_the_nearest_link_or_marker() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap().join("acme");
        std::fs::create_dir_all(project.join("src/deep")).unwrap();
        std::fs::write(project.join("hub.yml"), "version: 2\n").unwrap();
        let found = locate(&project.join("src/deep"), false).unwrap();
        assert_eq!(found.root, project);
        assert_eq!(found.state, project.join(STATE));
        let missing = locate(temp.path(), false).unwrap_err();
        assert_eq!(missing.code, "project_required");
    }

    #[test]
    fn an_explicit_folder_inside_a_project_selects_it_unless_it_becomes_one() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let (project, checkout) = (base.join("acme"), base.join("acme-feature"));
        let packages = [&project, &checkout].map(|folder| folder.join("packages/web"));
        for package in &packages {
            std::fs::create_dir_all(package).unwrap();
        }
        let root_id = storage::test_root_id(&project.join(STATE)).unwrap();
        let workspace = "1".repeat(32);
        link(
            &checkout,
            &Location::at(project.clone()),
            &root_id,
            &workspace,
        )
        .unwrap();
        let [inside, linked] = &packages;
        assert_eq!(locate(inside, true).unwrap().root, project);
        let found = locate(linked, true).unwrap();
        assert_eq!(found.root, project);
        assert_eq!(found.linked_checkout.unwrap().path, checkout);
        // A command that can establish a project takes the folder as named.
        assert_eq!(exact(linked).unwrap(), Location::at(linked.clone()));
        // A nested project, or a folder outside every project, names itself.
        std::fs::write(linked.join("hub.yml"), "version: 2\n").unwrap();
        for folder in [linked, &base] {
            assert_eq!(locate(folder, true).unwrap(), Location::at(folder.clone()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_artifacts_folder_is_private_ignored_and_never_a_link() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().canonicalize().unwrap();
        let folder = prepare_artifacts(&checkout).unwrap();
        assert_eq!(folder, checkout.join(".hub/local/artifacts"));
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let ignore = std::fs::read(checkout.join(".hub/local/.gitignore")).unwrap();
        assert_eq!(ignore, b"*\n");
        // Another launch keeps what is there.
        std::fs::write(folder.join("review.md"), "No findings").unwrap();
        prepare_artifacts(&checkout).unwrap();
        assert!(folder.join("review.md").exists());

        std::fs::remove_dir_all(&folder).unwrap();
        std::os::unix::fs::symlink(temp.path(), &folder).unwrap();
        let error = prepare_artifacts(&checkout).unwrap_err();
        assert_eq!(error.code, "workspace_artifacts");
        assert!(
            error.message.contains(folder.to_str().unwrap()),
            "{error:?}"
        );
    }

    #[test]
    fn a_checkout_linked_to_another_project_cannot_be_linked_again() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let (acme, other, checkout) = (base.join("acme"), base.join("other"), base.join("acme-a"));
        for directory in [&acme, &other, &checkout] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let location = Location::at(acme.clone());
        link(&checkout, &location, &"0".repeat(32), &"1".repeat(32)).unwrap();
        ensure_unlinked_elsewhere(&checkout, &acme).unwrap();
        let error = ensure_unlinked_elsewhere(&checkout, &other).unwrap_err();
        assert_eq!(error.code, "checkout_bound");
        unlink(&checkout, &"2".repeat(32)).unwrap();
        assert!(
            checkout.join(LINK).exists(),
            "another workspace's link stays"
        );
        unlink(&checkout, &"1".repeat(32)).unwrap();
        assert!(!checkout.join(LINK).exists());
    }

    #[test]
    fn a_checkout_moved_away_from_its_relative_link_still_belongs_to_its_project() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let (acme, other, checkout) = (base.join("acme"), base.join("other"), base.join("acme-a"));
        for directory in [&acme, &other, &checkout] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let root_id = storage::test_root_id(&acme.join(STATE)).unwrap();
        storage::test_root_id(&other.join(STATE)).unwrap();
        let location = Location::at(acme.clone());
        link(&checkout, &location, &root_id, &"1".repeat(32)).unwrap();
        let moved = acme.join("worktrees/a");
        std::fs::create_dir(acme.join("worktrees")).unwrap();
        std::fs::rename(&checkout, &moved).unwrap();
        ensure_unlinked_elsewhere(&moved, &acme).unwrap();
        let error = ensure_unlinked_elsewhere(&moved, &other).unwrap_err();
        assert_eq!(error.code, "checkout_bound");
        assert!(error.message.contains("no longer at"), "{error}");
    }

    #[test]
    fn a_missing_project_says_what_was_found_at_its_recorded_path() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let (project, checkout) = (base.join("acme"), base.join("acme-a"));
        std::fs::create_dir(&checkout).unwrap();
        link(
            &checkout,
            &Location::at(project.clone()),
            &"0".repeat(32),
            &"1".repeat(32),
        )
        .unwrap();
        let refused = |found: &str| {
            let error = follow(&checkout).unwrap_err();
            assert_eq!(error.code, "project_missing");
            assert!(error.message.contains(found), "{error}");
            assert!(error.message.contains("hub workspace remove"), "{error}");
        };
        refused("does not exist");
        std::fs::create_dir(&project).unwrap();
        refused("no readable Hub project state");
        storage::test_root_id(&project.join(STATE)).unwrap();
        refused("a different Hub project");
    }

    #[test]
    fn racing_claims_on_one_checkout_leave_exactly_one_owner() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let checkout = base.join("acme-shared");
        std::fs::create_dir(&checkout).unwrap();
        let claims: Vec<_> = (0..8u8)
            .map(|index| {
                let checkout = checkout.clone();
                let project = base.join(format!("project-{index}"));
                std::thread::spawn(move || {
                    let id = format!("{index:x}").repeat(32);
                    let outcome = link(&checkout, &Location::at(project), &id, &id);
                    (id, outcome)
                })
            })
            .collect();
        let outcomes: Vec<_> = claims
            .into_iter()
            .map(|claim| claim.join().unwrap())
            .collect();
        let winners: Vec<_> = outcomes
            .iter()
            .filter(|(_, outcome)| outcome.is_ok())
            .map(|(id, _)| id.clone())
            .collect();
        assert_eq!(winners.len(), 1, "{outcomes:?}");
        for (_, outcome) in outcomes.iter().filter(|(_, outcome)| outcome.is_err()) {
            assert_eq!(outcome.as_ref().unwrap_err().code, "checkout_bound");
        }
        let (project, workspace) = link_owner(&checkout).unwrap().unwrap();
        assert_eq!(
            (project, workspace),
            (winners[0].clone(), winners[0].clone())
        );
        let leftovers = std::fs::read_dir(checkout.join(".hub/local"))
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".pending")
            })
            .count();
        assert_eq!(leftovers, 0, "no pending claim files remain");
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_attachments_from_two_projects_register_the_checkout_once() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let checkout = base.join("acme-shared");
        std::fs::create_dir(&checkout).unwrap();
        let attach = |name: &'static str| {
            let project = base.join(name);
            std::fs::create_dir(&project).unwrap();
            let checkout = checkout.clone();
            std::thread::spawn(move || {
                let state = project.join(STATE);
                let engine = super::super::engine::Engine::open(&state).unwrap();
                let (operation, _) = engine
                    .reserve(
                        "feature".into(),
                        &project,
                        &checkout,
                        &super::super::model::id().unwrap(),
                    )
                    .unwrap();
                let outcome = engine.work(&operation.id, &operation.generation_id, false);
                (
                    storage::root_id(&state).unwrap(),
                    operation.workspace_id,
                    outcome,
                )
            })
        };
        let racers = [attach("acme"), attach("other")];
        let outcomes: Vec<_> = racers
            .into_iter()
            .map(|racer| racer.join().unwrap())
            .collect();
        let winners: Vec<_> = outcomes
            .iter()
            .filter(|(_, _, outcome)| outcome.is_ok())
            .collect();
        assert_eq!(winners.len(), 1, "{outcomes:?}");
        let loser = outcomes
            .iter()
            .find(|(_, _, outcome)| outcome.is_err())
            .unwrap();
        assert_eq!(loser.2.as_ref().unwrap_err().code, "checkout_bound");
        let (project, workspace) = link_owner(&checkout).unwrap().unwrap();
        assert_eq!(
            (project, workspace),
            (winners[0].0.clone(), winners[0].1.clone())
        );
    }

    #[test]
    fn a_link_to_a_missing_project_refuses_without_falling_back() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().canonicalize().unwrap().join("acme-a");
        std::fs::create_dir_all(checkout.join(".hub/local")).unwrap();
        std::fs::write(checkout.join("hub.yml"), "version: 2\n").unwrap();
        let link = Link {
            version: LINK_VERSION,
            project: temp.path().join("gone"),
            project_id: "0".repeat(32),
            workspace_id: "1".repeat(32),
        };
        storage::atomic(&checkout.join(LINK), &storage::encode(&link).unwrap()).unwrap();
        let error = locate(&checkout, false).unwrap_err();
        assert_eq!(error.code, "project_missing");
    }
}
