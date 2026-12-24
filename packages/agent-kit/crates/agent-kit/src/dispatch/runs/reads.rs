//! Share one fresh, read-only observation among delegated waits.
//! Use one queue for one authorized thread, principal and query shape.
//! The host drives reads, notifications, timeouts and each wait decision.
use std::sync::{Arc, OnceLock, Weak};

// None inside a published slot means the reader or supervisor was dropped.
type Slot<T> = OnceLock<Option<T>>;

/// The queue owns no results. Even an unfinished batch disappears when
/// the last interested waiter leaves before the host starts reading.
pub struct Reads<T> {
    pending: Weak<Slot<T>>,
    active: Weak<Slot<T>>,
}

impl<T> Default for Reads<T> {
    fn default() -> Self {
        Self {
            pending: Weak::new(),
            active: Weak::new(),
        }
    }
}

impl<T> Reads<T> {
    /// Call after the triggering event, before scheduling the next read.
    /// Drop this handle when the wait expires or access is revoked.
    #[must_use]
    pub fn request(&mut self) -> Check<T> {
        if let Some(slot) = self.pending.upgrade() {
            return Check(slot);
        }
        let slot = Arc::new(OnceLock::new());
        self.pending = Arc::downgrade(&slot);
        Check(slot)
    }

    /// Reserve the next batch before reading any state. Calls arriving
    /// after this point must wait for a subsequent read. Poll again on
    /// completion or cancellation. Never reuse a prior transaction.
    #[must_use]
    pub fn begin(&mut self) -> Option<Read<T>> {
        if self
            .active
            .upgrade()
            .is_some_and(|slot| slot.get().is_none())
        {
            return None;
        }
        let slot = std::mem::take(&mut self.pending).upgrade()?;
        self.active = Arc::downgrade(&slot);
        Some(Read { slot })
    }
}

impl<T> Drop for Reads<T> {
    fn drop(&mut self) {
        for batch in [&self.pending, &self.active] {
            if let Some(slot) = batch.upgrade() {
                let _ = slot.set(None);
            }
        }
    }
}

/// One reserved read. Dropping it abandons only this batch.
pub struct Read<T> {
    slot: Arc<Slot<T>>,
}

impl<T> Read<T> {
    /// Publish a single consistent snapshot. Use a `Result` as `T` to share
    /// a storage failure. Recheck access before using a result.
    pub fn finish(self, snapshot: T) {
        let _ = self.slot.set(Some(snapshot));
    }
}

impl<T> Drop for Read<T> {
    fn drop(&mut self) {
        let _ = self.slot.set(None);
    }
}

/// An individual interest in the next snapshot. Never acknowledges or
/// consumes a result for any other waiter.
pub struct Check<T>(Arc<Slot<T>>);

pub enum Status<'a, T> {
    Pending,
    Cancelled,
    Ready(&'a T),
}

impl<T> Check<T> {
    /// Nonblocking. Inspect after the host signals read completion.
    #[must_use]
    pub fn status(&self) -> Status<'_, T> {
        match self.0.get() {
            None => Status::Pending,
            Some(None) => Status::Cancelled,
            Some(Some(snapshot)) => Status::Ready(snapshot),
        }
    }
}
