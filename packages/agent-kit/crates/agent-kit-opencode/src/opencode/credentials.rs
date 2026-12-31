//! One refresh coordinator per approved credential and account scope.
//! Only the embedding store holds private values. Share this coordinator
//! across sessions and directories. Keep its runtime alive through settlement.
use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{runtime::Handle, sync::watch, time::timeout};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("credential refresh wait expired")]
    Wait,
    #[error("credential exchange outcome is unknown")]
    Uncertain,
    #[error("credential refresh not authorized")]
    Denied,
    #[error("credential requires sign-in")]
    NeedsAuth,
    #[error("credential store unavailable")]
    Store,
    #[error("credential refresh worker stopped")]
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Current,
    Refreshed,
    Superseded,
    Missing,
}

pub enum Selection<L> {
    Current,
    Missing,
    Stale(L),
}

/// Implement this on a private store bound to one principal, integration
/// and account. Bound storage operations independently. A lease must guard
/// against competing exchanges, including other processes when applicable.
pub trait Store: Send + Sync + 'static {
    type Lease: Send;
    type Replacement: Send;

    /// Acquire the account lock, recheck authorization, read the latest
    /// row and decide whether it still requires renewal.
    fn select(&self) -> impl Future<Output = Result<Selection<Self::Lease>, Error>> + Send;

    /// Dispatch once. Do not retry an uncertain exchange. Use a transport
    /// that yields and supports cancellation at the worker deadline.
    fn exchange(
        &self,
        lease: &mut Self::Lease,
    ) -> impl Future<Output = Result<Self::Replacement, Error>> + Send;

    /// Atomically compare the original revision before publishing. A newer
    /// login or a removed row wins. Mark ambiguous outcomes for recovery
    /// before releasing the lock. The lease must also fail closed on drop
    /// if the runtime exits before this operation can finish.
    fn settle(
        &self,
        lease: Self::Lease,
        result: Result<Self::Replacement, Error>,
    ) -> impl Future<Output = Result<Status, Error>> + Send;
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub wait: Duration,
    pub exchange: Duration,
}

impl Limits {
    /// Optional `OpenCode` 2.7 timing policy.
    #[must_use]
    pub fn opencode() -> Self {
        Self {
            wait: Duration::from_secs(30),
            exchange: Duration::from_secs(300),
        }
    }
}

type Outcome = Result<Status, Error>;

/// A waiter's interest in an exchange. Dropping all tickets or cancelling
/// a wait leaves completion and persistence with the worker.
#[derive(Clone)]
pub struct Ticket(watch::Receiver<Option<Outcome>>);

impl Ticket {
    /// # Errors
    /// Reports a local timeout independently of the eventual store result.
    /// A stopped runtime leaves the credential in need of reconciliation.
    pub async fn wait(&self, limit: Duration) -> Result<Status, Error> {
        let mut receiver = self.0.clone();
        let result = timeout(limit, receiver.wait_for(Option::is_some))
            .await
            .map_err(|_| Error::Wait)?
            .map_err(|_| Error::Stopped)?;
        (*result).ok_or(Error::Stopped)?
    }
}

/// Create a new coordinator after replacing the account or store. Do not
/// duplicate the coordinator for separate waiters on the same credential.
pub struct Refresh<S> {
    runtime: Handle,
    store: Arc<S>,
    limits: Limits,
    active: Mutex<Option<Ticket>>,
}

impl<S: Store> Refresh<S> {
    /// Use a host-owned Tokio runtime with the time driver enabled.
    #[must_use]
    pub fn new(runtime: Handle, store: Arc<S>, limits: Limits) -> Self {
        Self {
            runtime,
            store,
            limits,
            active: Mutex::new(None),
        }
    }

    /// Start or join the current operation. The worker owns the store
    /// through settlement, even after the last waiter goes away.
    ///
    /// # Errors
    /// A lost worker or uncertain result prevents further dispatch on
    /// this coordinator. Reconcile before replacing it.
    pub fn start(&self) -> Result<Ticket, Error> {
        let mut slot = self.active.lock().map_err(|_| Error::Stopped)?;
        if let Some(ticket) = slot.as_ref() {
            let closed = ticket.0.has_changed().is_err();
            match *ticket.0.borrow() {
                None if closed => return Err(Error::Stopped),
                None => return Ok(ticket.clone()),
                Some(Err(e @ (Error::Uncertain | Error::Stopped))) => return Err(e),
                _ => {}
            }
        }
        let (sender, receiver) = watch::channel(None);
        let ticket = Ticket(receiver);
        let store = self.store.clone();
        let limit = self.limits.exchange;
        drop(self.runtime.spawn(async move {
            let result = run(store.as_ref(), limit).await;
            let _ = sender.send_replace(Some(result));
        }));
        *slot = Some(ticket.clone());
        Ok(ticket)
    }

    /// Join a refresh using the configured caller wait. Read the current
    /// credential again from the authorized store after success.
    ///
    /// # Errors
    /// As for [`Self::start`] and [`Ticket::wait`].
    pub async fn refresh(&self) -> Result<Status, Error> {
        self.start()?.wait(self.limits.wait).await
    }
}

async fn run(store: &impl Store, limit: Duration) -> Outcome {
    if limit.is_zero() {
        return Err(Error::Denied);
    }
    let mut lease = match store.select().await? {
        Selection::Current => return Ok(Status::Current),
        Selection::Missing => return Ok(Status::Missing),
        Selection::Stale(lease) => lease,
    };
    let result = timeout(limit, store.exchange(&mut lease))
        .await
        .unwrap_or(Err(Error::Uncertain));
    match store.settle(lease, result).await {
        Err(Error::Store) => Err(Error::Uncertain),
        outcome => outcome,
    }
}
