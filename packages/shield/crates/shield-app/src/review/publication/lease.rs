//! Serialize derived publication independently of request authority/handoff.
use crate::review::{
    Checkpoint, Context, Error,
    storage::{objects::Directory, private_files},
};
use std::{
    cell::RefCell,
    marker::PhantomData,
    path::{Path, PathBuf},
    rc::Rc,
};

thread_local! {
    static HELD: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// Runtime writers may restore permissions lost while copying an owned runtime
/// folder. Inspectors never call this, and links/foreign ownership stay errors.
fn normalize_owned_runtime(path: &Path) -> Result<(), Error> {
    let parent = path.parent().ok_or(Error::Invalid("private parent"))?;
    let parent_metadata = std::fs::symlink_metadata(parent)?;
    if !parent_metadata.is_dir() || parent_metadata.file_type().is_symlink() {
        return Err(Error::Invalid("private parent cannot be a link or file"));
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(Error::Invalid("private directory cannot be a link or file"));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt as _;
                if metadata.uid() != parent_metadata.uid() {
                    return Err(Error::Invalid("private directory owner differs"));
                }
            }
            crate::review::storage::private_directory(path)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            private_files::directory(path, true)?;
        }
        Err(error) => return Err(error.into()),
    }
    private_files::directory(path, false)
}

pub(in crate::review) struct ProjectionLease {
    root: PathBuf,
    lease: Directory,
    _thread: PhantomData<Rc<()>>,
}

impl Drop for ProjectionLease {
    fn drop(&mut self) {
        HELD.with_borrow_mut(|paths| paths.retain(|path| path != &self.root));
    }
}

impl ProjectionLease {
    fn prepare(root: &Path) -> Result<(PathBuf, PathBuf), Error> {
        let root = root.canonicalize()?;
        if HELD.with_borrow(|paths| paths.iter().any(|path| path == &root)) {
            return Err(Error::Locked);
        }
        // Validate the containing source directory without changing its mode.
        let shield = root.join(".shield");
        let metadata = std::fs::symlink_metadata(&shield)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(Error::Invalid("state directories cannot be links or files"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if metadata.uid() != std::fs::metadata(&root)?.uid() {
                return Err(Error::Invalid("private directory owner differs"));
            }
        }
        let state = crate::layout::state(&root);
        normalize_owned_runtime(&state)?;
        let directory = state.join("publication");
        normalize_owned_runtime(&directory)?;
        Ok((root, directory))
    }

    fn finish(root: PathBuf, lease: Directory) -> Self {
        HELD.with_borrow_mut(|paths| paths.push(root.clone()));
        Self {
            root,
            lease,
            _thread: PhantomData,
        }
    }

    /// Acquire before any authority writer; pass this guard through nested
    /// setup/activation calls rather than reacquiring an ambient lock.
    /// Waits with backoff and cancellation checkpoints when another process or
    /// thread holds the lease; same-thread reentrancy refuses immediately.
    pub(in crate::review) fn acquire(
        root: &Path,
        checkpoint: Checkpoint<'_>,
    ) -> Result<Self, Error> {
        checkpoint()?;
        let (root, directory) = Self::prepare(root)?;
        let lease = Directory::enter_waiting(&directory, checkpoint)?;
        Ok(Self::finish(root, lease))
    }

    /// Acquire within a bounded retry window for paths without cancellation
    /// checkpoints, such as format conversion on a pre-tool hook or MCP
    /// startup adoption.
    pub(in crate::review) fn acquire_bounded(root: &Path) -> Result<Self, Error> {
        let (root, directory) = Self::prepare(root)?;
        let lease = Directory::enter(&directory)?;
        Ok(Self::finish(root, lease))
    }

    /// Opportunistic maintenance only enters an idle publication lane.
    pub(in crate::review) fn try_acquire(root: &Path) -> Result<Self, Error> {
        let (root, directory) = Self::prepare(root)?;
        let lease = Directory::try_enter(&directory)?;
        Ok(Self::finish(root, lease))
    }

    pub(in crate::review) fn check(&self, context: &Context) -> Result<(), Error> {
        self.lease.check_owner()?;
        if self.root == Path::new(&context.project_root) {
            Ok(())
        } else {
            Err(Error::StaleSnapshot)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> assert_fs::TempDir {
        let root = assert_fs::TempDir::new().unwrap();
        std::fs::create_dir_all(root.path().join(".shield")).unwrap();
        root
    }

    #[test]
    fn try_acquire_refuses_while_held_and_acquire_waits_for_release() {
        let root = project();
        let held = ProjectionLease::acquire(root.path(), &|| Ok(())).unwrap();
        // Same-thread reentrancy refuses immediately instead of deadlocking.
        assert!(matches!(
            ProjectionLease::acquire(root.path(), &|| Ok(())),
            Err(Error::Locked)
        ));
        assert!(matches!(
            ProjectionLease::try_acquire(root.path()),
            Err(Error::Locked)
        ));

        let try_path = root.path().to_path_buf();
        std::thread::spawn(move || {
            assert!(matches!(
                ProjectionLease::try_acquire(&try_path),
                Err(Error::Locked)
            ));
            assert!(matches!(
                ProjectionLease::acquire_bounded(&try_path),
                Err(Error::Locked)
            ));
        })
        .join()
        .unwrap();

        let wait_path = root.path().to_path_buf();
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let checks = std::cell::Cell::new(0);
            let notified = std::cell::Cell::new(false);
            let _lease = ProjectionLease::acquire(&wait_path, &|| {
                checks.set(checks.get() + 1);
                // Check 1 is before prepare, check 2 is before the first
                // try_lock, and check 3 proves the waiter retried under contention.
                if checks.get() >= 3 && !notified.replace(true) {
                    waiting_tx.send(()).unwrap();
                }
                Ok(())
            })
            .unwrap();
            assert!(checks.get() >= 3);
        });
        waiting_rx.recv().unwrap();
        drop(held);
        waiter.join().unwrap();
    }

    #[test]
    fn acquire_honors_cancellation_while_another_thread_holds_lease() {
        let root = project();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let holder_path = root.path().to_path_buf();
        let holder = std::thread::spawn(move || {
            let _lease = ProjectionLease::acquire(&holder_path, &|| Ok(())).unwrap();
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        locked_rx.recv().unwrap();
        let checks = std::cell::Cell::new(0);
        // Check 3 occurs only after the first try_lock returns WouldBlock.
        let result = ProjectionLease::acquire(root.path(), &|| {
            checks.set(checks.get() + 1);
            if checks.get() == 3 {
                Err(crate::policy::Error::Interrupted)
            } else {
                Ok(())
            }
        });
        assert!(matches!(
            result,
            Err(Error::Policy(crate::policy::Error::Interrupted))
        ));
        assert_eq!(checks.get(), 3);
        release_tx.send(()).unwrap();
        holder.join().unwrap();
    }
}
