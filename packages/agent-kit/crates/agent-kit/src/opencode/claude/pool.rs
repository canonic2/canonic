//! Host-driven, exclusive reuse of private Claude sessions. Supply a
//! monotonic clock and drop-safe handles such as `NativeProcess`.
//! Lifecycle decisions do not start a process or access credentials.
mod continuation;
use super::{Binding, Scope};
pub use continuation::{Continuation, Revocation};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::sync::watch;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid Claude session configuration")]
    Configuration,
    #[error("the session directory is unavailable")]
    Directory,
    #[error("the session is in use")]
    Busy,
    #[error("session capacity reached")]
    Capacity,
    #[error("the session has been retired")]
    Retired,
    #[error("unexpected Claude tool continuation")]
    Continuation,
}

#[derive(Clone, Copy)]
pub struct Policy {
    pub idle: Duration,
    pub handover: Duration,
    pub capacity: usize,
}

impl Policy {
    /// Optional `OpenCode` intervals. The host sets its own process cap.
    #[must_use]
    pub fn opencode(capacity: usize) -> Self {
        Self {
            idle: Duration::from_secs(300),
            handover: Duration::from_secs(10),
            capacity,
        }
    }
}

/// Use one generation per compatible prompt, settings, tools, model
/// options and grants. Do not include the secrets themselves.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub scope: Scope<'a>,
    pub session: &'a str,
    pub directory: &'a Path,
    pub generation: &'a str,
}

struct Cached<P> {
    process: P,
    directory: PathBuf,
    generation: String,
    pending: Vec<String>,
    since: Option<Duration>,
}

enum Entry<P> {
    Active {
        token: Weak<()>,
        _cancel: watch::Sender<()>,
    },
    Cached(Cached<P>),
}

/// The host serializes short registry operations only. Each turn can
/// run asynchronously outside the pool with its own exclusive lease.
pub struct Pool<'a, P> {
    scope: Scope<'a>,
    policy: Policy,
    entries: BTreeMap<String, Entry<P>>,
    owners: usize,
    detached: Option<Duration>,
}

/// A checkout removes the process from idle storage. Dropping the
/// lease without returning a confirmed process retires that process.
pub struct Lease<P> {
    id: String,
    token: Arc<()>,
    cancel: watch::Receiver<()>,
    directory: PathBuf,
    generation: String,
    pending: Vec<String>,
    process: Option<P>,
}

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 4096 && !id.chars().any(char::is_control)
}

impl<'a, P> Pool<'a, P> {
    /// Start with one owner. Use separate pools per host scope.
    ///
    /// # Errors
    /// Rejects zero capacity, anonymous sessions and invalid identities.
    pub fn new(scope: Scope<'a>, policy: Policy) -> Result<Self, Error> {
        if policy.capacity == 0
            || !valid(scope.profile)
            || match scope.binding {
                Binding::Anonymous => true,
                Binding::Credential(v) | Binding::Environment(v) => !valid(v),
            }
        {
            return Err(Error::Configuration);
        }
        Ok(Self {
            scope,
            policy,
            entries: BTreeMap::new(),
            owners: 1,
            detached: None,
        })
    }

    /// Attach another owner, or take over during a host reload.
    pub fn attach(&mut self, now: Duration) {
        self.expire(now);
        self.owners = self.owners.saturating_add(1);
        self.detached = None;
    }

    /// Release one owner. After the last release, give a reloading host
    /// the configured interval to reattach.
    pub fn detach(&mut self, now: Duration) {
        if self.owners > 0 {
            self.owners -= 1;
            if self.owners == 0 {
                self.detached = Some(now);
            }
        }
        self.expire(now);
    }

    /// Call on a timer and before dispatch. Active leases survive an
    /// ordinary idle timeout. Handover expiry revokes every lease.
    pub fn expire(&mut self, now: Duration) {
        if self
            .detached
            .is_some_and(|at| now.saturating_sub(at) >= self.policy.handover)
        {
            self.entries.clear();
            return;
        }
        self.entries.retain(|_, entry| match entry {
            Entry::Active { token, .. } => token.strong_count() != 0,
            Entry::Cached(row) => row
                .since
                .is_none_or(|at| now.saturating_sub(at) < self.policy.idle),
        });
    }

    /// Start the idle interval for a parked tool call after the host
    /// observes that its session has gone idle.
    pub fn idle(&mut self, session: &str, now: Duration) {
        if let Some(Entry::Cached(row)) = self.entries.get_mut(session)
            && !row.pending.is_empty()
        {
            row.since = Some(now);
        }
    }

    /// Retire cached state or signal cancellation of an active lease.
    /// The host separately decides whether to remove private checkpoints.
    pub fn remove(&mut self, session: &str) {
        self.entries.remove(session);
    }

    /// Check out the selected child if its full launch identity matches.
    /// Always recheck liveness, grants and the directory before dispatch.
    ///
    /// # Errors
    /// Rejects invalid scope, missing directory, concurrent use or
    /// excess capacity. A different launch generation retires old state.
    pub fn acquire(&mut self, request: Request<'_>, now: Duration) -> Result<Lease<P>, Error> {
        self.expire(now);
        if self.owners == 0
            || self.scope != request.scope
            || !valid(request.session)
            || !valid(request.generation)
            || !request.directory.is_absolute()
        {
            return Err(Error::Configuration);
        }
        let existing = self.entries.get(request.session);
        if matches!(existing, Some(Entry::Active { .. })) {
            return Err(Error::Busy);
        }
        if !request.directory.is_dir() {
            self.remove(request.session);
            return Err(Error::Directory);
        }
        if existing.is_none() && self.entries.len() >= self.policy.capacity {
            return Err(Error::Capacity);
        }
        let (tx, cancel) = watch::channel(());
        let token = Arc::new(());
        let active = Entry::Active {
            token: Arc::downgrade(&token),
            _cancel: tx,
        };
        let (process, pending) = match self.entries.insert(request.session.to_owned(), active) {
            Some(Entry::Cached(cache))
                if cache.directory == request.directory
                    && cache.generation == request.generation =>
            {
                (Some(cache.process), cache.pending)
            }
            _ => (None, Vec::new()),
        };
        Ok(Lease {
            id: request.session.to_owned(),
            token,
            cancel,
            directory: request.directory.to_owned(),
            generation: request.generation.to_owned(),
            process,
            pending,
        })
    }

    /// Return a confirmed reusable process, optionally waiting for tool
    /// IDs in provider order. A pending call pins the child until idle,
    /// explicit retirement or handover expiry.
    ///
    /// # Errors
    /// Consumes and discards invalid, incomplete or revoked checkouts.
    pub fn release(
        &mut self,
        lease: Lease<P>,
        waiting: Vec<String>,
        now: Duration,
    ) -> Result<(), Error> {
        self.expire(now);
        let Some(entry @ Entry::Active { .. }) = self.entries.get_mut(&lease.id) else {
            return Err(Error::Retired);
        };
        if !matches!(entry,Entry::Active{token,..} if token.ptr_eq(&Arc::downgrade(&lease.token))) {
            return Err(Error::Retired);
        }
        let mut ids = std::collections::BTreeSet::new();
        if !lease.pending.is_empty()
            || waiting.len() > 4096
            || waiting.iter().any(|id| !valid(id) || !ids.insert(id))
        {
            return Err(Error::Continuation);
        }
        *entry = Entry::Cached(Cached {
            process: lease.process.ok_or(Error::Retired)?,
            directory: lease.directory,
            generation: lease.generation,
            since: waiting.is_empty().then_some(now),
            pending: waiting,
        });
        self.expire(now);
        Ok(())
    }
}
