//! Run roots: one private directory per goal or connected program, removed
//! when it passes and kept for inspection when it fails, then swept by age.

use crate::error::{Error, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const KEPT_MARKER: &str = ".testrun-kept";
const ACTIVE_LOCK: &str = ".testrun-active";
/// A root without a kept marker this old belonged to a process that exited
/// without cleaning up.
const ORPHAN_AGE: Duration = Duration::from_secs(24 * 3600);

/// A run root and its well-known directories.
#[derive(Debug)]
pub(crate) struct RunRoot {
    path: PathBuf,
    _active: Option<fs::File>,
    removed: bool,
}

impl RunRoot {
    /// Creates a fresh run root under `base`, with HOME, XDG and TMP
    /// directories; the working directory is created by [`Self::populate`].
    pub(crate) fn create(base: &Path, label: &str) -> Result<Self> {
        fs::create_dir_all(base)
            .map_err(|error| io("create the run-root directory", base, &error))?;
        let base = base
            .canonicalize()
            .map_err(|error| io("resolve the run-root directory", base, &error))?;
        let safe: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .take(40)
            .collect();
        let path = base.join(format!(
            "{safe}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        ));
        fs::create_dir(&path).map_err(|error| io("create the run root", &path, &error))?;
        let mut root = Self {
            path,
            _active: None,
            removed: false,
        };
        let active = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(root.path.join(ACTIVE_LOCK))
            .map_err(|error| io("create the run-root lock", &root.path, &error))?;
        active.try_lock().map_err(|error| {
            io(
                "lock the run root",
                &root.path,
                &std::io::Error::other(error),
            )
        })?;
        root._active = Some(active);
        for directory in [
            "home",
            "config",
            "data",
            "cache",
            "state",
            "tmp",
            "bin",
            "appdata/roaming",
            "appdata/local",
        ] {
            let path = root.path.join(directory);
            fs::create_dir_all(&path)
                .map_err(|error| io("create a run-root directory", &path, &error))?;
        }
        Ok(root)
    }
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn home(&self) -> PathBuf {
        self.path.join("home")
    }
    /// The HOME of strict mode: a path that does not exist.
    pub(crate) fn absent_home(&self) -> PathBuf {
        self.path.join("home-absent")
    }
    pub(crate) fn tmp(&self) -> PathBuf {
        self.path.join("tmp")
    }
    pub(crate) fn work(&self) -> PathBuf {
        self.path.join("work")
    }
    /// The directory of links to declared binaries, first on PATH.
    pub(crate) fn bin(&self) -> PathBuf {
        self.path.join("bin")
    }
    pub(crate) fn xdg(&self, kind: &str) -> PathBuf {
        self.path.join(kind)
    }
    /// Creates the working directory, as a copy-on-write clone of `fixture`
    /// when one is given. Returns how it was cloned.
    pub(crate) fn populate(&self, fixture: Option<&Path>) -> Result<&'static str> {
        let work = self.work();
        match fixture {
            Some(tree) => crate::fixture::clone::clone_tree(tree, &work),
            None => {
                fs::create_dir(&work)
                    .map_err(|error| io("create the working directory", &work, &error))?;
                Ok("none")
            }
        }
    }
    /// Links a declared binary into the run's `bin` directory under `name`.
    pub(crate) fn link_binary(&self, name: &str, path: &Path) -> Result<()> {
        let link = self.bin().join(name);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(path, &link);
        #[cfg(windows)]
        let linked = fs::copy(path, link.with_extension("exe")).map(|_| ());
        linked.map_err(|error| io("link a binary into the run root", &link, &error))
    }
    /// Removes the root, for a run that passed.
    pub(crate) fn remove(mut self) -> Result<()> {
        self.removed = true;
        remove_tree(&self.path)
    }
    /// Keeps the root for inspection and returns its path.
    pub(crate) fn keep(mut self) -> PathBuf {
        self.removed = true;
        let _ = fs::write(self.path.join(KEPT_MARKER), b"");
        self.path.clone()
    }
}

impl Drop for RunRoot {
    fn drop(&mut self) {
        if !self.removed {
            let _ = remove_tree(&self.path);
        }
    }
}

/// Removes a directory tree, first restoring write permission on
/// directories a program made read-only.
pub(crate) fn remove_tree(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => {
            make_writable(path);
            fs::remove_dir_all(path).map_err(|error| io("remove the run root", path, &error))
        }
    }
}

fn make_writable(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if metadata.is_dir() {
        let mut permissions = metadata.permissions();
        // Restore owner access only. On Unix `set_readonly(false)` adds write
        // for group and other too, which would leave directories under the
        // data root world-writable if the removal below still fails.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            permissions.set_mode(permissions.mode() | 0o700);
        }
        #[cfg(not(unix))]
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows has only the read-only attribute"
        )]
        permissions.set_readonly(false);
        let _ = fs::set_permissions(path, permissions);
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                make_writable(&entry.path());
            }
        }
    }
}

/// Deletes kept roots older than `keep` and orphaned roots, under `base`.
/// Returns how many were removed.
pub(crate) fn sweep(base: &Path, keep: Duration) -> usize {
    let Ok(entries) = fs::read_dir(base) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let kept = path.join(KEPT_MARKER);
        let (age, limit) = match fs::metadata(&kept) {
            Ok(metadata) => (metadata.modified(), keep),
            Err(_) => (entry.metadata().and_then(|m| m.modified()), ORPHAN_AGE),
        };
        let old = age
            .ok()
            .and_then(|time| now.duration_since(time).ok())
            .is_some_and(|age| age >= limit);
        if !old {
            continue;
        }
        // A different process may be using even an old root. Keep the lock
        // through deletion, and sweep legacy roots without a lock as before.
        let _active = match fs::OpenOptions::new()
            .write(true)
            .open(path.join(ACTIVE_LOCK))
        {
            Ok(active) if active.try_lock().is_ok() => Some(active),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            _ => continue,
        };
        if remove_tree(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn io(action: &str, path: &Path, error: &std::io::Error) -> Error {
    Error::new("RUN_ROOT_IO", format!("Cannot {action}: {error}"))
        .details(serde_json::json!({"path":path}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_are_independent_and_removal_is_scoped() {
        let base = tempfile::tempdir().unwrap();
        let first = RunRoot::create(base.path(), "acme goal").unwrap();
        let second = RunRoot::create(base.path(), "acme goal").unwrap();
        assert_ne!(first.path(), second.path());
        first.populate(None).unwrap();
        second.populate(None).unwrap();
        fs::write(first.work().join("a"), "1").unwrap();
        assert!(!second.work().join("a").exists());
        let second_path = second.path().to_owned();
        first.remove().unwrap();
        assert!(second_path.join("work").is_dir());
        let kept = second.keep();
        assert!(kept.join(KEPT_MARKER).exists());
        assert_eq!(sweep(base.path(), Duration::from_secs(3600)), 0);
        let active = RunRoot::create(base.path(), "active").unwrap();
        fs::write(active.path().join(KEPT_MARKER), b"").unwrap();
        // A process another test is starting can briefly inherit the kept
        // root's released lock, which leaves that root for a later sweep.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while sweep(base.path(), Duration::ZERO) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the kept root was not swept"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(active.path().exists());
        assert!(!kept.exists());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_restores_owner_access_without_granting_group_or_other_write() {
        use std::os::unix::fs::PermissionsExt as _;
        let base = tempfile::tempdir().unwrap();
        let locked = base.path().join("locked");
        fs::create_dir_all(locked.join("inner")).unwrap();
        fs::write(locked.join("inner/file"), "x").unwrap();
        for dir in [locked.join("inner"), locked.clone()] {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        }
        make_writable(&locked);
        for dir in [&locked, &locked.join("inner")] {
            let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{} has mode {mode:o}", dir.display());
        }
        remove_tree(&locked).unwrap();
        assert!(!locked.exists());
    }
}
