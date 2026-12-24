//! A private, replace-on-commit snapshot for one supervised group.
use super::{Task, Tasks, error, nonce};
use crate::{
    relay::{Error, Result},
    storage,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
struct Header {
    schema: u64,
}

fn schema(tasks: &Tasks) -> u64 {
    if tasks.live.values().any(|task| task.observe_only) {
        4
    } else if tasks
        .live
        .values()
        .any(|t| t.inbox.unread_attempt().is_some())
    {
        3
    } else if tasks.live.values().any(|t| t.inbox.tracks_starts()) {
        2
    } else {
        1
    }
}

// Ordered pairs keep duplicate IDs visible to the reader. Persist parent
// pointers only. Rebuild all child links and inbox accounting on load.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot<T> {
    schema: u64,
    scope: String,
    revision: u64,
    next: u64,
    live: T,
}

fn invalid() -> Error {
    error("agent_snapshot", "Invalid task snapshot or group")
}

fn unavailable() -> Error {
    error(
        "agent_store",
        "Task snapshot changed or unavailable. Reopen and reconcile",
    )
}

fn scope(path: &Path, group: &str) -> Result<String> {
    if !path.is_absolute()
        || path.file_name().is_none()
        || path.components().any(|c| c == Component::ParentDir)
        || group.trim().is_empty()
    {
        return Err(invalid());
    }
    storage::safe(path).map_err(|_| unavailable())?;
    let mut digest = Sha256::new();
    digest.update(storage::identity(path));
    digest.update(group);
    Ok(storage::hex(&digest.finalize()))
}

fn restore(next: u64, records: Vec<(u64, Task)>) -> Result<Tasks> {
    let mut live = BTreeMap::<u64, Task>::new();
    let mut seen = BTreeSet::new();
    let mut receipts = BTreeSet::new();
    for (id, mut task) in records {
        if id > next
            || !seen.insert(id)
            || !task.binding.complete()
            || live.last_key_value().is_some_and(|(&last, _)| last >= id)
        {
            return Err(invalid());
        }
        match (id, task.parent) {
            (0, None) if !task.observe_only => {}
            (_, Some(parent)) => {
                let owner = live.get_mut(&parent).ok_or_else(invalid)?;
                if !task.grants.is_subset(&owner.grants) || (owner.stopping && !task.stopping) {
                    return Err(invalid());
                }
                owner.children.insert(id);
            }
            _ => return Err(invalid()),
        }
        task.inbox
            .restore(|child| child > id && child <= next && seen.insert(child))
            .map_err(|_| invalid())?;
        if let Some(attempt) = task.inbox.unread_attempt()
            && task
                .turn()
                .is_none_or(|turn| turn.waiting() || turn.key() != attempt)
        {
            return Err(invalid());
        }
        for key in [
            task.turn().map(super::TaskTurn::key),
            task.inbox.receipt_key(),
        ]
        .into_iter()
        .flatten()
        {
            if !receipts.insert(key) {
                return Err(invalid());
            }
        }
        live.insert(id, task);
    }
    Ok(Tasks {
        next,
        live,
        transaction: None,
    })
}

/// A private file for one group under a trusted, host-controlled directory.
/// Use a unique group name and path. Store only authorized result text and
/// opaque resource identifiers. Retention and authorization belong to the host.
pub struct TaskStore {
    path: PathBuf,
    scope: String,
    revision: u64,
    previous: String,
    tasks: Tasks,
}

impl TaskStore {
    /// Publish an admitted tree to a new file. Use an absolute, link-free path.
    ///
    /// # Errors
    /// Rejects existing files, invalid bindings and publication failures.
    pub fn create(path: PathBuf, group: &str, tasks: Tasks) -> Result<Self> {
        let mut store = Self {
            scope: scope(&path, group)?,
            path,
            revision: 0,
            previous: String::new(),
            tasks,
        };
        store.previous = store.publish(&store.tasks, 0, None)?;
        Ok(store)
    }

    /// Rebuild the group only if the host still authorizes every live task.
    /// The callback should check the exact binding, grants and parent.
    /// Never infer process death, acceptance or retry eligibility from a file.
    ///
    /// # Errors
    /// Refuses mismatched, unavailable, malformed or unsupported snapshots
    /// and revoked tasks. Does not write or launch anything.
    pub fn open(
        path: PathBuf,
        group: &str,
        mut authorize: impl FnMut(u64, &Task) -> bool,
    ) -> Result<Self> {
        let scope = scope(&path, group)?;
        let previous = storage::read(&path)
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        let header: Header = serde_json::from_str(&previous).map_err(|_| invalid())?;
        if !matches!(header.schema, 1..=4) {
            return Err(error(
                "agent_snapshot_version",
                "Unsupported task snapshot version. Open with a compatible Agent Kit release",
            ));
        }
        let snapshot: Snapshot<Vec<(u64, Task)>> =
            serde_json::from_str(&previous).map_err(|_| invalid())?;
        if snapshot.scope != scope {
            return Err(invalid());
        }
        let tasks = restore(snapshot.next, snapshot.live)?;
        if snapshot.schema != schema(&tasks) {
            return Err(invalid());
        }
        if !tasks.live.iter().all(|(&id, task)| authorize(id, task)) {
            return Err(error("agent_permission", "Task group authorization denied"));
        }
        Ok(Self {
            path,
            scope,
            revision: snapshot.revision,
            previous,
            tasks,
        })
    }

    /// Last committed view for this handle. Other supervisors can advance it.
    #[must_use]
    pub fn tasks(&self) -> &Tasks {
        &self.tasks
    }

    /// Commit a pure change against this exact snapshot. Perform effects
    /// only after success. In particular, claim a batch here and read the
    /// committed prefix through `Task::offered` before sending it.
    ///
    /// # Errors
    /// Returns the callback error or refuses a stale writer, a replacement
    /// tree or a failed publication. Reopen after storage errors, including
    /// uncertain failures flushing the directory after publication.
    pub fn update<T>(&mut self, change: impl FnOnce(&mut Tasks) -> Result<T>) -> Result<T> {
        let revision = self.revision.checked_add(1).ok_or_else(invalid)?;
        let transaction = nonce()?;
        let mut tasks = Tasks {
            next: self.tasks.next,
            live: self.tasks.live.clone(),
            transaction: Some(transaction),
        };
        let result = change(&mut tasks)?;
        if tasks.transaction.take() != Some(transaction) {
            return Err(invalid());
        }
        self.previous = self.publish(&tasks, revision, Some(&self.previous))?;
        self.revision = revision;
        self.tasks = tasks;
        Ok(result)
    }

    fn publish(&self, tasks: &Tasks, revision: u64, expected: Option<&str>) -> Result<String> {
        if tasks.live.values().any(|task| !task.binding.complete()) {
            return Err(invalid());
        }
        let snapshot = Snapshot {
            schema: schema(tasks),
            scope: self.scope.clone(),
            revision,
            next: tasks.next,
            live: tasks.live.iter().collect::<Vec<_>>(),
        };
        let bytes = serde_json::to_string(&snapshot).map_err(|_| invalid())?;
        if bytes.len() as u64 > storage::LIMIT {
            return Err(error("agent_snapshot_size", "Task snapshot exceeds 16 MiB"));
        }
        let root = self.path.parent().ok_or_else(invalid)?;
        let _guard =
            storage::lock(root, &storage::identity(&self.path)).map_err(|_| unavailable())?;
        storage::write(&self.path, &bytes, true, expected).map_err(|_| unavailable())?;
        Ok(bytes)
    }
}
