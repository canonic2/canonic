//! Gate combined worktrees through the installed CLI. Hub owns workspaces, copying,
//! journals and cleanup choices; Gate owns repository rules and native worktrees.
mod base;
mod continuity;
mod process;
pub use base::creation_bases;
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
pub use process::test_executable;

/// Provider timeout diagnostics for the disposable manager-coordination fixtures.
#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[must_use]
pub fn test_timeout_error(
    args: &[&str],
    elapsed: std::time::Duration,
    seconds: u64,
) -> canonic_hub_foundation::Error {
    process::timeout_error(args, elapsed, seconds)
}

use canonic_hub_foundation::{
    Error, Result,
    filesystem::{self as storage, Binding},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub source: Binding,
    pub destination: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Binding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub executable: PathBuf,
    pub version: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repo_from: BTreeMap<String, String>,
    /// Opaque bytes from older Hub records, retained for decoding, never interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub location: Binding,
    pub source: PathBuf,
    pub branch: String,
    pub repositories: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Value>,
    #[serde(default)]
    pub report: Value,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    branch_sources: BTreeMap<String, BranchSource>,
}

/// Public Git entries bound while Gate still verifies the live worktree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct BranchSource {
    entry: Binding,
    common: Binding,
    created: bool,
}

impl Receipt {
    #[cfg(unix)]
    #[must_use]
    pub fn checkout_gitfiles(&self) -> Option<Vec<PathBuf>> {
        let observed = report(&self.report).ok()?;
        self.repositories
            .iter()
            .map(|id| {
                let entry = entry_path(&observed.repository_details, id, "worktree_entry").ok()?;
                // Both paths come from the same provider observation. The
                // relative entry survives a lexical alias or a project move.
                Some(entry.strip_prefix(&observed.location).ok()?.join(".git"))
            })
            .collect()
    }

    /// Map Hub-owned location fields only; Gate's opaque reports and plans
    /// remain historical provider evidence rather than rewritten authority.
    pub fn map_locations(&mut self, map: &mut dyn FnMut(&mut PathBuf) -> Result<()>) -> Result<()> {
        map(&mut self.location.path)?;
        map(&mut self.source)?;
        for source in self.branch_sources.values_mut() {
            map(&mut source.entry.path)?;
            map(&mut source.common.path)?;
        }
        Ok(())
    }

    /// Persisted receipts name their folders by path only.
    pub fn clear_identities(&mut self) {
        self.location.stored();
        for source in self.branch_sources.values_mut() {
            source.entry.stored();
            source.common.stored();
        }
    }
}

/// Gate's public worktree report. Additional public fields remain Gate-owned.
#[derive(Debug, Clone, Deserialize)]
struct Worktree {
    location: PathBuf,
    source: PathBuf,
    branch: String,
    ready: bool,
    repositories: Vec<String>,
    #[serde(default)]
    repository_details: BTreeMap<String, Value>,
}

pub fn installed() -> Result<(PathBuf, String)> {
    let executable = process::executable()?;
    // The version needs no project, so a deleted working directory is no reason to fail.
    let directory = std::env::current_dir()
        .ok()
        .or_else(|| executable.parent().map(Path::to_owned))
        .unwrap_or_default();
    let version = process::version(&executable, &directory)?;
    Ok((executable, version))
}

pub fn status(root: &Path) -> Result<Value> {
    let (executable, _) = installed()?;
    process::json(&executable, root, &["status"], None, process::DEADLINE)
}

/// Public navigation entries for resolving a workspace input in this project.
pub fn reference_entries(root: &Path) -> Result<BTreeMap<String, PathBuf>> {
    base::entries(&process::executable()?, root)
}

/// Check the selected remote through Gate before a reference performs transport.
pub fn reference_remote(root: &Path, repo: &str, remote: &str) -> Result<String> {
    let value = process::json(
        &process::executable()?,
        root,
        &["remote", "show", "-r", repo, remote],
        None,
        process::DEADLINE,
    )?;
    if value["repo"] != repo || value["remote"] != remote {
        return Err(Error::new(
            "gate_capability",
            "Gate remote binding does not match the reference",
        ));
    }
    value["url"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::new("gate_capability", "Gate remote binding lacks its URL"))
}

fn list(executable: &Path, root: &Path) -> Result<Vec<Value>> {
    let data = process::json(
        executable,
        root,
        &["worktree", "list"],
        None,
        process::DEADLINE,
    )?;
    let worktrees = data["worktrees"]
        .as_array()
        .ok_or_else(|| Error::new("gate_capability", "Gate worktree list lacks worktrees"))?;
    if worktrees.len() > 1024 {
        return Err(Error::new(
            "gate_output_limit",
            "Gate reported more than 1024 worktrees",
        ));
    }
    worktrees
        .iter()
        .map(|value| {
            if !value.is_object() {
                return Err(Error::new(
                    "gate_protocol",
                    "Gate listed a worktree that is not an object",
                ));
            }
            let mut value = value.clone();
            if value.get("source").is_none() {
                value["source"] = data["source"].clone();
            }
            Ok(value)
        })
        .collect()
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if parent != path => canonical(parent).join(name),
            _ => path.to_owned(),
        })
}

fn report(value: &Value) -> Result<Worktree> {
    let report: Worktree = serde_json::from_value(value.clone()).map_err(|_| {
        Error::new(
            "gate_capability",
            "Gate worktree report is missing required identity fields",
        )
    })?;
    if !report.location.is_absolute()
        || !report.source.is_absolute()
        || (report.branch.is_empty() && report.location != report.source)
        || report.branch.chars().any(char::is_control)
        || report.repositories.is_empty()
        || report
            .repositories
            .iter()
            .any(|id| validate_repository_id(id).is_err())
        || report.repositories.iter().collect::<BTreeSet<_>>().len() != report.repositories.len()
    {
        return Err(Error::new(
            "gate_protocol",
            "Gate worktree report has an invalid identity",
        ));
    }
    Ok(report)
}

fn find(intent: &Intent, root: &Path) -> Result<Option<Value>> {
    let mut found = None;
    for value in list(&intent.executable, root)? {
        let location = value["location"].as_str().ok_or_else(|| {
            Error::new(
                "gate_protocol",
                "Gate listed a worktree without its location",
            )
        })?;
        if canonical(Path::new(location)) == canonical(&intent.destination)
            && found.replace(value).is_some()
        {
            return Err(Error::new(
                "gate_protocol",
                "Gate reported the same worktree twice",
            ));
        }
    }
    Ok(found)
}

fn ready_observation(intent: &Intent, value: &Value) -> Result<Worktree> {
    let observed = report(value)?;
    if !observed.ready {
        return Err(Error::new(
            "gate_not_ready",
            "Gate worktree is not ready; inspect it with gate worktree list --json",
        ));
    }
    if canonical(&observed.location) != canonical(&intent.destination)
        || (intent.parent.is_some() && canonical(&observed.source) != intent.source.path)
        || intent
            .branch
            .as_ref()
            .is_some_and(|branch| branch != &observed.branch)
    {
        return Err(Error::new(
            "gate_changed",
            "Gate reported a different worktree, source or branch",
        ));
    }
    Ok(observed)
}

fn ready(intent: &Intent, value: Value) -> Result<Receipt> {
    let observed = ready_observation(intent, &value)?;
    let branch_sources = capture_branch_sources(&observed)?;
    Ok(Receipt {
        location: storage::binding(&intent.destination)?,
        source: canonical(&observed.source),
        branch: observed.branch,
        branch_sources,
        repositories: observed.repositories,
        executable: Some(intent.executable.clone()),
        plan: None,
        report: value,
    })
}

fn capture_branch_sources(observed: &Worktree) -> Result<BTreeMap<String, BranchSource>> {
    // Creation remains available when Gate lacks optional branch capabilities.
    if observed.repositories.iter().any(|id| {
        observed.repository_details.get(id).is_none_or(|details| {
            details["source_entry"].as_str().is_none()
                || details["branch_created"].as_bool().is_none()
        })
    }) {
        return Ok(BTreeMap::new());
    }
    let git = super::git::Git::installed()?;
    observed
        .repositories
        .iter()
        .map(|id| {
            let path = entry(&observed.repository_details, id, "source_entry")?;
            let common = git.text(
                &path,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?;
            Ok((
                id.clone(),
                BranchSource {
                    entry: storage::binding(&path)?,
                    common: storage::binding(Path::new(&common))?,
                    created: observed.repository_details[id]["branch_created"]
                        .as_bool()
                        .expect("checked provenance"),
                },
            ))
        })
        .collect()
}

pub struct Destination {
    pub path: PathBuf,
    pub parent: Binding,
}
/// Gate's nested worktree container.
#[must_use]
pub fn container(source: &Path) -> PathBuf {
    source.join(".gate").join("worktrees")
}

/// Containers that earlier Gate versions used. Recorded preparations and their
/// retries keep resolving to them; Gate decides whether it still creates there.
const LEGACY_CONTAINERS: [&str; 2] = ["workspaces", "tasks"];

/// Whether `path` names a child of the container, or of a legacy one, under an
/// alias of `source`, whatever the container's current state.
fn names_container_child(source: &Path, path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(metadata) = parent.parent() else {
        return false;
    };
    parent
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "worktrees" || LEGACY_CONTAINERS.contains(&name))
        && metadata.file_name() == Some(".gate".as_ref())
        && metadata
            .parent()
            .and_then(|root| root.canonicalize().ok())
            .is_some_and(|root| root == source)
}

/// Resolves a creation destination for the canonical Gate `source`.
///
/// Destinations outside the source keep the ordinary rules. Inside it, only a
/// direct child of the real `.gate/worktrees` container, or of a legacy
/// container named by a recorded preparation, is admitted; the container may be
/// absent, because Gate creates it. A symlinked or non-directory container
/// refuses rather than redirecting the destination elsewhere.
/// Validates a destination and preserves recorded legacy container layouts.
///
/// # Panics
/// Panics if a matching legacy container path has no final directory component.
pub fn destination(source: &Path, path: &Path) -> Result<Destination> {
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(Error::new(
            "checkout_path",
            "destination cannot contain parent traversal",
        ));
    }
    let path = std::path::absolute(path)?;
    if names_container_child(source, &path) {
        // Keep the container the path names, so a legacy destination resolves
        // to exactly what its preparation recorded.
        let container = source.join(".gate").join(
            path.parent()
                .and_then(Path::file_name)
                .expect("container name"),
        );
        let name = path.file_name().ok_or_else(|| {
            Error::new("checkout_path", "destination needs a final directory name")
        })?;
        if name.to_str().is_none_or(|text| {
            text.is_empty() || text.starts_with('.') || text.chars().any(char::is_control)
        }) {
            return Err(Error::new(
                "checkout_path",
                "a workspace inside .gate/worktrees needs a plain folder name",
            ));
        }
        let metadata = source.join(".gate");
        let parent = match std::fs::symlink_metadata(&container) {
            Ok(entry) if entry.is_dir() => storage::binding(&container)?,
            Ok(_) => {
                return Err(Error::new(
                    "gate_container",
                    "the main worktree's .gate/worktrees is not a directory; inspect it with Gate",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                storage::binding(&metadata)?
            }
            Err(error) => return Err(error.into()),
        };
        if parent.path != container && parent.path != metadata {
            return Err(Error::new(
                "gate_container",
                "the main worktree's .gate folder is redirected; inspect it with Gate",
            ));
        }
        return Ok(Destination {
            path: container.join(name),
            parent,
        });
    }
    let overlap = || {
        Error::new(
            "path_overlap",
            "the checkout destination must be outside the Gate main worktree, or directly inside its .gate/worktrees",
        )
    };
    // Report a source descendant as overlap even when its parent is absent.
    if path
        .ancestors()
        .find_map(|ancestor| ancestor.canonicalize().ok())
        .is_some_and(|existing| existing.starts_with(source))
    {
        return Err(overlap());
    }
    let (resolved, parent) = super::git::destination(&path)?;
    if resolved.starts_with(source) || source.starts_with(&resolved) {
        return Err(overlap());
    }
    Ok(Destination {
        path: resolved,
        parent,
    })
}

/// Build Hub's intent before any native worktree effect.
pub fn create_intent(source: &Path, destination: &Path, branch: &str) -> Result<Intent> {
    let (executable, version) = installed()?;
    let source = storage::binding(source)?;
    let target = self::destination(&source.path, destination)?;
    if target.path.parent() == Some(container(&source.path).as_path())
        && !process::supports_nested_worktrees(&executable, &source.path)?
    {
        return Err(Error::new(
            "gate_capability",
            format!(
                "installed {version} does not support .gate/worktrees; upgrade Gate before creating a nested workspace, or select a sibling destination with --path"
            ),
        ));
    }
    if branch.is_empty() || branch.chars().any(char::is_control) {
        return Err(Error::new("gate_branch", "select a branch name"));
    }
    Ok(Intent {
        source,
        destination: target.path,
        parent: Some(target.parent),
        branch: Some(branch.into()),
        executable,
        version,
        repo_from: BTreeMap::new(),
        plan: None,
    })
}

pub fn validate_repository_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id.as_bytes()[0].is_ascii_alphanumeric()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        let mut error = Error::new(
            "gate_arguments",
            "repository IDs must be short ASCII names starting with a letter or digit",
        );
        error
            .context
            .insert("category".into(), json!("invalid_selector"));
        error.context.insert("repository".into(), json!(id));
        return Err(error);
    }
    Ok(())
}

pub fn selectors(values: &[String]) -> Result<BTreeMap<String, String>> {
    if values.len() > 1024 {
        return Err(Error::new(
            "gate_arguments",
            "too many repository revision selectors",
        ));
    }
    let mut selectors = BTreeMap::new();
    for value in values {
        let (id, revision) = value
            .split_once('=')
            .ok_or_else(|| Error::new("gate_arguments", "use REPOSITORY=REVISION"))?;
        validate_repository_id(id)?;
        if revision.trim().is_empty()
            || value.len() > 8192
            || value.chars().any(char::is_control)
            || selectors.insert(id.into(), revision.into()).is_some()
        {
            return Err(Error::new(
                "gate_arguments",
                "repository revision selectors must be nonempty and unique",
            ));
        }
    }
    Ok(selectors)
}

pub fn attach_intent(root: &Path) -> Result<Intent> {
    let (executable, version) = installed()?;
    let source = storage::binding(root)?;
    let intent = Intent {
        destination: source.path.clone(),
        source,
        parent: None,
        branch: None,
        executable,
        version,
        repo_from: BTreeMap::new(),
        plan: None,
    };
    let value = attach_observation(&intent)?;
    ready_observation(&intent, &value)?;
    Ok(intent)
}

fn attach_observation(intent: &Intent) -> Result<Value> {
    let executable = &intent.executable;
    let root = &intent.destination;
    match process::worktree_status(executable, root, false) {
        Err(error) if error.code == "gate_refused" && error.message == "not a Gate worktree" => {
            main_observation(executable, root)
        }
        result => result,
    }
}

fn main_observation(executable: &Path, root: &Path) -> Result<Value> {
    // Gate's list is scoped to the main checkout and reports its absolute source.
    let inventory = process::json(
        executable,
        root,
        &["worktree", "list"],
        None,
        process::DEADLINE,
    )?;
    if !inventory["source"].as_str().is_some_and(|source| {
        let source = Path::new(source);
        source.is_absolute() && canonical(source) == root
    }) {
        return Err(Error::new(
            "gate_changed",
            "Gate reported a different main checkout",
        ));
    }
    let entries = base::entries(executable, root)?;
    let details: BTreeMap<_, _> = entries
        .iter()
        .map(|(id, path)| {
            (
                id,
                json!({"source_entry":path,"worktree_entry":path,"branch_created":false}),
            )
        })
        .collect();
    // Each repository owns its branch. The report uses an empty combined branch for main.
    Ok(
        json!({"location":root,"source":root,"branch":"","ready":true,
        "repositories":entries.keys().collect::<Vec<_>>(),"repository_details":details}),
    )
}

/// One Gate command owns native admission, locking, pinning and retained recovery.
pub fn prepare(intent: &Intent) -> Result<Receipt> {
    if intent.parent.is_some() && intent.plan.is_some() {
        return Err(Error::new(
            "gate_legacy_preparation",
            "This pending Hub workspace contains an older Gate plan; inspect its native worktree with Gate before attaching it to Hub",
        ));
    }
    let value = if let Some(branch) = &intent.branch {
        storage::verify(&intent.source)?;
        let destination = intent.destination.to_string_lossy();
        let mut args = vec![
            "worktree",
            "add",
            destination.as_ref(),
            "--branch",
            branch.as_str(),
        ];
        let revisions: Vec<_> = intent
            .repo_from
            .iter()
            .map(|(id, revision)| format!("{id}={revision}"))
            .collect();
        for revision in &revisions {
            args.extend(["--repo-from", revision.as_str()]);
        }
        process::json(
            &intent.executable,
            &intent.source.path,
            &args,
            None,
            process::DEADLINE,
        )
        .map_err(process::without_recovery)?
    } else {
        attach_observation(intent)?
    };
    ready(intent, value)
}

/// Reselect only after the installed provider verifies its complete public inventory.
pub fn reselect(intent: &Intent, selectors: BTreeMap<String, String>) -> Result<Intent> {
    storage::verify(&intent.source)?;
    let parent = intent.parent.as_ref().ok_or_else(|| {
        Error::new(
            "preparation_blocked",
            "borrowed Gate checkouts cannot be prepared",
        )
    })?;
    storage::verify(parent)?;
    if intent.plan.is_some() {
        return Err(Error::new(
            "preparation_blocked",
            "a retained legacy plan must be reconciled before selecting revisions",
        ));
    }
    let inventory = process::json(
        &intent.executable,
        &intent.source.path,
        &["worktree", "list"],
        None,
        process::DEADLINE,
    )?;
    if inventory["preparation_observation"] != "verified"
        || inventory["source"].as_str() != intent.source.path.to_str()
    {
        return Err(Error::new(
            "gate_capability",
            "Gate cannot verify that no preparation remains; resolve the entries `gate worktree list` cannot verify, or update Gate if it reports no preparation observation, then retry",
        ));
    }
    let entries = inventory["worktrees"]
        .as_array()
        .ok_or_else(|| Error::new("gate_protocol", "Gate worktree list lacks worktrees"))?;
    if lists_destination_or_unknown(intent, entries) {
        return Err(Error::new(
            "preparation_blocked",
            "Gate retains a preparation or cannot verify its inventory; inspect its worktree list and reconcile the original attempt before revising it",
        ));
    }
    super::git::absent(&intent.destination)?;
    storage::verify(&intent.source)?;
    storage::verify(parent)?;
    let mut revised = intent.clone();
    revised.repo_from = selectors;
    Ok(revised)
}

/// Whether a verified `worktree list` might still hold the destination: it
/// names it, lists too much, has an entry Gate could not read, or has a
/// worktree on the intent's branch, which may be the same checkout elsewhere.
fn lists_destination_or_unknown(intent: &Intent, entries: &[Value]) -> bool {
    entries.len() > 1024
        || entries.iter().any(|entry| {
            entry["location"].as_str().is_none_or(|path| {
                !Path::new(path).is_absolute()
                    || canonical(Path::new(path)) == canonical(&intent.destination)
            }) || !entry["error"].is_null()
                || intent
                    .branch
                    .as_deref()
                    .is_some_and(|branch| entry["branch"].as_str() == Some(branch))
        })
}

/// Whether Gate no longer knows an absent destination: the folder is gone and
/// Gate's verified public list, read from the source, neither names it nor has
/// an entry it could not read. Gate lists registrations whose folder is gone as
/// unverified, so a remaining Git registration keeps this false. Anything
/// ambiguous is false, and the caller keeps Gate's refusal.
fn unregistered(intent: &Intent) -> Result<bool> {
    match std::fs::symlink_metadata(&intent.destination) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    let inventory = process::json(
        &intent.executable,
        &intent.source.path,
        &["worktree", "list"],
        None,
        process::DEADLINE,
    )?;
    Ok(inventory["preparation_observation"] == "verified"
        && inventory["source"]
            .as_str()
            .is_some_and(|source| canonical(Path::new(source)) == canonical(&intent.source.path))
        && inventory["worktrees"]
            .as_array()
            .is_some_and(|entries| !lists_destination_or_unknown(intent, entries)))
}

pub fn inspect(intent: &Intent, receipt: &Receipt) -> Result<()> {
    storage::verify(&receipt.location)?;
    let value = observe(&intent.executable, receipt, false)?;
    verify_observation(intent, receipt, &value)
}

fn verify_observation(intent: &Intent, receipt: &Receipt, value: &Value) -> Result<()> {
    let current = ready_observation(intent, value)?;
    if !storage::binding(&current.location)?.same(&receipt.location)
        || canonical(&current.source) != receipt.source
        || current.branch != receipt.branch
    {
        return Err(Error::new(
            "gate_changed",
            "Gate's worktree identity changed since Hub recorded it",
        ));
    }
    continuity::reconcile(receipt, value)?;
    Ok(())
}

#[cfg(unix)]
pub fn inspect_runtime(intent: &Intent, receipt: &Receipt) -> Result<()> {
    storage::verify(&receipt.location)?;
    let value = observe(&intent.executable, receipt, true)?;
    verify_observation(intent, receipt, &value)
}

fn observe(executable: &Path, receipt: &Receipt, runtime: bool) -> Result<Value> {
    let root = &receipt.location.path;
    if receipt.branch.is_empty() && receipt.source == *root {
        main_observation(executable, root)
    } else {
        process::worktree_status(executable, root, runtime)
    }
}

/// Only public CLI observations are exposed; Hub never interprets Gate policy.
pub fn decorate(value: &mut Value, _intent: &Intent, receipt: Option<&Receipt>, observe: bool) {
    let observed = if observe {
        receipt.map(observe_receipt).transpose()
    } else {
        Ok(receipt.map(|receipt| receipt.report.clone()))
    };
    match observed {
        Ok(Some(report)) => {
            value["repository_details"] = report["repository_details"].clone();
            value["policy_details"] = report["policy_details"].clone();
            value["revision_plan_status"] = json!("provider");
        }
        Ok(None) => {
            value["revision_plan_status"] = json!("unobserved");
        }
        Err(error) => {
            value["checkout_problem"] = json!({"code":error.code,"message":error.message});
        }
    }
}

/// Retained older Hub records may contain opaque legacy policy bytes.
#[cfg(unix)]
pub fn public_view(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            if let Some(Value::Object(policy)) = fields.get_mut("committed_policy") {
                policy.remove("text");
            }
            for value in fields.values_mut() {
                public_view(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                public_view(value);
            }
        }
        _ => {}
    }
}

/// Public Git navigation entries reported by Gate, never derived from its storage layout.
pub fn git_entries(receipt: &Receipt) -> Result<Vec<PathBuf>> {
    let report = report(&observe_receipt(receipt)?)?;
    report
        .repositories
        .iter()
        .map(|id| entry(&report.repository_details, id, "worktree_entry"))
        .collect()
}

fn observe_receipt(receipt: &Receipt) -> Result<Value> {
    Ok(refresh(receipt)?.report)
}

/// Rebind renamed public entries before the lifecycle owner deletes the checkout.
pub fn refresh(receipt: &Receipt) -> Result<Receipt> {
    storage::verify(&receipt.location)?;
    let executable = receipt
        .executable
        .clone()
        .map_or_else(process::executable, Ok)?;
    let value = observe(&executable, receipt, false)?;
    let current = report(&value)?;
    if !current.ready
        || canonical(&current.location) != receipt.location.path
        || canonical(&current.source) != receipt.source
        || current.branch != receipt.branch
    {
        return Err(Error::new(
            "gate_changed",
            "Gate's worktree identity changed since Hub recorded it",
        ));
    }
    continuity::reconcile(receipt, &value)
}

fn entry(details: &BTreeMap<String, Value>, id: &str, field: &str) -> Result<PathBuf> {
    entry_path(details, id, field)?
        .canonicalize()
        .map_err(Into::into)
}

/// A public entry path as Gate reported it, which may no longer exist.
fn entry_path(details: &BTreeMap<String, Value>, id: &str, field: &str) -> Result<PathBuf> {
    details
        .get(id)
        .and_then(|value| value[field].as_str())
        .map(PathBuf::from)
        .filter(|path| {
            path.is_absolute()
                && !path
                    .components()
                    .any(|component| component == std::path::Component::ParentDir)
        })
        .ok_or_else(|| {
            Error::new(
                "gate_capability",
                format!("Gate worktree list lacks a public {field} for {id}"),
            )
        })
}

/// Plans cleanup of the workspace branch in each repository. A live checkout
/// is observed through Gate first; a deleted or absent one uses the source
/// identities and creation provenance retained at acceptance, since Gate cannot
/// report on a folder that is gone.
pub fn branch_targets(
    receipt: &Receipt,
    removing: bool,
    deleted: bool,
) -> Result<Vec<super::git::branches::Target>> {
    let absent = deleted
        || match std::fs::symlink_metadata(&receipt.location.path) {
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(error.into()),
        };
    let refreshed = if absent {
        None
    } else {
        Some(refresh(receipt)?)
    };
    let receipt = refreshed.as_ref().unwrap_or(receipt);
    let observed = report(&receipt.report)?;
    let git = super::git::Git::installed()?;
    let targets: Vec<_> = observed
        .repositories
        .iter()
        .map(|id| {
            let source = entry(&observed.repository_details, id, "source_entry")?;
            // Git lists a registration whose folder is gone at its recorded path.
            let worktree = removing
                .then(|| {
                    if absent {
                        entry_path(&observed.repository_details, id, "worktree_entry")
                            .map(|path| canonical(&path))
                    } else {
                        entry(&observed.repository_details, id, "worktree_entry")
                    }
                })
                .transpose()?;
            // Only a live checkout can show which branch it has checked out; a
            // missing repository folder there just reports none.
            let checkout = (!absent)
                .then(|| entry_path(&observed.repository_details, id, "worktree_entry"))
                .transpose()?;
            let created = branch_created(receipt, &observed, id, &source, &git, absent)?;
            super::git::branches::Target::plan(
                &source,
                &git,
                false,
                &receipt.branch,
                worktree.as_deref(),
                created,
                checkout.as_deref(),
            )
        })
        .collect::<Result<_>>()?;
    Ok(targets.into_iter().flatten().collect())
}

fn branch_created(
    receipt: &Receipt,
    observed: &Worktree,
    id: &str,
    source: &Path,
    git: &super::git::Git,
    deleted: bool,
) -> Result<bool> {
    if let Some(saved) = receipt.branch_sources.get(id) {
        storage::verify(&saved.entry)?;
        storage::verify(&saved.common)?;
        let common = git.text(
            source,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        if saved.entry.path != source || !storage::binding(Path::new(&common))?.same(&saved.common)
        {
            return Err(Error::new(
                "branch_repository_changed",
                "Gate's public source Git entry changed since Hub recorded it",
            ));
        }
        return Ok(saved.created);
    }
    if deleted {
        return Err(Error::new(
            "gate_capability",
            "Branch cleanup after checkout deletion needs retained public source Git identities; inspect the branch with Gate",
        ));
    }
    observed
        .repository_details
        .get(id)
        .and_then(|value| value["branch_created"].as_bool())
        .ok_or_else(|| {
            Error::new(
                "gate_capability",
                "Gate worktree status lacks branch creation provenance",
            )
        })
}

pub fn ignored_paths(root: &Path, paths: &[String], source: &Path) -> Result<BTreeSet<String>> {
    explain_paths(root, paths, source).map(|paths| paths.eligible)
}

/// Gate's answer for a set of checkout paths.
#[derive(Default)]
pub struct Explained {
    /// Paths no repository owns, or that every owner ignores.
    pub eligible: BTreeSet<String>,
    /// The repositories that own each remaining path.
    pub owners: BTreeMap<String, Vec<String>>,
}

pub fn explain_paths(root: &Path, paths: &[String], source: &Path) -> Result<Explained> {
    if paths.is_empty() {
        return Ok(Explained::default());
    }
    let executable = process::executable()?;
    // Several copy patterns can match one path; Gate answers each input line,
    // so each path is asked once.
    let mut remaining: BTreeSet<_> = paths.iter().map(String::as_str).collect();
    let mut input = Vec::new();
    for &path in &remaining {
        if path.contains('\0') {
            return Err(Error::new(
                "gate_arguments",
                "copy paths cannot contain NUL",
            ));
        }
        input.extend_from_slice(path.as_bytes());
        if std::fs::symlink_metadata(source.join(path)).is_ok_and(|metadata| metadata.is_dir()) {
            input.push(b'/');
        }
        input.push(0);
    }
    let data = process::json(
        &executable,
        root,
        &["explain", "--stdin"],
        Some(&input),
        process::DEADLINE,
    )?;
    let results = data["paths"]
        .as_array()
        .ok_or_else(|| Error::new("gate_capability", "Gate explain lacks path results"))?;
    let mut explained = Explained::default();
    for result in results {
        let path = result["path"]
            .as_str()
            .ok_or_else(|| Error::new("gate_protocol", "Gate explain path is missing"))?;
        if !remaining.remove(path) {
            return Err(Error::new(
                "gate_protocol",
                "Gate explain returned an unexpected or repeated path",
            ));
        }
        let owners = result["owners"]
            .as_array()
            .ok_or_else(|| Error::new("gate_protocol", "Gate explain owners are missing"))?;
        let ignored = result["ignored"]
            .as_bool()
            .ok_or_else(|| Error::new("gate_protocol", "Gate explain ignored state is missing"))?;
        if owners.is_empty() || ignored {
            explained.eligible.insert(path.into());
        } else {
            let owners = owners.iter().filter_map(Value::as_str).map(str::to_owned);
            explained.owners.insert(path.into(), owners.collect());
        }
    }
    if !remaining.is_empty() {
        return Err(Error::new(
            "gate_protocol",
            "Gate explain did not classify every requested path",
        ));
    }
    Ok(explained)
}

/// Makes each branch Gate created track the same-named remote branch it was
/// created from. A branch Gate did not report creating is left alone.
pub fn track_upstreams(
    receipt: &Receipt,
    bases: &BTreeMap<String, crate::base::Resolved>,
) -> Result<()> {
    use super::git::{Git, upstream};
    let git = Git::installed()?;
    for (id, source) in &receipt.branch_sources {
        let Some(base) = bases.get(id).filter(|_| source.created) else {
            continue;
        };
        let repository = &source.entry.path;
        if let Some(remote) = upstream::remote(&git, repository, &receipt.branch, base)? {
            upstream::track(&git, repository, &receipt.branch, &remote)?;
        }
    }
    Ok(())
}

pub struct Removal {
    report: Value,
    pub digest: String,
    pub heads: BTreeMap<String, String>,
    pub removed: bool,
    pub unassigned: Vec<String>,
    pub unassigned_count: u64,
    pub changes: serde_json::Value,
    /// Gate refused and no longer knows the absent checkout; see [`unregistered`].
    unregistered: bool,
}

impl Removal {
    /// The already-completed removal of a checkout Gate no longer knows. Its
    /// digest binds the recorded destination, so a confirmation of it never
    /// applies to a worktree Gate knows again.
    fn unregistered(intent: &Intent, discard_changes: bool) -> Result<Self> {
        let digest = canonic_hub_foundation::hash::digest(
            &serde_json::to_vec(&(
                "unregistered",
                &intent.source.path,
                &intent.destination,
                &intent.branch,
                discard_changes,
            ))
            .map_err(|_| Error::new("state_encoding", "cannot encode absent worktree"))?,
        );
        Ok(Self {
            report: Value::Null,
            digest,
            heads: BTreeMap::new(),
            removed: true,
            unassigned: Vec::new(),
            unassigned_count: 0,
            changes: json!({"count":0,"examples":[]}),
            unregistered: true,
        })
    }
}

/// Every Gate removal holds its main worktree's lease while it scans and deletes,
/// so one call per main worktree runs at a time. Concurrent workspace closures
/// queue here instead of spending their Gate time bounds waiting on each other.
fn removal_turn(source: &Path) -> Arc<Mutex<()>> {
    static TURNS: super::Turns = OnceLock::new();
    super::turn(&TURNS, source)
}

/// The code of a removal call that ended behind another Gate writer. Gate
/// refuses before it takes its lease, so the call had no effect.
pub const SOURCE_BUSY: &str = "gate_source_busy";

/// Repeats `call` while another Gate writer holds its source, so removals queue
/// instead of failing. `give_up` may end the wait after each busy answer and
/// again right before the next call, which returns that answer.
pub fn queued<T>(
    mut give_up: impl FnMut() -> Result<bool>,
    mut call: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut pause = Duration::from_millis(100);
    loop {
        match call() {
            Err(error) if error.code == SOURCE_BUSY => {
                if give_up()? {
                    return Err(error);
                }
                std::thread::sleep(pause);
                if give_up()? {
                    return Err(error);
                }
                pause = (pause * 2).min(Duration::from_secs(2));
            }
            settled => return settled,
        }
    }
}

/// Holds back every removal of `source` in this process, as a running one does.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn test_removal_turn(source: &Path) -> Arc<Mutex<()>> {
    removal_turn(source)
}

/// The scans of one source that wait for their turn in this process.
fn waiting_scans(source: &Path) -> Arc<AtomicUsize> {
    static SCANS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<AtomicUsize>>>> = OnceLock::new();
    let mut scans = SCANS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    Arc::clone(scans.entry(source.to_owned()).or_default())
}

/// One scan counted in [`waiting_scans`] until it is dropped.
struct WaitingScan<'a>(&'a AtomicUsize);

impl<'a> WaitingScan<'a> {
    fn new(scans: &'a AtomicUsize) -> Self {
        scans.fetch_add(1, Ordering::SeqCst);
        Self(scans)
    }
}

impl Drop for WaitingScan<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Waits at most `limit` behind another removal, and while `yields` says that
/// others go first, then reports it busy, for [`queued`] to repeat.
fn take_turn(
    turn: &Mutex<()>,
    limit: Duration,
    yields: impl Fn() -> bool,
) -> Result<MutexGuard<'_, ()>> {
    let deadline = Instant::now() + limit;
    let mut pause = Duration::from_millis(10);
    loop {
        if !yields() {
            match turn.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => {}
            }
        }
        if Instant::now() >= deadline {
            return Err(Error::new(
                SOURCE_BUSY,
                "another Gate removal of this main worktree is running; retry after it finishes",
            ));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(250));
    }
}

/// Waits for `source`'s `turn`. A deletion can take minutes and a removal is
/// recorded only after its scan, whose caller has a limit, so waiting scans go
/// before deletions.
fn queue_turn<'a>(turn: &'a Mutex<()>, source: &Path, deletes: bool) -> Result<MutexGuard<'a, ()>> {
    let scans = waiting_scans(source);
    if deletes {
        // Reports busy soon, so that a removal cancelled while it queues never
        // starts deleting when its turn comes.
        take_turn(turn, Duration::from_secs(1), || {
            scans.load(Ordering::SeqCst) > 0
        })
    } else {
        let _waiting = WaitingScan::new(&scans);
        take_turn(turn, Duration::from_secs(20), || false)
    }
}

fn removal_report(
    intent: &Intent,
    confirm: Option<&str>,
    discard_changes: bool,
) -> Result<Removal> {
    if intent.parent.is_none() {
        return Err(Error::new(
            "checkout_borrowed",
            "an attached Gate worktree remains user-owned",
        ));
    }
    storage::verify(&intent.source)?;
    let destination = intent.destination.to_string_lossy();
    let mut args = vec!["worktree", "remove", destination.as_ref()];
    if discard_changes {
        args.push("--discard-changes");
    }
    if let Some(digest) = confirm {
        args.extend(["--confirm", digest]);
    }
    let turn = removal_turn(&intent.source.path);
    let _turn = queue_turn(&turn, &intent.source.path, confirm.is_some())?;
    let data = match process::json(
        &intent.executable,
        &intent.source.path,
        &args,
        None,
        process::DEADLINE,
    ) {
        Ok(data) => data,
        Err(error) => return refused_removal(intent, confirm, discard_changes, error),
    };
    if discard_changes {
        validate_discard_report(&data)?;
    }
    if data["location"].as_str() != intent.destination.to_str()
        || data["source"].as_str() != intent.source.path.to_str()
        || data["branch"].as_str() != intent.branch.as_deref()
    {
        return Err(Error::new(
            "gate_changed",
            "Gate removal report names a different worktree",
        ));
    }
    let digest = data["digest"]
        .as_str()
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| Error::new("gate_protocol", "Gate removal inventory digest is missing"))?
        .to_owned();
    if confirm.is_some_and(|expected| expected != digest) {
        return Err(Error::new(
            "checkout_changed",
            "Gate worktree inventory changed",
        ));
    }
    let removed = data["removed"]
        .as_bool()
        .ok_or_else(|| Error::new("gate_protocol", "Gate removal outcome is missing"))?;
    if data["confirmation_required"] != !removed {
        return Err(Error::new(
            "gate_protocol",
            "Gate removal confirmation state is inconsistent",
        ));
    }
    let heads = serde_json::from_value(data["heads"].clone())
        .map_err(|_| Error::new("gate_protocol", "Gate removal heads are missing"))?;
    // Gate lists unassigned paths only for an unbound creation's verified
    // inventory; ordinary removals omit both fields.
    let unassigned: Vec<String> = match data.get("unassigned") {
        None => Vec::new(),
        Some(listed) => serde_json::from_value(listed.clone()).map_err(|_| {
            Error::new("gate_protocol", "Gate removal unassigned paths are invalid")
        })?,
    };
    if unassigned.len() > 64 {
        return Err(Error::new(
            "gate_output_limit",
            "Gate removal listed more than 64 unassigned paths",
        ));
    }
    let unassigned_count = match data.get("unassigned_count") {
        None if data.get("unassigned").is_none() => 0,
        count => count
            .and_then(Value::as_u64)
            .ok_or_else(|| Error::new("gate_protocol", "Gate removal path count is missing"))?,
    };
    if unassigned_count < unassigned.len() as u64 {
        return Err(Error::new(
            "gate_protocol",
            "Gate removal path count is inconsistent",
        ));
    }
    Ok(Removal {
        report: data.clone(),
        digest,
        heads,
        removed,
        unassigned,
        unassigned_count,
        changes: data["changes"].clone(),
        unregistered: false,
    })
}

/// A Gate removal call that failed. A checkout Gate already removed, possibly
/// under a path it recorded differently, is refused as unknown; its absence and
/// Gate's public list, not the refusal's wording, establish that nothing remains.
/// When that check itself fails, Gate's refusal is what the user acts on.
fn refused_removal(
    intent: &Intent,
    confirm: Option<&str>,
    discard_changes: bool,
    error: Error,
) -> Result<Removal> {
    if error.code == "gate_refused" && matches!(unregistered(intent), Ok(true)) {
        let removal = Removal::unregistered(intent, discard_changes)?;
        if confirm.is_none_or(|expected| expected == removal.digest) {
            return Ok(removal);
        }
        return Err(error);
    }
    Err(
        if discard_changes
            && error.message.contains("--discard-changes")
            && (error.message.contains("unexpected argument")
                || error.message.contains("unrecognized"))
        {
            Error::new(
                "gate_capability",
                "installed Gate lacks --discard-changes; update Gate before disposing of uncommitted work",
            )
        } else {
            error
        },
    )
}

fn validate_discard_report(data: &Value) -> Result<()> {
    if data["discard_changes"] != true || !data["changes"].is_object() {
        return Err(Error::new(
            "gate_capability",
            "Gate did not report confirmed discard support; update Gate before disposing of uncommitted work",
        ));
    }
    let summary = &data["changes"];
    let valid = summary["examples"].as_array().is_some_and(|examples| {
        examples.len() <= 64
            && summary["count"]
                .as_u64()
                .is_some_and(|count| count >= examples.len() as u64)
            && examples
                .iter()
                .all(|entry| entry["path"].is_string() && entry["status"].is_string())
    });
    if !valid {
        return Err(Error::new(
            "gate_protocol",
            "Gate discard change summary is missing or exceeds its public bounds",
        ));
    }
    Ok(())
}

pub fn removal_plan(
    intent: &Intent,
    receipt: &Receipt,
    _copied: &[String],
    discard_changes: bool,
) -> Result<Removal> {
    if std::fs::symlink_metadata(&receipt.location.path).is_ok() {
        storage::verify(&receipt.location)?;
    }
    let removal = removal_report(intent, None, discard_changes)?;
    if removal.unregistered {
        return Ok(removal);
    }
    let refreshed;
    let receipt = if removal.heads.keys().collect::<BTreeSet<_>>()
        == receipt.repositories.iter().collect::<BTreeSet<_>>()
    {
        receipt
    } else {
        refreshed = reconcile_removal(receipt, &removal)?;
        &refreshed
    };
    if removal.heads.keys().collect::<BTreeSet<_>>()
        != receipt.repositories.iter().collect::<BTreeSet<_>>()
    {
        return Err(Error::new(
            "gate_changed",
            "Gate removal repository set differs from the recorded worktree",
        ));
    }
    Ok(removal)
}

/// Missing checkouts retain source authority in Gate's public removal report.
pub fn refresh_removal(
    intent: &Intent,
    receipt: &Receipt,
    discard_changes: bool,
) -> Result<Receipt> {
    reconcile_removal(receipt, &removal_report(intent, None, discard_changes)?)
}

fn reconcile_removal(receipt: &Receipt, removal: &Removal) -> Result<Receipt> {
    // Nothing remains to rebind; the accepted receipt stays authoritative.
    if removal.unregistered {
        return Ok(receipt.clone());
    }
    if removal.report["repository_details"].is_object() {
        return continuity::reconcile(receipt, &removal.report);
    }
    if receipt.location.path.try_exists()? {
        return refresh(receipt);
    }
    Err(Error::new(
        "gate_capability",
        "Installed Gate lacks public source entries in its removal report; update Gate, then retry Hub cleanup of the missing checkout",
    ))
}

/// Read retained provider completion, including an externally selected discard.
pub fn completed_removal(intent: &Intent, receipt: &Receipt) -> Result<bool> {
    let plan = match removal_plan(intent, receipt, &[], false) {
        Err(error) if error.code == "gate_refused" => {
            // A retained removal may use either discard selection. Try both
            // read-only previews without depending on provider error wording;
            // only a validated success establishes completion and identity.
            removal_plan(intent, receipt, &[], true)?
        }
        other => other?,
    };
    Ok(plan.removed)
}

/// Gate lists pending native worktrees as well as ready ones. A reservation
/// that has not reached Gate owns no native resources and can be retired locally.
pub fn preparation_removal(
    intent: &Intent,
    confirm: Option<&str>,
    discard_changes: bool,
) -> Result<Removal> {
    storage::verify(&intent.source)?;
    if find(intent, &intent.source.path)?.is_none() && !intent.destination.try_exists()? {
        let digest = canonic_hub_foundation::hash::digest(
            &serde_json::to_vec(&(
                &intent.source,
                &intent.destination,
                &intent.branch,
                &intent.repo_from,
                discard_changes,
            ))
            .map_err(|_| {
                Error::new("state_encoding", "cannot encode empty worktree reservation")
            })?,
        );
        if confirm.is_some_and(|expected| expected != digest) {
            // Gate may have finished native cleanup before Hub checkpointed
            // success. Its retained removal journal owns that confirmed digest;
            // absence from the live list does not turn it into an unused intent.
            return removal_report(intent, confirm, discard_changes);
        }
        return Ok(Removal {
            report: Value::Null,
            digest,
            heads: BTreeMap::new(),
            removed: true,
            unassigned: Vec::new(),
            unassigned_count: 0,
            changes: serde_json::json!({"count":0,"examples":[]}),
            unregistered: false,
        });
    }
    removal_report(intent, confirm, discard_changes)
}

/// Runs the confirmed removal. Gate completes it once the registrations are
/// gone; the folder a process still running in it kept writing to is returned
/// as `remaining` for the user to delete, not treated as a failure.
pub fn remove(
    intent: &Intent,
    _receipt: &Receipt,
    digest: &str,
    _copied: &[String],
    discard_changes: bool,
) -> Result<Option<Value>> {
    let report = removal_report(intent, Some(digest), discard_changes)?;
    if !report.removed {
        return Err(Error::new(
            "checkout_ambiguous",
            "Gate has not completed worktree removal",
        ));
    }
    Ok(report.remaining())
}

pub fn removed(
    intent: &Intent,
    _receipt: &Receipt,
    digest: &str,
    _copied: &[String],
    discard_changes: bool,
) -> Result<bool> {
    let report = removal_report(intent, None, discard_changes)?;
    if report.digest != digest {
        return Err(Error::new(
            "checkout_changed",
            "Gate worktree inventory changed",
        ));
    }
    Ok(report.removed)
}

impl Removal {
    /// The folder Gate could not delete, from a completed removal's report.
    #[must_use]
    pub fn remaining(&self) -> Option<Value> {
        Some(self.report["remaining"].clone()).filter(Value::is_object)
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, SOURCE_BUSY, WaitingScan, queued, removal_turn, take_turn, waiting_scans};
    use std::{path::Path, sync::atomic::Ordering, time::Duration};

    #[test]
    fn removals_of_one_source_take_turns_while_other_sources_proceed() {
        let source = Path::new("/acme/turns/main");
        let held = removal_turn(source);
        let _held = held.lock().unwrap();
        assert!(removal_turn(source).try_lock().is_err());
        assert!(
            removal_turn(Path::new("/acme/turns/other"))
                .try_lock()
                .is_ok()
        );
    }

    #[test]
    fn a_call_behind_a_running_removal_reports_busy_at_its_limit() {
        let turn = removal_turn(Path::new("/acme/turns/limit"));
        let held = turn.lock().unwrap();
        let error = take_turn(&turn, Duration::ZERO, || false).unwrap_err();
        assert_eq!(error.code, "gate_source_busy");
        drop(held);
        assert!(take_turn(&turn, Duration::ZERO, || false).is_ok());
    }

    #[test]
    fn a_deletion_lets_the_waiting_scans_of_its_source_go_first() {
        let source = Path::new("/acme/turns/scans");
        let turn = removal_turn(source);
        let scans = waiting_scans(source);
        let delete = || take_turn(&turn, Duration::ZERO, || scans.load(Ordering::SeqCst) > 0);
        let waiting = WaitingScan::new(&scans);
        assert_eq!(delete().unwrap_err().code, SOURCE_BUSY);
        assert!(take_turn(&turn, Duration::ZERO, || false).is_ok());
        assert_eq!(
            waiting_scans(Path::new("/acme/turns/unrelated")).load(Ordering::SeqCst),
            0
        );
        drop(waiting);
        assert!(delete().is_ok());
    }

    #[test]
    fn a_busy_call_repeats_until_it_settles_or_the_caller_gives_up() {
        let busy = || Error::new(SOURCE_BUSY, "busy");
        let mut calls = 0;
        let settled = queued(
            || Ok(false),
            || {
                calls += 1;
                if calls < 3 { Err(busy()) } else { Ok(calls) }
            },
        );
        assert_eq!(settled.unwrap(), 3);

        let given_up = queued(|| Ok(true), || Err::<(), _>(busy()));
        assert_eq!(given_up.unwrap_err().code, SOURCE_BUSY);

        // Giving up during the pause is seen before the source is tried again.
        let (mut checks, mut calls) = (0, 0);
        let paused = queued(
            || {
                checks += 1;
                Ok(checks == 2)
            },
            || {
                calls += 1;
                if calls == 1 { Err(busy()) } else { Ok(()) }
            },
        );
        assert_eq!(paused.unwrap_err().code, SOURCE_BUSY);
        assert_eq!(calls, 1);

        // Any other failure is the call's outcome, never a reason to wait.
        let refused = queued(
            || panic!("only a busy source waits"),
            || Err::<(), _>(Error::new("gate_refused", "dirty")),
        );
        assert_eq!(refused.unwrap_err().code, "gate_refused");
    }
}
