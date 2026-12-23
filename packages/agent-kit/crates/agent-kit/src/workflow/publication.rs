//! Revalidate reviewed inputs under lock and publish each change with its ledger.
use super::{Change, Kind, Plan};
use crate::{Error, Result, SetupPolicy, storage};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io};

impl Plan {
    /// Apply only after caller confirmation; refuses concurrent file changes.
    ///
    /// # Errors
    /// Returns an error on lock contention, changed reviewed files or publication
    /// failure. A partial-publication error identifies completed and pending agents.
    pub fn apply(self) -> Result<Value> {
        let mut locks = Vec::new();
        // Stable path order avoids cross-process deadlocks and protects entries
        // shared by multiple products/surfaces using this library.
        let paths: BTreeSet<_> = self.changes.iter().map(|c| c.path.clone()).collect();
        for path in paths {
            locks.push(storage::lock(
                &self.context.state,
                &storage::identity(&path),
            )?);
        }
        self.check_inputs()?;
        if self.unchanged() {
            return Ok(self.result("unchanged"));
        }
        let mut completed = Vec::new();
        for (index, change) in self.changes.iter().enumerate() {
            if let Err(error) = self.publish(change) {
                return Err(Error::Partial {
                    completed,
                    pending: self.changes[index..]
                        .iter()
                        .flat_map(|change| change.agents.clone())
                        .collect(),
                    source: Box::new(error),
                });
            }
            completed.extend(change.agents.clone());
        }
        Ok(self.result("applied"))
    }

    /// Recheck a retained plan before the consumer begins another setup phase.
    /// Publication checks these inputs again under the destination locks.
    ///
    /// # Errors
    /// Returns an error if reviewed configuration or ownership bytes changed.
    pub fn check_inputs(&self) -> Result<()> {
        for change in &self.changes {
            Self::validate(change)?;
        }
        Ok(())
    }

    fn result(&self, status: &str) -> Value {
        let mut result = self.review();
        result["status"] = json!(status);
        result["applied"] = json!(true);
        result["configuration_written"] = json!(self.changes.iter().any(|c| c.before != c.after));
        result["registration_verified"] = json!(true);
        result["connected"] = Value::Null;
        result
    }

    /// Run the trusted catalog check before publishing a changed install plan.
    ///
    /// # Errors
    /// Returns a catalog check error without changing any registrations.
    pub fn preflight(&self, policy: SetupPolicy) -> Result<()> {
        if !self.remove && !self.unchanged() {
            let _observed = policy
                .catalog_observer
                .map(|observe| observe(&self.context.program));
            crate::check_catalog(&self.context)?;
        }
        Ok(())
    }

    fn validate(change: &Change) -> Result<()> {
        let legacy_changed = match &change.legacy_ledger {
            Some((legacy_path, legacy_before)) => {
                storage::read(legacy_path)?.as_deref() != Some(legacy_before.as_str())
            }
            None => false,
        };
        if storage::read(&change.path)? != change.before
            || storage::read(&change.ledger)? != change.ledger_before
            || legacy_changed
        {
            return Err(Error::Conflict(format!(
                "Configuration changed after review: {}; run setup again",
                change.path.display()
            )));
        }
        Ok(())
    }
    fn publish(&self, change: &Change) -> Result<()> {
        // Apply already checked fresh bytes under the lock; a change that
        // writes nothing needs no second identical read.
        if self.settled(change) {
            return Ok(());
        }
        Self::validate(change)?;
        let mut record = change.record.clone();
        record.pending = true;
        let pending =
            serde_json::to_string_pretty(&record).map_err(|e| Error::invalid(e.to_string()))?;
        storage::write(
            &change.ledger,
            &pending,
            true,
            change.ledger_before.as_deref(),
        )?;
        // Recheck host bytes after recording intent, before replacing the file.
        if storage::read(&change.path)? != change.before {
            return Err(Error::Conflict(
                "Host configuration changed during setup".into(),
            ));
        }
        if change.before != change.after {
            match &change.after {
                Some(after) => {
                    storage::write(&change.path, after, false, change.before.as_deref())?;
                }
                // Only a whole owned file is removed rather than edited.
                None if change.kind == Kind::Definition => {
                    storage::remove(&change.path)?;
                }
                None => {}
            }
        }
        if storage::read(&change.path)? != change.after {
            return Err(Error::invalid("Registration verification failed"));
        }
        if storage::read(&change.ledger)?.as_deref() != Some(&pending) {
            return Err(Error::Conflict(
                "Setup ownership changed during publication; review it before repair".into(),
            ));
        }
        if self.remove {
            storage::remove(&change.ledger)?;
            return Self::retire_legacy(change);
        }
        record.previous = record.desired.clone();
        record.pending = false;
        storage::write(
            &change.ledger,
            &serde_json::to_string_pretty(&record).map_err(|e| Error::invalid(e.to_string()))?,
            true,
            Some(&pending),
        )?;
        Self::retire_legacy(change)
    }

    /// Remove an earlier per-user record once the project holds its own.
    fn retire_legacy(change: &Change) -> Result<()> {
        if let Some((legacy, _)) = &change.legacy_ledger {
            match storage::remove(legacy) {
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
                other => other?,
            }
        }
        Ok(())
    }
}
