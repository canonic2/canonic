//! Nonblocking, shared refresh admission. One private root per trust
//! boundary. The application resolves Git, runs work off the prompt path,
//! verifies results and decides when old generations can be retired.
use super::{Invalid, Remote};
use crate::storage;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// Optional native interval, measured from the last attempt including failure.
pub const DAILY: u64 = 86_400;

pub struct Cache {
    root: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    identity: String,
    attempted: u64,
    current: Option<Generation>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Generation {
    folder: String,
    revision: String,
}

pub struct Snapshot {
    pub path: PathBuf,
    pub revision: String,
}

pub struct Attempt<'a> {
    _lease: storage::Lock,
    remote: &'a Remote,
    state: PathBuf,
    attempted: u64,
    expected: String,
    folder: tempfile::TempDir,
}

fn valid(revision: &str) -> bool {
    !revision.trim().is_empty() && revision.len() <= 256 && !revision.chars().any(char::is_control)
}

fn read(file: &Path, identity: &str) -> Result<Option<(String, Record)>, Invalid> {
    let Some(raw) = storage::read(file).map_err(|_| Invalid)? else {
        return Ok(None);
    };
    let item: Record = serde_json::from_str(&raw).map_err(|_| Invalid)?;
    if item.identity != identity
        || item.current.as_ref().is_some_and(|g| {
            !g.folder.starts_with("generation-")
                || g.folder.len() > 96
                || !g
                    .folder
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || !valid(&g.revision)
        })
    {
        return Err(Invalid);
    }
    Ok(Some((raw, item)))
}

fn save(file: &Path, item: &Record, expected: Option<&str>) -> Result<String, Invalid> {
    let raw = serde_json::to_string(item).map_err(|_| Invalid)?;
    storage::write(file, &raw, true, expected).map_err(|_| Invalid)?;
    Ok(raw)
}

impl Cache {
    /// # Errors
    /// Refuses relative paths, traversal and unsafe ancestors.
    pub fn new(root: PathBuf) -> Result<Self, Invalid> {
        if !root.is_absolute() || root.components().any(|c| c == Component::ParentDir) {
            return Err(Invalid);
        }
        storage::safe(&root).map_err(|_| Invalid)?;
        Ok(Self { root })
    }

    /// Read only the most recently published generation without waiting
    /// for an acquisition. Do not modify this checkout in place.
    ///
    /// # Errors
    /// Refuses malformed state, missing published trees or replaced roots.
    pub fn current(&self, remote: &Remote) -> Result<Option<Snapshot>, Invalid> {
        let id = remote.identity();
        let dir = self.root.join(&id);
        let Some((_, record)) = read(&dir.join("state.json"), &id)? else {
            return Ok(None);
        };
        let Some(active) = record.current else {
            return Ok(None);
        };
        let path = dir.join(active.folder).join("checkout");
        storage::safe(&path).map_err(|_| Invalid)?;
        if !path.is_dir() {
            return Err(Invalid);
        }
        Ok(Some(Snapshot {
            path,
            revision: active.revision,
        }))
    }

    /// Schedule on configuration load or admitted input. Supply wall-clock
    /// seconds and a minimum interval. Return none during that interval.
    /// Record the attempt before returning the private staging directory.
    ///
    /// # Errors
    /// Reports contention, unsafe state and failed private publication.
    /// Keep using the prior generation when a refresh cannot proceed.
    pub fn begin<'a>(
        &self,
        remote: &'a Remote,
        now: u64,
        interval: u64,
    ) -> Result<Option<Attempt<'a>>, Invalid> {
        let id = remote.identity();
        let lease = storage::lock(&self.root, &id).map_err(|_| Invalid)?;
        let directory = self.root.join(&id);
        storage::directory(&directory, true).map_err(|_| Invalid)?;
        let state = directory.join("state.json");
        let earlier = read(&state, &id)?;
        if earlier
            .as_ref()
            .is_some_and(|(_, item)| now.saturating_sub(item.attempted) < interval)
        {
            return Ok(None);
        }
        let (prior, current) =
            earlier.map_or((None, None), |(text, item)| (Some(text), item.current));
        let folder = tempfile::Builder::new()
            .prefix("generation-")
            .tempdir_in(directory)
            .map_err(|_| Invalid)?;
        let record = Record {
            identity: id,
            attempted: now,
            current,
        };
        let expected = save(&state, &record, prior.as_deref())?;
        Ok(Some(Attempt {
            _lease: lease,
            remote,
            state,
            attempted: now,
            expected,
            folder,
        }))
    }
}

impl Attempt<'_> {
    /// Missing child path within a fresh private staging directory.
    #[must_use]
    pub fn destination(&self) -> PathBuf {
        self.folder.path().join("checkout")
    }

    /// Publish a complete, authorized snapshot after host verification.
    /// Approval must check repository identity, branch, revision, checkout
    /// integrity and any required signatures. Dropping a failed attempt
    /// before publication discards staging and preserves the cooldown.
    ///
    /// # Errors
    /// Refuses missing or linked trees, rejected verification, invalid
    /// revisions and conflicting state. Reconcile any ambiguous write.
    pub fn publish(
        self,
        verify: impl FnOnce(&Remote, &Path) -> Result<String, Invalid>,
    ) -> Result<Snapshot, Invalid> {
        let path = self.destination();
        storage::safe(&path).map_err(|_| Invalid)?;
        if !path.is_dir() {
            return Err(Invalid);
        }
        let revision = verify(self.remote, &path)?;
        if !valid(&revision) || !path.is_dir() {
            return Err(Invalid);
        }
        storage::safe(&path).map_err(|_| Invalid)?;
        let name = self
            .folder
            .path()
            .file_name()
            .and_then(|p| p.to_str())
            .ok_or(Invalid)?
            .to_owned();
        let record = Record {
            identity: self.remote.identity(),
            attempted: self.attempted,
            current: Some(Generation {
                folder: name,
                revision: revision.clone(),
            }),
        };
        // The pointer write may succeed even if its final sync reports an
        // error. Keep both generations until the owner reconciles storage.
        let _published = self.folder.keep();
        save(&self.state, &record, Some(&self.expected))?;
        Ok(Snapshot { path, revision })
    }
}
