//! The upstream of a branch created from the remote branch of the same name.
use super::{Git, base::past_contention};
use crate::base::Resolved;
use canonic_hub_foundation::Result;
use std::path::Path;

/// The remote whose branch of the same name the new `branch` was explicitly
/// created from. The selection either names that remote branch or pins its
/// commit, which cannot tell remotes apart: a pin counts only when a single
/// remote has a branch of that name. Any other starting point, such as the
/// integration base, has none.
pub(crate) fn remote(
    git: &Git,
    repository: &Path,
    branch: &str,
    base: &Resolved,
) -> Result<Option<String>> {
    let pinned = base.reference == base.commit;
    if base.reason != "explicit" || (base.freshness == "local" && !pinned) {
        return Ok(None);
    }
    let remotes = git.text(repository, &["remote"])?;
    let mut tips = Vec::new();
    for remote in remotes.lines() {
        let reference = format!("refs/remotes/{remote}/{branch}");
        if !pinned && base.reference == reference {
            return Ok(Some(remote.to_owned()));
        }
        let arguments = [
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &reference,
        ];
        if pinned && let Some(tip) = git.optional_text(repository, &arguments)? {
            tips.push((remote, tip));
        }
    }
    Ok(match tips.as_slice() {
        [(remote, tip)] if *tip == base.commit => Some((*remote).to_owned()),
        _ => None,
    })
}

/// Makes the new local `branch` track the branch of that name on `remote`, as
/// `git switch` does.
pub(crate) fn track(git: &Git, repository: &Path, branch: &str, remote: &str) -> Result<()> {
    for (name, value) in [
        ("remote", remote.to_owned()),
        ("merge", format!("refs/heads/{branch}")),
    ] {
        let key = format!("branch.{branch}.{name}");
        past_contention(
            || {
                git.run(
                    repository,
                    &["config", "--local", "--replace-all", &key, &value],
                )
                .map(|_| ())
            },
            || Ok(false),
        )?;
    }
    Ok(())
}

/// Forgets a deleted branch's settings, as `git branch -d` does, so a later
/// branch of the same name does not inherit its upstream. Repeating it for a
/// branch without settings changes nothing.
pub(super) fn forget(git: &Git, repository: &Path, branch: &str) -> Result<()> {
    let prefix = format!("branch.{branch}.");
    past_contention(
        || {
            git.run(
                repository,
                &[
                    "config",
                    "--local",
                    "--remove-section",
                    &format!("branch.{branch}"),
                ],
            )
            .map(|_| ())
        },
        || {
            // Variable names have no dots, so `fix` does not match `fix.v2`.
            let names = git.text(repository, &["config", "--local", "--list", "--name-only"])?;
            Ok(!names.lines().any(|name| {
                name.strip_prefix(&prefix)
                    .is_some_and(|variable| !variable.contains('.'))
            }))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Fixture, git};

    fn base(f: &Fixture, reference: &str, freshness: &str, reason: &str) -> Resolved {
        Resolved {
            reference: reference.into(),
            commit: f.commit.clone(),
            freshness: freshness.into(),
            reason: reason.into(),
        }
    }

    #[test]
    fn only_an_explicit_same_named_remote_branch_is_an_upstream() {
        let f = Fixture::new();
        let native = Git::installed().unwrap();
        for remote in ["origin", "fork"] {
            git(&f.source, &["remote", "add", remote, "/unused"]);
        }
        for branch in ["origin/main", "origin/fix", "origin/team/fix"] {
            let reference = format!("refs/remotes/{branch}");
            git(&f.source, &["update-ref", &reference, &f.commit]);
        }
        let of = |branch: &str, reference: &str, freshness: &str, reason: &str| {
            remote(
                &native,
                &f.source,
                branch,
                &base(&f, reference, freshness, reason),
            )
            .unwrap()
        };
        let origin = Some("origin".to_owned());
        let named = "refs/remotes/origin/fix";
        assert_eq!(of("fix", named, "fetched", "explicit"), origin);
        assert_eq!(of("fix", named, "fetched", "configured"), None);
        assert_eq!(of("other", named, "cached", "explicit"), None);
        // `origin/team` is no remote, so this is another branch than `fix`.
        let nested = "refs/remotes/origin/team/fix";
        assert_eq!(of("fix", nested, "fetched", "explicit"), None);
        assert_eq!(of("team/fix", nested, "fetched", "explicit"), origin);
        // References and pull requests pin the commit of the branch.
        assert_eq!(of("fix", &f.commit, "local", "explicit"), origin);
        assert_eq!(of("new", &f.commit, "local", "explicit"), None);
        assert_eq!(of("fix", "HEAD", "local", "explicit"), None);
        // Two remotes have it: only a named one is certain, even when just one
        // of them is still at the pinned commit.
        let fork = "refs/remotes/fork/fix";
        git(&f.source, &["update-ref", fork, &f.commit]);
        assert_eq!(of("fix", &f.commit, "local", "explicit"), None);
        git(&f.source, &["commit", "--allow-empty", "-m", "newer"]);
        git(&f.source, &["update-ref", named, "HEAD"]);
        assert_eq!(of("fix", &f.commit, "local", "explicit"), None);
        assert_eq!(of("fix", named, "fetched", "explicit"), origin);
    }

    #[test]
    fn an_upstream_is_set_once_and_forgotten_with_its_branch() {
        let f = Fixture::new();
        let native = Git::installed().unwrap();
        let value = |key: &str| {
            native
                .optional_text(&f.source, &["config", "--local", "--get", key])
                .unwrap()
        };
        track(&native, &f.source, "fix", "origin").unwrap();
        track(&native, &f.source, "fix.v2", "origin").unwrap();
        assert_eq!(value("branch.fix.remote").as_deref(), Some("origin"));
        assert_eq!(value("branch.fix.merge").as_deref(), Some("refs/heads/fix"));
        // An abandoned lock is reported, and a repeat finishes the work.
        let lock = f.source.join(".git/config.lock");
        std::fs::write(&lock, "").unwrap();
        assert!(forget(&native, &f.source, "fix").is_err());
        std::fs::remove_file(&lock).unwrap();
        forget(&native, &f.source, "fix").unwrap();
        assert_eq!(value("branch.fix.remote"), None);
        forget(&native, &f.source, "fix").unwrap();
        assert_eq!(value("branch.fix.v2.remote").as_deref(), Some("origin"));
    }
}
