use super::{Channel, Endpoint, Error, Mode, Plan, Routed};
use crate::mcp::{Catalog, Client, Connection, Protocol};
use serde_json::Value;
use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// Use distinct scopes for each trust domain, account and effective launch
/// or credential revision. Include inherited environment and sandbox changes
/// in the revision. The directory identifies the original call site.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub principal: &'a str,
    pub account: Option<&'a str>,
    pub revision: &'a str,
    pub directory: &'a str,
    pub workspace: bool,
}

/// Admission runs for every acquisition, including reuse and fallback.
pub struct Attempt<'a> {
    pub plan: &'a Plan,
    pub scope: &'a Scope<'a>,
    pub protocol: Protocol,
    pub pooled: bool,
    pub reuse: bool,
}

pub(super) type Session<W> = Client<Connection<Routed<W>>>;

enum Negotiation {
    Legacy,
    MissedProbe,
    RequiresDiscovery,
    Configured,
    Failed(Error),
}

struct Peer<W> {
    plan: Plan,
    principal: String,
    account: Option<String>,
    revision: String,
    pooled: bool,
    protocol: Protocol,
    retired: AtomicBool,
    refused: AtomicBool,
    refreshes: AtomicUsize,
    client: Mutex<Option<Session<W>>>,
}

impl<W> Peer<W> {
    fn fresh(attempt: &Attempt<'_>, client: Session<W>) -> Self {
        let Attempt {
            plan,
            scope,
            protocol,
            pooled,
            ..
        } = *attempt;
        Self {
            plan: plan.clone(),
            principal: scope.principal.into(),
            account: scope.account.map(str::to_owned),
            revision: scope.revision.into(),
            pooled,
            protocol,
            retired: AtomicBool::new(false),
            refused: AtomicBool::new(false),
            refreshes: AtomicUsize::new(0),
            client: Mutex::new(Some(client)),
        }
    }

    fn matches(&self, plan: &Plan, scope: &Scope<'_>) -> bool {
        let named = matches!(&plan.endpoint, Endpoint::Remote { oauth, identity, .. }
            if oauth.is_object() || identity.is_some() || scope.account.is_some());
        self.pooled
            && self.plan.same_revision(plan)
            && !self.client.is_poisoned()
            && !self.retired.load(Ordering::Acquire)
            && self.principal == scope.principal
            && self.account.as_deref() == scope.account
            && self.revision == scope.revision
            && (!named || self.plan.name == plan.name)
            && self.plan.mode == plan.mode
            && self.plan.codemode == plan.codemode
            && self.plan.transport_url() == plan.transport_url()
            && self.plan.timeouts == plan.timeouts
            && self.plan.endpoint == plan.endpoint
    }

    fn revoke(&self) {
        self.retired.store(true, Ordering::Release);
        if let Ok(mut slot) = self.client.try_lock() {
            slot.take();
        }
    }
}

/// One directory's interest in this channel. Drop to release. The final
/// release closes the channel even if the pool is still alive.
pub struct Lease<W> {
    peer: Arc<Peer<W>>,
    name: String,
    directory: String,
}

impl<W: Channel> Lease<W> {
    /// A rejected HTTP credential retires all interests on this connection.
    #[must_use]
    pub fn needs_auth(&self) -> bool {
        self.peer.refused.load(Ordering::Acquire)
    }

    /// Count explicit catalog refresh attempts on this connection. Every
    /// holder can observe a reconnect independently. On change, inspect the
    /// shared lists again. Subscribe separately to server notifications.
    #[must_use]
    pub fn refreshes(&self) -> usize {
        self.peer.refreshes.load(Ordering::Acquire)
    }

    /// Refresh the shared tool list and any loaded prompts and skills.
    /// Resource lists and templates are invalidated for lazy discovery.
    /// A remote list error can retain an existing snapshot on a healthy
    /// connection. No tool invocation is replayed.
    ///
    /// # Errors
    /// Returns [`Error::Busy`] during another operation. Retry the list
    /// refresh only after that call completes. Other failures may close
    /// the underlying peer or leave a required catalog unavailable.
    pub fn refresh(&self) -> Result<(), Error> {
        self.with_client(|client| {
            let prompts = client.catalog(Catalog::Prompts).is_some();
            let skills = client.catalog(Catalog::Skills).is_some();
            let tools = client.server()["capabilities"]["tools"].is_object();
            if tools {
                let _ = client.relist(Catalog::Tools);
            }
            client.notify("notifications/resources/list_changed");
            if prompts && !client.channel().1 {
                let _ = client.relist(Catalog::Prompts);
            }
            if skills && !client.channel().1 {
                let _ = client.refresh(Catalog::Skills);
            }
            self.peer.refreshes.fetch_add(1, Ordering::Release);
            if tools && client.catalog(Catalog::Tools).is_none() {
                return Err(Error::Negotiation);
            }
            Ok(())
        })?
    }

    /// A peer lost during another directory's call is no longer ready.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        !self.peer.plan.current()
            || self.peer.retired.load(Ordering::Acquire)
            || self.peer.client.is_poisoned()
    }

    #[must_use]
    pub fn protocol(&self) -> Protocol {
        self.peer.protocol
    }

    #[must_use]
    pub fn shared_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.peer, &other.peer)
    }

    /// Retire all borrowers of this transport. Separately request transport
    /// cancellation if a call may be in flight.
    pub fn revoke(&self) {
        self.peer.revoke();
    }

    /// Access the shared client and its catalogs for a bounded operation.
    /// Direct calls and nested tools inherit this lease's return route.
    /// Do not replace the client. Do not hold the lease lock across a wait
    /// for another call on the same transport.
    ///
    /// # Errors
    /// Rejects overlapping operations, revoked peers and failed connections.
    /// A loss during dispatch can follow an effect. Never replay it.
    pub fn with_client<R>(&self, run: impl FnOnce(&mut Session<W>) -> R) -> Result<R, Error> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        let mut slot = self.peer.client.try_lock().map_err(|e| match e {
            std::sync::TryLockError::WouldBlock => Error::Busy,
            std::sync::TryLockError::Poisoned(_) => Error::Closed,
        })?;
        if self.is_closed() {
            slot.take();
            return Err(Error::Closed);
        }
        let client = slot.as_mut().ok_or(Error::Closed)?;
        client.channel().0.route = Some((self.name.clone(), self.directory.clone()));
        let result = run(client);
        let (channel, failed) = client.channel();
        channel.route = None;
        channel.operation = None;
        if channel.refused {
            self.peer.refused.store(true, Ordering::Release);
        }
        if failed || channel.refused {
            self.peer.retired.store(true, Ordering::Release);
        }
        drop(slot);
        if self.is_closed() {
            self.peer.revoke();
            return Err(Error::Delivery);
        }
        Ok(result)
    }
}

pub struct Pool<W> {
    info: Value,
    capabilities: Value,
    peers: Vec<Weak<Peer<W>>>,
    stdio_probe: Option<Duration>,
}

fn validate(plan: &Plan, scope: &Scope<'_>) -> Result<(), Error> {
    if !plan.current() {
        return Err(Error::Closed);
    }
    if plan.disabled {
        return Err(Error::Denied);
    }
    if [scope.principal, scope.revision, scope.directory]
        .iter()
        .any(|s| s.trim().is_empty())
        || scope.account.is_some_and(|s| s.trim().is_empty())
        || [
            plan.timeouts.startup,
            plan.timeouts.catalog,
            plan.timeouts.execution,
        ]
        .iter()
        .any(std::time::Duration::is_zero)
    {
        return Err(Error::Settings);
    }
    Ok(())
}

impl<W: Channel> Pool<W> {
    /// Select one client identity and implemented capability set for the
    /// lifetime of this pool. Shared transports never advertise roots.
    ///
    /// # Errors
    /// Rejects malformed capabilities or missing client identity.
    pub fn new(info: Value, capabilities: Value) -> Result<Self, Error> {
        if !capabilities.is_object()
            || ["name", "version"]
                .iter()
                .any(|&k| info[k].as_str().is_none_or(|s| s.trim().is_empty()))
        {
            return Err(Error::Settings);
        }
        Ok(Self {
            info,
            capabilities,
            peers: Vec::new(),
            stdio_probe: None,
        })
    }

    /// Bound automatic local discovery and allow fresh private startup
    /// after a missed probe. Each replacement needs separate approval
    /// and gets its own startup budget. Keep an outer deadline in the host.
    /// A discovery pin never falls back to legacy. Remote channels,
    /// established sessions and tools are unaffected.
    ///
    /// # Errors
    /// Refuses a zero probe interval.
    pub fn with_stdio_recovery(mut self, probe: Duration) -> Result<Self, Error> {
        if probe.is_zero() {
            return Err(Error::Settings);
        }
        self.stdio_probe = Some(probe);
        Ok(self)
    }

    /// Open, or reuse an exact modern connection. A rejected discovery
    /// attempt must be dropped before opening an independent legacy channel.
    /// The host enforces the remaining startup budget on transport creation.
    /// With direct-tool negotiation, review `attempt.plan.transport_url()`
    /// on every attempt and construct each channel from `attempt.plan`.
    ///
    /// # Errors
    /// Refuses disabled and unauthorized plans, invalid scopes, unavailable
    /// channels and failed handshakes. No downgrade on ambiguous errors.
    pub fn acquire(
        &mut self,
        plan: &Plan,
        scope: &Scope<'_>,
        mut approve: impl FnMut(&Attempt<'_>) -> bool,
        mut open: impl FnMut(&Attempt<'_>) -> Result<W, Error>,
    ) -> Result<Lease<W>, Error> {
        validate(plan, scope)?;
        self.peers.retain(|handle| handle.strong_count() > 0);
        let local = matches!(plan.endpoint, Endpoint::Local { .. });
        let initial = if plan.mode == Mode::Legacy {
            Protocol::Initialize
        } else {
            Protocol::Discover
        };
        let lease = |peer| Lease {
            peer,
            name: plan.name.clone(),
            directory: scope.directory.into(),
        };
        let mut startup = Instant::now();
        let mut missed_probe = false;
        let mut active = std::borrow::Cow::Borrowed(plan);
        let mut protocol = initial;
        loop {
            let plan = active.as_ref();
            let pooled =
                plan.pool && matches!(protocol, Protocol::Discover) && !(local && scope.workspace);
            let existing = if pooled {
                self.peers
                    .iter()
                    .filter_map(Weak::upgrade)
                    .find(|peer| peer.matches(plan, scope))
            } else {
                None
            };
            let attempt = Attempt {
                plan,
                scope,
                protocol,
                pooled,
                reuse: existing.is_some(),
            };
            if !plan.current() || !approve(&attempt) {
                return Err(Error::Denied);
            }
            if !plan.current() {
                return Err(Error::Closed);
            }
            if let Some(peer) = existing {
                if peer.retired.load(Ordering::Acquire) {
                    return Err(Error::Closed);
                }
                return Ok(lease(peer));
            }
            let client = match self.negotiate(&attempt, startup, &mut open) {
                Ok(client) => client,
                Err(Negotiation::Legacy) => {
                    protocol = Protocol::Initialize;
                    continue;
                }
                Err(Negotiation::MissedProbe) if !missed_probe => {
                    missed_probe = true;
                    if plan.mode == Mode::Auto {
                        protocol = Protocol::Initialize;
                    }
                    active.to_mut().pool = false;
                    startup = Instant::now();
                    continue;
                }
                Err(Negotiation::RequiresDiscovery) if missed_probe && plan.mode == Mode::Auto => {
                    active.to_mut().mode = Mode::Discover;
                    protocol = Protocol::Discover;
                    startup = Instant::now();
                    continue;
                }
                Err(Negotiation::MissedProbe | Negotiation::RequiresDiscovery) => {
                    return Err(Error::Negotiation);
                }
                Err(Negotiation::Configured) => {
                    active.to_mut().dial = None;
                    protocol = initial;
                    continue;
                }
                Err(Negotiation::Failed(error)) => return Err(error),
            };
            if !plan.current() {
                return Err(Error::Closed);
            }
            let peer = Arc::new(Peer::fresh(&attempt, client));
            self.peers.push(Arc::downgrade(&peer));
            return Ok(lease(peer));
        }
    }

    fn negotiate(
        &self,
        attempt: &Attempt<'_>,
        startup: Instant,
        open: impl FnOnce(&Attempt<'_>) -> Result<W, Error>,
    ) -> Result<Session<W>, Negotiation> {
        if startup.elapsed() >= attempt.plan.timeouts.startup {
            return Err(Negotiation::Failed(Error::Negotiation));
        }
        let channel = open(attempt).map_err(Negotiation::Failed)?;
        let local = matches!(attempt.plan.endpoint, Endpoint::Local { .. });
        let mut timeouts = attempt.plan.timeouts;
        if local
            && attempt.plan.mode == Mode::Auto
            && matches!(attempt.protocol, Protocol::Discover)
            && let Some(probe) = self.stdio_probe
        {
            timeouts.startup = timeouts.startup.min(probe);
        }
        let wire = Routed {
            revision: attempt.plan.revision.clone(),
            channel,
            refused: false,
            local,
            timeouts,
            startup,
            operation: None,
            route: (!attempt.pooled)
                .then(|| (attempt.plan.name.clone(), attempt.scope.directory.into())),
        };
        let mut capabilities = self.capabilities.clone();
        if attempt.pooled
            && let Some(fields) = capabilities.as_object_mut()
        {
            fields.remove("roots");
        }
        match Connection::open(wire, attempt.protocol, &self.info, &capabilities) {
            Ok(connection) => Ok(Client::new(connection)),
            Err(error)
                if local
                    && self.stdio_probe.is_some()
                    && (error.code == "mcp_probe_timeout"
                        || (error.code == "mcp_probe_closed"
                            && attempt.plan.mode == Mode::Auto)) =>
            {
                Err(Negotiation::MissedProbe)
            }
            Err(error) if error.code == "mcp_requires_discovery" => {
                Err(Negotiation::RequiresDiscovery)
            }
            Err(error)
                if attempt.plan.codemode
                    && attempt.plan.dial.is_some()
                    && error.code == "mcp_address_rejected" =>
            {
                Err(Negotiation::Configured)
            }
            Err(error)
                if attempt.plan.mode == Mode::Auto
                    && matches!(attempt.protocol, Protocol::Discover)
                    && matches!(error.code.as_str(), "mcp_unsupported" | "mcp_probe_timeout") =>
            {
                Err(Negotiation::Legacy)
            }
            Err(_) => Err(Negotiation::Failed(Error::Negotiation)),
        }
    }

    /// Revoke all connections opened by this pool, including private ones.
    pub fn revoke_all(&mut self) {
        for peer in self.peers.drain(..).filter_map(|weak| weak.upgrade()) {
            peer.revoke();
        }
    }
}
