//! Resolve integration bases using only public Gate navigation entries.
use super::{Intent, process};
use crate::{
    base::{Request, Resolved},
    git::{Git, base},
};
use canonic_hub_foundation::{Error, Result};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(super) fn entries(executable: &Path, source: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let report = process::json(
        executable,
        source,
        &["status", "--all-repos", "--entries-only"],
        None,
        process::DEADLINE,
    )?;
    if report["entries_only"] != true {
        return Err(capability());
    }
    let rows = report["repositories"].as_array().ok_or_else(capability)?;
    let mut entries = BTreeMap::new();
    for row in rows {
        let id = row["repo"].as_str().ok_or_else(capability)?;
        let path = row["git_entry"].as_str().ok_or_else(capability)?;
        if !Path::new(path).is_absolute()
            || entries.insert(id.into(), PathBuf::from(path)).is_some()
        {
            return Err(capability());
        }
    }
    if entries.is_empty() {
        return Err(capability());
    }
    Ok(entries)
}

fn capability() -> Error {
    Error::new(
        "gate_capability",
        "Gate status must report every repository's public git_entry; upgrade Gate",
    )
}

pub fn creation_bases(
    intent: &Intent,
    caller: &Path,
    explicit: &BTreeMap<String, String>,
    inputs: &Request,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, Resolved>)> {
    let project = entries(&intent.executable, &intent.source.path)?;
    let sources = if caller == intent.source.path {
        project.clone()
    } else {
        entries(&intent.executable, caller)?
    };
    if sources.keys().ne(project.keys())
        || explicit
            .keys()
            .chain(inputs.bases.keys())
            .any(|id| !project.contains_key(id))
    {
        return Err(Error::new(
            "gate_base",
            "base selection must use repositories in this Gate project",
        ));
    }
    let git = Git::installed()?;
    let mut pins = BTreeMap::new();
    let mut bases = BTreeMap::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(process::DEADLINE);
    for (id, entry) in &project {
        let source = &sources[id];
        let binding_root = if explicit.contains_key(id) {
            caller
        } else {
            &intent.source.path
        };
        let check_remote = |remote: &str| -> Result<()> {
            verify_remote(intent, binding_root, id, remote, deadline)
        };
        require_shared_metadata(&git, entry, source)?;
        let existing = existing_branch(&git, entry, intent.branch.as_deref())?;
        let resolved = if let Some((branch, commit)) = existing {
            if let Some(revision) = explicit.get(id) {
                let selected = base::resolve_checked(
                    source,
                    &inputs.base,
                    Some(revision),
                    inputs.no_fetch,
                    deadline,
                    &check_remote,
                )?;
                if selected.commit != commit {
                    let mut error = Error::new(
                        "gate_branch",
                        format!(
                            "repository {id}: existing branch {branch} differs from the requested revision; choose another --branch or omit this repository's --repo-from selector"
                        ),
                    );
                    error
                        .context
                        .insert("repository".into(), serde_json::json!(id));
                    return Err(error);
                }
            }
            Resolved {
                reference: format!("refs/heads/{branch}"),
                commit,
                freshness: "local".into(),
                reason: "existing_branch".into(),
            }
        } else {
            if !explicit.contains_key(id)
                && let Some(branch) = &intent.branch
            {
                crate::git::require_source_choice(&git, entry, branch, Some(id))?;
            }
            let mut configured = inputs.base.clone();
            if let Some(override_) = inputs.bases.get(id) {
                if override_.remote.is_some() {
                    configured.remote.clone_from(&override_.remote);
                }
                if override_.branch.is_some() {
                    configured.branch.clone_from(&override_.branch);
                }
            }
            base::resolve_checked(
                if explicit.contains_key(id) {
                    source
                } else {
                    entry
                },
                &configured,
                explicit.get(id).map(String::as_str),
                inputs.no_fetch,
                deadline,
                &check_remote,
            )?
        };
        pins.insert(id.clone(), resolved.commit.clone());
        bases.insert(id.clone(), resolved);
    }
    Ok((pins, bases))
}

fn require_shared_metadata(git: &Git, entry: &Path, source: &Path) -> Result<()> {
    let common = |path: &Path| {
        git.text(
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
    };
    if entry != source && common(entry)? != common(source)? {
        return Err(Error::new(
            "gate_source",
            "revision source belongs to a different Gate project",
        ));
    }
    Ok(())
}

fn verify_remote(
    intent: &Intent,
    root: &Path,
    id: &str,
    remote: &str,
    deadline: std::time::Instant,
) -> Result<()> {
    let seconds = deadline
        .saturating_duration_since(std::time::Instant::now())
        .as_secs()
        .max(1);
    let binding = process::json(
        &intent.executable,
        root,
        &["remote", "show", "-r", id, remote],
        None,
        seconds,
    )?;
    if binding["repo"] != id || binding["remote"] != remote || !binding["url"].is_string() {
        return Err(Error::new(
            "gate_protocol",
            "Gate remote show did not verify the selected repository and remote binding",
        ));
    }
    Ok(())
}

fn existing_branch<'a>(
    git: &Git,
    entry: &Path,
    branch: Option<&'a str>,
) -> Result<Option<(&'a str, String)>> {
    let Some(branch) = branch else {
        return Ok(None);
    };
    Ok(git
        .optional_text(
            entry,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("refs/heads/{branch}^{{commit}}"),
            ],
        )?
        .map(|oid| (branch, oid)))
}
