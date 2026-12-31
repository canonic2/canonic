//! Resolve workspace task references without creating a checkout or moving branches.
use crate::{
    gate,
    git::{self, Git},
};
use canonic_hub_foundation::{Error, Result};
use std::{collections::BTreeMap, path::Path};

mod github;

#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Github {
        repository: String,
        number: u64,
        pull: bool,
    },
    Trello {
        id: String,
        title: String,
    },
}

#[derive(Debug)]
pub struct Resolved {
    pub name: String,
    pub branch: String,
    pub existing: bool,
    pub revision: Option<String>,
    pub repo_from: BTreeMap<String, String>,
    pub goal: Option<String>,
    pub description: Option<String>,
}

fn invalid(message: &str) -> Error {
    Error::new("workspace_reference", message)
}

/// Only recognized hosts and exact reference forms enter external resolution.
pub fn parse(value: &str) -> Result<Option<Input>> {
    if value.len() > 4096 || value.chars().any(char::is_control) {
        return Err(invalid(
            "workspace reference is too long or contains control characters",
        ));
    }
    let clean = value
        .split(['?', '#'])
        .next()
        .unwrap_or(value)
        .trim_end_matches('/');
    if let Some(path) = clean.strip_prefix("https://github.com/") {
        let parts: Vec<_> = path.split('/').collect();
        if let [owner, repo, kind @ ("pull" | "issues"), number] = parts.as_slice() {
            return github_input(&format!("{owner}/{repo}"), number, *kind == "pull").map(Some);
        }
        return Err(invalid("use a GitHub pull request or issue URL"));
    }
    if let Some(path) = clean.strip_prefix("https://trello.com/c/") {
        let (id, title) = path.split_once('/').ok_or_else(|| {
            invalid("use the full Trello card URL including its number and title")
        })?;
        let (number, title) = title
            .split_once('-')
            .ok_or_else(|| invalid("Trello URL lacks the card number and title"))?;
        if !token(id)
            || !number.bytes().all(|b| b.is_ascii_digit())
            || number.is_empty()
            || title.is_empty()
            || title.contains('/')
        {
            return Err(invalid("invalid Trello card URL"));
        }
        return Ok(Some(Input::Trello {
            id: format!("{number}-{id}"),
            title: title.into(),
        }));
    }
    if let Some((repo, number)) = value.split_once('#')
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && repo
            .split_once('/')
            .is_some_and(|(owner, repo)| token(owner) && token(repo))
    {
        return github_input(repo, number, false).map(Some);
    }
    if value.starts_with("https://") || value.starts_with("http://") {
        return Err(invalid("unsupported workspace reference URL"));
    }
    Ok(None)
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !matches!(value, "." | "..")
}

fn github_input(repo: &str, number: &str, pull: bool) -> Result<Input> {
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| invalid("use owner/repository#number"))?;
    let number = number
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("GitHub reference needs a positive issue or PR number"))?;
    if !token(owner) || !token(name) {
        return Err(invalid("invalid GitHub repository"));
    }
    Ok(Input::Github {
        repository: repo.into(),
        number,
        pull,
    })
}

/// A bounded single path component; branch paths are retained separately.
fn slug(value: &str) -> String {
    let mut output = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            output.push(ch.to_ascii_lowercase());
        } else if !output.is_empty() && !output.ends_with('-') {
            output.push('-');
        }
        if output.len() >= 100 {
            break;
        }
    }
    output.trim_end_matches('-').to_owned()
}

fn github_repository(url: &str) -> Option<String> {
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))
        .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    (token(owner) && token(repo)).then(|| format!("{owner}/{repo}"))
}

fn entries(root: &Path, uses_gate: bool) -> Result<BTreeMap<String, std::path::PathBuf>> {
    if uses_gate {
        gate::reference_entries(root)
    } else {
        Ok(BTreeMap::from([("git".into(), root.to_owned())]))
    }
}

/// A branch selector is recognized only from exact refs or a configured remote.
/// Plain names that are not local branches keep their existing creation meaning.
pub fn resolve(
    root: &Path,
    value: &str,
    uses_gate: bool,
    no_fetch: bool,
) -> Result<Option<Resolved>> {
    resolve_with(root, value, uses_gate, no_fetch, &github::read)
}

fn pull_branch(
    metadata: &serde_json::Value,
    repository: &str,
    number: u64,
    branch: &str,
) -> String {
    // A fork's main is a different branch from this project's main.
    // Qualify all fork heads so they cannot reuse a base-repository branch.
    if metadata["head"]
        .get("repo")
        .is_some_and(serde_json::Value::is_null)
        || metadata["head"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|head| !head.eq_ignore_ascii_case(repository))
    {
        format!("pr-{number}-{branch}")
    } else {
        branch.to_owned()
    }
}

fn resolve_with(
    root: &Path,
    value: &str,
    uses_gate: bool,
    no_fetch: bool,
    metadata: &dyn Fn(&Path, &str, u64, bool) -> Result<serde_json::Value>,
) -> Result<Option<Resolved>> {
    let input = parse(value)?;
    if let Some(Input::Trello { id, title }) = input {
        return Ok(Some(new_task(
            format!("trello-{id}-{}", slug(&title)),
            title.replace('-', " "),
            value.into(),
        )));
    }
    let git = Git::installed()?;
    let entries = entries(root, uses_gate)?;
    if let Some(Input::Github {
        repository,
        number,
        pull,
    }) = input
    {
        let mut matches = Vec::new();
        for (id, entry) in &entries {
            for remote in git.text(entry, &["remote"])?.lines() {
                let url = git.text(entry, &["remote", "get-url", "--", remote])?;
                if github_repository(&url).is_some_and(|r| r.eq_ignore_ascii_case(&repository)) {
                    matches.push((id, entry, remote.to_owned()));
                }
            }
        }
        if matches.len() != 1 {
            return Err(invalid(
                "GitHub reference must match exactly one remote in the selected project",
            ));
        }
        let (id, entry, remote) = &matches[0];
        if uses_gate {
            gate::reference_remote(root, id, remote)?;
        }
        let mut document = metadata(entry, &repository, number, pull)?;
        // GitHub's issues endpoint includes PRs; shorthand must retain the
        // same checkout selection as the canonical pull-request URL.
        let pull = pull || document.get("pull_request").is_some();
        if pull && document.get("head").is_none() {
            document = metadata(entry, &repository, number, true)?;
        }
        let metadata = document;
        let title = metadata["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("GitHub response lacks a title"))?;
        if !pull {
            return Ok(Some(new_task(
                format!("issue-{number}-{}", slug(title)),
                title.into(),
                format!("https://github.com/{repository}/issues/{number}"),
            )));
        }
        let branch = metadata["head"]["ref"]
            .as_str()
            .ok_or_else(|| invalid("PR response lacks its head branch"))?;
        git.text(entry, &["check-ref-format", "--branch", branch])?;
        let branch = pull_branch(&metadata, &repository, number, branch);
        let oid = metadata["head"]["sha"]
            .as_str()
            .ok_or_else(|| invalid("PR response lacks its head commit"))?;
        if !git::base::is_commit_id(&git, entry, oid)? {
            return Err(invalid(
                "PR head commit does not match this repository's object format",
            ));
        }
        if !uses_gate {
            git::branch_exists(&git, entry, &branch)?;
        }
        github::fetch_pull(&git, entry, remote, number, oid, no_fetch)?;
        let local = local_branch(&git, entry, &branch)?;
        if local.as_deref().is_some_and(|commit| commit != oid) {
            return Err(invalid(
                "local PR branch differs from its head commit; reconcile it before creating the workspace",
            ));
        }
        // The pinned head came from the PR's own ref. Refresh its branch too, so
        // a new local branch can track it. A closed PR's branch may be gone;
        // the checkout needs only the head, so that refuses nothing.
        if !no_fetch && local.is_none() && metadata["head"]["ref"] == branch.as_str() {
            let _ = git::base::refresh(&git, entry, remote, &branch);
        }
        return Ok(Some(Resolved {
            name: folder(&branch)?,
            branch,
            existing: local.is_some(),
            revision: (!uses_gate && local.is_none()).then(|| oid.into()),
            repo_from: if uses_gate {
                BTreeMap::from([((*id).clone(), oid.into())])
            } else {
                BTreeMap::new()
            },
            goal: Some(title.into()),
            description: Some(format!("https://github.com/{repository}/pull/{number}")),
        }));
    }
    resolve_branches(&git, &entries, root, value, uses_gate, no_fetch)
}

fn resolve_branches(
    git: &Git,
    entries: &BTreeMap<String, std::path::PathBuf>,
    root: &Path,
    value: &str,
    uses_gate: bool,
    no_fetch: bool,
) -> Result<Option<Resolved>> {
    let remote_ref = value.strip_prefix("refs/remotes/").unwrap_or(value);
    let mut selected = Vec::new();
    let mut remote_selected = false;
    for (id, entry) in entries {
        let remotes = git.text(entry, &["remote"])?;
        let remote = remotes
            .lines()
            .filter(|r| remote_ref.starts_with(&format!("{r}/")))
            .max_by_key(|r| r.len());
        let (branch, revision, existing) = if let Some(remote) = remote {
            remote_selected = true;
            let branch = &remote_ref[remote.len() + 1..];
            git.text(entry, &["check-ref-format", "--branch", branch])?;
            if uses_gate {
                gate::reference_remote(root, id, remote)?;
            } else {
                git::branch_exists(git, entry, branch)?;
            }
            // A combined checkout can have origin in every repository while
            // the task branch exists in just one. Absence is not a transport
            // failure: leave that repository on its configured creation base.
            if uses_gate && !remote_branch_exists(git, entry, remote, branch, no_fetch)? {
                continue;
            }
            let base = git::base::resolve(
                entry,
                &canonic_hub_configuration::model::Base::default(),
                Some(value),
                no_fetch,
            )?;
            let local = local_branch(git, entry, branch)?;
            if local.as_deref().is_some_and(|oid| oid != base.commit) {
                return Err(invalid(
                    "local branch differs from selected remote branch; reconcile it before creating the workspace",
                ));
            }
            (branch.to_owned(), base.commit, local.is_some())
        } else {
            let branch = value.strip_prefix("refs/heads/").unwrap_or(value);
            let Some(oid) = local_branch(git, entry, branch)? else {
                continue;
            };
            (branch.into(), oid, true)
        };
        selected.push((id.clone(), branch, revision, existing));
    }
    if selected.is_empty() {
        if remote_selected || value.starts_with("refs/") {
            return Err(invalid("selected branch reference does not exist"));
        }
        return Ok(None);
    }
    let branch = selected[0].1.clone();
    if selected.iter().any(|(_, b, _, _)| *b != branch) {
        return Err(invalid("branch reference is ambiguous across repositories"));
    }
    Ok(Some(Resolved {
        name: folder(&branch)?,
        branch,
        existing: selected[0].3,
        revision: (!uses_gate && !selected[0].3).then(|| selected[0].2.clone()),
        repo_from: if uses_gate {
            selected
                .into_iter()
                .map(|(id, _, oid, _)| (id, oid))
                .collect()
        } else {
            BTreeMap::new()
        },
        goal: None,
        description: None,
    }))
}

/// A reference that names a new task branch with no pinned revision.
fn new_task(name: String, goal: String, description: String) -> Resolved {
    Resolved {
        branch: name.clone(),
        name,
        existing: false,
        revision: None,
        repo_from: BTreeMap::new(),
        goal: Some(goal),
        description: Some(description),
    }
}

fn folder(branch: &str) -> Result<String> {
    let value = branch.replace('/', "-");
    if value.is_empty() {
        return Err(invalid(
            "branch needs a workspace name containing letters or digits",
        ));
    }
    Ok(value)
}

fn remote_branch_exists(
    git: &Git,
    root: &Path,
    remote: &str,
    branch: &str,
    no_fetch: bool,
) -> Result<bool> {
    if no_fetch {
        return git
            .optional_text(
                root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &format!("refs/remotes/{remote}/{branch}"),
                ],
            )
            .map(|value| value.is_some());
    }
    let reference = format!("refs/heads/{branch}");
    let output = git.network(
        root,
        &["ls-remote", "--refs", "--", remote, &reference],
        std::time::Duration::from_secs(30),
    )?;
    Ok(output.lines().any(|line| {
        line.split_once('\t')
            .is_some_and(|(_, name)| name == reference)
    }))
}

fn local_branch(git: &Git, root: &Path, branch: &str) -> Result<Option<String>> {
    git.optional_text(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("refs/heads/{branch}"),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_reference_forms_and_rejected_urls() {
        assert_eq!(
            parse("https://github.com/acme/app/issues/407?tab=comments#x").unwrap(),
            parse("acme/app#407").unwrap()
        );
        assert_eq!(
            parse("https://github.com/acme/app/pull/66").unwrap(),
            Some(Input::Github {
                repository: "acme/app".into(),
                number: 66,
                pull: true
            })
        );
        assert_eq!(
            parse("https://trello.com/c/Acme123/877-lock-screen-play").unwrap(),
            Some(Input::Trello {
                id: "877-Acme123".into(),
                title: "lock-screen-play".into()
            })
        );
        for bad in [
            "https://github.com/acme/app/pull/0",
            "https://github.com.evil/acme/app/pull/66",
            "https://trello.com/c/id",
            "https://github.com/acme/app/pull/1/files",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse("origin/feature").unwrap().is_none());
        assert!(parse("feature").unwrap().is_none());
        for name in [
            "fix#12",
            "Fix #12 crash",
            "Review :// request",
            "team/notes#draft",
        ] {
            assert!(parse(name).unwrap().is_none(), "{name}");
        }
        assert_eq!(slug("feature/Fix the 🔒 screen"), "feature-fix-the-screen");
    }

    #[test]
    fn workspace_reference_preserves_simple_names_and_detects_remote_absence() {
        use crate::test_support::{Fixture, git};
        let f = Fixture::new();
        git(&f.source, &["branch", "My_fix"]);
        assert_eq!(
            resolve(&f.source, "My_fix", false, true)
                .unwrap()
                .unwrap()
                .name,
            "My_fix"
        );
        let native = Git::installed().unwrap();
        git(
            &f.source,
            &["remote", "add", "origin", "https://github.com/acme/app.git"],
        );
        assert!(!remote_branch_exists(&native, &f.source, "origin", "feature", true).unwrap());
        git(
            &f.source,
            &["update-ref", "refs/remotes/origin/feature", &f.commit],
        );
        assert!(remote_branch_exists(&native, &f.source, "origin", "feature", true).unwrap());
        let remote = f.path("remote.git");
        git(
            &f.source,
            &["clone", "--bare", ".", remote.to_str().unwrap()],
        );
        git(
            &f.source,
            &["remote", "set-url", "origin", remote.to_str().unwrap()],
        );
        assert!(!remote_branch_exists(&native, &f.source, "origin", "feature", false).unwrap());
        assert!(remote_branch_exists(&native, &f.source, "origin", "main", false).unwrap());
        std::fs::rename(&remote, f.path("offline.git")).unwrap();
        assert!(remote_branch_exists(&native, &f.source, "origin", "feature", false).is_err());
    }

    #[test]
    fn workspace_reference_shorthand_pr_and_fork_main_use_pr_selection() {
        use crate::test_support::{Fixture, git};
        let f = Fixture::new();
        git(
            &f.source,
            &["remote", "add", "origin", "https://github.com/acme/app.git"],
        );
        let metadata = |_: &Path, _: &str, _: u64, pull: bool| {
            Ok(if pull {
                serde_json::json!({"title":"Fork fix", "head":{"ref":"main", "sha":f.commit,"repo":{"full_name":"contributor/app"}}})
            } else {
                serde_json::json!({"title":"Fork fix", "pull_request":{}})
            })
        };
        for reference in [
            "acme/app#66",
            "https://github.com/acme/app/issues/66",
            "https://github.com/acme/app/pull/66",
        ] {
            let selected = resolve_with(&f.source, reference, false, true, &metadata)
                .unwrap()
                .unwrap();
            assert_eq!(selected.branch, "pr-66-main");
            assert_eq!(selected.name, "pr-66-main");
            assert!(!selected.existing);
            assert_eq!(selected.revision.as_deref(), Some(f.commit.as_str()));
        }
    }

    #[test]
    fn workspace_reference_refuses_a_pr_head_in_another_object_format() {
        use crate::test_support::{Fixture, git};
        let f = Fixture::with_object_format("sha256");
        git(
            &f.source,
            &["remote", "add", "origin", "https://github.com/acme/app.git"],
        );
        let select = |sha: &str| {
            resolve_with(
                &f.source,
                "https://github.com/acme/app/pull/66",
                false,
                true,
                &|_, _, _, _| {
                    Ok(serde_json::json!({
                        "title": "Fix", "head": {"ref": "fix", "sha": sha}
                    }))
                },
            )
        };
        // Git alone would accept this prefix as an abbreviated commit.
        let error = select(&f.commit[..40]).unwrap_err();
        assert!(error.message.contains("object format"), "{error}");
        let selected = select(&f.commit).unwrap().unwrap();
        assert_eq!(selected.revision.as_deref(), Some(f.commit.as_str()));
    }

    #[test]
    fn workspace_reference_reports_branch_conflicts_before_remote_or_pr_head_resolution() {
        use crate::test_support::{Fixture, git};
        let f = Fixture::new();
        git(&f.source, &["branch", "feature"]);
        let missing = f.path("missing-remote");
        git(
            &f.source,
            &["remote", "add", "origin", missing.to_str().unwrap()],
        );
        let error = resolve(&f.source, "origin/feature/test", false, false).unwrap_err();
        assert_eq!(error.context["conflicting_branch"], "feature");
        git(
            &f.source,
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/acme/app.git",
            ],
        );
        let error = resolve_with(
            &f.source,
            "https://github.com/acme/app/pull/1",
            false,
            true,
            &|_, _, _, _| {
                Ok(serde_json::json!({
                    "title": "Check",
                    "head": {"ref": "feature/test", "sha": "1".repeat(40)}
                }))
            },
        )
        .unwrap_err();
        assert_eq!(error.context["conflicting_branch"], "feature");
        assert_eq!(error.code, "git_branch");
    }

    #[test]
    fn workspace_reference_branches_select_exact_tips_and_refuse_divergence() {
        use crate::test_support::{Fixture, git};
        let f = Fixture::new();
        git(&f.source, &["branch", "feature/fix"]);
        let selected = resolve(&f.source, "feature/fix", false, true)
            .unwrap()
            .unwrap();
        assert_eq!(selected.name, "feature-fix");
        assert_eq!(selected.branch, "feature/fix");
        assert!(selected.existing);
        assert!(
            resolve(&f.source, "new-name", false, true)
                .unwrap()
                .is_none()
        );
        git(
            &f.source,
            &["remote", "add", "origin", "https://github.com/acme/app.git"],
        );
        git(
            &f.source,
            &["update-ref", "refs/remotes/origin/feature/fix", &f.commit],
        );
        let selected = resolve(&f.source, "origin/feature/fix", false, true)
            .unwrap()
            .unwrap();
        assert_eq!(selected.branch, "feature/fix");
        assert!(selected.existing);
        git(&f.source, &["branch", "-D", "feature/fix"]);
        let selected = resolve(&f.source, "origin/feature/fix", false, true)
            .unwrap()
            .unwrap();
        assert!(!selected.existing);
        assert_eq!(selected.revision.as_deref(), Some(f.commit.as_str()));
        git(&f.source, &["commit", "--allow-empty", "-m", "diverge"]);
        git(&f.source, &["branch", "feature/fix"]);
        assert!(resolve(&f.source, "origin/feature/fix", false, true).is_err());
        assert!(resolve(&f.source, "origin/missing", false, true).is_err());
    }

    #[test]
    fn workspace_reference_github_metadata_is_project_bound_and_pins_pr_head() {
        use crate::test_support::{Fixture, git};
        let f = Fixture::new();
        git(
            &f.source,
            &["remote", "add", "origin", "git@github.com:acme/app.git"],
        );
        let metadata = |_: &Path, repo: &str, n: u64, _: bool| {
            assert_eq!(repo, "acme/app");
            assert_eq!(n, 66);
            Ok(
                serde_json::json!({"title":"Fix first screenshot", "head":{"ref":"issue-66-first-screenshot", "sha":f.commit}}),
            )
        };
        let issue = resolve_with(&f.source, "acme/app#66", false, true, &metadata)
            .unwrap()
            .unwrap();
        assert_eq!(issue.name, "issue-66-fix-first-screenshot");
        assert_eq!(issue.goal.as_deref(), Some("Fix first screenshot"));
        let pr = resolve_with(
            &f.source,
            "https://github.com/acme/app/pull/66",
            false,
            true,
            &metadata,
        )
        .unwrap()
        .unwrap();
        assert_eq!(pr.branch, "issue-66-first-screenshot");
        assert_eq!(pr.revision.as_deref(), Some(f.commit.as_str()));
        git(&f.source, &["branch", "issue-66-first-screenshot"]);
        assert!(
            resolve_with(
                &f.source,
                "https://github.com/acme/app/pull/66",
                false,
                true,
                &metadata
            )
            .unwrap()
            .unwrap()
            .existing
        );
        assert!(resolve_with(&f.source, "other/app#66", false, true, &metadata).is_err());
        git(
            &f.source,
            &["remote", "add", "duplicate", "https://github.com/acme/app"],
        );
        assert!(resolve_with(&f.source, "acme/app#66", false, true, &metadata).is_err());
    }
}
