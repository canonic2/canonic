//! Debug integration fixtures can bind detached managers to an OS-held lease.

use super::{Error, Handler, Manager, Result};
use std::{
    fs::{File, OpenOptions, TryLockError},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{RecvTimeoutError, channel},
    },
    time::{Duration, Instant},
};

const CHECK: Duration = Duration::from_millis(100);
const DRAIN_BUDGET: Duration = Duration::from_secs(12);

pub(super) fn legacy_process_list() -> bool {
    std::env::var_os("HUB_TEST_USER_DIR").is_some_and(|user| {
        PathBuf::from(user)
            .join("manager-fixture-legacy-process-list")
            .is_file()
    })
}

pub(super) fn open() -> Result<Option<File>> {
    let Some(user) = std::env::var_os("HUB_TEST_USER_DIR") else {
        return Ok(None);
    };
    if std::env::var_os("HUB_TEST_MANAGER_FIXTURE").as_deref() != Some("1".as_ref()) {
        return Ok(None);
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags((nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits())
        .open(PathBuf::from(user).join("manager-fixture-owner.lock"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != nix::unistd::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(Error::new(
            "fixture_owner",
            "expected a private fixture lease",
        ));
    }
    if released(&file)? {
        return Err(Error::new(
            "fixture_owner",
            "the fixture has already exited",
        ));
    }
    Ok(Some(file))
}

fn released(file: &File) -> std::io::Result<bool> {
    match file.try_lock() {
        Ok(()) => file.unlock().map(|()| true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub(super) fn serve<T>(
    fixture: Option<File>,
    manager: &Arc<Manager>,
    run: impl FnOnce() -> T,
) -> T {
    let Some(file) = fixture else {
        return run();
    };
    std::thread::scope(|scope| {
        let (_done, finished) = channel::<()>();
        scope.spawn(move || {
            loop {
                if finished.recv_timeout(CHECK) != Err(RecvTimeoutError::Timeout) {
                    return;
                }
                if released(&file).is_ok_and(|released| released) {
                    break;
                }
            }
            let deadline = Instant::now() + DRAIN_BUDGET;
            let admission = manager.engine.pins.admission();
            // Retry a fenced predecessor until its handover settles or the
            // fixture deadline expires. The successor checks its own lease.
            let drain_admitted = loop {
                if let Ok(started) = admission.try_drain() {
                    if started {
                        let manager = Arc::clone(manager);
                        std::thread::spawn(move || manager.drain());
                    }
                    break true;
                }
                if Instant::now() >= deadline {
                    break false;
                }
                if finished.recv_timeout(CHECK) != Err(RecvTimeoutError::Timeout) {
                    return;
                }
            };
            if !drain_admitted
                || finished.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    == Err(RecvTimeoutError::Timeout)
            {
                // A destroyed fixture may be unable to publish cleanup receipts.
                std::process::exit(75);
            }
        });
        run()
    })
}
