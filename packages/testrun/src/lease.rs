//! Kernel-owned controller exclusion across MCP processes and direct CLI invocations.
use crate::error::{Error, Result};
#[cfg(any(unix, windows))]
use sha2::{Digest, Sha256};
use std::fs::File;
#[cfg(any(unix, windows))]
use std::path::Path;

/// The Windows folder that `acquire` locks and `inspect` probes.
#[cfg(windows)]
const CONTROL_FOLDER: &str = "control";

pub struct ControlLease {
    _file: File,
    /// Windows byte-range locks keep other processes from reading the locked
    /// file, so owner diagnostics live beside it.
    #[cfg(windows)]
    owner: std::path::PathBuf,
}
#[cfg(unix)]
impl Drop for ControlLease {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: this live descriptor owns the acquired lock. Explicit unlock
        // releases this controller even while a forked child still holds an
        // inherited descriptor before close-on-exec takes effect.
        unsafe {
            libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
impl ControlLease {
    /// Browser ownership spans independent local manager roots.
    pub(crate) fn acquire_browser(target: &str) -> Result<Self> {
        #[cfg(windows)]
        return Self::acquire_windows(
            target,
            "browser-control",
            "Another Testrun connection holds browser control",
        );
        #[cfg(not(windows))]
        Self::acquire(target)
    }

    /// Lock `<local data>/Testrun/<folder>/<target digest>.lock`. The folder is
    /// per user and independent of data roots and installed versions.
    #[cfg(windows)]
    fn acquire_windows(target: &str, folder: &str, busy: &str) -> Result<Self> {
        let directory = dirs::data_local_dir()
            .ok_or_else(lock_unavailable)?
            .join("Testrun")
            .join(folder);
        Self::acquire_windows_in(target, &directory, busy)
    }
    #[cfg(windows)]
    fn acquire_windows_in(target: &str, directory: &Path, busy: &str) -> Result<Self> {
        use canonic_process_kit::endpoint;
        let (path, owner) = windows_paths(directory, target);
        let file = endpoint::lock_private_file(&path).map_err(|error| {
            if !matches!(error, canonic_process_kit::Error::AlreadyRunning) {
                return lock_unavailable();
            }
            let reported = read_owner(&owner);
            let mut error = Error::new("TARGET_BUSY", busy).details(serde_json::json!({
                "blockingState":"local_process_lease","lockPath":path,
                "reportedOwnerPid":reported.and_then(|v| v["pid"].as_u64()),
                "recoveryAction":"Close the owning session or wait for its cleanup. Lock files are not authority; keep them in place."
            }));
            error.retryable = true;
            error
        })?;
        let mut lease = Self { _file: file, owner };
        lease.publish(serde_json::json!({}))?;
        Ok(lease)
    }

    #[cfg(windows)]
    pub(crate) fn inspect(target: &str) -> Result<Option<(bool, serde_json::Value)>> {
        let Some(local) = dirs::data_local_dir() else {
            return Ok(None);
        };
        Self::inspect_windows_in(target, &local.join("Testrun").join(CONTROL_FOLDER))
    }
    /// Probe the kernel lock without creating it, then read the advisory owner.
    #[cfg(windows)]
    fn inspect_windows_in(
        target: &str,
        directory: &Path,
    ) -> Result<Option<(bool, serde_json::Value)>> {
        let (path, owner) = windows_paths(directory, target);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(Error::new(
                    "LEASE_IO",
                    "Cannot inspect controller ownership",
                ));
            }
        }
        let held = match canonic_process_kit::endpoint::lock_private_file(&path) {
            Ok(probe) => {
                drop(probe);
                false
            }
            Err(canonic_process_kit::Error::AlreadyRunning) => true,
            Err(_) => return Err(Error::new("LEASE_IO", "Cannot probe controller ownership")),
        };
        Ok(Some((
            held,
            read_owner(&owner).unwrap_or(serde_json::Value::Null),
        )))
    }

    #[cfg(windows)]
    pub(crate) fn publish(&mut self, mut value: serde_json::Value) -> Result<()> {
        value["pid"] = serde_json::json!(std::process::id());
        // Only the lock holder writes, so the staging name cannot collide.
        let staged = self.owner.with_extension("partial");
        std::fs::write(&staged, value.to_string())
            .and_then(|()| crate::artifacts::windows::publish(&staged, &self.owner, true))
            .map_err(|_| {
                let _ = std::fs::remove_file(&staged);
                Error::new("LEASE_IO", "Cannot publish controller ownership")
            })
    }
    #[cfg(not(windows))]
    pub(crate) fn publish(&mut self, mut value: serde_json::Value) -> Result<()> {
        use std::io::{Seek, Write};
        value["pid"] = serde_json::json!(std::process::id());
        self._file
            .rewind()
            .and_then(|()| self._file.set_len(0))
            .and_then(|()| self._file.write_all(value.to_string().as_bytes()))
            .and_then(|()| crate::artifacts::sync(&self._file))
            .map_err(|_| Error::new("LEASE_IO", "Cannot publish controller ownership"))
    }
    #[cfg(unix)]
    pub(crate) fn inspect(target: &str) -> Result<Option<(bool, serde_json::Value)>> {
        use std::{
            io::Read,
            os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
        };
        // SAFETY: read-only identity query.
        let root = std::path::PathBuf::from("/tmp")
            .join(format!("testrun-control-{}", unsafe { libc::geteuid() }));
        if !root.exists() {
            return Ok(None);
        }
        crate::artifacts::check_private_directory(&root)?;
        let path = root.join(format!(
            "{}.lock",
            crate::hex::encode(&Sha256::digest(target.as_bytes()))
        ));
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(Error::new(
                    "LEASE_IO",
                    "Cannot inspect controller ownership",
                ));
            }
        };
        // SAFETY: probe only this opened lock; never delete or replace the anchor.
        let acquired = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if acquired {
            // SAFETY: release only the probe's lock.
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        } else if std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock {
            return Err(Error::new("LEASE_IO", "Cannot probe controller ownership"));
        }
        let mut bytes = Vec::new();
        file.take(16384)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::new("LEASE_IO", "Cannot read controller ownership"))?;
        Ok(Some((
            !acquired,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )))
    }
    #[cfg(unix)]
    pub fn acquire(target: &str) -> Result<Self> {
        // SAFETY: this read-only syscall reports our own effective user identity.
        let uid = unsafe { libc::geteuid() };
        Self::acquire_in(
            target,
            &std::path::PathBuf::from("/tmp").join(format!("testrun-control-{uid}")),
        )
    }
    #[cfg(unix)]
    fn acquire_in(target: &str, root: &Path) -> Result<Self> {
        use std::os::{
            fd::AsRawFd,
            unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        };
        match std::fs::DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => {
                return Err(Error::new(
                    "LEASE_IO",
                    "Cannot create private controller lock directory",
                ));
            }
        }
        let metadata = std::fs::symlink_metadata(root)
            .map_err(|_| Error::new("LEASE_IO", "Cannot inspect controller lock directory"))?;
        // SAFETY: this read-only syscall reports our own effective user identity.
        if !metadata.is_dir()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.permissions().mode() & 0o077 != 0
        {
            return Err(Error::new(
                "LEASE_IO",
                "Controller lock directory must be private and owned by this user",
            ));
        }
        let path = root.join(format!(
            "{}.lock",
            crate::hex::encode(&Sha256::digest(target.as_bytes()))
        ));
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|_| Error::new("LEASE_IO", "Cannot open controller lock"))?;
        // SAFETY: the live file descriptor is owned here; a nonblocking exclusive
        // flock changes only this lock file. Closing it releases kernel authority.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            let busy = error.kind() == std::io::ErrorKind::WouldBlock;
            let mut result = Error::new(
                if busy { "TARGET_BUSY" } else { "LEASE_IO" },
                "Target control is held by another Testrun process or could not be acquired",
            );
            if busy {
                use std::io::Read;
                let mut metadata = String::new();
                let _ = (&file).take(1024).read_to_string(&mut metadata);
                let owner = serde_json::from_str::<serde_json::Value>(&metadata).ok();
                result.retryable = true;
                result.details = Some(serde_json::json!({
                    "blockingState":"local_process_lease","lockPath":path,
                    "reportedOwnerPid":owner.and_then(|v|v["pid"].as_u64()),
                    "recoveryAction":"Close the owning session or wait for its cleanup; use lsof on lockPath to confirm the holder. Persistent lock files are not authority and must not be deleted."
                }));
            }
            return Err(result);
        }
        use std::io::Write;
        let owner = serde_json::json!({"pid":std::process::id()}).to_string();
        file.set_len(0)
            .and_then(|()| file.write_all(owner.as_bytes()))
            .map_err(|_| Error::new("LEASE_IO", "Cannot record controller lease diagnostics"))?;
        Ok(Self { _file: file })
    }
    #[cfg(windows)]
    pub fn acquire(target: &str) -> Result<Self> {
        Self::acquire_windows(
            target,
            CONTROL_FOLDER,
            "Target control is held by another Testrun process",
        )
    }
}

#[cfg(windows)]
fn windows_paths(directory: &Path, target: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let digest = crate::hex::encode(&Sha256::digest(target.as_bytes()));
    (
        directory.join(format!("{digest}.lock")),
        directory.join(format!("{digest}.owner.json")),
    )
}

#[cfg(windows)]
fn lock_unavailable() -> Error {
    Error::new("LEASE_IO", "Cannot open private controller lock")
}

/// Owner records are advisory diagnostics; an unreadable record is absent.
#[cfg(windows)]
fn read_owner(path: &Path) -> Option<serde_json::Value> {
    let bytes = crate::artifacts::read_private_file(path, 16384).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn controllers_exclude_other_process_handles_and_release_on_drop() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("private-locks");
        let first = ControlLease::acquire_in("simulator:Acme", &root).unwrap();
        assert_eq!(
            ControlLease::acquire_in("simulator:Acme", &root)
                .err()
                .unwrap()
                .code,
            "TARGET_BUSY"
        );
        let other = ControlLease::acquire_in("simulator:Other", &root).unwrap();
        drop(first);
        ControlLease::acquire_in("simulator:Acme", &root).unwrap();
        drop(other);
    }
    #[test]
    fn busy_diagnostics_are_advisory_and_stale_files_allow_reacquisition() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("locks");
        let owner = ControlLease::acquire_in("device:Acme", &root).unwrap();
        let busy = ControlLease::acquire_in("device:Acme", &root)
            .err()
            .unwrap();
        assert!(busy.retryable);
        let details = busy.details.unwrap();
        assert_eq!(details["reportedOwnerPid"], std::process::id());
        assert_eq!(details["blockingState"], "local_process_lease");
        drop(owner);
        assert!(Path::new(details["lockPath"].as_str().unwrap()).exists());
        ControlLease::acquire_in("device:Acme", &root).unwrap();
    }
    #[test]
    fn process_lease_fixture() {
        let Some(root) = std::env::var_os("TESTRUN_LEASE_TEST_ROOT") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        let _control = ControlLease::acquire_in("device:Acme", &root).unwrap();
        let _media = ControlLease::acquire_in("device-media:Acme", &root).unwrap();
        let _endpoint = std::os::unix::net::UnixListener::bind(root.join("control.sock")).unwrap();
        std::fs::write(root.join("ready"), b"ready").unwrap();
        use std::io::Read;
        let _ = std::io::stdin().read_exact(&mut [0]);
    }
    #[test]
    fn abrupt_owner_termination_releases_both_leases_with_a_stale_endpoint() {
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("locks");
        let mut child = Child(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "lease::tests::process_lease_fixture",
                    "--nocapture",
                ])
                .env("TESTRUN_LEASE_TEST_ROOT", &root)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !root.join("ready").exists() {
            assert!(child.0.try_wait().unwrap().is_none());
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for target in ["device:Acme", "device-media:Acme"] {
            assert_eq!(
                ControlLease::acquire_in(target, &root).err().unwrap().code,
                "TARGET_BUSY"
            );
        }
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(root.join("control.sock").exists());
        assert!(std::os::unix::net::UnixStream::connect(root.join("control.sock")).is_err());
        for target in ["device:Acme", "device-media:Acme"] {
            ControlLease::acquire_in(target, &root).unwrap();
        }
    }
    #[test]
    fn releasing_owner_does_not_wait_for_an_inherited_descriptor() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("private-locks");
        let owner = ControlLease::acquire_in("simulator:Acme", &root).unwrap();
        let inherited = owner._file.try_clone().unwrap();
        drop(owner);
        let replacement = ControlLease::acquire_in("simulator:Acme", &root).unwrap();
        drop(inherited);
        assert_eq!(
            ControlLease::acquire_in("simulator:Acme", &root)
                .err()
                .unwrap()
                .code,
            "TARGET_BUSY"
        );
        drop(replacement);
        ControlLease::acquire_in("simulator:Acme", &root).unwrap();
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    const BUSY: &str = "Target control is held by another Testrun process";

    #[test]
    fn controllers_exclude_other_handles_and_release_on_drop() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("locks");
        let first = ControlLease::acquire_windows_in("android:Acme", &root, BUSY).unwrap();
        let busy = ControlLease::acquire_windows_in("android:Acme", &root, BUSY)
            .err()
            .unwrap();
        assert_eq!(busy.code, "TARGET_BUSY");
        assert!(busy.retryable);
        let details = busy.details.unwrap();
        assert_eq!(details["reportedOwnerPid"], std::process::id());
        assert_eq!(details["blockingState"], "local_process_lease");
        let other = ControlLease::acquire_windows_in("android:Other", &root, BUSY).unwrap();
        drop(first);
        ControlLease::acquire_windows_in("android:Acme", &root, BUSY).unwrap();
        drop(other);
    }

    #[test]
    fn inspection_reports_the_holder_without_creating_a_lock() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("locks");
        assert!(
            ControlLease::inspect_windows_in("managed:android:Acme", &root)
                .unwrap()
                .is_none()
        );
        let mut owner =
            ControlLease::acquire_windows_in("managed:android:Acme", &root, BUSY).unwrap();
        owner
            .publish(serde_json::json!({"epoch":"acme-epoch"}))
            .unwrap();
        let (held, record) = ControlLease::inspect_windows_in("managed:android:Acme", &root)
            .unwrap()
            .unwrap();
        assert!(held);
        assert_eq!(record["epoch"], "acme-epoch");
        assert_eq!(record["pid"], std::process::id());
        drop(owner);
        let (held, _) = ControlLease::inspect_windows_in("managed:android:Acme", &root)
            .unwrap()
            .unwrap();
        assert!(!held);
        ControlLease::acquire_windows_in("managed:android:Acme", &root, BUSY).unwrap();
        assert!(
            ControlLease::inspect_windows_in("managed:android:Other", &root)
                .unwrap()
                .is_none()
        );
    }
}
