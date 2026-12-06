//! Compatibility checks for sessions launched by earlier Hub binaries. New
//! commands use the manager's guarded runtime; legacy locks and birth receipts
//! still prevent cleanup beneath an older running launcher.

use super::{
    model::{Error, Result},
    storage,
};
use std::{fs::File, path::Path};

const RUNNING: &str =
    "a hub shell or process exec is running in this workspace; exit it, then retry";

fn lock_file(root: &Path, workspace: &str) -> Result<File> {
    let directory = root.join("commands");
    storage::directory(&directory)?;
    let path = directory.join(format!("{workspace}.lock"));
    let file = storage::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    storage::regular(&path)?;
    Ok(file)
}

/// Refuses while a direct command runs in `workspace`. The returned lock keeps new
/// direct commands out until it is dropped; hold it while recording cleanup.
/// The program does not inherit the lock, so a program that outlives its
/// killed launcher is found through its session record instead.
pub(crate) fn exclusive(root: &Path, workspace: &str) -> Result<File> {
    let file = lock_file(root, workspace)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(Error::new("runtime_active", RUNNING));
        }
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    #[cfg(unix)]
    if closing::orphaned(root, workspace)? {
        return Err(Error::new("runtime_active", RUNNING));
    }
    Ok(file)
}

/// Deletes a forgotten workspace's lock file. Direct commands refuse a workspace that is
/// no longer registered, so a command that opened the old file still refuses.
pub(crate) fn forget(root: &Path, workspace: &str) {
    let _ = std::fs::remove_file(root.join("commands").join(format!("{workspace}.lock")));
    #[cfg(unix)]
    closing::forget(root, workspace);
}

#[cfg(unix)]
mod closing;

#[cfg(unix)]
pub(crate) use closing::{Close, observation, refuse_legacy};

/// The `remove` waiting for this workspace's sessions to exit, if any.
#[cfg(unix)]
pub(crate) fn closing(root: &Path, workspace: &str) -> Result<Option<Close>> {
    closing::pending(root, workspace)
}
