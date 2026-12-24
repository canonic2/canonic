//! Per-directory MCP lifetime. Schedule setup on a host worker and
//! publish the result only while this exact configuration is still live.
use super::{Attempt, Channel, Error, Lease, Plan, Pool, Scope};
use crate::{
    mcp::Catalog,
    opencode::api::mcp::{Server, Status},
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

type Definitions = BTreeMap<String, Value>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Initial setup under the configured disabled flag.
    Startup,
    /// Explicit request to connect, including a disabled server.
    Connect,
    /// Application-scheduled retry. Never initiates a tool call.
    Retry,
}

struct Pending {
    owner: Arc<()>,
    started: Instant,
    retry: bool,
    preview: Option<Definitions>,
}

enum State<W> {
    Idle,
    Disabled,
    Pending(Pending),
    Ready(Lease<W>),
    Failed,
    NeedsAuth,
}

/// A single server in one directory. Replace the whole manager on a
/// change of principal, environment, account, policy or configuration.
pub struct Managed<'a, W> {
    plan: &'a Plan,
    scope: Scope<'a>,
    state: State<W>,
}

/// Schedule once. Dropping a job or an unpublished outcome abandons it.
pub struct Setup<'a> {
    live: Weak<()>,
    reconnect: bool,
    plan: &'a Plan,
    scope: Scope<'a>,
}

/// Private result for delivery back to the owning directory.
pub struct Outcome<W> {
    live: Weak<()>,
    result: Result<Option<Lease<W>>, Error>,
}

impl<'a, W: Channel> Managed<'a, W> {
    #[must_use]
    pub fn new(plan: &'a Plan, scope: Scope<'a>) -> Self {
        Self {
            plan,
            scope,
            state: State::Idle,
        }
    }

    #[must_use]
    pub fn server(&self) -> Server {
        let status = match &self.state {
            _ if !self.plan.current() => Status::Disabled,
            State::Idle if !self.plan.disabled => Status::Pending,
            State::Idle | State::Disabled => Status::Disabled,
            State::Pending(job) if Arc::weak_count(&job.owner) > 0 => Status::Pending,
            State::Ready(lease) if lease.needs_auth() => Status::NeedsAuth,
            State::Ready(lease) if !lease.is_closed() => Status::Connected,
            State::NeedsAuth => Status::NeedsAuth,
            _ => Status::Failed,
        };
        Server {
            name: self.plan.name().into(),
            status,
            integration: None,
        }
    }

    /// Start or supersede setup. An explicit reconnect can retain the
    /// previous tool descriptions for display. It cannot keep approvals.
    ///
    /// # Errors
    /// Startup runs only once. Retry cannot override a disconnect, a
    /// pending sign-in or a setup still in progress.
    pub fn start(&mut self, trigger: Trigger, now: Instant) -> Result<Setup<'a>, Error> {
        if !self.plan.current() {
            return Err(Error::Closed);
        }
        match trigger {
            Trigger::Startup if !matches!(self.state, State::Idle) || self.plan.disabled => {
                return Err(Error::Denied);
            }
            Trigger::Retry
                if !matches!(self.server().status, Status::Connected | Status::Failed) =>
            {
                return Err(Error::Denied);
            }
            _ => {}
        }
        let preview = match &self.state {
            State::Ready(peer) => peer
                .with_client(|client| client.catalog(Catalog::Tools).cloned())
                .ok()
                .flatten(),
            _ => None,
        };
        let owner = Arc::new(());
        let setup = Setup {
            live: Arc::downgrade(&owner),
            reconnect: trigger == Trigger::Connect,
            plan: self.plan,
            scope: self.scope,
        };
        self.state = State::Pending(Pending {
            owner,
            started: now,
            retry: trigger == Trigger::Retry,
            preview,
        });
        Ok(setup)
    }

    /// Display-only definitions while reconnecting. Never bind or dispatch
    /// until the new lease is ready and the caller has reviewed its list.
    #[must_use]
    pub fn preview(&self) -> Option<&BTreeMap<String, Value>> {
        self.pending()?.preview.as_ref()
    }

    fn pending(&self) -> Option<&Pending> {
        if !self.plan.current() {
            return None;
        }
        match &self.state {
            State::Pending(job) if Arc::weak_count(&job.owner) > 0 => Some(job),
            _ => None,
        }
    }

    /// Remaining model wait for this setup. For parallel servers take
    /// the maximum remaining duration and stop waiting as each settles.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Duration {
        self.pending().map_or(Duration::ZERO, |job| {
            self.plan
                .wait(job.started, now, job.preview.is_some(), job.retry)
        })
    }

    /// Publish exactly once to the initiating directory.
    ///
    /// # Errors
    /// Stale or foreign outcomes drop their own interest and leave the
    /// current state alone. An unsuccessful setup reports its original error.
    pub fn publish(&mut self, outcome: Outcome<W>) -> Result<(), Error> {
        let pending = self.pending().ok_or(Error::Closed)?;
        if !outcome.live.ptr_eq(&Arc::downgrade(&pending.owner)) {
            return Err(Error::Closed);
        }
        self.state = State::Failed;
        self.state = match outcome.result? {
            Some(lease) if lease.is_closed() => return Err(Error::Closed),
            Some(lease) => State::Ready(lease),
            None => State::NeedsAuth,
        };
        Ok(())
    }

    #[must_use]
    pub fn lease(&self) -> Option<&Lease<W>> {
        match &self.state {
            State::Ready(lease) if !lease.is_closed() => Some(lease),
            _ => None,
        }
    }

    /// Release this directory only. For in-flight I/O also cancel the
    /// owning host operation. A late completion cannot reconnect it.
    pub fn disconnect(&mut self) {
        self.state = State::Disabled;
    }
}

impl Setup<'_> {
    /// Publish a sign-in requirement without opening a channel.
    #[must_use]
    pub fn needs_auth<W>(self) -> Outcome<W> {
        Outcome {
            live: self.live,
            result: Ok(None),
        }
    }

    /// Run setup on the application's worker. Acquire the approved channel
    /// and load its tool list if advertised. Initial setup may reuse a valid
    /// snapshot. Explicit reconnects refresh a shared connection.
    /// The host owns worker cancellation and retry scheduling.
    #[must_use]
    pub fn connect<W: Channel>(
        self,
        pool: &mut Pool<W>,
        approve: impl FnMut(&Attempt<'_>) -> bool,
        open: impl FnMut(&Attempt<'_>) -> Result<W, Error>,
    ) -> Outcome<W> {
        self.connect_when(pool, approve, open, || false)
    }

    /// As [`Self::connect`]. If a shared operation is in flight, let the
    /// worker wait for it without holding the client lock. Return true
    /// only after waiting and checking the application's deadline. This
    /// retries lock acquisition alone and never replays a sent request.
    #[must_use]
    pub fn connect_when<W: Channel>(
        self,
        pool: &mut Pool<W>,
        mut approve: impl FnMut(&Attempt<'_>) -> bool,
        open: impl FnMut(&Attempt<'_>) -> Result<W, Error>,
        mut wait: impl FnMut() -> bool,
    ) -> Outcome<W> {
        let current = || self.live.strong_count() != 0 && self.plan.current();
        let setup = || {
            if !current() {
                return Err(Error::Closed);
            }
            let mut plan = self.plan.clone();
            plan.disabled = false;
            let mut refresh = false;
            let lease = pool.acquire(
                &plan,
                &self.scope,
                |attempt| {
                    refresh = self.reconnect && attempt.reuse;
                    current() && approve(attempt) && current()
                },
                open,
            )?;
            loop {
                if !current() {
                    return Err(Error::Closed);
                }
                let result = if refresh {
                    lease.refresh()
                } else {
                    lease
                        .with_client(|client| {
                            if client.server()["capabilities"]["tools"].is_object()
                                && client.catalog(Catalog::Tools).is_none()
                            {
                                client
                                    .refresh(Catalog::Tools)
                                    .map_err(|_| Error::Negotiation)?;
                            }
                            Ok(())
                        })
                        .flatten()
                };
                match result {
                    Err(Error::Busy) if current() && wait() => {}
                    Err(_) if lease.needs_auth() => return Ok(None),
                    Err(error) => return Err(error),
                    Ok(()) => break,
                }
            }
            if !current() {
                return Err(Error::Closed);
            }
            Ok(Some(lease))
        };
        let result = setup();
        Outcome {
            live: self.live,
            result,
        }
    }
}
