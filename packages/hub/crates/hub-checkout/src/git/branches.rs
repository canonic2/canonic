//! Receipt-bound local branch planning and non-forced deletion using installed Git.

use super::{Error, Result, process::Git};
use canonic_hub_foundation::filesystem::{self as storage, Binding};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Unpinned placeholder stored in Gate branch targets so preview and manager
/// digests do not depend on `PATH`, while older Hub readers still decode the
/// required `executable` field and find `git` on `PATH` during recovery.
const UNPINNED_EXECUTABLE: &str = "git";

/// How many first-parent commits of a kept commit that touch a branch's
/// files, newest first, are searched for the commit that brought its
/// changes in.
const HISTORY: usize = 64;

/// A branch and the exact repository and commit approved for deletion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    repository: Binding,
    common: Binding,
    executable: PathBuf,
    branch: String,
    head: Option<String>,
    blocked: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    preexisting: bool,
}

impl Target {
    /// A branch the user had before the workspace stays theirs; removal never deletes it.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg(unix)]
    #[must_use]
    pub fn preexisting(&self) -> bool {
        self.preexisting
    }

    /// Why planning kept this branch: it existed before the workspace, is
    /// unintegrated, is checked out elsewhere or replaced the created branch in
    /// the checkout. A kept branch is the plan, not a failure.
    #[must_use]
    pub fn kept(&self) -> Option<&str> {
        self.blocked.as_deref()
    }

    /// The branch name, without `refs/heads/`.
    #[must_use]
    pub fn branch(&self) -> &str {
        &self.branch
    }

    /// The repository entry the branch belongs to.
    #[must_use]
    pub fn repository(&self) -> &Path {
        &self.repository.path
    }

    #[must_use]
    pub fn view(&self) -> serde_json::Value {
        serde_json::json!({"repository":self.repository.path,"branch":self.branch,"head":self.head,"retained_reason":self.blocked})
    }

    /// Planning permits only the workspace worktree that this same plan will remove.
    /// A branch the workspace did not create is planned as kept. `checkout` is
    /// the live checkout's Git entry for this repository: when the created
    /// branch is absent and the checkout has checked out a branch Git's reflog
    /// shows was renamed from it, that branch is planned as kept with
    /// `branch_renamed`.
    /// Pin the executable when it comes from a persisted checkout intent.
    pub fn plan(
        repository: &Path,
        git: &Git,
        pin_executable: bool,
        branch: &str,
        removing: Option<&Path>,
        created: bool,
        checkout: Option<&Path>,
    ) -> Result<Self> {
        let common = git.text(
            repository,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let mut target = Self {
            repository: storage::binding(repository)?,
            common: storage::binding(Path::new(&common))?,
            executable: if pin_executable {
                git.executable.clone()
            } else {
                PathBuf::from(UNPINNED_EXECUTABLE)
            },
            branch: branch.into(),
            head: None,
            blocked: None,
            preexisting: !created,
        };
        git.run(repository, &["check-ref-format", &target.reference()])?;
        target.head = target.current(git)?;
        if created
            && target.head.is_none()
            && let Some(renamed) = target.renamed(git, checkout)?
        {
            return Ok(renamed);
        }
        if target.preexisting {
            target.blocked = Some(
                "branch_preexisting: the branch existed before the workspace and stays with its user"
                    .into(),
            );
        } else if target.head.is_some()
            && let Err(error) = target.check(git, removing)
        {
            if matches!(error.code.as_str(), "branch_unmerged" | "branch_in_use") {
                target.blocked = Some(format!("{}: {}", error.code, error.message));
            } else {
                return Err(error);
            }
        }
        Ok(target)
    }

    /// The branch a live checkout has checked out in place of the absent created
    /// branch, when Git's reflog records that it was renamed from it. A branch
    /// the user merely switched to, or a folder that is no longer this
    /// repository's worktree, reports nothing: this report is advisory and
    /// never blocks planning.
    fn renamed(&self, git: &Git, checkout: Option<&Path>) -> Result<Option<Self>> {
        let Some(checkout) = checkout.and_then(|path| path.canonicalize().ok()) else {
            return Ok(None);
        };
        // Git searches parent folders, so require this repository's worktree at exactly this folder.
        let Ok(found) = git.text(
            &checkout,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-common-dir",
                "--symbolic-full-name",
                "HEAD",
            ],
        ) else {
            return Ok(None);
        };
        let mut lines = found.lines();
        let (Some(top), Some(common), Some(head)) = (lines.next(), lines.next(), lines.next())
        else {
            return Ok(None);
        };
        let ours = Path::new(top)
            .canonicalize()
            .is_ok_and(|top| top == checkout)
            && storage::binding(Path::new(common)).is_ok_and(|common| common.same(&self.common));
        let Some(name) = head
            .strip_prefix("refs/heads/")
            .filter(|name| ours && *name != self.branch)
        else {
            return Ok(None);
        };
        let mut renamed = Self {
            branch: name.into(),
            ..self.clone()
        };
        let evidence = format!("Branch: renamed {} to ", self.reference());
        let log = git
            .text(
                &self.repository.path,
                &["reflog", "show", "--format=%gs", &renamed.reference()],
            )
            .unwrap_or_default();
        if !log.lines().any(|entry| entry.starts_with(&evidence)) {
            return Ok(None);
        }
        renamed.head = renamed.current(git)?;
        if renamed.head.is_none() {
            return Ok(None);
        }
        renamed.blocked = Some(format!(
            "branch_renamed: renamed from the workspace's branch {}; removal deletes only the branch name it confirmed, so this one stays",
            self.branch
        ));
        Ok(Some(renamed))
    }

    fn reference(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }

    fn current(&self, git: &Git) -> Result<Option<String>> {
        storage::verify(&self.repository)?;
        storage::verify(&self.common)?;
        let common = git.text(
            &self.repository.path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        if !storage::binding(Path::new(&common))?.same(&self.common) {
            return Err(Error::new(
                "branch_repository_changed",
                "branch repository identity changed",
            ));
        }
        // Enumerating an exact ref distinguishes verified absence from a Git failure.
        let listing = git.text(
            &self.repository.path,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                &self.reference(),
            ],
        )?;
        Ok(listing.lines().find_map(|line| {
            let (reference, head) = line.split_once(' ')?;
            (reference == self.reference()).then(|| head.into())
        }))
    }

    fn check(&self, git: &Git, removing: Option<&Path>) -> Result<()> {
        storage::verify(&self.repository)?;
        storage::verify(&self.common)?;
        let common = git.text(
            &self.repository.path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        if !storage::binding(Path::new(&common))?.same(&self.common) {
            return Err(Error::new(
                "branch_repository_changed",
                "branch repository identity changed",
            ));
        }
        let worktrees = git.text(
            &self.repository.path,
            &["worktree", "list", "--porcelain", "-z"],
        )?;
        let mut worktree = None;
        for field in worktrees.split('\0') {
            if let Some(path) = field.strip_prefix("worktree ") {
                worktree = Some(Path::new(path));
            }
            if field.strip_prefix("branch ") == Some(self.reference().as_str())
                && (removing.is_none() || worktree != removing)
            {
                return Err(Error::new(
                    "branch_in_use",
                    "workspace branch is still checked out; select worktree cleanup or release the other worktree first",
                ));
            }
        }
        if !self.integrated(git)? && !self.pushed(git)? {
            return Err(Error::new(
                "branch_unmerged",
                "could not confirm preservation in source HEAD, a fetched remote default or remote ancestry. Keep the branch and review it with Gate branch removal for a Gate checkout, or merge or push it",
            ));
        }
        Ok(())
    }

    /// Whether a remote-tracking branch contains the tip, so deleting the
    /// local branch loses no commits. Remote branches are never deleted.
    fn pushed(&self, git: &Git) -> Result<bool> {
        let found = git.text(
            &self.repository.path,
            &[
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "--contains",
                &self.reference(),
                "refs/remotes/",
            ],
        )?;
        Ok(!found.trim().is_empty())
    }

    /// Whether the source's current HEAD or a fetched remote default already
    /// holds the branch's work, independent of upstream settings: HEAD
    /// contains the tip, or merging the tip into one of them, or into a
    /// recent commit of its first-parent history, would leave that commit's
    /// tree unchanged, as after a squash merge.
    fn integrated(&self, git: &Git) -> Result<bool> {
        let merged = git.text(
            &self.repository.path,
            &["branch", "--merged", "HEAD", "--format=%(refname)"],
        )?;
        if merged
            .lines()
            .any(|reference| reference == self.reference())
        {
            return Ok(true);
        }
        let objects = git.text(
            &self.repository.path,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?;
        let path = &self.repository.path;
        // Only Git's built-in merges decide: a configured merge driver could
        // resolve a conflict as the kept version, making work the kept commit
        // lacks look integrated, and would run a program. `false` reports a
        // conflict instead.
        let drivers: Vec<String> = git
            .optional_text(
                path,
                &[
                    "config",
                    "--name-only",
                    "--get-regexp",
                    r"^merge\..+\.driver$",
                ],
            )?
            .unwrap_or_default()
            .lines()
            .map(|key| format!("{key}=false"))
            .collect();
        let unchanged = |commit: &str, tree: &str| -> Result<bool> {
            Ok(git
                .merged_tree(
                    path,
                    Path::new(&objects),
                    &drivers,
                    commit,
                    &self.reference(),
                )?
                .is_some_and(|merged| merged == tree))
        };
        let head = git.text(path, &["rev-parse", "HEAD", "HEAD^{tree}"])?;
        let Some((commit, tree)) = head.split_once('\n') else {
            return Err(Error::new("git_output", "unexpected git rev-parse output"));
        };
        let mut kept = vec![(commit.to_owned(), tree.to_owned())];
        // Use the commit and tree from the same snapshot. A remote HEAD
        // must point into that remote, never back to the branch being removed.
        let defaults = git.text(
            path,
            &[
                "for-each-ref",
                "--format=%(refname) %(symref) %(objectname) %(tree)",
                "refs/remotes/*/HEAD",
            ],
        )?;
        for line in defaults.lines() {
            let mut fields = line.split(' ');
            if let (Some(name), Some(target), Some(commit), Some(tree)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
                && let Some(prefix) = name.strip_suffix("/HEAD")
                && target
                    .strip_prefix(prefix)
                    .is_some_and(|s| s.starts_with('/'))
                && !tree.is_empty()
                && !kept.iter().any(|(seen, _)| seen == commit)
            {
                kept.push((commit.to_owned(), tree.to_owned()));
            }
        }
        for (commit, tree) in &kept {
            if unchanged(commit, tree)? {
                return Ok(true);
            }
        }
        // Later commits that change the same lines again make the merge at
        // the tip conflict, while the commit that brought the branch's
        // changes in still has them all.
        for (commit, _) in &kept {
            // Git before 2.33 has no `--no-commit-header`, so skip the headers.
            let history = self.history(git, commit)?;
            for line in history.lines().filter(|line| !line.starts_with("commit ")) {
                let Some((commit, tree)) = line.split_once(' ') else {
                    return Err(Error::new("git_output", "unexpected git rev-list output"));
                };
                if unchanged(commit, tree)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// `commit tree` lines, after each commit's `commit <oid>` header, for at
    /// most [`HISTORY`] first-parent commits of
    /// `kept` that the branch lacks, newest first, that touch a file the
    /// branch changed since its merge base with `kept`. Paths are read
    /// literally from standard input; one with a line feed is left out, which
    /// only narrows the search. Without a merge base, nothing is searched.
    fn history(&self, git: &Git, kept: &str) -> Result<String> {
        let path = &self.repository.path;
        let tip = self.reference();
        let Some(base) = git.optional_text(path, &["merge-base", kept, &tip])? else {
            return Ok(String::new());
        };
        let changed = git.run(
            path,
            &[
                "diff-tree",
                "-r",
                "-z",
                "--name-only",
                "--no-renames",
                &base,
                &tip,
            ],
        )?;
        let mut input = b"--\n".to_vec();
        for file in changed
            .split(|byte| *byte == 0)
            .filter(|file| !file.is_empty() && !file.contains(&b'\n'))
        {
            input.extend_from_slice(file);
            input.push(b'\n');
        }
        git.text_with_input(
            path,
            &[
                "--literal-pathspecs",
                "rev-list",
                "--first-parent",
                &format!("--max-count={HISTORY}"),
                "--format=%H %T",
                kept,
                &format!("^{tip}"),
                "--stdin",
            ],
            input,
        )
    }

    /// Returns false for verified absence. Occupancy and merge status are rechecked
    /// first; the deletion itself applies only to the confirmed tip.
    pub fn remove(&self) -> Result<bool> {
        if let Some(reason) = &self.blocked {
            return Err(Error::new("branch_kept", reason));
        }
        let git = if self.executable == Path::new(UNPINNED_EXECUTABLE) {
            Git::installed()?
        } else {
            Git {
                executable: self.executable.clone(),
            }
        };
        storage::verify(&self.repository)?;
        storage::verify(&self.common)?;
        let Some(current) = self.current(&git)? else {
            return Ok(false);
        };
        if self.head.as_ref() != Some(&current) {
            return Err(Error::new(
                "branch_changed",
                "workspace branch moved after confirmation and was kept",
            ));
        }
        self.check(&git, None)?;
        // Git refuses atomically if the branch moved after the checks above.
        if let Err(error) = git.run(
            &self.repository.path,
            &["update-ref", "-d", &self.reference(), &current],
        ) {
            return Err(if self.current(&git)?.as_ref() == Some(&current) {
                error
            } else {
                Error::new(
                    "branch_changed",
                    "workspace branch moved during deletion and was kept",
                )
            });
        }
        if self.current(&git)?.is_some() {
            return Err(Error::new(
                "branch_changed",
                "branch still exists after deletion; inspect before recovery",
            ));
        }
        Ok(true)
    }
}
