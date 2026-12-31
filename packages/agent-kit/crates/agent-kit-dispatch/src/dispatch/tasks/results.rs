//! Parent-scoped delivery of host-approved child output. Acknowledgement
//! means the parent accepted that specific batch, not that a worker exited.
use super::{Task, Tasks, busy, error, nonce, stale};
use crate::relay::Result;
use serde::{Deserialize, Serialize};

mod read;
mod start;
pub use read::Consumption;
pub use start::{DeliveryFailures, PromptStart, StartFailure};

const MAX_RESULTS: usize = 100;
const MAX_TEXT: usize = 256 * 1024;

/// An opaque, single-use delivery attempt. Keep receipts private to the host.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Receipt([u8; 16]);

impl Receipt {
    /// A private correlation key for the host's independent delivery log.
    #[must_use]
    pub fn key(self) -> [u8; 16] {
        self.0
    }
}

/// A completed child and only the text approved for its parent.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChildResult {
    pub child: u64,
    pub text: String,
}

/// The host controls the wire representation and authorizes the recipient.
/// Send these results together and acknowledge only confirmed acceptance.
pub struct Batch<'a> {
    pub receipt: Receipt,
    pub results: &'a [ChildResult],
}

/// An ambiguous send has no acknowledgement. Reconcile that attempt first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acknowledgement {
    Accepted,
    /// Confirmed refusal. Do not offer again before this host clock time
    /// unless the parent becomes ready or a sibling finishes.
    RetryAt(u64),
    /// Confirmed refusal. Wait for a readiness signal without polling.
    Blocked,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inbox {
    results: Vec<ChildResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    failures: Vec<DeliveryFailures>,
    #[serde(skip)]
    bytes: usize,
    state: State,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum State {
    #[default]
    Idle,
    Offered {
        receipt: [u8; 16],
        count: usize,
    },
    Unread {
        receipt: [u8; 16],
        count: usize,
        attempt: [u8; 16],
    },
    Held {
        receipt: [u8; 16],
        until: Option<u64>,
    },
}

impl Inbox {
    fn offered_count(&self) -> usize {
        match self.state {
            State::Offered { count, .. } | State::Unread { count, .. } => count,
            State::Held { .. } | State::Idle => 0,
        }
    }

    pub(super) fn restore(&mut self, mut register: impl FnMut(u64) -> bool) -> Result<()> {
        let count = self.results.len();
        self.bytes = self.results.iter().map(|r| r.text.len()).sum();
        if count > MAX_RESULTS
            || self.bytes > MAX_TEXT
            || !self.valid_failures()
            || !self.results.iter().all(|r| register(r.child))
            || match self.state {
                State::Idle => false,
                State::Offered { count: offered, .. } | State::Unread { count: offered, .. } => {
                    offered == 0 || offered > count
                }
                State::Held { .. } => count == 0,
            }
        {
            return Err(stale());
        }
        Ok(())
    }

    fn push(&mut self, child: u64, text: String) -> Result<()> {
        let total = self.bytes.saturating_add(text.len());
        if self.results.len() >= MAX_RESULTS || total > MAX_TEXT {
            return Err(error("agent_results", "Parent result inbox is full"));
        }
        self.results.push(ChildResult { child, text });
        self.bytes = total;
        if matches!(self.state, State::Held { .. }) {
            self.state = State::Idle;
        }
        Ok(())
    }

    fn claim(&mut self, now: u64) -> Result<Option<Batch<'_>>> {
        if self.results.is_empty() {
            return Ok(None);
        }
        match self.state {
            State::Offered { .. } | State::Unread { .. } => return Err(busy()),
            State::Held { until, .. } if until.is_none_or(|time| time > now) => return Ok(None),
            State::Idle | State::Held { .. } => {}
        }
        let ready = self.results.len() - self.failures.iter().filter(|f| f.suspended).count();
        if ready == 0 {
            return Ok(None);
        }
        let receipt = nonce()?;
        if ready < self.results.len() {
            // Retain a durable offered prefix and the relative order of eligible results.
            let failures = &self.failures;
            self.results
                .sort_by_key(|r| failures.iter().any(|f| f.child == r.child && f.suspended));
        }
        self.state = State::Offered {
            receipt,
            count: ready,
        };
        Ok(Some(Batch {
            receipt: Receipt(receipt),
            results: &self.results[..ready],
        }))
    }

    fn consume(&mut self, count: usize) {
        for result in self.results.drain(..count) {
            self.bytes -= result.text.len();
            self.failures.retain(|f| f.child != result.child);
        }
    }

    fn settle(&mut self, sent: Receipt, outcome: Acknowledgement) -> Result<()> {
        let State::Offered { receipt, count } = self.state else {
            return Err(stale());
        };
        if receipt != sent.0 {
            return Err(stale());
        }
        self.state = match outcome {
            Acknowledgement::Accepted => {
                self.consume(count);
                State::Idle
            }
            // A sibling already finished between claim and refusal. Include
            // its result in a fresh offer instead of losing the release event.
            _ if self.results[count..]
                .iter()
                .any(|r| !self.suspended(r.child)) =>
            {
                State::Idle
            }
            Acknowledgement::RetryAt(time) => State::Held {
                receipt,
                until: Some(time),
            },
            Acknowledgement::Blocked => State::Held {
                receipt,
                until: None,
            },
        };
        Ok(())
    }
}

impl Task {
    /// Results a host can use to render a queued notification. This
    /// includes held results but excludes unresolved offers and unread batches.
    /// Claim the current batch before sending a wake. A separate status read
    /// leaves the queue intact until the host confirms delivery.
    #[must_use]
    pub fn queued_results(&self) -> &[ChildResult] {
        if self.stopping {
            return &[];
        }
        self.inbox
            .results
            .get(self.inbox.offered_count()..)
            .unwrap_or_default()
    }

    /// Reconcile this exact prefix against the host delivery log before
    /// acknowledging it. This is not permission to resend.
    #[must_use]
    pub fn offered(&self) -> Option<Batch<'_>> {
        let State::Offered { receipt, count } = self.inbox.state else {
            return None;
        };
        if self.stopping {
            return None;
        }
        Some(Batch {
            receipt: Receipt(receipt),
            results: self.inbox.results.get(..count)?,
        })
    }

    /// Receipt and optional earliest retry time for a refused delivery.
    #[must_use]
    pub fn held(&self) -> Option<(Receipt, Option<u64>)> {
        match self.inbox.state {
            State::Held { receipt, until } if !self.stopping => Some((Receipt(receipt), until)),
            _ => None,
        }
    }

    /// Includes pending, offered, unread and held messages. A stopped parent cannot
    /// deliver or acknowledge them.
    #[must_use]
    pub fn pending_results(&self) -> usize {
        self.inbox.results.len()
    }
}

impl Tasks {
    /// Includes offers, holds and accepted messages awaiting a read receipt.
    /// Do not let a stale parent ID hide an unread result.
    pub(in crate::dispatch) fn released_child(&self, child: u64) -> Result<bool> {
        if child == 0 || child > self.next || self.get(child).is_some() {
            return Err(stale());
        }
        Ok(!self.live.values().any(|task| {
            task.inbox
                .results
                .iter()
                .any(|result| result.child == child)
        }))
    }

    fn inbox(&mut self, parent: u64) -> Result<&mut Inbox> {
        self.live
            .get_mut(&parent)
            .filter(|task| !task.stopping)
            .map(|task| &mut task.inbox)
            .ok_or_else(stale)
    }

    /// Release a settled child and enqueue reviewed text for its live parent.
    /// Failure leaves the child attached. Use `finish` for silent completion.
    ///
    /// # Errors
    /// Refuses a root, an observe-only, stopped or busy child, or a full inbox.
    pub fn finish_with_result(&mut self, child: u64, text: String) -> Result<u64> {
        let task = self.settled(child)?;
        let parent = task.recipient().ok_or_else(stale)?;
        self.inbox(parent)?.push(child, text)?;
        self.release(child, Some(parent));
        Ok(parent)
    }

    /// Claim one batch for the named parent. No new claim is possible after
    /// a lost delivery response until the host resolves the previous one.
    ///
    /// # Errors
    /// Refuses a stopped, missing, waiting or already delivering parent or unavailable randomness.
    pub fn claim_results(&mut self, parent: u64, now: u64) -> Result<Option<Batch<'_>>> {
        if self
            .get(parent)
            .and_then(Task::turn)
            .is_some_and(super::TaskTurn::waiting)
        {
            return Err(busy());
        }
        self.inbox(parent)?.claim(now)
    }

    /// Confirm a specific attempt. Later results stay pending.
    ///
    /// # Errors
    /// Rejects stale, duplicate, stopped and cross-parent receipts.
    pub fn acknowledge(
        &mut self,
        parent: u64,
        receipt: Receipt,
        outcome: Acknowledgement,
    ) -> Result<()> {
        self.inbox(parent)?.settle(receipt, outcome)
    }

    /// Remove one queued result the parent accepted through another
    /// channel. Returns false if it is no longer queued for this parent.
    /// Refresh or cancel the host notification from `Task::queued_results`.
    ///
    /// # Errors
    /// Refuses a missing or stopped parent and a result in an unresolved offer.
    pub fn acknowledge_queued(&mut self, parent: u64, child: u64) -> Result<bool> {
        let inbox = self.inbox(parent)?;
        let Some(index) = inbox
            .results
            .iter()
            .position(|result| result.child == child)
        else {
            return Ok(false);
        };
        if index < inbox.offered_count() {
            return Err(busy());
        }
        inbox.bytes -= inbox.results.remove(index).text.len();
        inbox.failures.retain(|f| f.child != child);
        if inbox.results.is_empty() {
            inbox.state = State::Idle;
        }
        Ok(true)
    }

    /// Release the specific hold after a host-observed readiness event.
    /// A fresh probe finding no background work also qualifies.
    ///
    /// # Errors
    /// Rejects stale receipts, including events from a previous hold.
    pub fn parent_ready(&mut self, parent: u64, held: Receipt) -> Result<()> {
        let inbox = self.inbox(parent)?;
        if !matches!(inbox.state, State::Held { receipt, .. } if receipt == held.0) {
            return Err(stale());
        }
        inbox.state = State::Idle;
        Ok(())
    }
}
