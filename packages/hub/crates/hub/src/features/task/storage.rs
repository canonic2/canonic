//! Digest-addressed bodies published by the existing workspace registry writer.

use super::{model::Document, mutation::digest};
use crate::workspaces::{
    Error, Result,
    model::{Registry, Workspace},
    storage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    /// Verified agent host-thread keys to their agent IDs, unique project-wide.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) bindings: std::collections::BTreeMap<String, String>,
    /// The retained agent operations, so `operation show` finds their workspace.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub(crate) agent_operations: std::collections::BTreeSet<String>,
    pub(crate) directory: crate::workspaces::model::Binding,
    pub(crate) revision: u64,
    pub(crate) digest: String,
    pub(crate) previous: Option<String>,
    pub(crate) summary: Value,
}

impl Reference {
    pub(crate) fn valid(&self) -> bool {
        let valid = |digest: &str| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        self.bindings
            .iter()
            .all(|(key, id)| valid(key) && crate::workspaces::model::valid_id(id))
            && self
                .agent_operations
                .iter()
                .all(|id| crate::workspaces::model::valid_id(id))
            && valid(&self.digest)
            && self.previous.as_deref().is_none_or(valid)
            && self.summary["revision"].as_u64() == Some(self.revision)
            && self.summary.is_object()
    }
}

pub(crate) fn summary(state: &Registry, workspace_id: &str) -> Value {
    state.planning.get(workspace_id).map_or_else(
        || super::summary(&Document::default()),
        |reference| {
            let mut summary = reference.summary.clone();
            // Summaries saved with earlier tasks carry a work status.
            if let Some(fields) = summary.as_object_mut() {
                fields.remove("work_status");
            }
            summary
        },
    )
}

pub(crate) fn selected<'a>(state: &'a Registry, selector: &str) -> Result<&'a Workspace> {
    let workspaces: Vec<_> = state
        .workspaces
        .values()
        .filter(|workspace| {
            (workspace.removal.is_none() || workspace.id == selector)
                && state.selects(workspace, selector)
        })
        .collect();
    if workspaces.len() != 1 {
        return Err(Error::new(
            "workspace_selection",
            "select one unambiguous registered workspace; removed workspaces require their exact ID",
        ));
    }
    Ok(workspaces[0])
}

pub(crate) fn load(root: &Path, state: &Registry, workspace: &Workspace) -> Result<Document> {
    load_reference(root, state.planning.get(&workspace.id), workspace)
}

/// Loads one captured immutable reference without retaining the registry lock.
pub(crate) fn load_reference(
    root: &Path,
    reference: Option<&Reference>,
    workspace: &Workspace,
) -> Result<Document> {
    let Some(reference) = reference else {
        return Ok(Document {
            workspace_id: workspace.id.clone(),
            ..Document::default()
        });
    };
    let directory = root
        .canonicalize()?
        .join("workspace-content")
        .join(&workspace.id);
    if reference.directory.path != directory {
        return Err(Error::new(
            "corrupt_state",
            "task directory does not match its workspace",
        ));
    }
    // Immutable bodies remain readable beneath the observed private root when
    // containment and content digests validate. Writes retain strict receipts.
    storage::private_directory(&root.join("workspace-content"))?;
    storage::private_directory(&directory)?;
    let path = directory.join(format!("{}.json", reference.digest));
    let bytes = storage::read(&path)?;
    if bytes.len() > 512 * 1024 {
        return Err(Error::new(
            "corrupt_state",
            "committed task exceeds its byte bound",
        ));
    }
    // Each refusal names the check that failed, the file and both values, so
    // the damage can be told apart from a writer or reader mismatch.
    let mismatch = |check: &str, expected: Value, found: Value| {
        let mut error = Error::new(
            "corrupt_state",
            format!(
                "committed task {check} differs: the registry expects {expected}, {} holds {found}; preserve files for inspection",
                path.display()
            ),
        );
        error.context.insert("check".into(), check.into());
        error.context.insert("path".into(), json!(path));
        error.context.insert("expected".into(), expected);
        error.context.insert("found".into(), found);
        error
    };
    // Hub publishes each body as its canonical encoding, so the digest of the
    // stored bytes is the digest of the document it holds.
    let digest = crate::interface::hash::digest(&bytes);
    if digest != reference.digest {
        return Err(mismatch("digest", json!(reference.digest), json!(digest)));
    }
    let mut body: Value = storage::decode(&bytes)?;
    if let Some(fields) = body.as_object_mut() {
        // Earlier bodies carried a task work status; drop it on read.
        for key in ["work_status", "result", "reason", "completed_at"] {
            fields.remove(key);
        }
        // Their retry outcomes hold the summary those builds returned. A retry
        // replays its outcome verbatim, so without this it would return the
        // work status again.
        for retry in fields
            .get_mut("retries")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(summary) = retry
                .pointer_mut("/outcome/summary")
                .and_then(Value::as_object_mut)
            {
                summary.remove("work_status");
            }
        }
    }
    let mut doc: Document = serde_json::from_value(body).map_err(|_| {
        Error::new(
            "corrupt_state",
            "invalid or unsupported private record; preserve files for inspection",
        )
    })?;
    if doc.workspace_id != workspace.id {
        return Err(mismatch(
            "workspace ID",
            json!(workspace.id),
            json!(doc.workspace_id),
        ));
    }
    if doc.revision != reference.revision {
        return Err(mismatch(
            "revision",
            json!(reference.revision),
            json!(doc.revision),
        ));
    }
    super::validation::validate(&doc)
        .map_err(|_| Error::new("corrupt_state", "committed task violates its contract"))?;
    // Verify the original body before removing legacy message data.
    for message in &mut doc.messages {
        if message.direction == super::model::Direction::ToAgent {
            message.digest = None;
        }
    }
    doc.history.retain(
        |entry| !matches!(entry.changes.as_slice(), [change] if change.op == "agent_message_add"),
    );
    resolve_agents(root, &mut doc);
    Ok(doc)
}

/// The task body stores each agent's checkout relative to the project, so
/// moving or copying the project with its checkouts keeps agents verified.
fn stored_agents(root: &Path, doc: &Document) -> Document {
    let project = crate::workspaces::project::root_of(root);
    let mut stored = doc.clone();
    for agent in stored.agents.values_mut() {
        agent.checkout.stored();
        if agent.checkout.path.is_absolute() {
            agent.checkout.path = storage::portable(project, &agent.checkout.path);
        }
    }
    stored
}

/// Resolves stored agent checkouts against the current project.
fn resolve_agents(root: &Path, doc: &mut Document) {
    let project = crate::workspaces::project::root_of(root);
    for agent in doc.agents.values_mut() {
        if agent.checkout.path.is_relative() {
            agent.checkout.path = storage::join_relative(project, &agent.checkout.path);
        }
        agent.checkout.stored();
    }
}

pub(crate) fn prepare(
    root: &Path,
    doc: &Document,
    previous: Option<&Reference>,
) -> Result<Reference> {
    super::validation::validate(doc)?;
    let doc = &stored_agents(root, doc);
    let bytes = storage::encode(doc)?;
    if bytes.len() > 512 * 1024 {
        return Err(Error::new("task_capacity", "the task exceeds 512 KiB"));
    }
    storage::directory(&root.join("workspace-content"))?;
    let directory = root.join("workspace-content").join(&doc.workspace_id);
    if let Some(previous) = previous {
        storage::verify(&previous.directory)?;
    }
    storage::directory(&directory)?;
    let hash = digest(doc)?;
    let path = directory.join(format!("{hash}.json"));
    if path.exists() {
        if storage::read(&path)? != bytes {
            return Err(Error::new(
                "corrupt_state",
                "task digest path contains different bytes",
            ));
        }
    } else {
        storage::atomic(&path, &bytes)?;
    }
    Ok(Reference {
        bindings: {
            let mut bindings: std::collections::BTreeMap<_, _> = previous
                .into_iter()
                .flat_map(|r| r.bindings.iter())
                .filter(|(key, id)| {
                    doc.agents.get(*id).is_some_and(|a| {
                        a.verification != crate::features::agents::model::Verification::Verified
                            || crate::features::agents::state::key(
                                &a.kind,
                                &a.host_id,
                                &a.thread_id,
                            )
                            .as_ref()
                            .is_ok_and(|expected| expected == *key)
                    })
                })
                .map(|(key, id)| (key.clone(), id.clone()))
                .collect();
            bindings.extend(crate::features::agents::state::bindings(doc)?);
            bindings
        },
        agent_operations: doc.agent_operations.keys().cloned().collect(),
        directory: storage::binding(&directory)?,
        revision: doc.revision,
        digest: hash,
        previous: previous.map(|r| r.digest.clone()),
        summary: super::summary(doc),
    })
}

pub(crate) fn reclaim(root: &Path, workspace_id: &str, reference: &Reference) -> Result<()> {
    let directory = root.join("workspace-content").join(workspace_id);
    storage::verify(&reference.directory)?;
    let pinned = storage::pinned_bodies(root, workspace_id)?;
    for entry in std::fs::read_dir(&directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(hash) = name.strip_suffix(".json") else {
            continue;
        };
        if hash == reference.digest
            || reference.previous.as_deref() == Some(hash)
            || pinned.contains(hash)
        {
            continue;
        }
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && entry.file_type()?.is_file()
        {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
