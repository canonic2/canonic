//! Receipt-bound local branch planning and non-forced deletion using installed Git.

use super::{Error, Result, process::Git};
use canonic_hub_foundation::filesystem::{self as storage, Binding};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::PoisonError,
};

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

/// A remote-tracking branch that merged work reaches, as last fetched.
struct RemoteTarget {
    name: String,
    commit: String,
    tree: String,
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
    /// unintegrated, is checked out elsewhere or was only switched to in the
    /// checkout. A kept branch is the plan, not a failure.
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

    /// Plans the workspace's recorded branch and, when the live `checkout`, its
    /// Git entry for this repository, has another branch checked out, that
    /// branch too. An absent recorded branch is left out beside another one.
    /// Planning permits only the workspace worktree that this same plan will
    /// remove. A branch the workspace did not create is planned as kept.
    /// Pin the executable when it comes from a persisted checkout intent.
    pub fn plan(
        repository: &Path,
        git: &Git,
        pin_executable: bool,
        branch: &str,
        removing: Option<&Path>,
        created: bool,
        checkout: Option<&Path>,
    ) -> Result<Vec<Self>> {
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
        // The repository was bound just above, so its identity needs no second check.
        target.head = target.tip(git)?;
        let other = checkout.and_then(|checkout| target.checked_out(git, checkout, removing));
        if target.head.is_none()
            && let Some(other) = other
        {
            return Ok(vec![other]);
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
        Ok(std::iter::once(target).chain(other).collect())
    }

    /// The branch a live checkout has checked out instead of the recorded one,
    /// planned as kept unless Git's reflog shows this workspace created it. A
    /// detached HEAD or a folder that is no longer this repository's worktree
    /// reports nothing, and a failed check keeps the branch: this branch never
    /// blocks planning.
    fn checked_out(&self, git: &Git, checkout: &Path, removing: Option<&Path>) -> Option<Self> {
        let checkout = checkout.canonicalize().ok()?;
        // Git searches parent folders, but never past a linked worktree's own `.git`
        // file. A Gate entry has one too, although its files live elsewhere.
        if !checkout.join(".git").is_file() {
            return None;
        }
        let found = git
            .text(
                &checkout,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-common-dir",
                    "--symbolic-full-name",
                    "HEAD",
                ],
            )
            .ok()?;
        let (common, head) = found.split_once('\n')?;
        let ours = storage::binding(Path::new(common)).ok()?.same(&self.common);
        let name = head
            .strip_prefix("refs/heads/")
            .filter(|name| ours && *name != self.branch)?;
        let mut other = Self {
            branch: name.into(),
            preexisting: false,
            ..self.clone()
        };
        // `other` shares the repository bound for this plan.
        other.head = Some(other.tip(git).ok()??);
        let created = (!self.preexisting).then(|| self.reference());
        other.blocked = if other.created_in(git, &checkout, created.as_deref()) {
            other
                .check(git, removing)
                .err()
                .map(|error| format!("{}: {}", error.code, error.message))
        } else {
            Some(
                "branch_switched: the workspace switched to this branch, and Git's reflog does not show that it was created there, so it stays"
                    .into(),
            )
        };
        Some(other)
    }

    /// Whether the branch was created in this worktree, or renamed there from a
    /// branch that was or from `recorded`, the branch creation made. All
    /// worktrees share a branch's reflog, so it alone cannot say where the
    /// branch was made. `git switch -c` and `git branch -m` write the same time
    /// to it and to the worktree's own HEAD reflog, so each step has to be in
    /// both. `recorded` counts only for a branch as old as the worktree: the
    /// name can be reused later. A missing or expired entry is no evidence.
    fn created_in(&self, git: &Git, checkout: &Path, recorded: Option<&str>) -> bool {
        let reflog = |root: &Path, reference: &str| -> Vec<(u64, String)> {
            git.text(
                root,
                &[
                    "reflog",
                    "show",
                    "--no-show-signature",
                    "--date=unix",
                    "--format=%gd %gs",
                    reference,
                ],
            )
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (_, entry) = line.split_once("@{")?;
                let (time, subject) = entry.split_once("} ")?;
                Some((time.parse().ok()?, subject.to_owned()))
            })
            .collect()
        };
        let mut name = self.reference();
        let branch = reflog(&self.repository.path, &name);
        let head = reflog(checkout, "HEAD");
        // Newest first, following the branch back to the name it was created with.
        for entry in &branch {
            // A copy carries its original's history, which is not its own.
            if entry.1.starts_with("Branch: copied ") {
                return false;
            }
            if let Some(previous) = entry
                .1
                .strip_prefix("Branch: renamed ")
                .and_then(|names| names.strip_suffix(&format!(" to {name}")))
            {
                if !head.contains(entry) {
                    return false;
                }
                name = previous.to_owned();
            }
        }
        let (Some((created, subject)), Some((oldest, _))) = (branch.last(), head.last()) else {
            return false;
        };
        if !subject.starts_with("branch: Created from ") {
            return false;
        }
        let switched = format!(" to {}", name.trim_start_matches("refs/heads/"));
        (recorded == Some(name.as_str()) && created <= oldest)
            || head.iter().any(|(time, subject)| {
                time == created
                    && subject.starts_with("checkout: moving from ")
                    && subject.ends_with(&switched)
            })
    }

    fn reference(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }

    /// [`Self::tip`], once the repository is verified to be the one planned.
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
        self.tip(git)
    }

    /// The branch's commit, or `None` for a branch that does not exist.
    fn tip(&self, git: &Git) -> Result<Option<String>> {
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

    /// Refuses a branch that another worktree has checked out or whose work
    /// would be lost. The caller reads the branch first, which binds or
    /// verifies the repository's identity for this check too.
    fn check(&self, git: &Git, removing: Option<&Path>) -> Result<()> {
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
        let Some(searched) = self.unintegrated(git)? else {
            return Ok(());
        };
        if self.pushed(git)? {
            return Ok(());
        }
        Err(Error::new(
            "branch_unmerged",
            format!(
                "its work was not found in {}, and no remote-tracking branch contains it. If it was merged, fetch the source repository and remove the workspace again; otherwise merge or push it. To delete it anyway, use Gate branch removal for a Gate checkout or git branch -D",
                searched.join(", ")
            ),
        ))
    }

    /// The remote-tracking branches that receive merged work: each remote's
    /// default and the upstream of the source's checked-out branch, which a
    /// source behind its remote has not pulled yet. A remote HEAD must point
    /// into its own remote, never back to the branch being removed.
    fn remote_targets(&self, git: &Git) -> Result<Vec<RemoteTarget>> {
        let path = &self.repository.path;
        let mut names = Vec::new();
        if let Some(branch) = git.optional_text(path, &["symbolic-ref", "--quiet", "HEAD"])? {
            names.push(git.text(path, &["for-each-ref", "--format=%(upstream)", &branch])?);
        }
        let defaults = git.text(
            path,
            &[
                "for-each-ref",
                "--format=%(refname) %(symref)",
                "refs/remotes/*/HEAD",
            ],
        )?;
        names.extend(defaults.lines().filter_map(|line| {
            let (name, target) = line.split_once(' ')?;
            target
                .strip_prefix(name.strip_suffix("/HEAD")?)?
                .starts_with('/')
                .then(|| target.to_owned())
        }));
        names.retain(|name| name.starts_with("refs/remotes/"));
        // Without a name, Git would list every reference.
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut arguments = vec!["for-each-ref", "--format=%(refname) %(objectname) %(tree)"];
        arguments.extend(names.iter().map(String::as_str));
        let found = git.text(path, &arguments)?;
        Ok(found
            .lines()
            .filter_map(|line| {
                let mut fields = line.split(' ');
                let name = fields.next()?.to_owned();
                let (commit, tree) = (fields.next()?.to_owned(), fields.next()?.to_owned());
                // A name also matches the references below it.
                (names.contains(&name) && !tree.is_empty()).then_some(RemoteTarget {
                    name,
                    commit,
                    tree,
                })
            })
            .collect())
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

    /// `None` when the source's current HEAD or one of its [remote
    /// targets](Self::remote_targets), as last fetched, already holds the
    /// branch's work, independent of the branch's own upstream: HEAD
    /// contains the tip, or merging the tip into one of them, or into a
    /// recent commit of its first-parent history, would leave that commit's
    /// tree unchanged, as after a squash merge. Otherwise the places that were
    /// searched: the source HEAD, then each remote target without
    /// `refs/remotes/`.
    fn unintegrated(&self, git: &Git) -> Result<Option<Vec<String>>> {
        let merged = git.text(
            &self.repository.path,
            &["branch", "--merged", "HEAD", "--format=%(refname)"],
        )?;
        if merged
            .lines()
            .any(|reference| reference == self.reference())
        {
            return Ok(None);
        }
        let path = &self.repository.path;
        // One call reads HEAD's commit and tree and the object folder, which
        // comes last because only a path can span lines.
        let source = git.text(
            path,
            &[
                "rev-parse",
                "HEAD",
                "HEAD^{tree}",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?;
        let mut fields = source.splitn(3, '\n');
        let (Some(commit), Some(tree), Some(objects)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(Error::new("git_output", "unexpected git rev-parse output"));
        };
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
                    Path::new(objects),
                    &drivers,
                    commit,
                    &self.reference(),
                )?
                .is_some_and(|merged| merged == tree))
        };
        let targets = self.remote_targets(git)?;
        let mut searched = vec!["the source HEAD".to_owned()];
        searched.extend(
            targets
                .iter()
                .map(|target| target.name.trim_start_matches("refs/remotes/").to_owned()),
        );
        let mut kept = vec![(commit.to_owned(), tree.to_owned())];
        for target in targets {
            if !kept.iter().any(|(seen, _)| *seen == target.commit) {
                kept.push((target.commit, target.tree));
            }
        }
        for (commit, tree) in &kept {
            if unchanged(commit, tree)? {
                return Ok(None);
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
                    return Ok(None);
                }
            }
        }
        Ok(Some(searched))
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
            // `diff-tree` names files from the worktree root, and a Gate entry
            // folder is below it, where a plain pathspec would be resolved.
            input.extend_from_slice(b":(top,literal)");
            input.extend_from_slice(file);
            input.push(b'\n');
        }
        git.text_with_input(
            path,
            &[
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
        // Its settings go last, so a repeated removal finishes an interrupted one.
        let forget = || {
            let turn = super::worktree_turn(&self.common.path);
            let _turn = turn.lock().unwrap_or_else(PoisonError::into_inner);
            // A branch recreated while this waited owns the settings now.
            if self.current(&git)?.is_some() {
                return Ok(());
            }
            super::upstream::forget(&git, &self.repository.path, self.branch())
        };
        let Some(current) = self.current(&git)? else {
            forget()?;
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
        forget()?;
        Ok(true)
    }
}
