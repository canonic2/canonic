//! Installed Git discovery, managed worktree receipts, removal checks and checked deletion.

pub mod base;
pub(crate) mod blockers;
pub mod branches;
pub mod discard;
mod process;
pub(crate) mod upstream;
pub use blockers::refusal as removal_refusal;
pub use process::Git;
#[cfg(test)]
mod tests;

use canonic_hub_foundation::{
    Error, Result,
    filesystem::{self as storage, Binding},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub request_source: Binding,
    pub source: Binding,
    pub common: Binding,
    pub parent: Binding,
    pub destination: PathBuf,
    pub branch: String,
    pub new_branch: bool,
    pub revision_input: Option<String>,
    pub commit: String,
    pub executable: PathBuf,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub directory: Binding,
    pub administration: Binding,
    pub common: Binding,
    pub commit: String,
    pub branch: String,
}

/// Resolve overlap boundaries before a client can initialize project state.
pub fn source_boundaries(source: &Path) -> Result<[Binding; 2]> {
    let git = Git::installed()?;
    ordinary_source(&git, source)?;
    Ok([
        storage::binding(Path::new(
            &git.text(source, &["rev-parse", "--show-toplevel"]).map_err(|_| Error::new("git_repository", "select an ordinary non-bare Git working tree; use attach for non-Git directories"))?,
        ))?,
        storage::binding(Path::new(&git.text(
            source,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?))?,
    ])
}

/// Managed client entries project several repositories into one logical root;
/// ordinary Git discovery cannot retain their explicit repository selection.
fn ordinary_source(git: &Git, source: &Path) -> Result<()> {
    // Let ordinary discovery classify non-repositories with its existing error.
    if let Ok(keys) = git.run(source, &["config", "--null", "--list", "--name-only"])
        && keys
            .split(|byte| *byte == 0)
            .any(|key| key == b"gate.repository")
    {
        return Err(Error::new(
            "git_mode",
            "the Git provider creates ordinary worktrees, not combined Gate checkouts; create from the workspace root with --provider gate and select revisions with --repo-from REPOSITORY=REVISION",
        ));
    }
    Ok(())
}

pub fn destination(path: &Path) -> Result<(PathBuf, Binding)> {
    if path
        .to_str()
        .is_none_or(|text| text.chars().any(char::is_control))
    {
        return Err(Error::new(
            "git_path",
            "destination requires UTF-8 without control characters",
        ));
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(Error::new(
            "checkout_path",
            "destination cannot contain parent traversal",
        ));
    }
    let name = path
        .file_name()
        .ok_or_else(|| Error::new("checkout_path", "destination needs a final directory name"))?;
    let parent = storage::binding(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    Ok((parent.path.join(name), parent))
}

pub fn discover(
    source: &Path,
    path: &Path,
    branch: String,
    new_branch: bool,
    revision: Option<String>,
) -> Result<Intent> {
    discover_with_tree(source, path, branch, new_branch, revision, true)
}

/// Check source, destination and branch policy before fetching, then validate
/// the selected tree after its commit is pinned, independently of source HEAD.
pub fn discover_for_base(
    source: &Path,
    path: &Path,
    branch: String,
    new_branch: bool,
    revision: Option<String>,
) -> Result<Intent> {
    discover_with_tree(source, path, branch, new_branch, revision, false)
}

fn discover_with_tree(
    source: &Path,
    path: &Path,
    branch: String,
    new_branch: bool,
    revision: Option<String>,
    check_tree: bool,
) -> Result<Intent> {
    let git = Git::installed()?;
    ordinary_source(&git, source)?;
    let source = storage::binding(source)?;
    if source
        .path
        .to_str()
        .is_none_or(|text| text.chars().any(char::is_control))
    {
        return Err(Error::new(
            "git_path",
            "source requires UTF-8 without control characters",
        ));
    }
    let version = supported_version(&git, &source.path)?;
    if git.text(&source.path, &["rev-parse", "--is-bare-repository"])? != "false" {
        return Err(Error::new(
            "git_mode",
            "bare repositories are not supported",
        ));
    }
    let top = git.text(&source.path, &["rev-parse", "--show-toplevel"])?;
    let request_source = source;
    let source = storage::binding(Path::new(&top))?;
    let common = storage::binding(Path::new(&git.text(
        &source.path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?))?;
    if common
        .path
        .to_str()
        .is_none_or(|text| text.chars().any(char::is_control))
    {
        return Err(Error::new(
            "git_path",
            "common metadata requires UTF-8 without control characters",
        ));
    }
    git.run(
        &source.path,
        &["check-ref-format", &format!("refs/heads/{branch}")],
    )?;
    if branch.starts_with('-') || branch == "HEAD" {
        return Err(Error::new(
            "git_branch",
            "select a local branch name, not HEAD or an option",
        ));
    }
    if !new_branch && revision.is_some() {
        return Err(Error::new(
            "git_branch",
            "existing branches use their own pinned tip",
        ));
    }
    if new_branch && revision.is_none() {
        require_source_choice(&git, &source.path, &branch, None)?;
    }
    let selected = if new_branch {
        revision.as_deref().unwrap_or("HEAD").to_owned()
    } else {
        format!("refs/heads/{branch}")
    };
    let commit = git.text(
        &source.path,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{selected}^{{commit}}"),
        ],
    )?;
    let (destination, parent) = destination(path)?;
    let intent = Intent {
        request_source,
        source,
        common,
        parent,
        destination,
        branch,
        new_branch,
        revision_input: revision,
        commit,
        executable: git.executable,
        version,
    };
    if check_tree {
        validate_mode(&intent)?;
    } else {
        validate_source(&intent)?;
    }
    absent(&intent.destination)?;
    branch_available(&intent)?;
    Ok(intent)
}

fn supported_version(git: &Git, source: &Path) -> Result<String> {
    let version = git.text(source, &["--version"])?;
    // These flags and worktree porcelain -z are the selected capability floor.
    let numbers: Vec<_> = version
        .strip_prefix("git version ")
        .unwrap_or("")
        .split('.')
        .take(2)
        .map(|n| n.parse::<u32>().unwrap_or(0))
        .collect();
    if numbers.len() != 2 || (numbers[0], numbers[1]) < (2, 31) {
        return Err(Error::new(
            "git_capability",
            "Git 2.31 or newer is required; native acceptance names the tested version",
        ));
    }
    Ok(version)
}

/// A remote branch named like the requested workspace needs an explicit choice.
/// `repository` is the Gate repository ID the choice is for.
pub(crate) fn require_source_choice(
    git: &Git,
    source: &Path,
    branch: &str,
    repository: Option<&str>,
) -> Result<()> {
    let listing = git.text(
        source,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/remotes/*/{branch}"),
        ],
    )?;
    let namesakes: Vec<_> = listing
        .lines()
        .filter_map(|name| {
            let (remote, rest) = name.strip_prefix("refs/remotes/")?.split_once('/')?;
            (rest == branch).then(|| format!("{remote}/{branch}"))
        })
        .collect();
    if let Some(first) = namesakes.first() {
        let choice = repository.map_or_else(
            || format!("select --from {first} or --from HEAD (MCP: from)"),
            |id| {
                format!(
                    "select --repo-from {id}={first} or --repo-from {id}=HEAD, with --branch {branch} instead of --existing-branch (MCP: repo_from with branch)"
                )
            },
        );
        let mut error = Error::new(
            "git_branch",
            format!("{first} exists but branch {branch} does not; {choice}"),
        );
        if let Some(id) = repository {
            error
                .context
                .insert("repository".into(), serde_json::json!(id));
        }
        error
            .context
            .insert("remote_branches".into(), serde_json::json!(namesakes));
        return Err(error);
    }
    Ok(())
}

/// Refuse a destination that already contains any filesystem entry.
pub fn absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => Err(Error::new(
            "checkout_exists",
            "destination already exists; no files were changed",
        )),
    }
}

/// A blocked new-branch attempt may retain its verified empty directory, but
/// never a native registration, branch or arbitrary files.
pub fn reselect(intent: &Intent, revision: &str, directory: Option<&Binding>) -> Result<Intent> {
    reselect_with(intent, revision, directory, || {
        base::pin(&Git::for_intent(intent), &intent.source.path, revision)
    })
}

/// Native absence/branch checks precede an explicit revised selection's fetch.
pub fn reselect_with(
    intent: &Intent,
    revision: &str,
    directory: Option<&Binding>,
    select: impl FnOnce() -> Result<String>,
) -> Result<Intent> {
    if !intent.new_branch || revision.trim().is_empty() || revision.chars().any(char::is_control) {
        return Err(Error::new(
            "preparation_arguments",
            "revised Git preparation requires a new-branch attempt and a nonempty committed revision",
        ));
    }
    // The replacement may be necessary because the old pinned commit is gone.
    // Inspect the repository and destination before validating the new tree.
    validate_source(intent)?;
    storage::verify(&intent.parent)?;
    match directory {
        Some(directory) if directory.path == intent.destination => {
            storage::verify(directory)?;
            if fs::read_dir(&directory.path)?.next().is_some() {
                return Err(Error::new(
                    "preparation_blocked",
                    "the checkpointed checkout is not empty; reconcile the original attempt before revising it",
                ));
            }
        }
        Some(_) => {
            return Err(Error::new(
                "preparation_blocked",
                "checkout directory does not match the recorded destination",
            ));
        }
        None => absent(&intent.destination)?,
    }
    let git = Git::for_intent(intent);
    let listing = git.text(
        &intent.source.path,
        &["worktree", "list", "--porcelain", "-z"],
    )?;
    if listing
        .split('\0')
        .any(|field| field.strip_prefix("worktree ") == intent.destination.to_str())
    {
        return Err(Error::new(
            "preparation_blocked",
            "Git retains a registration at this destination; reconcile it before revising the selection",
        ));
    }
    branch_available(intent)?;
    let mut revised = intent.clone();
    revised.commit = select()?;
    revised.revision_input = Some(revision.to_owned());
    validate_mode(&revised)?;
    Ok(revised)
}

/// Revalidate the pinned source and committed tree before journaled creation.
pub fn validate_mode(intent: &Intent) -> Result<()> {
    validate_source(intent)?;
    validate_tree(intent)
}

/// A repository Hub cannot create a checkout for. A worktree the user adds and
/// attaches still keeps the work out of the source checkout.
fn unsupported(reason: &str) -> Error {
    Error::new(
        "git_mode",
        format!(
            "Hub cannot create a checkout of {reason}; add a worktree with `git worktree add`, then register it with `hub workspace attach NAME PATH` (MCP: workspace_attach)"
        ),
    )
}

fn validate_source(intent: &Intent) -> Result<()> {
    let git = Git::for_intent(intent);
    storage::verify(&intent.source)?;
    storage::verify(&intent.common)?;
    let common = git.text(
        &intent.source.path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    if !storage::binding(Path::new(&common))?.same(&intent.common) {
        return Err(Error::new("git_identity", "source common metadata changed"));
    }
    if git.text(
        &intent.source.path,
        &["rev-parse", "--is-shallow-repository"],
    )? != "false"
    {
        return Err(unsupported("a shallow repository"));
    }
    let config = git.text(&intent.source.path, &["config", "--local", "--list"])?;
    let effective = git.text(&intent.source.path, &["config", "--list"])?;
    if config.lines().chain(effective.lines()).any(|line| {
        let key = line.split('=').next().unwrap_or("").to_ascii_lowercase();
        key.starts_with("filter.")
            || key.starts_with("remote.") && key.ends_with(".promisor")
            || key == "core.sparsecheckout"
            || key == "core.sparsecheckoutcone"
    }) {
        return Err(unsupported(
            "a repository configured with filters, a partial clone or a sparse checkout",
        ));
    }
    Ok(())
}

fn validate_tree(intent: &Intent) -> Result<()> {
    let git = Git::for_intent(intent);
    let tree = git
        .run(
            &intent.source.path,
            &["ls-tree", "-r", "-z", "--full-tree", &intent.commit],
        )
        .map_err(|error| {
            if !git
                .object_missing(&intent.source.path, &intent.commit)
                .unwrap_or(false)
            {
                return error;
            }
            let mut error = Error::new(
                "git_base",
                "the recorded commit is missing; select an available commit with --from",
            );
            error
                .context
                .insert("category".into(), serde_json::json!("revision_unavailable"));
            error.context.insert(
                "requested_revision".into(),
                serde_json::json!(intent.commit),
            );
            error
        })?;
    let entries = || tree.split(|byte| *byte == 0);
    if entries().any(|line| line.starts_with(b"160000 ")) {
        return Err(unsupported("a repository with submodules"));
    }
    // `<mode> blob <object>\t<path>`
    let objects: Vec<_> = entries()
        .filter(|line| line.ends_with(b"\t.gitattributes") || line.ends_with(b"/.gitattributes"))
        .filter_map(|line| {
            line.split(|byte| *byte == b'\t')
                .next()?
                .rsplit(|byte| *byte == b' ')
                .next()
        })
        .collect();
    if objects.is_empty() {
        return Ok(());
    }
    let attributes = git.run_with_input(
        &intent.source.path,
        &["cat-file", "--batch"],
        objects.join(&b'\n'),
    )?;
    if selects_filter(&attributes) {
        return Err(unsupported(
            "a repository whose .gitattributes select a filter, such as Git LFS",
        ));
    }
    Ok(())
}

/// Whether any attribute line assigns a filter driver. Hub runs Git without
/// the user's configuration, so the driver would be undefined and the checkout
/// would silently hold unfiltered content. Other attributes need no driver to
/// check files out.
fn selects_filter(attributes: &[u8]) -> bool {
    attributes.split(|byte| *byte == b'\n').any(|line| {
        let mut words = line
            .split(u8::is_ascii_whitespace)
            .filter(|word| !word.is_empty());
        // The first word is the pattern, or `#` in a comment.
        words.next().is_some_and(|first| !first.starts_with(b"#"))
            && words.any(|word| word.starts_with(b"filter="))
    })
}

/// Check local name conflicts before resolving a remote base. A matching
/// local branch still needs separate tip and occupancy checks.
pub(crate) fn branch_exists(git: &Git, source: &Path, branch: &str) -> Result<bool> {
    use canonic_agent_kit::worktree::branch::{self, Local};
    let refs = git.text(
        source,
        &["for-each-ref", "--format=%(refname)", "refs/heads/"],
    )?;
    match branch::local(branch, refs.lines()) {
        Local::Present => Ok(true),
        Local::Absent => Ok(false),
        Local::Blocked(other) => {
            let mut error = Error::new(
                "git_branch",
                format!(
                    "Branch {branch:?} conflicts with local branch {other:?}. Choose a different branch name."
                ),
            );
            error
                .context
                .insert("requested_branch".into(), serde_json::json!(branch));
            error
                .context
                .insert("conflicting_branch".into(), serde_json::json!(other));
            Err(error)
        }
    }
}

fn branch_available(intent: &Intent) -> Result<()> {
    let git = Git::for_intent(intent);
    let exists = branch_exists(&git, &intent.source.path, &intent.branch)?;
    if exists == intent.new_branch {
        return Err(Error::new(
            "git_branch",
            "new branches must not exist; existing branches must exist",
        ));
    }
    if !intent.new_branch {
        let branch_ref = format!("refs/heads/{}", intent.branch);
        let current = git.text(&intent.source.path, &["rev-parse", "--verify", &branch_ref])?;
        let registrations = git.run(
            &intent.source.path,
            &["worktree", "list", "--porcelain", "-z"],
        )?;
        if current != intent.commit
            || registrations
                .split(|c| *c == 0)
                .any(|line| line == format!("branch {branch_ref}").as_bytes())
        {
            return Err(Error::new(
                "git_branch",
                "existing branch moved or is occupied by a worktree",
            ));
        }
    }
    Ok(())
}

/// Invoked only after the manager journals the destination's native identity.
pub fn prepare(intent: &Intent, directory: &Binding, recover: bool) -> Result<Receipt> {
    storage::verify(&intent.parent)?;
    storage::verify(directory)?;
    validate_mode(intent)?;
    if recover && directory.path.join(".git").exists() {
        return receipt(intent, directory, true);
    }
    if fs::read_dir(&directory.path)?.next().is_some() {
        return Err(Error::new(
            "git_ambiguous",
            "unregistered destination is not empty; preserved for inspection",
        ));
    }
    // A relative add (Git 2.48+) can write extensions.relativeWorktrees to the
    // repository's config, and Git fails at once, instead of waiting, while
    // another add holds that config lock. The manager prepares checkouts side
    // by side, so their adds take turns per repository. Only the branch check
    // and the add wait; fetching, copying and hooks still overlap. Git run by
    // another process can still hold the lock.
    let turn = worktree_turn(&intent.common.path);
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    branch_available(intent)?;
    let git = Git::for_intent(intent);
    let path = directory
        .path
        .to_str()
        .ok_or_else(|| Error::new("git_path", "Git paths must be UTF-8 in this capability set"))?;
    let mut args = vec!["worktree", "add", "--no-guess-remote"];
    // Relative links keep the worktree and its repository working after the
    // group of folders moves together; older Git writes absolute links.
    if relative_worktrees(&intent.version) {
        args.push("--relative-paths");
    }
    if intent.new_branch {
        args.extend(["-b", &intent.branch, "--", path, &intent.commit]);
    } else {
        args.extend(["--", path, &intent.branch]);
    }
    git.run(&intent.source.path, &args)?;
    receipt(intent, directory, true)
}

/// Makes the intent's new branch track the same-named remote branch it was
/// created from. It writes the configuration file that a worktree addition
/// locks, so it takes the same turn.
pub fn track_upstream(intent: &Intent, base: &crate::base::Resolved) -> Result<()> {
    if !intent.new_branch {
        return Ok(());
    }
    let git = Git::for_intent(intent);
    let repository = &intent.source.path;
    let Some(remote) = upstream::remote(&git, repository, &intent.branch, base)? else {
        return Ok(());
    };
    let turn = worktree_turn(&intent.common.path);
    let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
    upstream::track(&git, repository, &intent.branch, &remote)
}

/// The turn every worktree addition to one repository, named by its
/// canonical common Git directory, takes in this process.
fn worktree_turn(common: &Path) -> Arc<Mutex<()>> {
    static TURNS: crate::Turns = OnceLock::new();
    crate::turn(&TURNS, common)
}

/// Whether `git version X.Y...` supports `git worktree add --relative-paths` (2.48).
fn relative_worktrees(version: &str) -> bool {
    let numbers: Vec<u32> = version
        .strip_prefix("git version ")
        .unwrap_or("")
        .split('.')
        .take(2)
        .map(|n| n.parse().unwrap_or(0))
        .collect();
    numbers.len() == 2 && (numbers[0], numbers[1]) >= (2, 48)
}

/// The checkout a worktree's `gitdir` backlink names; Git writes it relative
/// to the worktree's administrative folder when links are relative.
fn backlink(administration: &Path) -> Result<PathBuf> {
    let text = fs::read_to_string(administration.join("gitdir"))?;
    let recorded = Path::new(text.trim_end_matches('\n'));
    Ok(if recorded.is_relative() {
        administration.join(recorded)
    } else {
        recorded.to_owned()
    })
}

/// Whether `gitfile`, relative to both canonical folders, makes `checkout` a
/// linked worktree of the repository `project` holds at the same place: the
/// checkout's Git file names a worktree that repository's own administration
/// registers, and the registration names the Git file back. No file committed
/// to a repository can produce that registration, and a copied Git file does
/// not match its back-link.
#[must_use]
pub fn is_linked_worktree(project: &Path, checkout: &Path, gitfile: &Path) -> bool {
    linked(project, checkout, gitfile).is_some()
}

fn linked(project: &Path, checkout: &Path, gitfile: &Path) -> Option<()> {
    let common = project.join(gitfile);
    if !common.is_dir() || common.canonicalize().ok()? != common {
        return None;
    }
    // Gate reaches a repository's Git file through a link inside the checkout.
    let gitfile = checkout.join(gitfile).canonicalize().ok()?;
    if !gitfile.starts_with(checkout) || !gitfile.is_file() {
        return None;
    }
    let text = fs::read_to_string(&gitfile).ok()?;
    let named = text
        .strip_prefix("gitdir: ")?
        .trim_end_matches(['\r', '\n']);
    let administration = gitfile.parent()?.join(named).canonicalize().ok()?;
    if administration.parent()? != common.join("worktrees") {
        return None;
    }
    let shared = fs::read_to_string(administration.join("commondir")).ok()?;
    let shared = administration.join(shared.trim_end_matches(['\r', '\n']));
    let registered = backlink(&administration).ok()?.canonicalize().ok()?;
    (shared.canonicalize().ok()? == common && registered == gitfile).then_some(())
}

fn receipt(intent: &Intent, directory: &Binding, pinned: bool) -> Result<Receipt> {
    storage::verify(directory)?;
    storage::verify(&intent.common)?;
    let git = Git::for_intent(intent);
    // One Git process prints both directories, one per line.
    let directories = git.text(
        &directory.path,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--absolute-git-dir",
        ],
    )?;
    let mut lines = directories.lines();
    let (Some(common), Some(administration), None) = (lines.next(), lines.next(), lines.next())
    else {
        return Err(Error::new(
            "git_registration",
            "Git did not report the checkout's repository directories",
        ));
    };
    let common = storage::binding(Path::new(common))?;
    let administration = storage::binding(Path::new(administration))?;
    if !common.same(&intent.common)
        || administration.path.parent() != Some(common.path.join("worktrees").as_path())
    {
        return Err(Error::new(
            "git_registration",
            "checkout is not a linked worktree of the recorded repository",
        ));
    }
    if backlink(&administration.path)?.canonicalize()?
        != directory.path.join(".git").canonicalize()?
    {
        return Err(Error::new(
            "git_registration",
            "Git registration does not point back to the checkout",
        ));
    }
    // Git's inventory lists each administration directory's `gitdir` record,
    // which the backlink above already read. Creation also confirms the exact
    // listed path once; later observations need no extra Git process.
    if pinned {
        let registrations = git.run(&common.path, &["worktree", "list", "--porcelain", "-z"])?;
        let record = format!("worktree {}", directory.path.display());
        if !registrations
            .split(|c| *c == 0)
            .any(|line| line == record.as_bytes())
        {
            return Err(Error::new(
                "git_registration",
                "checkout is absent from Git's worktree inventory",
            ));
        }
    }
    if pinned
        && (git.text(&directory.path, &["rev-parse", "HEAD"])? != intent.commit
            || git.text(&directory.path, &["symbolic-ref", "HEAD"])?
                != format!("refs/heads/{}", intent.branch))
    {
        return Err(Error::new(
            "git_revision",
            "prepared worktree differs from pinned commit/branch; preserved",
        ));
    }
    if pinned
        && !git
            .run(
                &directory.path,
                &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
            )?
            .is_empty()
    {
        return Err(Error::new(
            "git_incomplete",
            "worktree has changes or incomplete checkout; preserve and reconcile explicitly",
        ));
    }
    Ok(Receipt {
        directory: directory.clone(),
        administration,
        common,
        commit: intent.commit.clone(),
        branch: intent.branch.clone(),
    })
}

pub fn inspect(intent: &Intent, saved: &Receipt) -> Result<()> {
    storage::verify(&saved.administration)?;
    let observed = receipt(intent, &saved.directory, false)?;
    if observed != *saved {
        return Err(Error::new(
            "git_registration",
            "provider receipt changed; explicit reconciliation required",
        ));
    }
    Ok(())
}

/// Which `paths` of the source checkout Git reports ignored as a whole:
/// tracked paths and directories holding tracked or plain untracked files are not.
pub fn ignored_paths(
    intent: &Intent,
    paths: &[String],
) -> Result<std::collections::BTreeSet<String>> {
    let git = Git::for_intent(intent);
    let mut reported = std::collections::BTreeSet::new();
    // Bounded batches keep each argument list far below the system limit.
    for batch in paths.chunks(256) {
        let mut args = vec![
            "--literal-pathspecs",
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--",
        ];
        args.extend(batch.iter().map(String::as_str));
        let output = git.run(&intent.source.path, &args)?;
        for record in output.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
            let path = std::str::from_utf8(record)
                .map_err(|_| Error::new("git_encoding", "Git reported a non-UTF-8 path"))?;
            reported.insert(path.trim_end_matches('/').to_owned());
        }
    }
    Ok(paths
        .iter()
        .filter(|path| crate::copy::patterns::reported_ignored(&reported, path))
        .cloned()
        .collect())
}

/// Paths ignored by the prepared destination, including paths not present yet.
pub fn destination_ignored_paths(
    intent: &Intent,
    paths: &[String],
) -> Result<std::collections::BTreeSet<String>> {
    let git = Git::for_intent(intent);
    let mut ignored = std::collections::BTreeSet::new();
    for batch in paths.chunks(256) {
        let paths: Vec<String> = batch
            .iter()
            .map(|path| {
                fs::symlink_metadata(intent.source.path.join(path)).map(|metadata| {
                    if metadata.is_dir() {
                        format!("{path}/")
                    } else {
                        path.clone()
                    }
                })
            })
            .collect::<std::io::Result<_>>()?;
        let paths: Vec<_> = paths.iter().map(String::as_str).collect();
        let output = git.check_ignore(&intent.destination, &paths)?;
        for record in output
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
        {
            ignored.insert(
                std::str::from_utf8(record)
                    .map_err(|_| Error::new("git_encoding", "Git reported a non-UTF-8 path"))?
                    .trim_end_matches('/')
                    .to_owned(),
            );
        }
    }
    Ok(ignored)
}

/// Fresh provider checks for checkout deletion; nothing is changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemovalCheck {
    pub head: String,
    /// Tracked changes or untracked files that Git does not ignore.
    pub dirty: bool,
    pub blockers: Vec<serde_json::Value>,
    pub locked: bool,
    pub missing: bool,
}

/// The commit checked out at `root`, a checkout or a repository's Git entry.
pub fn head_commit(root: &Path) -> Result<String> {
    Git::installed()?.text(root, &["rev-parse", "--verify", "HEAD^{commit}"])
}

/// Read-only repository evidence for a managed ordinary Git checkout.
pub fn repository_view(root: &Path) -> Result<serde_json::Value> {
    // Reading current repository evidence grants no cleanup authority. Retired
    // workspace status may omit the provider receipt; deletion still verifies it.
    let directory = storage::binding(root)?;
    let git = Git::installed()?;
    ordinary_source(&git, root)?;
    let root = &directory.path;
    let status = git.run(
        root,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let changes: Vec<_> = status_entries(&status)
        .map_err(|error| Error::new("git_status", error.to_string()))?
        .into_iter()
        .map(|entry| serde_json::json!({"status":entry.code,"path":entry.path}))
        .collect();
    let remotes: Vec<_> = git.text(root, &["remote", "-v"])?.lines().filter_map(|line| {
        let (name, binding) = line.split_once('\t')?;
        let (url, direction) = binding.rsplit_once(' ')?;
        Some(serde_json::json!({"name":name,"url":without_credentials(url),"direction":direction}))
    }).collect();
    Ok(
        serde_json::json!({"repositories":[{"branch":git.text(root, &["rev-parse", "--abbrev-ref", "HEAD"])?,"changes":changes,"remotes":remotes}]}),
    )
}

pub fn removal_check(intent: &Intent, saved: &Receipt) -> Result<RemovalCheck> {
    if missing(&saved.directory.path)? {
        let check = missing_registration(intent, saved)?;
        if !missing(&saved.administration.path)? {
            require_idle(saved)?;
        }
        return Ok(check);
    }
    inspect(intent, saved)?;
    let git = Git::for_intent(intent);
    // Ignored content is disposable; `git worktree remove` deletes it and refuses only real work.
    let status = git.run(
        &saved.directory.path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let blockers = status_entries(&status)
        .map_err(|error| Error::new("git_status", error.to_string()))?
        .into_iter()
        .map(|entry| {
            let kind = if entry.code == "??" {
                "untracked"
            } else {
                "tracked_change"
            };
            serde_json::json!({"kind":kind,"path":entry.path})
        })
        .collect();
    let head = git.text(&saved.directory.path, &["rev-parse", "HEAD"])?;
    require_idle(saved)?;
    Ok(RemovalCheck {
        head,
        dirty: !status.is_empty(),
        blockers,
        locked: saved.administration.path.join("locked").try_exists()?,
        missing: false,
    })
}

// A clean index can hide a rebase or merge autostash. Discard consent
// covers the files in the inventory, never the operation's saved work.
fn require_idle(saved: &Receipt) -> Result<()> {
    use canonic_agent_kit::worktree::{self, Operation};

    storage::verify(&saved.administration)?;
    if let Some(operation) = worktree::operation(&saved.administration.path)? {
        let message = if operation == Operation::Write {
            "Git holds a HEAD or index lock. Wait for Git to finish and preview removal again."
        } else {
            "A Git operation may hold saved work. Check git status in the worktree and resolve the operation before removing it."
        };
        return Err(Error::new("checkout_in_progress", message));
    }
    Ok(())
}

fn missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

/// A deleted checkout still has a receipt-bound Git registration; inspect only
/// that exact metadata, without pruning any neighboring worktree.
fn missing_registration(intent: &Intent, saved: &Receipt) -> Result<RemovalCheck> {
    storage::verify(&intent.common)?;
    if !saved.common.same(&intent.common) {
        return Err(Error::new("git_identity", "saved common metadata differs"));
    }
    let git = Git::for_intent(intent);
    let (head, locked) = if missing(&saved.administration.path)? {
        if !removed(intent, saved)? {
            return Err(Error::new(
                "checkout_ambiguous",
                "worktree registration could not be reconciled",
            ));
        }
        (saved.commit.clone(), false)
    } else {
        storage::verify(&saved.administration)?;
        // The checkout is gone, so its backlink is compared lexically.
        let backlink =
            storage::join_relative(Path::new("/"), &backlink(&saved.administration.path)?);
        if backlink != saved.directory.path.join(".git") {
            return Err(Error::new(
                "git_identity",
                "missing worktree's registration moved; preserved",
            ));
        }
        let directory = format!("--git-dir={}", saved.administration.path.display());
        let common = git.text(
            &saved.common.path,
            &[
                &directory,
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
            ],
        )?;
        if !storage::binding(Path::new(&common))?.same(&saved.common) {
            return Err(Error::new(
                "git_identity",
                "missing worktree's common metadata changed",
            ));
        }
        let head = git.text(&saved.common.path, &[&directory, "rev-parse", "HEAD"])?;
        // The registration's HEAD and reflog keep its commits from garbage
        // collection. A missing folder may have been moved or be on an
        // unmounted volume, so a ref must still hold that HEAD.
        let holder = git.text(
            &saved.common.path,
            &[
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "--contains",
                &head,
                "refs/heads",
                "refs/tags",
                "refs/remotes",
            ],
        )?;
        if holder.is_empty() {
            return Err(Error::new(
                "head_unreachable",
                format!(
                    "missing worktree's HEAD {head} is on no branch or tag; if the folder was moved or its volume is unmounted, restore it, or create a branch at {head}, then retry"
                ),
            ));
        }
        (head, saved.administration.path.join("locked").try_exists()?)
    };
    Ok(RemovalCheck {
        head,
        locked,
        dirty: false,
        blockers: Vec::new(),
        missing: true,
    })
}

/// Inspect a failed preparation without adding a worktree or creating a branch.
pub fn preparation_check(
    intent: &Intent,
    directory: Option<&Binding>,
    discard: bool,
) -> Result<Option<Receipt>> {
    storage::verify(&intent.source)?;
    storage::verify(&intent.common)?;
    storage::verify(&intent.parent)?;
    let present = match fs::symlink_metadata(&intent.destination) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    if present {
        let directory = directory.ok_or_else(|| {
            Error::new(
                "ownership_ambiguous",
                "destination exists without a recorded directory identity; preserved",
            )
        })?;
        storage::verify(directory)?;
        if fs::symlink_metadata(directory.path.join(".git")).is_ok() {
            return receipt(intent, directory, false).map(Some);
        }
        if !discard && fs::read_dir(&directory.path)?.next().is_some() {
            return Err(Error::new(
                "checkout_dirty",
                "unprepared directory contains files; workspace preserved",
            ));
        }
    }
    let listing = Git::for_intent(intent).run(
        &intent.common.path,
        &["worktree", "list", "--porcelain", "-z"],
    )?;
    if listing.split(|byte| *byte == 0).any(|field| {
        field.strip_prefix(b"worktree ") == Some(intent.destination.as_os_str().as_encoded_bytes())
    }) {
        return Err(Error::new(
            "git_ambiguous",
            "registration remains without a reciprocal checkout; preserve and inspect",
        ));
    }
    Ok(None)
}

/// Deletes a checked managed worktree through Git without force. Git refuses
/// tracked or untracked changes and locks itself and deletes ignored content
/// with the folder; branches and common metadata remain.
pub fn remove(intent: &Intent, saved: &Receipt) -> Result<()> {
    let path = saved
        .directory
        .path
        .to_str()
        .ok_or_else(|| Error::new("git_path", "checkout path is not UTF-8"))?;
    let git = Git::for_intent(intent);
    if missing(&saved.directory.path)? {
        let check = missing_registration(intent, saved)?;
        if check.locked {
            return Err(Error::new(
                "checkout_locked",
                "Git reports the missing worktree as locked",
            ));
        }
        if !missing(&saved.administration.path)? {
            require_idle(saved)?;
            // The path is absent; force authorizes only its verified stale registration.
            git.run(
                &saved.common.path,
                &["worktree", "remove", "--force", "--", path],
            )?;
        }
    } else {
        inspect(intent, saved)?;
        require_idle(saved)?;
        git.run(&saved.common.path, &["worktree", "remove", "--", path])?;
    }
    Ok(())
}

/// `Ok(true)` when the checkout, its administration directory and its Git
/// registration are all verifiably gone, `Ok(false)` when the receipt still
/// verifies; anything in between is ambiguous and refuses.
pub fn removed(intent: &Intent, saved: &Receipt) -> Result<bool> {
    let ambiguous = || {
        Error::new(
            "checkout_ambiguous",
            "checkout is neither intact nor verifiably removed; inspect it before recovery",
        )
    };
    match fs::symlink_metadata(&saved.directory.path) {
        Ok(_) => {
            return inspect(intent, saved)
                .map(|()| false)
                .map_err(|_| ambiguous());
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    if fs::symlink_metadata(&saved.administration.path).is_ok() {
        missing_registration(intent, saved)?;
        return Ok(false);
    }
    storage::verify(&saved.common)?;
    let registrations = Git::for_intent(intent).run(
        &saved.common.path,
        &["worktree", "list", "--porcelain", "-z"],
    )?;
    let record = format!("worktree {}", saved.directory.path.display());
    if registrations
        .split(|c| *c == 0)
        .any(|line| line == record.as_bytes())
    {
        return Err(ambiguous());
    }
    Ok(true)
}

fn without_credentials(url: &str) -> String {
    let Some(rest) = url.strip_prefix("https://") else {
        return url.to_owned();
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority.rsplit('@').next().unwrap_or(authority);
    format!("https://{host}/{path}")
}

#[derive(Debug)]
struct StatusEntry {
    code: String,
    path: String,
}

fn status_entries(bytes: &[u8]) -> anyhow::Result<Vec<StatusEntry>> {
    bytes
        .split(|&b| b == 0)
        .filter(|record| !record.is_empty())
        .map(|record| {
            if record.len() < 4 || record[2] != b' ' {
                anyhow::bail!("invalid Git status");
            }
            Ok(StatusEntry {
                code: std::str::from_utf8(&record[..2])?.to_owned(),
                path: std::str::from_utf8(&record[3..])?.to_owned(),
            })
        })
        .collect()
}
