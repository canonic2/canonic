//! A user's decision about observing a provider is independent of whether
//! the provider currently has credentials, supports reporting or has limits.
use super::{Error, Snapshot, Update};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Access {
    #[default]
    Unanswered,
    Allowed,
    Denied,
}

/// An outstanding read or subscription. Keep the same ticket through
/// delivery. Selecting a new account requires a new [Monitor].
#[derive(Clone)]
pub struct Ticket(Arc<()>);

/// One provider instance in one environment under one account.
#[derive(Default)]
pub struct Monitor {
    access: Access,
    generation: Arc<()>,
    snapshot: Snapshot,
}

impl Monitor {
    #[must_use]
    pub fn access(&self) -> Access {
        self.access
    }

    /// Return true when the caller should republish the decision. Clear
    /// prior observations and retire all outstanding tickets on a change.
    pub fn set_access(&mut self, access: Access) -> bool {
        if self.access == access {
            return false;
        }
        self.access = access;
        self.generation = Arc::default();
        self.snapshot = Snapshot::default();
        true
    }

    /// The host still authorizes the transport and stops revoked probes.
    #[must_use]
    pub fn ticket(&self) -> Option<Ticket> {
        (self.access == Access::Allowed).then(|| Ticket(Arc::clone(&self.generation)))
    }

    #[must_use]
    pub fn snapshot(&self) -> Option<&Snapshot> {
        (self.access == Access::Allowed).then_some(&self.snapshot)
    }

    /// A retired or foreign probe cannot refresh the snapshot even if its
    /// observation time is newer. Reuse a ticket for subscription updates.
    ///
    /// # Errors
    /// Propagates invalid updates from the current probe only.
    pub fn apply(&mut self, ticket: &Ticket, at: i64, update: Update) -> Result<bool, Error> {
        if !Arc::ptr_eq(&self.generation, &ticket.0) {
            return Ok(false);
        }
        self.snapshot.apply(at, update)
    }
}
