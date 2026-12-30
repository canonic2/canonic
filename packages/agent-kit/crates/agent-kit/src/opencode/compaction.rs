//! Optional local compaction for a host-owned conversation. No calls,
//! prompt instructions or provider fallbacks are injected. Keep the
//! archive private and reconcile outstanding calls before restoring.
use serde_json::Value;
use std::sync::Arc;
pub mod checkpoint;
mod history;
pub mod inputs;
mod policy;
mod reduction;
mod schedule;
use history::{Archive, Checkpoint};
pub use history::{Binding, Context, Exchange, Replacement};
pub use policy::{Policy, Strategy, Window};
use reduction::Reduction;
pub use reduction::{Detail, Fragment, retry_budget};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("invalid compaction settings")]
    Settings,
    #[error("invalid or unavailable history")]
    History,
    #[error("compaction is in progress")]
    Busy,
    #[error("stale compaction or incompatible route")]
    Stale,
    #[error("context limit cannot be recovered")]
    NoRoom,
}

/// Recompute usage for the current model and active checkpoint. Include
/// fixed instructions and pending work in total. Never include pending
/// work in the history submitted to the summary model.
pub struct Usage<'a> {
    pub route: &'a Binding,
    pub strategy: Strategy,
    pub window: Window,
    pub total: u64,
    pub fixed: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Boundary {
    /// Before delivering any waiting input.
    Pending,
    /// After an assistant response with reusable cache.
    Response,
    /// A new model or expired cache. Cancel any speculative summary.
    Cold,
}

/// A private request for a summary or provider-native checkpoint. The
/// actual target for summaries is chosen by the application.
pub struct Job {
    ticket: Arc<()>,
    route: Binding,
    strategy: Strategy,
    background: bool,
    checkpoint: Option<Replacement>,
    messages: Vec<Value>,
    reduction: Reduction,
}

impl Job {
    /// True when the engine has released this ticket, for example
    /// after interruption, rollback or a route change. Stop polling
    /// and cancel the provider operation when the ticket retires.
    #[must_use]
    pub fn retired(&self) -> bool {
        Arc::strong_count(&self.ticket) == 1
    }

    #[must_use]
    pub fn route(&self) -> &Binding {
        &self.route
    }
    #[must_use]
    pub fn strategy(&self) -> Strategy {
        self.strategy
    }
    /// Resolve an optional summary model under host policy. Return `None`
    /// from the resolver only for an unavailable model. Propagate access
    /// refusals as errors. Never forward native state to another model.
    ///
    /// # Errors
    /// Rejects malformed settings, foreign scopes and resolver denials.
    pub fn target(
        &self,
        settings: &super::config::Settings,
        resolve: impl FnOnce(&str) -> Result<Option<Binding>, Error>,
    ) -> Result<Binding, Error> {
        if self.strategy == Strategy::Summary
            && !matches!(self.checkpoint, Some(Replacement::Native(_)))
            && let Some(value) = settings.values().pointer("/agents/compaction/model")
        {
            let name = value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or(Error::Settings)?;
            if let Some(candidate) = resolve(name)? {
                if !candidate.valid() || candidate.scope != self.route.scope {
                    return Err(Error::Stale);
                }
                return Ok(candidate);
            }
        }
        Ok(self.route.clone())
    }

    #[must_use]
    pub fn background(&self) -> bool {
        self.background
    }
    #[must_use]
    pub fn checkpoint(&self) -> Option<&Replacement> {
        self.checkpoint.as_ref()
    }
    #[must_use]
    pub fn messages(&self) -> &[Value] {
        &self.messages
    }
    #[must_use]
    pub fn shortened(&self) -> bool {
        !matches!(self.reduction, Reduction::Original)
    }
}

pub enum Action {
    Proceed,
    /// Persist the pending decision and authorize any cost before starting.
    Prepare(Job),
    /// An already dispatched request must finish before pending work.
    Wait,
    /// The former job is invalid. Cancel or reconcile it, then plan again.
    Cancel,
    /// Record the new baseline and refresh instructions before delivery.
    Applied {
        manual: Option<String>,
        recovering: bool,
    },
}

struct Active {
    ticket: Arc<()>,
    route: Binding,
    strategy: Strategy,
    background: bool,
    start: usize,
    through: usize,
    replacement: Option<Replacement>,
}

pub struct Engine {
    archive: Archive,
    last: Option<Binding>,
    first: Option<u64>,
    active: Option<Active>,
}

impl Engine {
    /// # Errors
    /// Requires a nonempty private session scope.
    pub fn new(scope: String) -> Result<Self, Error> {
        Self::open(Archive {
            scope,
            ..Archive::default()
        })
    }

    fn open(archive: Archive) -> Result<Self, Error> {
        archive.validate()?;
        Ok(Self {
            archive,
            last: None,
            first: None,
            active: None,
        })
    }

    /// # Errors
    /// Refuses malformed or cross-tenant state. Never replay an unconfirmed
    /// external request from a saved archive.
    pub fn restore(scope: &str, snapshot: Value) -> Result<Self, Error> {
        let archive: Archive = serde_json::from_value(snapshot).map_err(|_| Error::History)?;
        if archive.scope != scope {
            return Err(Error::Stale);
        }
        Self::open(archive)
    }

    /// Preserve original exchanges, the applied checkpoint, manual request
    /// IDs and overflow recovery. Speculative work stays in memory.
    ///
    /// # Errors
    /// Reports serialization failure. Save under the host's exclusive lease.
    pub fn snapshot(&self) -> Result<Value, Error> {
        serde_json::to_value(&self.archive).map_err(|_| Error::History)
    }

    /// # Errors
    /// Rejects missing or foreign model identity.
    pub fn context(&self, route: &Binding) -> Result<Context<'_>, Error> {
        if !route.valid() || route.scope != self.archive.scope {
            return Err(Error::Stale);
        }
        Ok(self.archive.context(route))
    }

    /// Append a whole confirmed exchange, excluding queued input.
    ///
    /// # Errors
    /// Rejects duplicates, broken records and foreground races.
    pub fn record(&mut self, exchange: Exchange) -> Result<(), Error> {
        if self.active.as_ref().is_some_and(|job| !job.background) {
            return Err(Error::Busy);
        }
        if exchange.id.trim().is_empty()
            || exchange.body.is_null()
            || exchange.reduced.as_ref().is_some_and(Value::is_null)
            || self.archive.exchanges.iter().any(|e| e.id == exchange.id)
        {
            return Err(Error::History);
        }
        self.archive.exchanges.push(exchange);
        Ok(())
    }

    /// Keep the first `length` exchanges. Earlier guidance must be restored
    /// by the host. Returns true if a prior job needs cancellation.
    ///
    /// # Errors
    /// Refuses an unavailable boundary.
    pub fn rewind(&mut self, length: usize) -> Result<bool, Error> {
        if length > self.archive.exchanges.len() {
            return Err(Error::History);
        }
        self.archive.exchanges.truncate(length);
        if self
            .archive
            .checkpoint
            .as_ref()
            .is_some_and(|cp| cp.through > length)
        {
            self.archive.checkpoint = None;
        }
        self.first = None;
        self.archive.overflow = false;
        Ok(self.active.take().is_some())
    }

    /// Merge pending manual requests and return the admitted message ID.
    /// Check the global message namespace against other operations first.
    ///
    /// # Errors
    /// Refuses invalid request IDs.
    pub fn request(&mut self, id: &str) -> Result<String, Error> {
        if !id.starts_with("msg_") || !super::api::segment(id) {
            return Err(Error::History);
        }
        if let Some(first) = self.archive.manual.get(id) {
            return Ok(first.clone());
        }
        let first = self
            .archive
            .pending
            .get_or_insert_with(|| id.to_owned())
            .clone();
        self.archive.manual.insert(id.to_owned(), first.clone());
        Ok(first)
    }

    /// Reserve at most one overflow recovery for the exact provider input.
    ///
    /// # Errors
    /// Returns the second rejection to the application.
    pub fn rejected(&mut self, policy: &Policy, input: &str) -> Result<(), Error> {
        if !policy.automatic
            || input.trim().is_empty()
            || self.archive.overflow
            || !self.archive.recovery.insert(input.to_owned())
        {
            return Err(Error::NoRoom);
        }
        self.archive.overflow = true;
        Ok(())
    }
}
