//! Application-scoped subscription fan-out. The receiving sessions still
//! enforce their own filters, stream bounds and expiration.

use crate::{
    Change,
    stdio::{ChangeSender, SendChangeError},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// Counts of local enqueue outcomes, independent of final client delivery.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Delivery {
    /// Enqueued to a server's own dispatcher.
    pub queued: usize,
    /// Existing server queue full. The producer decides how to recover.
    pub full: usize,
    /// Registrations removed because their server stopped.
    pub closed: usize,
    /// A receiving server refused the target.
    pub invalid: usize,
}

/// Why a bus operation failed.
#[derive(Debug, thiserror::Error)]
pub enum BusError {
    /// Empty or excessive scope.
    #[error("expected a bus scope of 1 to 256 bytes")]
    Scope,
    /// The configured listener budget is exhausted or invalid.
    #[error("subscription bus capacity exceeded or invalid")]
    Capacity,
    /// The consumer's shared transport is unavailable.
    #[error("subscription bus unavailable")]
    Unavailable,
}

/// Holds one bus registration active until dropped.
#[must_use]
pub struct Registration(Option<Box<dyn FnOnce() + Send + Sync>>);

impl Registration {
    /// Provides cleanup for a custom bus implementation.
    pub fn new(close: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self(Some(Box::new(close)))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(close) = self.0.take() {
            close();
        }
    }
}

/// Replaceable change transport. Use a trusted scope for a group of servers
/// serving the same application and authority boundary. Never use client
/// metadata as a tenant selector. Implementations must bound queued work and
/// avoid blocking on network I/O in dispatch callbacks.
pub trait Bus: Send + Sync {
    /// Connects a server's bounded producer to the selected scope.
    ///
    /// # Errors
    /// Refuses invalid scopes, capacity exhaustion or backend failure.
    fn subscribe(&self, scope: &str, sender: ChangeSender) -> Result<Registration, BusError>;

    /// Offers a change only to registrations in the same scope.
    ///
    /// # Errors
    /// Returns a scope or backend failure. Inspect successful delivery counts
    /// for partial backpressure before deciding whether to coalesce updates.
    fn publish(&self, scope: &str, change: &Change) -> Result<Delivery, BusError>;
}

/// Bounded fan-out between servers in one process.
pub struct MemoryBus {
    capacity: usize,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    next: u64,
    subscribers: BTreeMap<u64, (String, ChangeSender)>,
}

impl MemoryBus {
    /// Creates a shared bus for up to `capacity` server registrations.
    ///
    /// # Errors
    /// Refuses capacities outside 1 to 4096.
    pub fn new(capacity: usize) -> Result<Self, BusError> {
        if !(1..=4096).contains(&capacity) {
            return Err(BusError::Capacity);
        }
        Ok(Self {
            capacity,
            state: Arc::default(),
        })
    }
}

fn check_scope(scope: &str) -> Result<(), BusError> {
    if scope.is_empty() || scope.len() > 256 {
        Err(BusError::Scope)
    } else {
        Ok(())
    }
}

impl Bus for MemoryBus {
    fn subscribe(&self, scope: &str, sender: ChangeSender) -> Result<Registration, BusError> {
        check_scope(scope)?;
        let mut state = self.state.lock().map_err(|_| BusError::Unavailable)?;
        if state.subscribers.len() >= self.capacity {
            return Err(BusError::Capacity);
        }
        let id = state.next;
        state.next = id.checked_add(1).ok_or(BusError::Capacity)?;
        state.subscribers.insert(id, (scope.to_owned(), sender));
        let owner = Arc::downgrade(&self.state);
        Ok(Registration::new(move || {
            if let Some(owner) = owner.upgrade()
                && let Ok(mut state) = owner.lock()
            {
                state.subscribers.remove(&id);
            }
        }))
    }

    fn publish(&self, scope: &str, change: &Change) -> Result<Delivery, BusError> {
        check_scope(scope)?;
        let mut state = self.state.lock().map_err(|_| BusError::Unavailable)?;
        let mut report = Delivery::default();
        state.subscribers.retain(|_, (group, sender)| {
            if group.as_str() == scope {
                match sender.send(change.clone()) {
                    Ok(()) => report.queued += 1,
                    Err(SendChangeError::Full(_)) => report.full += 1,
                    Err(SendChangeError::Invalid(_)) => report.invalid += 1,
                    Err(SendChangeError::Closed(_)) => {
                        report.closed += 1;
                        return false;
                    }
                }
            }
            true
        });
        Ok(report)
    }
}
