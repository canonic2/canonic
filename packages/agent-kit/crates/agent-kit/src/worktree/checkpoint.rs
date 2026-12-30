//! Preflight a Git checkpoint restore before changing a provider session.
//! Hosts authorize targets, lock workspaces, validate current file versions
//! and handle recovery if a provider or filesystem write is ambiguous.
use super::{
    operation,
    review::{ReadGit, check_ref, revision, valid_oid},
};
use std::{fs, io, path::PathBuf};

/// An application-owned ref and the commit saved when it was captured.
#[derive(Clone, Copy)]
pub struct Checkpoint<'a> {
    pub reference: &'a str,
    pub commit: &'a str,
}

/// A pair of immutable checkpoints from the same approved worktree.
/// `before` is the restore destination, `after` the last discarded state.
#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub before: Checkpoint<'a>,
    pub after: Checkpoint<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("The workspace is shared")]
    Shared,
    #[error("The checkpoint is missing or changed")]
    Checkpoint,
    #[error("The worktree index is locked")]
    Locked,
    #[error("The worktree has an unfinished Git operation")]
    Busy,
    #[error("The workspace could not be verified")]
    Unavailable,
    #[error("The workspace changed after preflight")]
    Changed,
    #[error("The selected changes exceed the byte limit")]
    Limit,
}

impl From<io::Error> for Refusal {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::FileTooLarge => Self::Limit,
            _ => Self::Unavailable,
        }
    }
}

/// Read the approved worktree at a stable position in the target list.
/// Follow the same restrictions as [`ReadGit`]. No shell interpolation.
pub type Reader<'a> = dyn FnMut(usize, &[&str], usize) -> io::Result<Option<Vec<u8>>> + 'a;

struct Selection {
    administration: PathBuf,
    index: PathBuf,
    paths: Vec<u8>,
}

/// A private, read-only file selection. No checkpoint data is written by
/// the library. The caller keeps its workspace locks until the final commit.
pub struct Plan<'a> {
    targets: &'a [Target<'a>],
    selected: Vec<Selection>,
}

/// The application authorizes a restore scope independently of rewind.
#[derive(Clone, Copy)]
pub enum Scope {
    Changed,
    /// Also overwrite tracked files outside the diff. Requires explicit
    /// authorization and version checks for the whole worktree.
    AllTracked,
}

/// A single worktree-only Git restore. Run at the corresponding approved
/// repository root with a trusted Git environment and lazy fetching off.
/// Stream the supplied bytes exactly, then close stdin. No shell.
pub struct Restore<'a> {
    pub position: usize,
    pub args: Vec<&'a str>,
    pub stdin: Option<&'a [u8]>,
}

fn location(git: &mut ReadGit<'_>, args: &[&str]) -> Result<PathBuf, Refusal> {
    const MAX: usize = 32_768;
    let reply = git(args, MAX)?
        .filter(|data| data.len() <= MAX)
        .ok_or(Refusal::Unavailable)?;
    let line = std::str::from_utf8(&reply).map_err(|_| Refusal::Unavailable)?;
    let path = line.strip_suffix('\n').ok_or(Refusal::Unavailable)?;
    let result = PathBuf::from(path);
    if !result.is_absolute() || path.contains(['\n', '\r', '\0']) {
        return Err(Refusal::Unavailable);
    }
    Ok(result)
}

fn inspect(git: &mut ReadGit<'_>, target: Target<'_>) -> Result<(PathBuf, PathBuf), Refusal> {
    for item in [target.before, target.after] {
        if !valid_oid(item.commit) || !item.reference.starts_with("refs/") {
            return Err(Refusal::Checkpoint);
        }
        check_ref(git, item.reference).map_err(|_| Refusal::Checkpoint)?;
        if revision(git, item.reference)?.as_deref() != Some(item.commit) {
            return Err(Refusal::Checkpoint);
        }
    }
    let administration = location(git, &["rev-parse", "--absolute-git-dir"])?;
    let index = location(
        git,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    )?;
    let mut lock = index.as_os_str().to_owned();
    lock.push(".lock");
    match fs::symlink_metadata(lock) {
        Ok(_) => return Err(Refusal::Locked),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(Refusal::Unavailable),
    }
    if operation(&administration)?.is_some() {
        return Err(Refusal::Busy);
    }
    Ok((administration, index))
}

fn paths(git: &mut ReadGit<'_>, target: Target<'_>, limit: usize) -> Result<Vec<u8>, Refusal> {
    let names = git(
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=none",
            "--no-renames",
            "--name-only",
            "-z",
            target.before.commit,
            target.after.commit,
            "--",
        ],
        limit,
    )?
    .ok_or(Refusal::Unavailable)?;
    if names.len() > limit {
        return Err(Refusal::Limit);
    }
    if !names.is_empty() {
        let data = names.strip_suffix(&[0]).ok_or(Refusal::Unavailable)?;
        for path in data.split(|&b| b == 0) {
            if path.split(|&b| b == b'/').any(|part| {
                part.is_empty()
                    || matches!(part, b"." | b"..")
                    || part.eq_ignore_ascii_case(b".git")
            }) {
                return Err(Refusal::Unavailable);
            }
        }
    }
    Ok(names)
}

impl<'a> Plan<'a> {
    /// Check every worktree before invoking the provider. The host supplies
    /// the latest exclusivity check under the same locks as the restore.
    /// Use no targets for conversation-only rewind. The aggregate path
    /// budget includes NUL separators and both sides of a rename.
    ///
    /// # Errors
    /// Fails the whole request on any unavailable, busy or shared workspace,
    /// stale reference, duplicate worktree or excessive output.
    pub fn prepare(
        targets: &'a [Target<'a>],
        mut bytes: usize,
        mut exclusive: impl FnMut(usize) -> bool,
        read: &mut Reader<'_>,
    ) -> Result<Self, Refusal> {
        let mut selected = Vec::<Selection>::new();
        for (position, &target) in targets.iter().enumerate() {
            if !exclusive(position) {
                return Err(Refusal::Shared);
            }
            let mut git = |args: &[&str], limit| read(position, args, limit);
            let (administration, index) = inspect(&mut git, target)?;
            if selected
                .iter()
                .any(|prior| prior.administration == administration || prior.index == index)
            {
                return Err(Refusal::Changed);
            }
            let paths = paths(&mut git, target, bytes)?;
            bytes -= paths.len();
            selected.push(Selection {
                administration,
                index,
                paths,
            });
        }
        Ok(Self { targets, selected })
    }

    /// Inspect only paths that differ between the saved trees. Treat them
    /// as literal, repository-relative Git bytes, including trailing spaces.
    /// Never issue an unrestricted restore for an empty selection.
    pub fn selections(&self) -> impl Iterator<Item = (Target<'a>, &[u8])> {
        self.targets
            .iter()
            .copied()
            .zip(self.selected.iter().map(|item| item.paths.as_slice()))
    }

    /// Prepare a non-recursive worktree write for each nonempty selection.
    /// Keep the index and any checked-out submodules untouched. Authorize
    /// a child worktree separately with its own checkpoint pair.
    /// This does not clean untracked files or initialize submodules.
    /// Validate again and compare current versions before applying.
    pub fn restores(&self, scope: Scope) -> impl Iterator<Item = Restore<'_>> {
        self.selections()
            .enumerate()
            .filter_map(move |(position, (target, paths))| {
                if paths.is_empty() {
                    return None;
                }
                let mut args = vec![
                    "-c",
                    "submodule.recurse=false",
                    "--literal-pathspecs",
                    "restore",
                    "--worktree",
                    "--no-recurse-submodules",
                    "--source",
                    target.before.commit,
                ];
                let stdin = match scope {
                    Scope::Changed => {
                        args.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
                        Some(paths)
                    }
                    Scope::AllTracked => {
                        args.extend(["--", "."]);
                        None
                    }
                };
                Some(Restore {
                    position,
                    args,
                    stdin,
                })
            })
    }

    /// Recheck immediately before provider rollback and again before
    /// committing file changes. If a later check fails after provider
    /// success, preserve the journal for reconciliation. Never retry
    /// rollback solely because file restoration was refused.
    ///
    /// # Errors
    /// Refuses changed worktrees, lost exclusivity and the same inspection
    /// failures as [`Self::prepare`]. File contents still require a host
    /// comparison at commit time.
    pub fn validate(
        &self,
        mut exclusive: impl FnMut(usize) -> bool,
        read: &mut Reader<'_>,
    ) -> Result<(), Refusal> {
        for (position, (&target, prior)) in self.targets.iter().zip(&self.selected).enumerate() {
            if !exclusive(position) {
                return Err(Refusal::Shared);
            }
            let (administration, index) =
                inspect(&mut |args, limit| read(position, args, limit), target)?;
            if administration != prior.administration || index != prior.index {
                return Err(Refusal::Changed);
            }
        }
        Ok(())
    }
}
