//! Concurrent serving generations with explicit, origin-bound obligations.
//!
//! This is separate from exclusive [`crate::worker`] replacement. A generation
//! adapter must keep writer authority in the product's existing exclusive owner.
//! Switching admission here transfers neither authority nor native resources.

use crate::{Error, Result, protocol::Identity};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

/// Native process adapter. Readiness includes artifact/channel authentication
/// and protocol compatibility. Callbacks run without lifecycle locks.
pub trait Backend: Send + Sync + 'static {
    /// Exact authenticated process incarnation, immutable for its lifetime.
    fn identity(&self) -> &Identity;
    /// Prove graceful cleanup and exit of this exact process. Failure retains
    /// the process and its capacity slot; it never authorizes force-stop.
    ///
    /// # Errors
    /// Returns cleanup failure or uncertainty, preserving ownership for retry.
    fn retire(&self, deadline: Instant) -> Result<()>;
}

/// State of an authenticated process, independent of manager writer state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Accepting,
    Draining,
    Retiring,
    CleanupRequired,
    Retired,
}

/// Secret-free inspection of one retained process.
#[derive(Clone, Debug, Serialize)]
pub struct GenerationStatus {
    pub incarnation: String,
    pub build: String,
    pub phase: Phase,
    pub calls: usize,
    pub holds: usize,
}

/// Coherent admission and obligation status. A preparing candidate consumes a
/// slot even before its native process exists.
#[derive(Clone, Debug, Serialize)]
pub struct Status {
    pub closing: bool,
    pub preparing: bool,
    pub limit: usize,
    pub generations: Vec<GenerationStatus>,
}

struct Counts {
    phase: Phase,
    calls: usize,
    holds: usize,
}

struct Slot<B> {
    identity: Identity,
    backend: B,
    counts: Mutex<Counts>,
}

struct State<B> {
    slots: BTreeMap<String, Arc<Slot<B>>>,
    active: String,
    preparing: bool,
    closing: bool,
}

/// Bounded active/draining process set. Product adapters select and coalesce
/// installations before reserving a candidate slot. This type never launches,
/// replays, migrates, or kills application work.
pub struct Pool<B> {
    state: Mutex<State<B>>,
    limit: usize,
    obligations: usize,
}

impl<B: Backend> Pool<B> {
    /// Start with one authenticated, compatible and ready backend.
    /// `limit` includes active, draining, preparing and failed-cleanup processes.
    /// `obligations` bounds calls plus holds in each generation.
    ///
    /// # Errors
    /// Returns invalid limits or an invalid incarnation.
    pub fn new(backend: B, limit: usize, obligations: usize) -> Result<Self> {
        if !(2..=64).contains(&limit) || !(1..=65_536).contains(&obligations) {
            return Err(Error::Options);
        }
        let identity = backend.identity().clone();
        if !crate::protocol::valid_id(&identity.manager_id) {
            return Err(Error::Envelope);
        }
        let active = identity.manager_id.clone();
        Ok(Self {
            state: Mutex::new(State {
                slots: BTreeMap::from([(
                    active.clone(),
                    slot(backend, identity, Phase::Accepting),
                )]),
                active,
                preparing: false,
                closing: false,
            }),
            limit,
            obligations,
        })
    }

    /// Reserve a slot **before** launching a candidate. At most one candidate
    /// may prepare. Dropping an unused reservation releases only that slot;
    /// adapters must positively clean up any process they launched before drop.
    ///
    /// # Errors
    /// Returns draining or capacity without changing the serving generation.
    pub fn prepare(&self) -> Result<Preparation<'_, B>> {
        let mut state = lock(&self.state);
        if state.closing {
            return Err(Error::Draining);
        }
        if state.preparing || state.slots.len() >= self.limit {
            return Err(Error::Capacity);
        }
        state.preparing = true;
        Ok(Preparation {
            pool: self,
            active: true,
        })
    }

    /// Admit an independent call to the current generation atomically with
    /// cutover. The reservation lasts through delivery or uncertain settlement.
    ///
    /// # Errors
    /// Returns draining or capacity; no backend has received the call.
    pub fn admit(&self) -> Result<Call<B>> {
        let state = lock(&self.state);
        if state.closing {
            return Err(Error::Draining);
        }
        let slot = state.slots.get(&state.active).ok_or(Error::Absent)?;
        call(slot, self.obligations, false)
    }

    /// Close independent admission. Existing origin handles remain routable
    /// until their product-owned cleanup has settled.
    pub fn close(&self) {
        let mut state = lock(&self.state);
        state.closing = true;
        for slot in state.slots.values() {
            let mut counts = lock(&slot.counts);
            if counts.phase == Phase::Accepting {
                counts.phase = Phase::Draining;
            }
        }
    }

    /// Retire idle draining generations, retaining failed cleanup for retry.
    /// No backend callback runs while admission or lifecycle locks are held.
    /// A failure does not prevent cleanup of the other eligible processes.
    ///
    /// # Errors
    /// Returns the first cleanup failure after attempting all eligible slots.
    pub fn reap(&self, deadline: Instant) -> Result<()> {
        let candidates: Vec<_> = {
            let state = lock(&self.state);
            state
                .slots
                .values()
                .filter_map(|slot| {
                    let mut counts = lock(&slot.counts);
                    if matches!(counts.phase, Phase::Draining | Phase::CleanupRequired)
                        && counts.calls == 0
                        && counts.holds == 0
                    {
                        counts.phase = Phase::Retiring;
                        Some(slot.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };
        let mut failure = None;
        for slot in candidates {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                slot.backend.retire(deadline)
            }))
            .unwrap_or(Err(Error::Worker));
            let mut state = lock(&self.state);
            let mut counts = lock(&slot.counts);
            if let Err(error) = result {
                counts.phase = Phase::CleanupRequired;
                failure.get_or_insert(error);
            } else {
                counts.phase = Phase::Retired;
                state.slots.remove(&slot.identity.manager_id);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    /// Inspect retained owners without invoking product or native I/O.
    #[must_use]
    pub fn status(&self) -> Status {
        let state = lock(&self.state);
        Status {
            closing: state.closing,
            preparing: state.preparing,
            limit: self.limit,
            generations: state
                .slots
                .values()
                .map(|slot| {
                    let counts = lock(&slot.counts);
                    GenerationStatus {
                        incarnation: slot.identity.manager_id.clone(),
                        build: slot.identity.build.clone(),
                        phase: counts.phase,
                        calls: counts.calls,
                        holds: counts.holds,
                    }
                })
                .collect(),
        }
    }
}

/// Exclusive preparation reservation. Publish a ready backend, or retain an
/// uncertain candidate for cleanup. Never discard a live failed candidate.
pub struct Preparation<'a, B: Backend> {
    pool: &'a Pool<B>,
    active: bool,
}

impl<B: Backend> Preparation<'_, B> {
    /// Atomically select the authenticated, protocol-compatible ready process.
    /// The predecessor immediately drains; admitted calls need not finish first.
    ///
    /// # Errors
    /// Returns the unchanged backend with the error so native ownership cannot
    /// be lost when closing or an invalid/duplicate identity prevents cutover.
    pub fn publish(self, backend: B) -> std::result::Result<(), (Error, B)> {
        self.insert(backend, true)
    }

    /// Retain a launched candidate whose cleanup is unproved. It never accepts
    /// calls and consumes capacity until `reap` proves its retirement.
    ///
    /// # Errors
    /// Returns invalid/duplicate identity together with the still-owned backend.
    pub fn retain(self, backend: B) -> std::result::Result<(), (Error, B)> {
        self.insert(backend, false)
    }

    fn insert(mut self, backend: B, publish: bool) -> std::result::Result<(), (Error, B)> {
        let identity = backend.identity().clone();
        let id = identity.manager_id.clone();
        let mut state = lock(&self.pool.state);
        if !crate::protocol::valid_id(&id) || state.slots.contains_key(&id) {
            return Err((Error::Envelope, backend));
        }
        if publish && state.closing {
            return Err((Error::Draining, backend));
        }
        if publish {
            if let Some(old) = state.slots.get(&state.active) {
                lock(&old.counts).phase = Phase::Draining;
            }
            state.active.clone_from(&id);
        }
        state.slots.insert(
            id,
            slot(
                backend,
                identity,
                if publish {
                    Phase::Accepting
                } else {
                    Phase::CleanupRequired
                },
            ),
        );
        state.preparing = false;
        self.active = false;
        Ok(())
    }
}

impl<B: Backend> Drop for Preparation<'_, B> {
    fn drop(&mut self) {
        if self.active {
            lock(&self.pool.state).preparing = false;
        }
    }
}

/// One dispatch bound to its original native process. Dropping a call is a
/// settlement assertion by the adapter; transport uncertainty must keep it held.
pub struct Call<B> {
    slot: Arc<Slot<B>>,
    limit: usize,
}

impl<B: Backend> Call<B> {
    /// The process to receive this call. Never resolve through the active slot.
    #[must_use]
    pub fn backend(&self) -> &B {
        &self.slot.backend
    }

    /// Keep a product workflow alive past this reply. The product binds this
    /// opaque owner to its exact approval/task/resource handle. It grants no
    /// authority and carries no product payload.
    ///
    /// # Errors
    /// Returns capacity without creating a hold.
    pub fn hold(&self) -> Result<Hold<B>> {
        let mut counts = lock(&self.slot.counts);
        if counts.calls + counts.holds >= self.limit {
            return Err(Error::Capacity);
        }
        counts.holds += 1;
        Ok(Hold {
            slot: self.slot.clone(),
            limit: self.limit,
        })
    }
}

impl<B> Drop for Call<B> {
    fn drop(&mut self) {
        lock(&self.slot.counts).calls -= 1;
    }
}

/// Origin-bound workflow/resource obligation. Release only after the product
/// proves settlement, revocation or exact native cleanup; not on RPC failure.
pub struct Hold<B> {
    slot: Arc<Slot<B>>,
    limit: usize,
}

impl<B: Backend> Hold<B> {
    /// Admit a continuation on its owner, including while that owner drains.
    ///
    /// # Errors
    /// Returns capacity. A live hold prevents retirement independently of calls.
    pub fn admit(&self) -> Result<Call<B>> {
        call(&self.slot, self.limit, true)
    }

    /// Inspect the exact origin for product diagnostics and routing.
    #[must_use]
    pub fn backend(&self) -> &B {
        &self.slot.backend
    }
}

impl<B> Drop for Hold<B> {
    fn drop(&mut self) {
        lock(&self.slot.counts).holds -= 1;
    }
}

fn slot<B>(backend: B, identity: Identity, phase: Phase) -> Arc<Slot<B>> {
    Arc::new(Slot {
        identity,
        backend,
        counts: Mutex::new(Counts {
            phase,
            calls: 0,
            holds: 0,
        }),
    })
}

fn call<B>(slot: &Arc<Slot<B>>, limit: usize, continuation: bool) -> Result<Call<B>> {
    let mut counts = lock(&slot.counts);
    if counts.phase != Phase::Accepting && !(continuation && counts.phase == Phase::Draining) {
        return Err(Error::Draining);
    }
    if counts.calls + counts.holds >= limit {
        return Err(Error::Capacity);
    }
    counts.calls += 1;
    Ok(Call {
        slot: slot.clone(),
        limit,
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
