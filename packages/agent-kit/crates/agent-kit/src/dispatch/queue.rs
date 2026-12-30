//! Schedule host-owned drafts across usage limits and asynchronous rewinds.
//! Keep the schedule, draft references and thread journal in the same
//! host transaction. No prompt, credential or attachment is stored here.

use super::{Binding, Delivery, Draft, Thread, busy, stale};
use crate::relay::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};

pub mod compact;
mod rewind;
pub mod routing;
pub mod wake;
pub use rewind::Rewind;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Hold {
    Ready,
    Paused,
    Rewind,
    Compaction,
}

/// A reference in the host's private draft store. Both numbers are
/// scoped to this schedule. A route identifies one provider quota pool.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    id: u64,
    route: u64,
    hold: Hold,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offer: Option<routing::Offer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wake: Option<wake::Ticket>,
}

impl Item {
    #[must_use]
    pub fn id(self) -> u64 {
        self.id
    }

    #[must_use]
    pub fn route(self) -> u64 {
        self.route
    }

    /// A paused draft or an unresolved offer cannot be dispatched.
    #[must_use]
    pub fn held(self) -> bool {
        self.hold != Hold::Ready || self.offer.is_some()
    }

    /// The receipt to reconcile after a restart. Never send this draft
    /// again while the original offer may still be delivered.
    #[must_use]
    pub fn offer(self) -> Option<routing::Offer> {
        self.offer
    }

    /// Recheck the trigger before delivery, including after recovery.
    #[must_use]
    pub fn wake(self) -> Option<wake::Ticket> {
        self.wake
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limit {
    turn: u64,
    route: u64,
}

/// Versioned queue metadata. Save only with its corresponding thread.
/// Restore through [`Schedule::recover`] after authorizing the draft store.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive: Option<super::archive::Ticket>,
    sequence: u64,
    items: VecDeque<Item>,
    #[serde(deserialize_with = "Option::deserialize")]
    limit: Option<Limit>,
    #[serde(deserialize_with = "Option::deserialize")]
    pending: Option<Rewind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compact: Option<compact::Attempt>,
}

/// Optional alternative to the raw draft deque. Commit a claim before
/// submitting it to a provider. Reconcile interrupted turns separately.
#[derive(Default)]
pub struct Schedule {
    pub(super) archive: Option<super::archive::Ticket>,
    sequence: u64,
    items: VecDeque<Item>,
    limit: Option<Limit>,
    pending: Option<Rewind>,
    compact: Option<compact::Attempt>,
}

fn version(archived: bool, compacting: bool, items: &VecDeque<Item>) -> u8 {
    if items.iter().any(|item| item.wake.is_some()) {
        5
    } else if compacting {
        4
    } else if items.iter().any(|item| item.offer.is_some()) {
        3
    } else {
        super::archive::version(archived)
    }
}

impl Schedule {
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            version: version(self.archive.is_some(), self.compact.is_some(), &self.items),
            archive: self.archive,
            sequence: self.sequence,
            items: self.items.clone(),
            limit: self.limit,
            pending: self.pending,
            compact: self.compact,
        }
    }

    /// Restore a queue after recovering its thread. The host must verify
    /// that the revision and draft references belong to the same thread.
    ///
    /// # Errors
    /// Rejects unknown versions, duplicate IDs, inconsistent holds and
    /// maintenance or limits that no longer match the journal.
    pub fn recover<S>(state: Snapshot, thread: &Thread<S>) -> Result<Self> {
        let mut seen = BTreeSet::new();
        let mut offers = BTreeSet::new();
        let mut wakes = BTreeSet::new();
        if state.version
            != version(
                state.archive.is_some(),
                state.compact.is_some(),
                &state.items,
            )
            || state.archive != thread.archive.and_then(super::archive::Status::schedule)
            || thread.archive.is_some()
                && (state.archive.is_none() || !state.items.is_empty() || state.pending.is_some())
            || state.items.iter().any(|item| {
                item.id == 0
                    || item.id > state.sequence
                    || !seen.insert(item.id)
                    || item
                        .wake
                        .is_some_and(|wake| wake.draft() != item.id || !wakes.insert(wake.nonce))
                    || (item.hold == Hold::Compaction && state.compact.is_none())
                    || item.offer.is_some_and(|offer| {
                        state.pending.is_some()
                            || !offer.matches(item.id, thread.next)
                            || !offers.insert(offer.ticket)
                    })
                    || (item.hold == Hold::Rewind
                        && state
                            .pending
                            .is_none_or(|r| r.route.is_none() || r.id() <= item.id))
            })
            || state.limit.is_some_and(|limit| {
                thread.history.last().map(|r| r.id) != Some(limit.turn) || thread.next != limit.turn
            })
        {
            return Err(stale());
        }
        if let Some(request) = state.pending {
            request.check(thread)?;
            if request.id() == 0
                || request.id() > state.sequence
                || seen.contains(&request.id())
                || state
                    .limit
                    .is_some_and(|limit| Some(limit.route) != request.route)
            {
                return Err(stale());
            }
        }
        if let Some(request) = state.compact {
            request.validate(&state, thread)?;
        }
        Ok(Self {
            archive: state.archive,
            sequence: state.sequence,
            items: state.items,
            limit: state.limit,
            pending: state.pending,
            compact: state.compact,
        })
    }

    fn allocate(&mut self) -> Result<u64> {
        if self.archive.is_some() {
            return Err(busy());
        }
        self.sequence = self.sequence.checked_add(1).ok_or_else(stale)?;
        Ok(self.sequence)
    }

    /// Outstanding usage gate as (turn, route), including after a restart.
    #[must_use]
    pub fn limit(&self) -> Option<(u64, u64)> {
        self.limit.map(|limit| (limit.turn, limit.route))
    }

    /// Ordered view including held items.
    pub fn items(&self) -> impl ExactSizeIterator<Item = Item> + '_ {
        self.items.iter().copied()
    }

    /// Register a draft at the back, without releasing existing holds.
    ///
    /// # Errors
    /// Refuses an archived schedule or ID exhaustion.
    pub fn enqueue(&mut self, route: u64) -> Result<u64> {
        let id = self.allocate()?;
        self.items.push_back(Item {
            id,
            route,
            hold: match self.compact {
                Some(attempt) if attempt.stopped() => Hold::Paused,
                Some(_) => Hold::Compaction,
                None => Hold::Ready,
            },
            offer: None,
            wake: None,
        });
        Ok(id)
    }

    /// Remove a queued draft, for example to stash it outside the queue.
    /// A pending steer must be settled first.
    pub fn remove(&mut self, id: u64) -> Option<Item> {
        let index = self.available(id)?;
        self.items.remove(index)
    }

    /// Cancel a set of drafts, including paused ones, in queue order.
    /// Supply IDs from this schedule only. All other holds, including
    /// reservations for steers, remain in place.
    ///
    /// # Errors
    /// A duplicate, missing or offered draft leaves the queue unchanged.
    pub fn remove_many(&mut self, ids: &[u64]) -> Result<Vec<Item>> {
        let selected: BTreeSet<_> = ids.iter().copied().collect();
        if selected.len() != ids.len()
            || self
                .items
                .iter()
                .filter(|i| i.offer.is_none() && selected.contains(&i.id))
                .count()
                != ids.len()
        {
            return Err(stale());
        }
        let mut removed = Vec::with_capacity(ids.len());
        self.items.retain(|item| {
            if selected.contains(&item.id) {
                removed.push(*item);
                false
            } else {
                true
            }
        });
        Ok(removed)
    }

    fn available(&self, id: u64) -> Option<usize> {
        self.items
            .iter()
            .position(|item| item.id == id && item.offer.is_none())
    }

    /// Move one queued draft immediately before another, or to the back
    /// with `None`. Leave holds and pending steer slots in the queue.
    ///
    /// # Errors
    /// Refuses missing or currently offered drafts and identical endpoints.
    pub fn move_before(&mut self, id: u64, before: Option<u64>) -> Result<()> {
        let from = self.available(id).ok_or_else(stale)?;
        let to = match before {
            Some(target) if target == id => return Err(stale()),
            Some(target) => self.available(target).ok_or_else(stale)?,
            None => self.items.len(),
        };
        let item = self.items.remove(from).ok_or_else(stale)?;
        self.items.insert(to - usize::from(from < to), item);
        Ok(())
    }

    /// Explicit Stop. Neither rewind nor compaction can release these holds.
    pub fn pause(&mut self) {
        if let Some(attempt) = &mut self.compact {
            attempt.stop();
        }
        for item in &mut self.items {
            item.hold = Hold::Paused;
        }
    }

    fn release(&mut self) {
        self.limit = None;
        for item in &mut self.items {
            item.hold = Hold::Ready;
        }
    }

    /// Resume all queued work, including an explicit retry after a limit.
    ///
    /// # Errors
    /// Refuses while archived, compacting or rewinding a limited turn.
    pub fn resume(&mut self) -> Result<()> {
        if self.archive.is_some()
            || self.compact.is_some()
            || self.pending.is_some_and(|r| r.route.is_some())
        {
            return Err(busy());
        }
        self.release();
        Ok(())
    }

    /// Prioritize a queued item and release the queue. While rewinding,
    /// delivery waits until the host settles the request.
    ///
    /// # Errors
    /// Refuses during compaction, for a missing ID or a pending limit rewind route.
    pub fn send_now(&mut self, id: u64) -> Result<()> {
        self.send_one(id)?;
        self.release();
        Ok(())
    }

    /// Prioritize and release only this draft, including one already at
    /// the front. Other holds and the thread's usage gate remain intact.
    ///
    /// # Errors
    /// Refuses compaction, missing drafts, pending offers and the limited rewind route.
    pub fn send_one(&mut self, id: u64) -> Result<()> {
        if self.compact.is_some() {
            return Err(busy());
        }
        let index = self.available(id).ok_or_else(stale)?;
        if self.pending.and_then(|r| r.route) == Some(self.items[index].route) {
            return Err(busy());
        }
        let mut item = self.items.remove(index).ok_or_else(stale)?;
        item.hold = Hold::Ready;
        self.items.push_front(item);
        Ok(())
    }

    /// Put newly authored input ahead of follow-ups and release the queue.
    /// No draft can start until an outstanding rewind settles.
    /// During compaction append the draft without releasing any holds.
    ///
    /// # Errors
    /// Refuses an archived schedule or ID exhaustion.
    pub fn submit(&mut self, route: u64) -> Result<u64> {
        if self.compact.is_some() {
            return self.enqueue(route);
        }
        let id = self.allocate()?;
        self.release();
        self.items.push_front(Item {
            id,
            route,
            hold: Hold::Ready,
            offer: None,
            wake: None,
        });
        Ok(id)
    }

    /// Resolve and claim the first eligible draft in one operation.
    /// The callback authorizes the route and supplies the current contents.
    /// A limit, pending maintenance or unresolved offer blocks automatic delivery.
    ///
    /// # Errors
    /// Refuses active threads, mixing raw queued drafts with scheduled
    /// work, failed resolution and invalid bindings. Errors preserve order.
    pub fn begin<S>(
        &mut self,
        thread: &mut Thread<S>,
        fresh: bool,
        resolve: impl FnOnce(Item) -> Result<(Binding, Draft)>,
    ) -> Result<Option<Delivery<S>>> {
        if self.archive.is_some() || thread.archive.is_some() {
            return Err(busy());
        }
        if self.pending.is_some()
            || self.compact.is_some()
            || self.limit.is_some()
            || self.offering()
        {
            return Ok(None);
        }
        if thread.active.is_some() || !thread.queue.is_empty() {
            return Err(busy());
        }
        let Some(index) = self.items.iter().position(|item| !item.held()) else {
            return Ok(None);
        };
        let (binding, draft) = resolve(self.items[index])?;
        let delivery = thread.claim(binding, fresh, Some(draft))?;
        self.items.remove(index);
        Ok(Some(delivery))
    }

    pub(super) fn freeze(&mut self, ticket: super::archive::Ticket) -> VecDeque<Item> {
        self.archive = Some(ticket);
        std::mem::take(&mut self.items)
    }
}
