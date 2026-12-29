//! Credential-writer exclusion and the fence shared by foreground and scheduled effects.
use super::home::Home;
use anyhow::{Context, Result, ensure};
use canonic_supervisor_kit::{
    core::{Admission, Permit, Quiescence},
    endpoint::{Lease, Root},
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

pub(super) struct Authority {
    gate: Admission,
    lease: Mutex<Option<Lease>>,
}

impl Authority {
    pub(super) fn acquire(home: &Home) -> Result<Arc<Self>> {
        let root = Root::explicit(home.run().join("w"))?;
        root.prepare()?;
        let lease = Lease::acquire(&root, Duration::ZERO)
            .context("Another auth manager owns credential writes")?;
        Ok(Self::new(Some(lease)))
    }

    fn new(lease: Option<Lease>) -> Arc<Self> {
        let gate = Admission::new();
        gate.ready();
        Arc::new(Self {
            gate,
            lease: Mutex::new(lease),
        })
    }

    #[cfg(test)]
    pub(super) fn fixture() -> Arc<Self> {
        Self::new(None)
    }

    pub(super) fn enter(&self) -> Result<Permit> {
        self.verify()?;
        self.gate
            .enter(false)
            .context("Auth credential authority is paused or fenced")
    }

    pub(super) fn prepare(&self) -> Result<Quiescence> {
        self.verify()?;
        self.gate.quiesce().context("Prepare credential authority")
    }

    pub(super) fn verify(&self) -> Result<()> {
        if let Some(lease) = self
            .lease
            .lock()
            .map_err(|_| anyhow::anyhow!("Credential authority lock failed"))?
            .as_ref()
        {
            lease.verify()?;
        }
        Ok(())
    }

    pub(super) fn release(&self) -> Result<()> {
        let snapshot = self.gate.snapshot();
        ensure!(
            snapshot.handover_fenced && snapshot.work == 0,
            "Credential writer cannot release before its irreversible fence"
        );
        self.lease
            .lock()
            .map_err(|_| anyhow::anyhow!("Credential authority lock failed"))?
            .take();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn credential_authority_never_reopens_after_releasing_its_writer_lease() {
        let temp = assert_fs::TempDir::new().unwrap();
        let home = Home::locate(&super::super::home::Overrides {
            user_dir: Some(temp.path().join(".hub")),
            ..Default::default()
        })
        .unwrap();
        home.private_dir(&home.run()).unwrap();
        let source = Authority::acquire(&home).unwrap();
        assert!(Authority::acquire(&home).is_err());
        assert!(source.release().is_err());
        let work = source.enter().unwrap();
        let mut prepare = source.prepare().unwrap();
        assert!(prepare.fence().is_err());
        assert!(source.enter().is_err());
        drop(work);
        prepare.fence().unwrap();
        source.release().unwrap();
        let successor = Authority::acquire(&home).unwrap();
        assert!(successor.enter().is_ok());
        assert!(source.enter().is_err());
        assert!(prepare.abort().is_err());
    }
}
