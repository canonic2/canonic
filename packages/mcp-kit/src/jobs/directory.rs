//! Optional single-writer Unix storage. The application supplies a dedicated,
//! private directory under trusted parents. No protocol value selects a path.

use super::{
    Catalog, Duration, InputHistory, RECORD_BYTES, Record, Snapshot, Store, TaskError, TaskOptions,
    execution, now, record, task,
};
use crate::json;
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) struct Directory {
    root: PathBuf,
    _lease: File,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    owner: String,
    producer: String,
    contract: String,
    snapshot: Value,
    history: Vec<String>,
    data: Value,
    elapsed: Duration,
    accepted: Option<Value>,
    cancelled: bool,
    modes: record::Modes,
}

fn invalid() -> io::Error {
    io::Error::other("Invalid task record or incompatible producer")
}

fn hex_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn private(meta: &fs::Metadata) -> bool {
    // The low six bits are the group and other permission bits.
    meta.uid() == rustix::process::geteuid().as_raw() && meta.mode().trailing_zeros() >= 6
}

fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options
        .mode(0o600)
        .custom_flags(i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits()).expect("O_NOFOLLOW fits"));
    options
}

impl Store {
    /// Opens an existing dedicated Unix directory owned by this user, with
    /// no group or other access. Keep its ancestors trusted and stable.
    /// Revalidates retained records against their original tool fingerprints.
    /// Reconciles interrupted jobs as failed without running application code.
    ///
    /// # Errors
    /// Rejects another owner, unsafe paths, unreadable or incompatible records,
    /// capacity overflow, clock regression and unsuccessful recovery writes.
    pub fn open(root: &Path, policy: TaskOptions, catalog: Arc<Catalog>) -> io::Result<Self> {
        let mut store = Self::memory(policy, catalog).map_err(io::Error::other)?;
        let meta = fs::symlink_metadata(root)?;
        if !meta.is_dir() || !private(&meta) {
            return Err(io::Error::other("Expected an owner-only task directory"));
        }
        let root = root.canonicalize()?;
        let lease = options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("jobs.lock"))?;
        if !lease.metadata()?.is_file() || !private(&lease.metadata()?) {
            return Err(invalid());
        }
        lease.try_lock().map_err(io::Error::other)?;
        let directory = Directory {
            root,
            _lease: lease,
        };
        let clock = now().map_err(|_| invalid())?;
        let inner = Arc::get_mut(&mut store.0).ok_or_else(invalid)?;
        let index = inner.index.get_mut().map_err(|_| invalid())?;
        let mut interrupted = Vec::new();
        let mut contracts = std::collections::BTreeMap::new();
        for entry in fs::read_dir(&directory.root)? {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| invalid())?;
            if name == "jobs.lock" {
                continue;
            }
            let meta = entry.metadata()?;
            if !meta.is_file() || meta.nlink() != 1 || !private(&meta) {
                return Err(invalid());
            }
            if name.strip_suffix(".staged").is_some_and(hex_id) {
                fs::remove_file(entry.path())?;
                continue;
            }
            let id = name
                .strip_suffix(".job")
                .filter(|id| hex_id(id))
                .ok_or_else(invalid)?;
            let record = read(&entry.path(), id, &inner.policy)?;
            match record.snapshot.ensure_live(&clock) {
                Ok(()) => {}
                Err(TaskError::Expired) => {
                    fs::remove_file(entry.path())?;
                    continue;
                }
                Err(_) => return Err(invalid()),
            }
            let contract = contracts
                .entry(record.producer.clone())
                .or_insert_with(|| inner.catalog.fingerprint(&record.producer));
            if contract.as_ref() != Some(&record.contract) {
                return Err(invalid());
            }
            record.check_output(&inner.catalog).map_err(|_| invalid())?;
            let count = index.records.len() + 1;
            inner
                .policy
                .admit(
                    count,
                    count.checked_mul(RECORD_BYTES).ok_or_else(invalid)?,
                    0,
                )
                .map_err(io::Error::other)?;
            if record.snapshot.status() == "working" {
                interrupted.push(
                    record
                        .successor(execution::interrupted(), &clock)
                        .map_err(|_| invalid())?,
                );
            }
            index.records.insert(id.into(), Arc::new(record));
        }
        sync(&File::open(&directory.root)?)?;
        inner.directory = Some(directory);
        for record in interrupted {
            store.save(record).map_err(|_| invalid())?;
        }
        Ok(store)
    }
}

fn read(path: &Path, id: &str, policy: &TaskOptions) -> io::Result<Record> {
    let mut bytes = Vec::new();
    options()
        .read(true)
        .open(path)?
        .take(RECORD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let value = json::parse(&bytes, RECORD_BYTES).map_err(|_| invalid())?;
    let stored: Stored = serde_json::from_value(value).map_err(|_| invalid())?;
    let snapshot = Snapshot::restore(&stored.snapshot).map_err(|_| invalid())?;
    let history = InputHistory::restore(stored.history, policy).map_err(|_| invalid())?;
    json::measure(&history, task::MAX_SNAPSHOT_BYTES / 2, &|| Ok(())).map_err(|_| invalid())?;
    crate::modern::bounded(&stored.data, task::MAX_INPUT_BYTES, 32).map_err(|_| invalid())?;
    if snapshot.metadata().id().as_str() != id
        || !record::valid_owner(&stored.owner)
        || !stored.modes.allows(&snapshot)
        || !snapshot.pending_keys().all(|key| history.contains(key))
        || (stored.cancelled && snapshot.pending_key().is_some())
    {
        return Err(invalid());
    }
    if let Some(accepted) = &stored.accepted {
        if snapshot.status() != "working"
            || !accepted
                .as_object()
                .is_some_and(|obj| !obj.is_empty() && obj.keys().all(|key| history.contains(key)))
        {
            return Err(invalid());
        }
        task::InputResponses::new(accepted.clone()).map_err(|_| invalid())?;
    }
    Ok(Record {
        owner: stored.owner,
        producer: stored.producer,
        contract: stored.contract,
        snapshot,
        history,
        accepted: stored.accepted,
        data: stored.data,
        elapsed: stored.elapsed,
        cancelled: stored.cancelled,
        modes: stored.modes,
    })
}

impl Directory {
    pub(super) fn write(&self, id: &str, bytes: &[u8]) -> io::Result<()> {
        let pending = self.root.join(format!("{id}.staged"));
        let mut file = options().create_new(true).write(true).open(&pending)?;
        file.write_all(bytes)?;
        sync(&file)?;
        drop(file);
        fs::rename(pending, self.root.join(format!("{id}.job")))?;
        sync(&File::open(&self.root)?)
    }

    pub(super) fn remove(&self, ids: &[String]) -> io::Result<()> {
        for id in ids {
            fs::remove_file(self.root.join(format!("{id}.job")))?;
        }
        sync(&File::open(&self.root)?)
    }
}

fn sync(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        rustix::fs::fsync(file).map_err(io::Error::from)
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}
