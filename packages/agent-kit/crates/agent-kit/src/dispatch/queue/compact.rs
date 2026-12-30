//! Coordinate native compaction separately from replacing portable history.
//! The host owns provider selection, user consent, dispatch and retries.
//! No method submits a command or interprets user text.

use super::{Hold, Schedule, Snapshot, Thread, busy, stale};
use crate::relay::Result;
use serde::{Deserialize, Serialize};

/// Record the reason even when a restart interrupts a retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Manual,
    OnReturn,
    BeforeExpiry,
}

/// One native attempt scoped to this schedule and journal revision.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    id: u64,
    original: u64,
    through: u64,
    high_water: u64,
    trigger: Trigger,
    stopped: bool,
}

impl Attempt {
    #[must_use]
    pub fn id(self) -> u64 {
        self.id
    }

    #[must_use]
    pub fn original(self) -> u64 {
        self.original
    }

    #[must_use]
    pub fn trigger(self) -> Trigger {
        self.trigger
    }

    #[must_use]
    pub fn stopped(self) -> bool {
        self.stopped
    }

    pub(super) fn stop(&mut self) {
        self.stopped = true;
    }

    fn check<S>(self, thread: &Thread<S>) -> Result<()> {
        if thread.archive.is_some()
            || thread.active.is_some()
            || !thread.queue.is_empty()
            || thread.next != self.high_water
            || thread.history.last().map(|record| record.id) != Some(self.through)
        {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn validate<S>(self, state: &Snapshot, thread: &Thread<S>) -> Result<()> {
        if state.pending.is_some()
            || state.limit.is_some()
            || self.original == 0
            || self.original > self.id
            || self.id > state.sequence
            || state.items.iter().any(|item| {
                item.id == self.id
                    || item.id == self.original
                    || item.offer.is_some()
                    || match item.hold {
                        Hold::Paused => false,
                        Hold::Compaction => self.stopped,
                        Hold::Ready | Hold::Rewind => true,
                    }
            })
        {
            return Err(stale());
        }
        self.check(thread)
    }
}

/// Use the result of the compaction itself. A completed provider turn
/// can still contain a failed compaction. Leave uncertain outcomes pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Compacted,
    Failed,
    Cancelled,
}

impl Outcome {
    /// Decide only after matching the receipt to the current native
    /// session and attempt. A terminal without a compaction marker is
    /// insufficient to release the queue.
    #[must_use]
    pub fn codex(receipt: &crate::codex::accounts::Compacted) -> Self {
        match receipt.status.as_str() {
            "completed" if receipt.saw_compaction => Self::Compacted,
            "interrupted" => Self::Cancelled,
            _ => Self::Failed,
        }
    }
}

impl Schedule {
    /// Inspect a pending operation, including after a restart.
    #[must_use]
    pub fn compaction(&self) -> Option<Attempt> {
        self.compact
    }

    /// Hold ready drafts and reserve one native operation. Save the
    /// schedule, journal and external session binding before dispatch.
    ///
    /// # Errors
    /// Requires a settled conversation without conflicting operations.
    pub fn request_compaction<S>(
        &mut self,
        thread: &Thread<S>,
        trigger: Trigger,
    ) -> Result<Attempt> {
        if !self.available_for_compaction(thread) || self.offering() {
            return Err(busy());
        }
        let through = thread.history.last().ok_or_else(stale)?.id;
        let id = self.allocate()?;
        let attempt = Attempt {
            id,
            original: id,
            through,
            high_water: thread.next,
            trigger,
            stopped: false,
        };
        for item in &mut self.items {
            if item.hold == Hold::Ready {
                item.hold = Hold::Compaction;
            }
        }
        self.compact = Some(attempt);
        Ok(attempt)
    }

    fn available_for_compaction<S>(&self, thread: &Thread<S>) -> bool {
        self.archive.is_none()
            && self.limit.is_none()
            && self.pending.is_none()
            && self.compact.is_none()
            && thread.archive.is_none()
            && thread.active.is_none()
            && thread.queue.is_empty()
    }

    fn current_compaction<S>(&self, thread: &Thread<S>, id: u64) -> Result<Attempt> {
        let current = self.compact.filter(|a| a.id == id).ok_or_else(stale)?;
        current.check(thread)?;
        Ok(current)
    }

    /// Reserve another attempt after the host has verified interruption,
    /// the same provider session and authorization to continue. Persist the
    /// new ID first. A disconnect alone does not establish interruption.
    /// A skipped cold timer closes the operation and returns no new ID.
    ///
    /// # Errors
    /// Refuses stale attempts, explicit stops and ID exhaustion.
    pub fn retry_compaction<S>(
        &mut self,
        thread: &Thread<S>,
        id: u64,
        retry: Retry,
    ) -> Result<Option<Attempt>> {
        let mut current = self.current_compaction(thread, id)?;
        if current.stopped {
            return Err(busy());
        }
        if let Retry::SkipColdTimer {
            now_ms,
            expires_at_ms,
        } = retry
            && current.trigger == Trigger::BeforeExpiry
            && expires_at_ms.is_none_or(|end| now_ms >= end)
            && !self.items.iter().any(|item| item.hold == Hold::Compaction)
        {
            self.compact = None;
            return Ok(None);
        }
        current.id = self.allocate()?;
        self.compact = Some(current);
        Ok(Some(current))
    }

    /// Close the matching operation. Only confirmed success may release
    /// its own holds. Any explicit pause survives, including a late stop.
    ///
    /// # Errors
    /// Refuses a different attempt or changed journal.
    pub fn settle_compaction<S>(
        &mut self,
        thread: &Thread<S>,
        id: u64,
        result: Outcome,
    ) -> Result<()> {
        let current = self.current_compaction(thread, id)?;
        self.compact = None;
        let release = result == Outcome::Compacted && !current.stopped;
        for item in &mut self.items {
            if item.hold == Hold::Compaction {
                item.hold = if release { Hold::Ready } else { Hold::Paused };
            }
        }
        Ok(())
    }
}

/// Latest usage from the same provider session and model. For a return
/// decision use the cache lifetime from the last usage update. For an
/// idle timer use the provider's explicit expiration, if known.
#[derive(Clone, Copy)]
pub struct Usage {
    pub tokens: u64,
    pub warm_until_ms: Option<u64>,
}

/// Opt-in thresholds for a host that offers idle compaction.
#[derive(Clone, Copy)]
pub struct Policy {
    pub min_tokens: u64,
    pub lead_ms: u64,
}

impl Policy {
    #[must_use]
    pub const fn t3() -> Self {
        Self {
            min_tokens: 200_000,
            lead_ms: 120_000,
        }
    }

    /// Given the last eligible completed user turn, return the timer
    /// interval, excluding the instant of expiry. Exclude compactions,
    /// changed bindings, inactive threads and pending work in the host.
    /// Recheck these conditions when the timer fires.
    #[must_use]
    pub fn window(self, usage: Usage, now_ms: u64) -> Option<std::ops::Range<u64>> {
        let end = usage.warm_until_ms?;
        (usage.tokens >= self.min_tokens && now_ms < end && self.lead_ms > 0)
            .then(|| end.saturating_sub(self.lead_ms)..end)
    }
}

/// A retry always requires explicit host approval. A timer can also
/// depend on recent cache evidence and the presence of waiting drafts.
#[derive(Clone, Copy)]
pub enum Retry {
    Authorized,
    SkipColdTimer {
        now_ms: u64,
        expires_at_ms: Option<u64>,
    },
}

impl Schedule {
    /// Recheck a client's compact-before-send request against current
    /// host state. Pass no usage for missing evidence or a failed native
    /// compaction. A skipped request leaves the queue and input untouched.
    ///
    /// # Errors
    /// Returns a reservation error for a missing history or exhausted IDs.
    pub fn compact_on_return<S>(
        &mut self,
        thread: &Thread<S>,
        policy: Policy,
        usage: Option<Usage>,
        now_ms: u64,
    ) -> Result<Option<Attempt>> {
        if !self.available_for_compaction(thread)
            || !self.items.is_empty()
            || usage.is_some_and(|u| {
                u.tokens < policy.min_tokens || u.warm_until_ms.is_some_and(|end| now_ms < end)
            })
        {
            return Ok(None);
        }
        self.request_compaction(thread, Trigger::OnReturn).map(Some)
    }
}
