//! Share a running project availability check between authorized threads.
//! No credentials, capabilities, catalogs or invocation decisions are cached.
use super::{Result, Scope, error, invalid};
use std::{
    collections::BTreeMap,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak},
    task::Poll,
    time::{Duration, Instant},
};

/// Identifiers assigned by the host after authenticating this request.
/// Change the revision when access, registration or project identity changes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Request {
    pub scope: Scope,
    pub principal: u64,
    pub thread: u64,
}

#[derive(Clone, Copy)]
pub struct Limits {
    /// Total number of retained thread entries.
    pub capacity: usize,
    /// Both the project sharing window and each thread's own wait budget.
    pub wait: Duration,
    /// Keep an answer for this thread, and retire a stuck lookup after
    /// this much time without an answer.
    pub lifetime: Duration,
}

impl Limits {
    pub const T3: Self = Self {
        capacity: 1_000,
        wait: Duration::from_secs(1),
        lifetime: Duration::from_secs(60),
    };
}

#[derive(Clone, Copy)]
enum State {
    Pending,
    Ready(Instant, Option<bool>),
    Retired,
}

struct Work {
    started: Instant,
    state: Mutex<State>,
    changed: Condvar,
}

impl Work {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn retire(&self) {
        *self.lock() = State::Retired;
        self.changed.notify_all();
    }
}

/// Hand this to a host worker independent of the request's lifetime.
/// Dropping an unfinished probe releases the waiters without an answer.
pub struct Probe(Arc<Work>);

impl Probe {
    /// Publish availability, absence or an inconclusive result. Returns
    /// false after revocation or for a clock earlier than admission.
    #[must_use]
    pub fn finish(self, observed: Instant, available: Option<bool>) -> bool {
        let mut state = self.0.lock();
        if observed < self.0.started || !matches!(*state, State::Pending) {
            return false;
        }
        *state = State::Ready(observed, available);
        self.0.changed.notify_all();
        true
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        if matches!(*state, State::Pending) {
            *state = State::Retired;
            self.0.changed.notify_all();
        }
    }
}

struct Slot {
    joined: Instant,
    work: Arc<Work>,
}

fn recent(now: Instant, since: Instant, limit: Duration) -> bool {
    now.checked_duration_since(since)
        .is_some_and(|age| age < limit)
}

impl Slot {
    fn expired(&self, now: Instant, lifetime: Duration) -> bool {
        let since = match *self.work.lock() {
            State::Ready(at, _) => at,
            State::Pending => self.joined,
            State::Retired => return true,
        };
        now.saturating_duration_since(since) >= lifetime
    }
}

/// A request's observation, never permission to list or call a tool.
/// Dropping one observation leaves the worker and other callers alone.
pub struct Observation {
    slot: Weak<Slot>,
    deadline: Instant,
    lifetime: Duration,
}

impl Observation {
    fn observed(&self, state: State, now: Instant) -> Poll<Option<bool>> {
        match state {
            State::Ready(at, value) if at <= self.deadline && recent(now, at, self.lifetime) => {
                Poll::Ready(value)
            }
            State::Pending if now < self.deadline => Poll::Pending,
            _ => Poll::Ready(None),
        }
    }

    /// An inconclusive result leaves fallback and tool filtering to the host.
    pub fn poll(&self, now: Instant) -> Poll<Option<bool>> {
        let Some(slot) = self.slot.upgrade() else {
            return Poll::Ready(None);
        };
        if now < slot.joined {
            return Poll::Ready(None);
        }
        self.observed(*slot.work.lock(), now)
    }

    /// Block only until the original thread deadline. Use a separate
    /// worker to run the probe. For an event loop use [`Self::poll`].
    #[must_use]
    pub fn wait(&self) -> Option<bool> {
        let slot = self.slot.upgrade()?;
        let mut state = slot.work.lock();
        loop {
            let now = Instant::now();
            if let Poll::Ready(value) = self.observed(*state, now) {
                return value;
            }
            state = slot
                .work
                .changed
                .wait_timeout(state, self.deadline.saturating_duration_since(now))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Host-owned registry. Serialize admission, then release the registry
/// before starting work or waiting. Only a boolean is shared, and only
/// among requests that joined before the check finished.
pub struct Checks {
    limits: Limits,
    slots: BTreeMap<Request, Arc<Slot>>,
}

impl Checks {
    /// # Errors
    /// Requires nonzero capacity and wait, and a lifetime at least as long as the wait.
    pub fn new(limits: Limits) -> Result<Self> {
        if limits.capacity == 0 || limits.wait.is_zero() || limits.lifetime < limits.wait {
            return Err(invalid());
        }
        Ok(Self {
            limits,
            slots: BTreeMap::new(),
        })
    }

    /// Authenticate and resolve current thread capabilities on every request,
    /// including cache hits. Exactly one overlapping caller receives the probe.
    ///
    /// # Errors
    /// Returns the host's refusal, clock overflow or saturation. Never
    /// evicts a waiting thread to start another probe.
    pub fn begin(
        &mut self,
        now: Instant,
        authorize: impl FnOnce() -> Result<Request>,
    ) -> Result<(Observation, Option<Probe>)> {
        let key = authorize()?;
        let limits = self.limits;
        let deadline = now.checked_add(limits.wait).ok_or_else(invalid)?;
        if let Some(slot) = self.slots.get(&key)
            && !slot.expired(now, limits.lifetime)
        {
            if now < slot.joined {
                return Err(invalid());
            }
            let until = slot.joined.checked_add(limits.wait).ok_or_else(invalid)?;
            return Ok((
                Observation {
                    slot: Arc::downgrade(slot),
                    deadline: until.max(now),
                    lifetime: limits.lifetime,
                },
                None,
            ));
        }
        self.slots.remove(&key);
        if self.slots.len() == limits.capacity {
            self.slots
                .retain(|_, slot| !slot.expired(now, limits.lifetime));
        }
        if self.slots.len() == limits.capacity {
            let oldest = self
                .slots
                .iter()
                .filter(|(_, slot)| {
                    now.saturating_duration_since(slot.joined) >= limits.wait
                        || !matches!(*slot.work.lock(), State::Pending)
                })
                .min_by_key(|(_, slot)| slot.joined)
                .map(|(id, _)| *id)
                .ok_or_else(|| error("mcp_busy", "Project discovery capacity reached"))?;
            self.slots.remove(&oldest);
        }
        let running = self
            .slots
            .range(
                Request { thread: 0, ..key }..=Request {
                    thread: u64::MAX,
                    ..key
                },
            )
            .map(|(_, slot)| &slot.work)
            .find(|work| {
                recent(now, work.started, limits.wait) && matches!(*work.lock(), State::Pending)
            });
        let (work, probe) = if let Some(work) = running {
            (Arc::clone(work), None)
        } else {
            let work = Arc::new(Work {
                started: now,
                state: Mutex::new(State::Pending),
                changed: Condvar::new(),
            });
            (Arc::clone(&work), Some(Probe(work)))
        };
        let slot = Arc::new(Slot { joined: now, work });
        let observation = Observation {
            slot: Arc::downgrade(&slot),
            deadline,
            lifetime: limits.lifetime,
        };
        self.slots.insert(key, slot);
        Ok((observation, probe))
    }

    /// Invalidate all thread answers and wake registered waiters for this scope.
    pub fn invalidate(&mut self, scope: Scope) {
        self.slots.retain(|key, slot| {
            if key.scope == scope {
                slot.work.retire();
                return false;
            }
            true
        });
    }
}

impl Drop for Checks {
    fn drop(&mut self) {
        for slot in self.slots.values() {
            slot.work.retire();
        }
    }
}
