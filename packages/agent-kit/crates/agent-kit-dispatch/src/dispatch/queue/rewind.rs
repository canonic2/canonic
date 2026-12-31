//! Holds belong to a pending request until a host action supersedes them.
use super::{Hold, Limit, Schedule, Thread, busy, stale};
use crate::{dispatch::Record, relay::Result};
use serde::{Deserialize, Serialize};

/// A host-managed checkpoint operation scoped to one queue. Supply
/// the request ID when settling an asynchronous result.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rewind {
    id: u64,
    through: u64,
    latest: u64,
    high_water: u64,
    pub(super) route: Option<u64>,
}

impl Rewind {
    #[must_use]
    pub fn id(self) -> u64 {
        self.id
    }

    /// Last retained turn, or zero to remove all settled turns.
    #[must_use]
    pub fn through(self) -> u64 {
        self.through
    }

    pub(super) fn check<S>(self, thread: &Thread<S>) -> Result<()> {
        if thread.archive.is_some()
            || thread.active.is_some()
            || thread.next != self.high_water
            || thread.history.last().map(|r| r.id) != Some(self.latest)
            || self.latest <= self.through
        {
            return Err(stale());
        }
        thread.through(self.through)?;
        Ok(())
    }
}

impl Schedule {
    /// Record a host-confirmed limit on the most recently settled attempt.
    ///
    /// # Errors
    /// Rejects stale turns, conflicting routes and rewinds already in progress.
    pub fn limited<S>(&mut self, thread: &Thread<S>, turn: u64, route: u64) -> Result<()> {
        if self.archive.is_some()
            || thread.archive.is_some()
            || self.pending.is_some()
            || self.compact.is_some()
            || thread.next != turn
            || thread.history.last().map(|r| r.id) != Some(turn)
            || self
                .limit
                .is_some_and(|limit| limit.route != route || limit.turn != turn)
        {
            return Err(stale());
        }
        self.limit = Some(Limit { turn, route });
        Ok(())
    }

    /// Release only the usage gate after a confirmed reset. Holds set by
    /// Stop or a rewind remain in effect.
    ///
    /// # Errors
    /// Refuses stale reset notifications.
    pub fn reset_limit(&mut self, turn: u64, route: u64) -> Result<()> {
        if self.limit() != Some((turn, route)) {
            return Err(stale());
        }
        self.limit = None;
        Ok(())
    }

    /// Persist this request with its holds before starting the native rewind.
    /// A newer request takes over all unmodified holds. The host serializes
    /// native changes and reconciles any superseded operation.
    ///
    /// # Errors
    /// Requires an idle thread, at least one discarded turn, a retained
    /// boundary and a matching latest turn.
    pub fn request_rewind<S>(&mut self, thread: &Thread<S>, through: u64) -> Result<Rewind> {
        if thread.active.is_some() || self.compact.is_some() || self.offering() {
            return Err(busy());
        }
        let latest = thread.history.last().ok_or_else(stale)?.id;
        if self
            .limit
            .is_some_and(|limit| limit.turn != latest || limit.turn != thread.next)
        {
            return Err(stale());
        }
        if let Some(prior) = self.pending {
            prior.check(thread)?;
        }
        let route = self
            .limit
            .map(|limit| limit.route)
            .or_else(|| self.pending.and_then(|r| r.route));
        let mut request = Rewind {
            id: 0,
            through,
            latest,
            high_water: thread.next,
            route,
        };
        request.check(thread)?;
        request.id = self.allocate()?;
        if self.limit.is_some() {
            for item in &mut self.items {
                if item.hold == Hold::Ready {
                    item.hold = Hold::Rewind;
                }
            }
        }
        self.pending = Some(request);
        Ok(request)
    }

    /// Recover the exact operation for reconciliation after restart.
    #[must_use]
    pub fn pending(&self) -> Option<Rewind> {
        self.pending
    }

    fn settle(&mut self, success: bool) {
        self.pending = None;
        for item in &mut self.items {
            if item.hold == Hold::Rewind {
                item.hold = if success { Hold::Paused } else { Hold::Ready };
            }
        }
    }

    /// Apply a confirmed rewind, preserving its holds until explicit input.
    ///
    /// # Errors
    /// Rejects superseded requests or a journal changed during the rewind.
    pub fn complete_rewind<S>(&mut self, thread: &mut Thread<S>, id: u64) -> Result<Vec<Record>> {
        let request = self.pending.filter(|r| r.id == id).ok_or_else(stale)?;
        request.check(thread)?;
        let detached = thread.rewind(request.through)?;
        self.limit = None;
        self.settle(true);
        Ok(detached)
    }

    /// Release only this request's holds on a confirmed failure. Keep
    /// waiting on any unresolved usage limit. Reconcile uncertain outcomes
    /// before calling this method.
    ///
    /// # Errors
    /// Rejects superseded or repeated replies.
    pub fn fail_rewind(&mut self, id: u64) -> Result<()> {
        if self.pending.is_none_or(|r| r.id != id) {
            return Err(stale());
        }
        self.settle(false);
        Ok(())
    }
}
