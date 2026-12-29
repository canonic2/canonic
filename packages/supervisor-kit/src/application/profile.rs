//! Application data stays separate from lifetime and lock files.
use super::{Failure, Result};
use crate::endpoint::{Lease, Root, RootIdentity, prepare_directory};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug)]
pub enum Profile {
    /// Exclusive root. The application receives its persistent data subdirectory.
    Persistent(PathBuf),
    /// Create a unique directory under this private parent for each launch.
    Temporary(PathBuf),
}

pub(super) struct Directory {
    path: PathBuf,
    temporary: Option<(Root, RootIdentity)>,
    _lease: Option<Lease>,
}

impl Profile {
    pub(super) fn open(&self) -> Result<Directory> {
        match self {
            Self::Persistent(parent) => {
                let root = Root::resolve(parent).map_err(|_| Failure::Profile)?;
                let lease = Lease::acquire(&root, Duration::ZERO).map_err(|_| Failure::Profile)?;
                let path =
                    prepare_directory(root.path().join("data")).map_err(|_| Failure::Profile)?;
                Ok(Directory {
                    path,
                    temporary: None,
                    _lease: Some(lease),
                })
            }
            Self::Temporary(parent) => {
                let parent = prepare_directory(parent).map_err(|_| Failure::Profile)?;
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes).map_err(|_| Failure::Profile)?;
                let name = format!("app-{:032x}", u128::from_le_bytes(bytes));
                let root = Root::resolve(parent.join(name)).map_err(|_| Failure::Profile)?;
                let identity = root.create().map_err(|_| Failure::Profile)?;
                Ok(Directory {
                    path: root.path().to_owned(),
                    temporary: Some((root, identity)),
                    _lease: None,
                })
            }
        }
    }
}

impl Directory {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn cleanup(&mut self) -> Result<()> {
        if let Some((root, identity)) = &self.temporary {
            if root.identity().as_ref().ok() != Some(identity) {
                return Err(Failure::Cleanup);
            }
            std::fs::remove_dir_all(root.path()).map_err(|_| Failure::Cleanup)?;
            self.temporary = None;
        }
        Ok(())
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}
