//! Optional SQLite storage for a supervised group's background work.
//! Use only inside a short shared transaction. The row's key is also its
//! pending-work index, so a wait never needs to load idle provider state.
use super::{Job, Roster};
use crate::{
    Error, Result,
    dispatch::{Binding, workflow::shared::Entries},
    relay, storage,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const LIMIT: usize = 65_536;

/// One authorized supervisor group. Give each group a private, unique name.
#[derive(Clone)]
pub struct Directory {
    prefix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    /// Live jobs and awaited losses that still need reconciliation.
    Pending,
    /// Include idle sessions when deciding which providers to release.
    All,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    generation: [u8; 16],
    roster: Value,
}

/// A private observation for a conditional update. Discard it after use.
pub struct Observed {
    directory: Directory,
    generation: [u8; 16],
    roster: Roster,
}

fn changed() -> Error {
    Error::Conflict("Provider roster changed or unavailable".into())
}

fn pending(roster: &Roster) -> bool {
    roster
        .jobs()
        .any(|job| job.loss.is_none() || job.item.awaited)
}

impl Directory {
    /// # Errors
    /// Rejects an empty group identity.
    pub fn new(group: &str) -> Result<Self> {
        if group.trim().is_empty() {
            return Err(Error::invalid("Missing provider group"));
        }
        let id = storage::hex(&Sha256::digest(group.as_bytes()));
        Ok(Self {
            prefix: format!("agent-kit/rosters/{id}/"),
        })
    }

    fn prefix_for(&self, busy: bool) -> String {
        let state = if busy { "pending" } else { "idle" };
        format!("{}{state}/", self.prefix)
    }

    fn key(&self, session: u64, busy: bool) -> String {
        format!("{}{session}", self.prefix_for(busy))
    }

    /// Read session IDs only. Always check for other session users before
    /// release. Use the full directory for rollback and notice delivery.
    ///
    /// # Errors
    /// Rejects malformed keys, duplicate sessions and over 65,536 matches.
    pub fn sessions(&self, db: &Entries<'_>, selection: Selection) -> Result<BTreeSet<u64>> {
        let mut ids = BTreeSet::new();
        for busy in [true, false] {
            if !busy && selection == Selection::Pending {
                break;
            }
            let prefix = self.prefix_for(busy);
            for key in db.keys(&prefix, LIMIT - ids.len())? {
                let id = key[prefix.len()..].parse::<u64>().map_err(|_| changed())?;
                if self.key(id, busy) != key || !ids.insert(id) {
                    return Err(changed());
                }
            }
        }
        Ok(ids)
    }

    fn row(&self, db: &Entries<'_>, id: u64) -> Result<Option<(bool, Row)>> {
        let busy = db.get::<Row>(&self.key(id, true))?;
        let idle = db.get::<Row>(&self.key(id, false))?;
        match (busy, idle) {
            (Some(row), None) => Ok(Some((true, row))),
            (None, Some(row)) => Ok(Some((false, row))),
            (None, None) => Ok(None),
            (Some(_), Some(_)) => Err(changed()),
        }
    }

    /// Register one authorized session. Keep run history and other provider
    /// metadata in separate host keys within this transaction.
    ///
    /// # Errors
    /// Rejects duplicate sessions and storage failures.
    pub fn insert(&self, db: &Entries<'_>, roster: &Roster) -> Result<()> {
        if self.row(db, roster.session)?.is_some() {
            return Err(changed());
        }
        self.write(db, roster)
    }

    fn write(&self, db: &Entries<'_>, roster: &Roster) -> Result<()> {
        let mut generation = [0; 16];
        getrandom::fill(&mut generation).map_err(|_| changed())?;
        let key = self.key(roster.session, pending(roster));
        db.set(
            &key,
            &json!({"generation":generation, "roster":roster.snapshot()}),
        )
    }

    /// Supply the authorized binding and session. Recheck each job before use.
    ///
    /// # Errors
    /// Rejects missing, malformed, mismatched and unauthorized observations.
    pub fn observe(
        &self,
        db: &Entries<'_>,
        binding: &Binding,
        session: u64,
        authorize: impl FnMut(&Job) -> bool,
    ) -> Result<Observed> {
        let (busy, row) = self.row(db, session)?.ok_or_else(changed)?;
        let roster =
            Roster::recover(row.roster, binding, session, authorize).map_err(|_| changed())?;
        if pending(&roster) != busy {
            return Err(changed());
        }
        Ok(Observed {
            directory: self.clone(),
            generation: row.generation,
            roster,
        })
    }
}

impl Observed {
    #[must_use]
    pub fn roster(&self) -> &Roster {
        &self.roster
    }

    fn current(&self, db: &Entries<'_>) -> Result<Roster> {
        let current =
            self.directory
                .observe(db, &self.roster.binding, self.roster.session, |_| true)?;
        if current.generation != self.generation || current.roster != self.roster {
            return Err(changed());
        }
        Ok(current.roster)
    }

    /// Commit a pure edit such as `Roster::provider_closed` after checking
    /// current authority and any host-owned metadata in the same transaction.
    /// Propagate errors to the transaction so all edits roll back together.
    ///
    /// # Errors
    /// Refuses a stale observation, changed identity or failed edit.
    pub fn update(
        &self,
        db: &Entries<'_>,
        edit: impl FnOnce(&mut Roster) -> relay::Result<()>,
    ) -> Result<()> {
        let mut next = self.roster.clone();
        edit(&mut next).map_err(|_| changed())?;
        if next.session != self.roster.session || next.binding != self.roster.binding {
            return Err(changed());
        }
        let was_pending = pending(&self.current(db)?);
        self.directory.write(db, &next)?;
        if was_pending != pending(&next) {
            db.delete(&self.directory.key(next.session, was_pending))?;
        }
        Ok(())
    }

    /// Forget a released session after all notices and jobs have retired.
    ///
    /// # Errors
    /// Refuses a changed or nonempty roster.
    pub fn remove(&self, db: &Entries<'_>) -> Result<()> {
        if !self.current(db)?.jobs.is_empty() {
            return Err(changed());
        }
        db.delete(&self.directory.key(self.roster.session, false))?;
        Ok(())
    }
}
