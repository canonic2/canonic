//! Ephemeral roots for Windows private side-channel listeners.
pub mod socket;

use canonic_supervisor_kit::{
    Error, Result,
    endpoint::{Lease, Root, RootIdentity},
};
use std::{fs, io, path::PathBuf, time::Duration};

/// Bound Windows nonblocking side-channel retries without a fixed-rate idle poll.
#[derive(Default)]
pub struct IdleBackoff(u64);

impl IdleBackoff {
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.0.max(10);
        self.0 = (delay * 2).min(100);
        Duration::from_millis(delay)
    }

    pub fn reset(&mut self) {
        self.0 = 0;
    }
}

pub struct ScratchRoot {
    root: Root,
    identity: RootIdentity,
}

impl ScratchRoot {
    pub fn create() -> Result<Self> {
        let name = format!("tr-{}", uuid::Uuid::new_v4().simple());
        let root = Root::explicit(std::env::temp_dir().join(name))?;
        let identity = root.create()?;
        Ok(Self { root, identity })
    }

    pub fn path(&self) -> PathBuf {
        self.root.socket(false)
    }

    pub fn acquire(&self) -> Result<Lease> {
        Lease::acquire(&self.root, Duration::ZERO)
    }

    pub fn close(&self) -> Result<()> {
        let path = self.root.path();
        match fs::symlink_metadata(path) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        if self.root.identity()? != self.identity {
            return Err(Error::PrivatePath);
        }
        // Only the original lease owner unlinks the socket. If it was
        // replaced or is still in use, preserve the root and its anchor.
        match fs::symlink_metadata(self.path()) {
            Ok(_) => return Err(Error::PrivatePath),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        // A lease keeps two anchors; the exclusion anchor goes last so a
        // concurrent acquirer never sees a liveness anchor without one.
        let anchors = ["liveness.lock", "manager.lock"].map(|name| path.join(name));
        let mut present = false;
        for anchor in &anchors {
            match fs::symlink_metadata(anchor) {
                Ok(_) => present = true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if present {
            let lease = self.acquire()?;
            lease.verify()?;
            for anchor in &anchors {
                fs::remove_file(anchor)?;
            }
        }
        fs::remove_dir(path)?;
        Ok(())
    }
}

impl Drop for ScratchRoot {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::ScratchRoot;

    #[test]
    fn close_removes_a_served_root_with_both_lease_anchors() {
        let root = ScratchRoot::create().unwrap();
        let directory = root.root.path().to_path_buf();
        {
            let lease = root.acquire().unwrap();
            let endpoint = lease.bind(false).unwrap();
            endpoint.unlink().unwrap();
        }
        assert!(directory.join("liveness.lock").exists());
        root.close().unwrap();
        assert!(!directory.exists());
        root.close().unwrap();
    }
}
