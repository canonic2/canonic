//! Reconcile a failed parent wake before making another delivery attempt.
use super::{Acknowledgement, Inbox, Receipt, Result, State, Task, Tasks, busy, stale};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Host classification of the root cause of a failed start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartFailure {
    Transient,
    BackgroundBusy,
    UsageLimit,
    Permission,
    Validation,
}

impl StartFailure {
    fn retryable(self) -> bool {
        matches!(self, Self::Transient | Self::BackgroundBusy)
    }
}

/// Evidence from the current attempt. Missing replies stay uncertain.
/// A prompt dropped during interruption is distinct from a failed launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptStart {
    FailedBeforeDelivery(StartFailure),
    DroppedOnInterrupt(StartFailure),
    Delivered,
    Unknown,
}

impl PromptStart {
    /// Delay for a failed continuation launch, using only the immediately
    /// preceding consecutive failed starts in that chain. Never infer these
    /// from a worker's exit code or reuse the crash recovery counter.
    #[must_use]
    pub fn continuation_delay(self, prior_failures: usize, delays: &[u64]) -> Option<u64> {
        match self {
            Self::FailedBeforeDelivery(reason) if reason.retryable() => {
                delays.get(prior_failures).copied()
            }
            _ => None,
        }
    }
}

/// Per-result delivery attempts that definitively failed before acceptance.
/// Suspended results stay queued for host review or another delivery channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryFailures {
    pub child: u64,
    pub count: u32,
    pub suspended: bool,
}

impl Inbox {
    pub(in crate::dispatch::tasks) fn tracks_starts(&self) -> bool {
        !self.failures.is_empty()
    }

    pub(super) fn suspended(&self, child: u64) -> bool {
        self.failures
            .iter()
            .any(|f| f.child == child && f.suspended)
    }

    pub(super) fn valid_failures(&self) -> bool {
        let mut seen = BTreeSet::new();
        self.failures.len() <= self.results.len()
            && self.failures.iter().all(|f| {
                f.count > 0
                    && seen.insert(f.child)
                    && self
                        .results
                        .iter()
                        .position(|r| r.child == f.child)
                        .is_some_and(|index| !f.suspended || index >= self.offered_count())
            })
    }

    fn reject_start(
        &mut self,
        receipt: Receipt,
        reason: StartFailure,
        now: u64,
        delays: &[u64],
    ) -> Result<()> {
        let State::Offered {
            receipt: key,
            count,
        } = self.state
        else {
            return Err(stale());
        };
        if key != receipt.0 {
            return Err(stale());
        }
        let mut next = self.failures.clone();
        let mut deadline: Option<u64> = None;
        for result in &self.results[..count] {
            let id = result.child;
            let previous = next.iter().find(|f| f.child == id).map_or(0, |f| f.count);
            let delay = delays
                .get(previous as usize)
                .copied()
                .filter(|_| reason.retryable());
            if let Some(delay) = delay {
                let at = now.checked_add(delay).ok_or_else(stale)?;
                deadline = Some(deadline.map_or(at, |current| current.max(at)));
            }
            next.retain(|f| f.child != id);
            next.push(DeliveryFailures {
                child: id,
                count: previous.saturating_add(1),
                suspended: delay.is_none() && reason != StartFailure::BackgroundBusy,
            });
        }
        let outcome = deadline.map_or(Acknowledgement::Blocked, Acknowledgement::RetryAt);
        self.settle(receipt, outcome)?;
        self.failures = next;
        Ok(())
    }
}

impl Task {
    /// Inspect only this parent's outstanding failures, including holds.
    #[must_use]
    pub fn delivery_failures(&self) -> &[DeliveryFailures] {
        &self.inbox.failures
    }
}

impl Tasks {
    /// Resolve an offered batch whose parent rejected the prompt before
    /// accepting any results. Count each child separately. Use one clock
    /// unit for `now` and `delays`. A shared retry takes the longest delay.
    /// Background contention can wait for readiness beyond the timer budget.
    /// A new sibling still releases the hold, never a suspension.
    ///
    /// # Errors
    /// Leaves the offer intact for delivered or uncertain prompts, stale
    /// receipts, stopped parents and clock overflow.
    pub fn failed_delivery(
        &mut self,
        parent: u64,
        receipt: Receipt,
        evidence: PromptStart,
        now: u64,
        delays: &[u64],
    ) -> Result<()> {
        let reason = match evidence {
            PromptStart::FailedBeforeDelivery(reason) | PromptStart::DroppedOnInterrupt(reason) => {
                reason
            }
            PromptStart::Delivered | PromptStart::Unknown => return Err(stale()),
        };
        self.inbox(parent)?
            .reject_start(receipt, reason, now, delays)
    }

    /// Authorize another delivery cycle for one suspended child result.
    /// The host must first resolve the cause and renew authorization.
    /// This does not send anything.
    ///
    /// # Errors
    /// Refuses outstanding offers, missing suspensions and stopped parents.
    pub fn resume_delivery(&mut self, parent: u64, child: u64) -> Result<()> {
        let inbox = self.inbox(parent)?;
        if inbox.offered_count() != 0 {
            return Err(busy());
        }
        if !inbox.suspended(child) {
            return Err(stale());
        }
        inbox.failures.retain(|f| f.child != child);
        inbox.state = State::Idle;
        Ok(())
    }
}
