//! The files of one slot: its private record, lifetime lock and socket path.
//!
//! A worker writes the record once, under the root's lease, before the helper
//! is armed. Only the helper removes it, after a confirmed end, so a record
//! without a live helper means that the application may have been orphaned.
//! Every path is derived from the root and the key, never read from a record.

use super::{Failure, Mismatch, Process, Processes, Result, Target, platform, wire};
use crate::{
    Error,
    endpoint::{self, Root, RootIdentity},
    frame,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) const VERSION: u32 = 1;
const LIMIT: usize = 4 * 1024;
pub(super) const LAUNCH_BYTES: usize = 16;
pub(super) const SECRET_BYTES: usize = 32;

pub(super) struct Paths {
    record: PathBuf,
    staged: PathBuf,
    lock: PathBuf,
    pub(super) socket: PathBuf,
}

impl Paths {
    pub(super) fn new(root: &Root, target: &Target) -> Result<Self> {
        let path = |suffix: &str| {
            root.path()
                .join(format!("rejoin-{}.{suffix}", target.key()))
        };
        let socket = path("sock");
        if socket.as_os_str().as_encoded_bytes().len() >= endpoint::SOCKET_PATH_LIMIT {
            return Err(Error::PathTooLong.into());
        }
        Ok(Self {
            record: path("json"),
            staged: path("new"),
            lock: path("lock"),
            socket,
        })
    }
}

/// Version 1 of the persisted registration. It holds the launch secret, so it
/// has no `Debug` form.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub version: u32,
    pub key: String,
    pub policy: String,
    pub launch: String,
    pub secret: String,
    pub root: RootIdentity,
    pub helper: Process,
    pub application: Process,
}

impl Record {
    pub(super) fn processes(&self) -> Processes {
        Processes {
            helper: self.helper.clone(),
            application: self.application.clone(),
        }
    }

    pub(super) fn mismatch(&self, root: &RootIdentity, target: &Target) -> Option<Mismatch> {
        if self.root != *root {
            Some(Mismatch::Root)
        } else if self.key != target.key() {
            Some(Mismatch::Key)
        } else if self.policy != target.policy() {
            Some(Mismatch::Policy)
        } else {
            None
        }
    }
}

pub(super) enum Stored {
    Absent,
    Incompatible,
    Invalid,
    Record(Box<Record>),
}

/// The version marker is checked before any other field is interpreted.
#[derive(Deserialize)]
struct Marker {
    version: u32,
}

/// Open a regular file this user keeps private, or `None` when it is absent.
///
/// # Errors
/// Returns `PrivatePath` for a link, another file type or a shared file.
fn open_private(path: &Path) -> crate::Result<Option<File>> {
    loop {
        // Look before opening: opening a named pipe would wait for its other end.
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(Error::PrivatePath),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let Some(file) = endpoint::open_existing(path)? else {
            return Ok(None);
        };
        match endpoint::private_file(&file) {
            Ok(()) => return Ok(Some(file)),
            // A file removed since it was opened has no links, which says
            // nothing about what the path holds now. Look again.
            Err(Error::PrivatePath)
                if endpoint::path_identity(path).ok() != endpoint::file_identity(&file).ok() => {}
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn read(paths: &Paths) -> Result<Stored> {
    let file = match open_private(&paths.record) {
        Ok(Some(file)) => file,
        Ok(None) => return Ok(Stored::Absent),
        Err(Error::PrivatePath) => return Ok(Stored::Invalid),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Ok(Stored::Invalid);
    }
    Ok(match serde_json::from_slice::<Marker>(&bytes) {
        Err(_) => Stored::Invalid,
        Ok(marker) if marker.version != VERSION => Stored::Incompatible,
        Ok(_) => match serde_json::from_slice::<Record>(&bytes) {
            Ok(record)
                if wire::is_hex(&record.launch, 2 * LAUNCH_BYTES)
                    && wire::is_hex(&record.secret, 2 * SECRET_BYTES) =>
            {
                Stored::Record(Box::new(record))
            }
            _ => Stored::Invalid,
        },
    })
}

/// Publish a complete record, or leave the slot exactly as it was. `proceed`
/// has the last word once the record is complete, since a flush can be slow.
pub(super) fn publish(
    paths: &Paths,
    record: &Record,
    proceed: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let bytes = frame::encode_json(record, LIMIT)?;
    // Only an interrupted publication by an earlier lease holder leaves this.
    remove(&paths.staged)?;
    let result = stage(&paths.staged, &bytes).and_then(|()| {
        proceed()?;
        match platform::publish(&paths.staged, &paths.record) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(Failure::Occupied),
            result => Ok(result?),
        }
    });
    if result.is_err() {
        let _ = remove(&paths.staged);
    }
    result
}

fn stage(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = endpoint::open_anchor(path)?;
    endpoint::private_file(&file)?;
    file.write_all(bytes)?;
    platform::sync(&file)?;
    Ok(())
}

/// Remove a private regular file. Anything else at the path is preserved.
fn remove(path: &Path) -> Result<()> {
    if open_private(path)?.is_some() {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Remove the record unless a process it names is alive. Holding the slot's
/// lock throughout keeps a new helper, and so a new record, from appearing.
pub(super) fn retire(paths: &Paths) -> Result<()> {
    let _slot = Lock::acquire(paths, Instant::now())?;
    match read(paths)? {
        Stored::Absent => return Ok(()),
        Stored::Record(record) if record.helper.alive()? || record.application.alive()? => {
            return Err(Failure::Running);
        }
        Stored::Record(_) | Stored::Incompatible | Stored::Invalid => {}
    }
    remove(&paths.record)
}

/// Remove the record that names this helper. The caller holds the slot's lock.
pub(super) fn retire_own(paths: &Paths, helper: &Process) -> Result<()> {
    if let Stored::Record(record) = read(paths)?
        && record.helper == *helper
    {
        remove(&paths.record)?;
    }
    Ok(())
}

/// The kernel lock a helper holds for its whole life. The file is never
/// removed, and every descriptor to it closes on exec, so an application the
/// helper started cannot keep the lock after the helper dies.
pub(super) struct Lock(File);

impl Lock {
    pub(super) fn acquire(paths: &Paths, deadline: Instant) -> Result<Self> {
        let file = endpoint::open_anchor(&paths.lock)?;
        endpoint::private_file(&file)?;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(TryLockError::WouldBlock) => return Err(Failure::Running),
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }

    /// Whether the published path still names this lock.
    pub(super) fn current(&self, paths: &Paths) -> bool {
        endpoint::path_identity(&paths.lock)
            .and_then(|path| Ok(path == endpoint::file_identity(&self.0)?))
            .unwrap_or(false)
    }
}

/// Whether a helper holds the slot's lock. The probe locks it shared, so two
/// probes never mistake each other for a helper.
pub(super) fn locked(paths: &Paths) -> Result<bool> {
    let Some(file) = open_private(&paths.lock)? else {
        return Ok(false);
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}
