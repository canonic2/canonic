//! Bounded durable outcomes of workspace removals that forgot their records.
//!
//! Forgetting deletes a workspace and its operations from the registry, so a
//! caller following `operation_show` after the manager exits or restarts would
//! otherwise see `operation_missing`. Keeping the newest [`FORGET_OUTCOMES`]
//! terminal views in root-bound project state (`removal-forgets.json`) lets
//! both live and offline `operation_show` (and request-ID retries) report the
//! final outcome without re-expanding the registry or holding a manager alive.

use crate::workspaces::{
    model::{CleanupSelection, Error, Registry, Result, valid_id},
    project, storage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Finished forgets whose last view Hub retains for later polls.
pub(crate) const FORGET_OUTCOMES: usize = 64;

/// Project-state sidecar holding the bounded retained outcomes.
pub(crate) const FILE: &str = "removal-forgets.json";

/// Aggregate byte bound for [`FILE`].
pub(crate) const MAX_BYTES: usize = 2 * 1024 * 1024;

const VERSION: u32 = 1;

/// A removal that forgets its workspace record, as the manager tracks it.
#[derive(Debug, Clone)]
pub(crate) struct Forget {
    pub(crate) operation: String,
    /// Monotonic attempt ID for the cleanup worker that owns this entry, so a
    /// late failure from an earlier attempt cannot clear a retry's mark.
    pub(crate) attempt: u64,
    /// The confirmed selection, which a retried request must repeat.
    pub(crate) selection: CleanupSelection,
    /// The view taken just before the forget, which outlives the operation's
    /// registry record; with `forgotten` or `forget_error` once `done`.
    pub(crate) view: Option<Value>,
    pub(crate) done: bool,
    /// Set while `forget_workspace` is about to commit or in flight, so a
    /// crash after the registry deletes the workspace still recovers an
    /// outcome instead of `operation_missing`.
    pub(crate) pending: bool,
}

/// Manager-owned collection of live and retained forgotten-removal outcomes.
#[derive(Debug, Default)]
pub(crate) struct Forgets {
    entries: Vec<Forget>,
    /// True when an existing file on disk could not be read or belonged to an
    /// unrecognized version/root; never overwrite preserved bytes.
    preserve_existing: bool,
}

/// One persisted outcome returned by offline inspection.
pub(crate) struct Lookup {
    pub(crate) view: Value,
    pub(crate) pending: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    operation: String,
    selection: CleanupSelection,
    view: Value,
    /// Portable path of the workspace checkout (sibling or project-relative),
    /// paired with `storage::freeze`/`thaw` so no absolute sibling path stays
    /// on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    root_id: String,
    entries: Vec<Entry>,
}

impl Forgets {
    /// Loads persisted outcomes for `root` bound to `root_id`, reconciling any
    /// pre-forget checkpoint against `state`. Malformed or unrecognized files
    /// are preserved untouched without blocking startup or work.
    pub(crate) fn load(root: &Path, root_id: &str, state: &Registry, warn: bool) -> Self {
        match read_entries(root, root_id) {
            Ok(entries) => {
                let mut loaded = Vec::with_capacity(entries.len());
                for mut entry in entries {
                    if entry.pending {
                        // Pre-forget checkpoint: if the registry still has the
                        // operation, forget never committed; otherwise it did.
                        if state.operations.contains_key(&entry.operation) {
                            continue;
                        }
                        if entry.view.get("forgotten").is_none() {
                            entry.view["forgotten"] = json!({"forgotten": true});
                        }
                    }
                    loaded.push(Forget {
                        operation: entry.operation,
                        attempt: 0,
                        selection: entry.selection,
                        view: Some(entry.view),
                        done: true,
                        pending: false,
                    });
                }
                Self {
                    entries: loaded,
                    preserve_existing: false,
                }
            }
            Err(error) => {
                if warn {
                    eprintln!(
                        "hub manager: forgotten removal outcomes unavailable; original bytes preserved: {error}"
                    );
                }
                Self {
                    entries: Vec::new(),
                    preserve_existing: true,
                }
            }
        }
    }

    pub(crate) fn find(&self, operation: &str) -> Option<Forget> {
        self.entries
            .iter()
            .find(|forget| forget.operation == operation)
            .cloned()
    }

    pub(crate) fn upsert(&mut self, forget: Forget) {
        self.entries
            .retain(|kept| kept.operation != forget.operation);
        self.entries.push(forget);
        while self.entries.iter().filter(|forget| forget.done).count() > FORGET_OUTCOMES {
            let Some(oldest) = self.entries.iter().position(|forget| forget.done) else {
                break;
            };
            self.entries.remove(oldest);
        }
    }

    /// Removes `operation` only if it still belongs to `attempt`, so an exiting
    /// earlier attempt cannot clear a retry's forget mark.
    pub(crate) fn remove_attempt(&mut self, operation: &str, attempt: u64) {
        self.entries
            .retain(|forget| forget.operation != operation || forget.attempt != attempt);
    }

    /// Attaches a non-fatal persistence failure to `operation`'s in-memory view
    /// before releasing the forgets lock, so waiting callers never observe
    /// completion without knowing persistence failed.
    pub(crate) fn mark_not_persisted(&mut self, operation: &str, error: &Error) {
        if let Some(forget) = self
            .entries
            .iter_mut()
            .find(|forget| forget.operation == operation)
            && let Some(view) = forget.view.as_mut()
        {
            view["outcome_not_persisted"] = json!({"code":error.code,"message":error.message});
        }
    }

    /// Persists finalized outcomes and active pre-forget checkpoints through
    /// the current unfenced writer, freezing project and sibling checkout paths
    /// for portability and trimming older entries to stay within
    /// [`FORGET_OUTCOMES`] and [`MAX_BYTES`]. Never drops the newest entry or
    /// overwrites preserved unreadable/future bytes.
    pub(crate) fn save(&self, store: &storage::Store) -> Result<()> {
        if self.preserve_existing {
            return Err(Error::new(
                "removal_forgets",
                "existing removal-forgets.json was preserved and not overwritten",
            ));
        }
        let project_root = project::root_of(&store.root);
        let mut entries: Vec<Entry> = self
            .entries
            .iter()
            .filter(|forget| (forget.done || forget.pending) && valid_id(&forget.operation))
            .filter_map(|forget| {
                let mut view = forget.view.clone()?;
                let checkout = freeze_view(&mut view, project_root);
                Some(Entry {
                    operation: forget.operation.clone(),
                    selection: forget.selection.clone(),
                    view,
                    checkout,
                    pending: forget.pending && !forget.done,
                })
            })
            .collect();
        if entries.len() > FORGET_OUTCOMES {
            entries.drain(..entries.len() - FORGET_OUTCOMES);
        }
        let mut record = Record {
            version: VERSION,
            root_id: store.root_id.clone(),
            entries,
        };
        let mut bytes = storage::encode(&record)?;
        while bytes.len() > MAX_BYTES && record.entries.len() > 1 {
            record.entries.remove(0);
            bytes = storage::encode(&record)?;
        }
        if bytes.len() > MAX_BYTES {
            return Err(Error::new(
                "removal_forgets",
                "forgotten removal outcome exceeds the retained sidecar capacity",
            ));
        }
        store.removal_forgets(&bytes)
    }
}

/// Looks up one persisted removal outcome offline by operation ID.
pub(crate) fn lookup(root: &Path, operation: &str) -> Option<Lookup> {
    if !valid_id(operation) {
        return None;
    }
    let root_id = storage::root_id(root).ok()?;
    read_entries(root, &root_id)
        .ok()?
        .into_iter()
        .find(|entry| entry.operation == operation)
        .map(|entry| Lookup {
            view: entry.view,
            pending: entry.pending,
        })
}

fn freeze_view(view: &mut Value, project_root: &Path) -> Option<PathBuf> {
    let checkout = view["workspace"]["checkout"]
        .as_str()
        .or_else(|| view["workspace"]["checkout"]["path"].as_str())
        .or_else(|| view["operation"]["arguments"]["checkout"]["path"].as_str())
        .map(PathBuf::from);
    // A non-Unicode project path keeps its absolute paths, matching
    // portability::stored.
    if storage::freeze(view, project_root, checkout.as_deref()).is_err() {
        return None;
    }
    view.as_object_mut()
        .and_then(|object| object.remove("checkout"))
        .and_then(|entry| entry["path"].as_str().map(PathBuf::from))
}

fn thaw_view(entry: &mut Entry, project_root: &Path) -> Result<()> {
    let injected = entry.checkout.is_some();
    if let Some(checkout) = &entry.checkout {
        entry.view["checkout"] = json!({"path": checkout});
    }
    storage::thaw(&mut entry.view, project_root)?;
    if injected && let Some(object) = entry.view.as_object_mut() {
        object.remove("checkout");
    }
    Ok(())
}

fn read_entries(root: &Path, root_id: &str) -> Result<Vec<Entry>> {
    let path = root.join(FILE);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io("inspect", &path, &error)),
        Ok(metadata) if metadata.len() > MAX_BYTES as u64 => {
            return Err(Error::new(
                "removal_forgets",
                "retained forgotten removal outcomes exceed capacity",
            ));
        }
        Ok(_) => {}
    }
    let mut record: Record = storage::decode(&storage::read(&path)?)?;
    if record.version != VERSION
        || record.root_id != root_id
        || record.entries.len() > FORGET_OUTCOMES
        || record
            .entries
            .iter()
            .any(|entry| !valid_id(&entry.operation) || !entry.view.is_object())
    {
        return Err(Error::new(
            "removal_forgets",
            "retained forgotten removal outcomes have incompatible identity or schema",
        ));
    }
    let project_root = project::root_of(root);
    for entry in &mut record.entries {
        thaw_view(entry, project_root)?;
    }
    Ok(record.entries)
}
