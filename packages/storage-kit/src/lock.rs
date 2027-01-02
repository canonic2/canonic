//! Exclusive locks between processes.

use crate::{
    Error, Result, at,
    folder::{file_exists, without_following},
};
use std::{
    fs::{File, OpenOptions, TryLockError},
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// The folder for locks inside the state folder.
pub(crate) const LOCKS: &str = ".locks";
const RETRY: Duration = Duration::from_millis(20);

/// Keeps other processes out until it is dropped. The system releases it if
/// the process ends first.
#[derive(Debug)]
#[must_use = "the lock is released as soon as it is dropped"]
pub struct Lock(File);

impl Lock {
    pub(crate) fn acquire(folder: &Path, name: &str, wait: Duration) -> Result<Self> {
        // The file stays after the lock ends: deleting it could hand the same
        // lock to two processes.
        let path = folder.join(format!("{name}.lock"));
        file_exists(&path)?;
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = without_following(&mut options)
            .open(&path)
            .map_err(at(&path))?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(TryLockError::WouldBlock) => {
                    let left = wait.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        return Err(Error::Busy(name.to_owned()));
                    }
                    thread::sleep(RETRY.min(left));
                }
                Err(TryLockError::Error(error)) => return Err(at(&path)(error)),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // A child process can hold a copy of this file for a moment, which
        // would keep the lock after the file is closed here.
        let _unlocked = self.0.unlock();
    }
}
