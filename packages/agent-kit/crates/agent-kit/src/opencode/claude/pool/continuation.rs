//! Resume only with a complete, unambiguous set of private tool replies.
use super::{Error, Lease};
use crate::opencode::claude::tools::{Batch, Reply};
use tokio::sync::watch;

pub enum Continuation {
    /// Deliver results in provider order, then pick up the message tail.
    Deliver {
        end: usize,
        replies: Vec<(String, Reply)>,
    },
    /// The host must interrupt the waiting turn before starting again.
    Interrupt,
    /// An incomplete reply set discarded the old process. Replay from
    /// the beginning in a new child without using the previous checkpoint.
    Restart,
}

/// Notification that an active lease was revoked. Race `cancelled` with
/// native I/O and drop the child on cancellation.
#[derive(Clone)]
pub struct Revocation(watch::Receiver<()>);

impl Revocation {
    #[must_use]
    pub fn retired(&self) -> bool {
        self.0.has_changed().is_err()
    }

    pub async fn cancelled(&mut self) {
        let _ = self.0.changed().await;
    }
}

impl<P> Lease<P> {
    #[must_use]
    pub fn revocation(&self) -> Revocation {
        Revocation(self.cancel.clone())
    }

    #[must_use]
    pub fn waiting(&self) -> &[String] {
        &self.pending
    }

    /// Use a batch already authorized for the same scope, session and
    /// turn. Unknown extra IDs are never forwarded to the child.
    ///
    /// # Errors
    /// Rejects revoked leases or an unsolicited continuation.
    pub fn resume(&mut self, mut batch: Batch) -> Result<Continuation, Error> {
        if self.cancel.has_changed().is_err() {
            return Err(Error::Retired);
        }
        if self.pending.is_empty() {
            return Err(Error::Continuation);
        }
        let mut replies = Vec::new();
        for id in std::mem::take(&mut self.pending) {
            let Some(reply) = batch.results.remove(&id) else {
                self.process = None;
                return Ok(Continuation::Restart);
            };
            replies.push((id, reply));
        }
        if batch.aborted {
            return Ok(Continuation::Interrupt);
        }
        Ok(Continuation::Deliver {
            end: batch.end,
            replies,
        })
    }

    /// Take ownership for an exchange. A vacant lease needs a new child.
    ///
    /// # Errors
    /// Rejects retired leases or unresolved tool continuations.
    pub fn take(&mut self) -> Result<Option<P>, Error> {
        if self.cancel.has_changed().is_err() {
            return Err(Error::Retired);
        }
        if !self.pending.is_empty() {
            return Err(Error::Continuation);
        }
        Ok(self.process.take())
    }

    /// Restore the child after the exchange or attach a fresh one.
    ///
    /// # Errors
    /// Rejects revoked, busy and waiting slots.
    pub fn put(&mut self, process: P) -> Result<(), Error> {
        if self.cancel.has_changed().is_err() {
            return Err(Error::Retired);
        }
        if self.process.is_some() || !self.pending.is_empty() {
            return Err(Error::Busy);
        }
        self.process = Some(process);
        Ok(())
    }
}
