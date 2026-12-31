//! Pin an advertised remote commit without moving a local branch or using `FETCH_HEAD`.
use super::process::Git;
use crate::base::Resolved;
use canonic_hub_configuration::model::Base;
use canonic_hub_foundation::{Error, Result};
use std::path::Path;
use std::time::{Duration, Instant};

fn invalid(message: &str) -> Error {
    Error::new("git_base", message)
}

pub fn require_repository(git: &Git, source: &Path, common: &Path) -> Result<()> {
    let observed = git.text(
        source,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    if Path::new(&observed).canonicalize()? != common {
        return Err(Error::new(
            "git_source",
            "revision source belongs to a different repository; select --source WORKSPACE",
        ));
    }
    Ok(())
}

pub fn resolve(
    root: &Path,
    base: &Base,
    revision: Option<&str>,
    no_fetch: bool,
) -> Result<Resolved> {
    resolve_checked(
        root,
        base,
        revision,
        no_fetch,
        Instant::now() + Duration::from_secs(30),
        &|_| Ok(()),
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "Git base resolution keeps fetch authorization and revision identity checks together"
)]
pub(crate) fn resolve_checked(
    root: &Path,
    base: &Base,
    revision: Option<&str>,
    no_fetch: bool,
    deadline: Instant,
    check_remote: &dyn Fn(&str) -> Result<()>,
) -> Result<Resolved> {
    let _trace = canonic_hub_foundation::trace::span("create.base.resolve");
    let git = Git::installed()?;
    let remotes = git.text(root, &["remote"])?;
    let remotes: Vec<_> = remotes.lines().collect();
    // Explicit expressions and local branches retain local Git semantics.
    if let Some(revision) = revision {
        let remote_ref = revision.strip_prefix("refs/remotes/").unwrap_or(revision);
        let remote = remotes
            .iter()
            .filter(|remote| remote_ref.starts_with(&format!("{remote}/")))
            .max_by_key(|remote| remote.len());
        if let Some(remote) = remote {
            let branch = &remote_ref[remote.len() + 1..];
            // Only exact branch refs are refreshed; expressions such as origin/main~1
            // remain explicit local revision expressions.
            if branch != "HEAD"
                && git
                    .run(root, &["check-ref-format", &format!("refs/heads/{branch}")])
                    .is_ok()
                && git
                    .run(
                        root,
                        &["show-ref", "--verify", &format!("refs/heads/{revision}")],
                    )
                    .is_err()
            {
                if !no_fetch {
                    remaining(deadline)?;
                    check_remote(remote)?;
                }
                return remote_base(&git, root, remote, branch, no_fetch, "explicit", deadline);
            }
        }
        if matches!(revision.len(), 40 | 64)
            && revision.bytes().all(|b| b.is_ascii_hexdigit())
            && !is_commit_id(&git, root, revision)?
        {
            return Err(invalid(
                "selected commit ID does not match this repository's object format",
            ));
        }
        return Ok(Resolved {
            reference: revision.into(),
            commit: pin(&git, root, revision)?,
            freshness: "local".into(),
            reason: "explicit".into(),
        });
    }
    if remotes.is_empty() && base.remote.is_none() && base.branch.is_none() {
        return Ok(Resolved {
            reference: "HEAD".into(),
            commit: pin(&git, root, "HEAD").map_err(|_| {
                invalid(
                    "local repository has no committed HEAD; create a commit or select --from REV",
                )
            })?,
            freshness: "local".into(),
            reason: "local_head".into(),
        });
    }
    let remote = if let Some(remote) = &base.remote {
        remotes
            .iter()
            .find(|name| **name == remote)
            .copied()
            .ok_or_else(|| invalid("configured base remote does not exist"))?
    } else if remotes.contains(&"origin") {
        "origin"
    } else if remotes.len() == 1 {
        remotes[0]
    } else {
        return Err(invalid(
            "select checkout.base.remote or --from: no unique integration remote exists",
        ));
    };
    if !no_fetch {
        remaining(deadline)?;
        check_remote(remote)?;
    }
    let branch = if let Some(branch) = &base.branch {
        branch.clone()
    } else if no_fetch {
        let reference = git.text(root, &["symbolic-ref", &format!("refs/remotes/{remote}/HEAD")])
            .map_err(|_| invalid("cached remote default is missing; configure checkout.base.branch or fetch without --no-fetch"))?;
        reference
            .strip_prefix(&format!("refs/remotes/{remote}/"))
            .ok_or_else(|| invalid("cached remote default points outside the selected remote"))?
            .to_owned()
    } else {
        let advertised = git.network(
            root,
            &["ls-remote", "--symref", "--", remote, "HEAD"],
            remaining(deadline)?,
        )?;
        advertised
            .lines()
            .find_map(|line| {
                line.strip_prefix("ref: refs/heads/")
                    .and_then(|line| line.strip_suffix("\tHEAD"))
            })
            .ok_or_else(|| {
                invalid(
                    "remote advertises no default branch; configure checkout.base.branch or --from",
                )
            })?
            .to_owned()
    };
    remote_base(
        &git,
        root,
        remote,
        &branch,
        no_fetch,
        if base.branch.is_some() {
            "configured"
        } else {
            "remote_default"
        },
        deadline,
    )
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| {
            Error::new(
                "git_timeout",
                "workspace base resolution exceeded its transport budget",
            )
        })
}

pub(crate) fn pin(git: &Git, root: &Path, reference: &str) -> Result<String> {
    git.text(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )
}

/// Whether `id` is a full commit ID in this repository's object format. Git
/// would read a SHA-1 ID in a SHA-256 repository as an abbreviation.
pub(crate) fn is_commit_id(git: &Git, root: &Path, id: &str) -> Result<bool> {
    let digits = match git
        .text(root, &["rev-parse", "--show-object-format"])?
        .as_str()
    {
        "sha256" => 64,
        _ => 40,
    };
    Ok(id.len() == digits && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn remote_base(
    git: &Git,
    root: &Path,
    remote: &str,
    branch: &str,
    cached: bool,
    reason: &str,
    deadline: Instant,
) -> Result<Resolved> {
    let _trace = canonic_hub_foundation::trace::span(if cached {
        "create.base.cached"
    } else {
        "create.base.fetch"
    });
    git.run(root, &["check-ref-format", &format!("refs/heads/{branch}")])?;
    let reference = format!("refs/remotes/{remote}/{branch}");
    let commit = if cached {
        pin(git, root, &reference)?
    } else {
        let branch_ref = format!("refs/heads/{branch}");
        let configured = git
            .optional_text(
                root,
                &["config", "--get-all", &format!("remote.{remote}.fetch")],
            )?
            .unwrap_or_default();
        // Publish only conventional tracking destinations explicitly declared
        // by this remote. Unrecognized/negative mappings remain Git-owned.
        let mapped = !configured.lines().any(|line| line.starts_with('^'))
            && configured.lines().any(|line| {
                let line = line.strip_prefix('+').unwrap_or(line);
                line == format!("refs/heads/*:refs/remotes/{remote}/*")
                    || line == format!("{branch_ref}:{reference}")
            });
        let previous = if mapped {
            git.optional_text(
                root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &reference,
                ],
            )?
            // Git reads an empty old value as "the ref must not exist yet".
            .unwrap_or_default()
        } else {
            String::new()
        };
        let advertised = git.network(
            root,
            &["ls-remote", "--refs", "--", remote, &branch_ref],
            remaining(deadline)?,
        )?;
        let oid = advertised
            .lines()
            .find_map(|line| {
                let (oid, name) = line.split_once('\t')?;
                (name == branch_ref).then_some(oid)
            })
            .ok_or_else(|| invalid("remote does not advertise the selected branch"))?;
        if !is_commit_id(git, root, oid)? {
            return Err(invalid(
                "selected remote uses a different object format than this repository",
            ));
        }
        // Fetch the observed object itself. Reading a shared tracking ref or
        // FETCH_HEAD afterwards could select another concurrent fetch's commit.
        // No private ref is left behind if the client is interrupted.
        git.network(
            root,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--",
                remote,
                oid,
            ],
            remaining(deadline)?,
        )?;
        let commit = pin(git, root, oid)?;
        if mapped {
            update_tracking(git, root, &reference, &commit, &previous)?;
        }
        if mapped && reason == "remote_default" {
            let head = format!("refs/remotes/{remote}/HEAD");
            let current = git.optional_text(root, &["symbolic-ref", "--quiet", &head])?;
            if current.as_deref() != Some(&reference) {
                // Only a later `--no-fetch` reads this cached default, so losing
                // it to another writer's lock is no reason to refuse or to wait.
                let _ = git.run(root, &["symbolic-ref", &head, &reference]);
            }
        }
        commit
    };
    Ok(Resolved {
        reference,
        commit,
        freshness: if cached { "cached" } else { "fetched" }.into(),
        reason: reason.into(),
    })
}

/// Fetches exactly this remote's branch into its tracking ref. The remote is
/// given rather than parsed, so `origin/team` never stands in for `origin`.
pub(crate) fn refresh(git: &Git, root: &Path, remote: &str, branch: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    remote_base(git, root, remote, branch, false, "explicit", deadline).map(|_| ())
}

/// Records the fetched commit in the shared tracking ref. The creation pins the
/// commit itself, so a ref another fetch moved meanwhile stays as that fetch
/// left it: its value is at least as recent as the one read before this fetch.
fn update_tracking(
    git: &Git,
    root: &Path,
    reference: &str,
    commit: &str,
    previous: &str,
) -> Result<()> {
    past_contention(
        || {
            git.run(root, &["update-ref", reference, commit, previous])
                .map(|_| ())
        },
        || {
            let current = git.optional_text(
                root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    reference,
                ],
            )?;
            Ok(current.is_some_and(|current| current != previous))
        },
    )
}

/// Repeats a small Git metadata write while another process may hold its lock,
/// which Git reports as a failure almost at once. `settled` tells whether the
/// other writer already left an acceptable value. A failure that lasts, such as
/// an abandoned lock file, is returned with Git's own message.
pub(super) fn past_contention(
    mut write: impl FnMut() -> Result<()>,
    mut settled: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut pause = Duration::from_millis(20);
    loop {
        let Err(error) = write() else {
            return Ok(());
        };
        if settled()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(error);
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(320));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{Fixture, git};

    fn remote(f: &Fixture) -> std::path::PathBuf {
        let remote = f.path("remote.git");
        git(
            &f.source,
            &["clone", "--bare", ".", remote.to_str().unwrap()],
        );
        git(
            &f.source,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        remote
    }

    #[test]
    fn tracking_publication_does_not_rewind_a_concurrently_changed_ref() {
        let f = Fixture::new();
        let git_api = Git::installed().unwrap();
        let reference = "refs/remotes/origin/main";
        git(&f.source, &["update-ref", reference, &f.commit]);
        std::fs::write(f.source.join("tracked"), "newer").unwrap();
        git(&f.source, &["commit", "-am", "newer"]);
        let newer = git(&f.source, &["rev-parse", "HEAD"]);
        git(&f.source, &["update-ref", reference, &newer]);
        // The other fetch's value stands and the creation goes ahead.
        update_tracking(&git_api, &f.source, reference, &f.commit, &f.commit).unwrap();
        assert_eq!(git(&f.source, &["rev-parse", reference]), newer);
        // So does one that created the ref after it was read as absent.
        update_tracking(&git_api, &f.source, reference, &f.commit, "").unwrap();
        assert_eq!(git(&f.source, &["rev-parse", reference]), newer);
    }

    #[test]
    fn sha256_repositories_fetch_their_base_and_refuse_a_sha1_remote() {
        let f = Fixture::with_object_format("sha256");
        let remote = remote(&f);
        let other = f.path("other");
        git(
            &f.source,
            &["clone", remote.to_str().unwrap(), other.to_str().unwrap()],
        );
        std::fs::write(other.join("tracked"), "published elsewhere").unwrap();
        git(&other, &["commit", "-am", "published elsewhere"]);
        git(&other, &["push", "origin", "main"]);
        let published = git(&other, &["rev-parse", "HEAD"]);
        let git_api = Git::installed().unwrap();
        assert!(git_api.object_missing(&f.source, &published).unwrap());

        let selected = resolve(&f.source, &Base::default(), None, false).unwrap();
        assert_eq!(selected.commit.len(), 64);
        assert_eq!(selected.commit, published);
        assert_eq!(selected.freshness, "fetched");
        assert_eq!(
            git(&f.source, &["show", &format!("{published}:tracked")]),
            "published elsewhere"
        );
        assert_eq!(
            git(&f.source, &["rev-parse", "refs/remotes/origin/main"]),
            published
        );

        let other = Fixture::new();
        git(
            &f.source,
            &[
                "remote",
                "set-url",
                "origin",
                other.source.to_str().unwrap(),
            ],
        );
        let error = resolve(&f.source, &Base::default(), None, false).unwrap_err();
        assert_eq!(error.code, "git_base");
        assert!(error.message.contains("object format"), "{error}");
        assert_eq!(
            git(&f.source, &["rev-parse", "refs/remotes/origin/main"]),
            published
        );
    }

    #[test]
    fn explicit_commit_ids_of_another_object_format_are_refused() {
        let f = Fixture::with_object_format("sha256");
        let select = |revision: &str| resolve(&f.source, &Base::default(), Some(revision), false);
        // Git alone would accept the first 40 digits as an abbreviation.
        let error = select(&f.commit[..40]).unwrap_err();
        assert_eq!(error.code, "git_base");
        assert!(error.message.contains("object format"), "{error}");
        for revision in [f.commit.as_str(), &f.commit[..12], "HEAD"] {
            assert_eq!(select(revision).unwrap().commit, f.commit);
        }
    }

    #[test]
    fn tracking_publication_waits_out_a_held_ref_lock_and_reports_an_abandoned_one() {
        let f = Fixture::new();
        let git_api = Git::installed().unwrap();
        let reference = "refs/remotes/origin/main";
        git(&f.source, &["update-ref", reference, &f.commit]);
        std::fs::write(f.source.join("tracked"), "newer").unwrap();
        git(&f.source, &["commit", "-am", "newer"]);
        let newer = git(&f.source, &["rev-parse", "HEAD"]);
        let lock = f.source.join(".git/refs/remotes/origin/main.lock");
        std::fs::write(&lock, "").unwrap();
        let error = update_tracking(&git_api, &f.source, reference, &newer, &f.commit).unwrap_err();
        assert!(error.message.contains("main.lock"), "{}", error.message);
        assert_eq!(git(&f.source, &["rev-parse", reference]), f.commit);
        // The holder lets go only after the first attempt has failed.
        past_contention(
            || {
                git_api
                    .run(&f.source, &["update-ref", reference, &newer, &f.commit])
                    .map(|_| ())
            },
            || {
                std::fs::remove_file(&lock)?;
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(git(&f.source, &["rev-parse", reference]), newer);
    }

    #[test]
    fn fresh_base_does_not_create_tracking_refs_outside_the_fetch_mapping() {
        let f = Fixture::new();
        remote(&f);
        git(
            &f.source,
            &["config", "remote.origin.fetch", "+refs/tags/*:refs/tags/*"],
        );
        let selected = resolve(&f.source, &Base::default(), None, false).unwrap();
        assert_eq!(selected.commit, f.commit);
        assert_eq!(git(&f.source, &["for-each-ref", "refs/remotes/origin"]), "");
    }

    #[test]
    fn fresh_base_uses_remote_default_and_never_local_divergent_head() {
        let f = Fixture::new();
        let remote = remote(&f);
        git(&f.source, &["checkout", "-b", "integration"]);
        std::fs::write(f.source.join("tracked"), "integration").unwrap();
        git(&f.source, &["commit", "-am", "integration"]);
        let integration = git(&f.source, &["rev-parse", "HEAD"]);
        git(&f.source, &["push", "origin", "integration"]);
        git(&remote, &["symbolic-ref", "HEAD", "refs/heads/integration"]);
        git(&f.source, &["checkout", "-b", "unrelated"]);
        std::fs::write(f.source.join("tracked"), "unpublished").unwrap();
        git(&f.source, &["commit", "-am", "local work"]);
        let local = git(&f.source, &["rev-parse", "HEAD"]);
        let base = resolve(&f.source, &Base::default(), None, false).unwrap();
        assert_eq!(base.commit, integration);
        assert_eq!(base.reference, "refs/remotes/origin/integration");
        assert_eq!(base.freshness, "fetched");
        assert_eq!(git(&f.source, &["rev-parse", "HEAD"]), local);
        assert_eq!(git(&f.source, &["for-each-ref", "refs/hub/bases"]), "");
        assert_eq!(
            resolve(&f.source, &Base::default(), Some("HEAD"), false)
                .unwrap()
                .commit,
            local
        );
    }

    #[test]
    fn cached_mode_is_explicit_and_network_failure_never_falls_back() {
        let f = Fixture::new();
        let remote = remote(&f);
        git(&f.source, &["fetch", "origin"]);
        git(&f.source, &["remote", "set-head", "origin", "main"]);
        std::fs::rename(&remote, f.path("offline.git")).unwrap();
        let cached = resolve(&f.source, &Base::default(), None, true).unwrap();
        assert_eq!(cached.commit, f.commit);
        assert_eq!(cached.freshness, "cached");
        assert!(
            resolve(&f.source, &Base::default(), None, false)
                .unwrap_err()
                .message
                .contains("--no-fetch")
        );
        assert!(
            resolve(
                &f.source,
                &Base {
                    branch: Some("missing".into()),
                    ..Base::default()
                },
                None,
                true
            )
            .is_err()
        );
        assert_eq!(
            resolve(&f.source, &Base::default(), Some("HEAD"), false)
                .unwrap()
                .commit,
            f.commit
        );
    }

    #[test]
    fn local_only_defaults_to_committed_head_and_ambiguous_remotes_require_a_choice() {
        let f = Fixture::new();
        let local = resolve(&f.source, &Base::default(), None, false).unwrap();
        assert_eq!(local.commit, f.commit);
        assert_eq!(local.reference, "HEAD");
        assert_eq!(local.reason, "local_head");
        assert_eq!(
            resolve(
                &f.source,
                &Base {
                    branch: Some("main".into()),
                    ..Base::default()
                },
                None,
                false
            )
            .unwrap_err()
            .code,
            "git_base"
        );
        let remote = remote(&f);
        git(&f.source, &["remote", "rename", "origin", "upstream"]);
        git(
            &f.source,
            &["remote", "add", "fork", remote.to_str().unwrap()],
        );
        assert_eq!(
            resolve(&f.source, &Base::default(), None, false)
                .unwrap_err()
                .code,
            "git_base"
        );
        assert_eq!(
            resolve(
                &f.source,
                &Base {
                    remote: Some("upstream".into()),
                    branch: Some("main".into())
                },
                None,
                false
            )
            .unwrap()
            .commit,
            f.commit
        );
    }
}
