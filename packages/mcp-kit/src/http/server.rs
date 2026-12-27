//! A blocking Streamable HTTP server over `std::net`, behind the `http-server` feature.
//!
//! [`serve`] runs a [`Handler`] over a bound [`TcpListener`]. An accept thread
//! starts one thread per connection, which reads the request, checks it with the
//! [`Endpoint`] and writes its response. The calling thread is
//! the dispatcher: it owns the one [`Session`] and the shared scheduler, and it
//! never writes to a socket. Each POST is independent; the dispatcher gives every
//! admitted request a server-unique ID and restores the client's ID in replies.

mod admission;
mod connection;
#[cfg(feature = "tower")]
pub mod tower;

use super::{
    Admitted, Endpoint, EndpointOptions, EndpointPolicy, Grant, ResourceServer, Response,
    ScopePolicy, TokenVerifier,
};
use crate::{
    json,
    rpc::{self, RpcError},
    session::{Inbound, Session},
    stdio::{
        self, CHANGE_BUFFER, Handler, Options, Outgoing, PROGRESS_BUFFER, ServeError, Trace,
        Wakeup,
        scheduler::{Scheduler, Submission},
    },
    subscription::SUBSCRIPTION_KEY,
    tool::{Catalog, ToolCall},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

#[cfg(test)]
mod tests;

/// The default number of connections served at once.
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;
/// The most connections [`HttpOptions::max_connections`] allows.
pub const MAX_CONNECTIONS: usize = 1024;
/// The default time to receive a request's line, headers and body.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// The default time one response write may take.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// The default interval between keep-alive comments on a quiet listen stream.
pub const DEFAULT_KEEP_ALIVE: Duration = Duration::from_secs(15);
/// The longest request line, in bytes, including its line break.
pub const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
/// The largest header section, in bytes.
pub const MAX_HEADER_BYTES: usize = 32 * 1024;
/// The most header fields in one request.
pub const MAX_HEADER_FIELDS: usize = 100;
/// Notifications one listen stream may have pending before it is ended.
pub const LISTEN_BUFFER: usize = 64;

/// How the HTTP server listens, bounds its connections and protects requests.
#[derive(Debug, Clone)]
pub struct HttpOptions {
    /// The exact endpoint path, `/mcp` by default.
    pub path: String,
    /// Browser origins allowed to call the endpoint; see [`EndpointOptions`].
    pub allowed_origins: Vec<String>,
    /// Connections served at once, within 1..=[`MAX_CONNECTIONS`]. Others get `503`.
    pub max_connections: usize,
    /// Time from accept to a complete request, within 1..=60 seconds.
    pub read_timeout: Duration,
    /// Time one response write may take, within 1..=300 seconds.
    pub write_timeout: Duration,
    /// Keep-alive interval for quiet listen streams, within 1..=300 seconds.
    pub keep_alive: Duration,
    /// Bearer token protection; `None` authenticates no one.
    pub authorization: Option<HttpAuthorization>,
    /// An embedded authorization server answering on the same listener. Its
    /// issuer must be listed by [`Self::authorization`]'s resource.
    #[cfg(feature = "authorization-server")]
    pub authorization_server: Option<Arc<crate::oauth::AuthorizationServer>>,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            path: super::DEFAULT_PATH.to_owned(),
            allowed_origins: Vec::new(),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            read_timeout: DEFAULT_READ_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            keep_alive: DEFAULT_KEEP_ALIVE,
            authorization: None,
            #[cfg(feature = "authorization-server")]
            authorization_server: None,
        }
    }
}

/// How the server checks bearer tokens.
///
/// The verifier runs on each request's connection thread before its body is
/// read; the policy runs there too, once the request is parsed. Neither runs
/// on the dispatcher.
#[derive(Clone)]
pub struct HttpAuthorization {
    /// The resource identity, metadata and challenges.
    pub resource: ResourceServer,
    /// Decides whether a token is genuine.
    pub verifier: Arc<dyn TokenVerifier>,
    /// Scopes per operation; without one, any verified grant may call anything.
    pub policy: Option<Arc<dyn ScopePolicy>>,
}

impl HttpAuthorization {
    /// Protection for `resource` with `verifier` and no scope policy.
    #[must_use]
    pub fn new(resource: ResourceServer, verifier: Arc<dyn TokenVerifier>) -> Self {
        Self {
            resource,
            verifier,
            policy: None,
        }
    }

    /// Adds a scope policy.
    #[must_use]
    pub fn with_policy(mut self, policy: Arc<dyn ScopePolicy>) -> Self {
        self.policy = Some(policy);
        self
    }
}

impl fmt::Debug for HttpAuthorization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpAuthorization")
            .field("resource", &self.resource)
            .field("policy", &self.policy.is_some())
            .finish_non_exhaustive()
    }
}

/// Stops a running [`serve`] from another thread.
///
/// Shutdown stops accepting connections, ends listen streams with their final
/// results and applies the stdio end-of-input rules to admitted work: queued
/// mutations are refused with [`rpc::REQUEST_CANCELLED`], running mutations are
/// cancelled after [`Options::disconnect_grace`], and read-only work continues
/// to its deadline. A handle serves one [`serve`] call.
#[derive(Debug, Clone, Default)]
pub struct Shutdown(Arc<ShutdownState>);

#[derive(Debug, Default)]
struct ShutdownState {
    requested: AtomicBool,
    wake: Mutex<Option<(Option<SocketAddr>, Wakeup)>>,
}

impl Shutdown {
    /// A handle for one server.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the server to stop; [`serve`] returns once every connection has closed.
    pub fn shutdown(&self) {
        self.0.requested.store(true, Ordering::SeqCst);
        let wake = self
            .0
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some((address, dispatcher)) = wake {
            dispatcher.wake();
            // A blocking accept returns for this connection and sees the request.
            if let Some(address) = address {
                let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
            }
        }
    }

    /// Whether shutdown was requested.
    #[must_use]
    pub fn requested(&self) -> bool {
        self.0.requested.load(Ordering::SeqCst)
    }
}

/// Serves Streamable HTTP on `listener` until `shutdown` is requested.
///
/// Requires [`SessionOptions::modern`](crate::SessionOptions::modern); the
/// legacy lifecycle is never reached and [`Handler::initialize`] is never
/// called. Legacy protocols are disabled in the driver's session regardless of
/// the caller's setting; discovery advertises only `2026-07-28`.
/// [`Handler::connected`] receives one server-wide change sender when
/// subscriptions are enabled. The request body limit is
/// [`SessionOptions::max_message_bytes`](crate::SessionOptions::max_message_bytes).
/// Without [`HttpOptions::authorization`] the server authenticates no one:
/// bind a loopback address.
///
/// # Errors
///
/// Returns [`ServeError`] for invalid options or endpoint settings, a thread
/// that cannot start, a listener without a local address, or a published
/// change the session refuses, which ends serving after the drain.
pub fn serve<H: Handler>(
    handler: Arc<H>,
    catalog: Arc<Catalog>,
    listener: TcpListener,
    http: &HttpOptions,
    options: &Options,
    shutdown: &Shutdown,
) -> Result<(), ServeError> {
    serve_with_policy(
        handler,
        catalog,
        listener,
        http,
        options,
        shutdown,
        EndpointPolicy::default(),
    )
}

/// Runs [`serve`] with optional Host, browser and public-operation policies.
///
/// # Errors
/// Refuses inconsistent policies before starting the server. Other failures
/// are the same as [`serve`].
pub fn serve_with_policy<H: Handler>(
    handler: Arc<H>,
    catalog: Arc<Catalog>,
    listener: TcpListener,
    http: &HttpOptions,
    options: &Options,
    shutdown: &Shutdown,
    policy: EndpointPolicy,
) -> Result<(), ServeError> {
    let address = listener.local_addr().map_err(ServeError::Input)?;
    let driver = Driver::start(
        handler,
        catalog,
        http,
        options,
        policy,
        shutdown,
        Some(address),
    )?;
    let accepting = {
        let shared = Arc::clone(&driver.shared);
        let shutdown = shutdown.clone();
        thread::Builder::new()
            .name("mcp-http-accept".into())
            .spawn(move || accept(&listener, &shared, &shutdown))
            .map_err(ServeError::Spawn)?
    };
    let result = driver.run(shutdown);
    let _ = accepting.join();
    result
}

/// A dispatcher and scheduler bound to their owning thread, shared by the
/// socket listener and the optional Tower service.
struct Driver<H> {
    shared: Arc<Shared>,
    events: Receiver<Event>,
    server: Dispatcher<H>,
}

impl<H: Handler> Driver<H> {
    fn start(
        handler: Arc<H>,
        catalog: Arc<Catalog>,
        http: &HttpOptions,
        options: &Options,
        policy: EndpointPolicy,
        shutdown: &Shutdown,
        address: Option<SocketAddr>,
    ) -> Result<Self, ServeError> {
        validate(http, options)?;
        let endpoint = Endpoint::new(EndpointOptions {
            path: http.path.clone(),
            allowed_origins: http.allowed_origins.clone(),
            max_body_bytes: options.session.max_message_bytes,
            authorization: http
                .authorization
                .as_ref()
                .map(|authorization| authorization.resource.clone()),
        })?
        .with_policy(policy)
        .map_err(|error| crate::ConfigurationError(error.to_string()))?;
        let mut session_options = options.session.clone();
        session_options.legacy_protocols = false;
        let session = Session::try_new(catalog, session_options)?;
        let dispatcher = Wakeup::current();
        let scheduler = Scheduler::start_with_catalog(
            &handler,
            options,
            dispatcher.clone(),
            session.catalog(),
        )?;
        let (events_sender, events) = mpsc::sync_channel(2 * http.max_connections + 1);
        let shared = Arc::new(Shared {
            endpoint,
            verifier: http
                .authorization
                .as_ref()
                .map(|authorization| Arc::clone(&authorization.verifier)),
            policy: http
                .authorization
                .as_ref()
                .and_then(|authorization| authorization.policy.clone()),
            #[cfg(feature = "authorization-server")]
            oauth: http.authorization_server.clone(),
            notifications: options
                .session
                .extension_notifications
                .iter()
                .cloned()
                .collect(),
            events: events_sender,
            dispatcher: dispatcher.clone(),
            next_id: AtomicU64::new(1),
            live: AtomicUsize::new(0),
            #[cfg(feature = "tower")]
            cancelled: AtomicBool::new(false),
            max_connections: http.max_connections,
            read_timeout: http.read_timeout,
            write_timeout: http.write_timeout,
            keep_alive: http.keep_alive,
        });
        *shutdown
            .0
            .wake
            .lock()
            .unwrap_or_else(PoisonError::into_inner) =
            Some((address.map(wake_address), dispatcher));
        let mut server = Dispatcher {
            handler,
            session,
            scheduler,
            changes: None,
            pending: HashMap::new(),
            limit: options.max_output_bytes,
            stopping: false,
            error: None,
        };
        if options.session.subscriptions.is_some() {
            let (sender, receiver) =
                stdio::change_channel(&options.session, shared.dispatcher.clone());
            server.changes = Some(receiver);
            server.handler.connected(sender);
        }
        Ok(Self {
            shared,
            events,
            server,
        })
    }

    fn run(self, shutdown: &Shutdown) -> Result<(), ServeError> {
        let Self {
            shared,
            events,
            mut server,
        } = self;
        server.run(&events, &shared, shutdown);
        server.changes = None;
        server.scheduler.shutdown();
        shutdown.shutdown();
        server
            .error
            .map_or(Ok(()), |error| Err(error.into()))
            .and(server.scheduler.finish_process())
    }
}

fn validate(http: &HttpOptions, options: &Options) -> Result<(), ServeError> {
    stdio::validate(options)?;
    if options.session.modern.is_none() {
        return Err(ServeError::Options(
            "HTTP serving requires modern protocol options",
        ));
    }
    if options.session.max_messages.is_some() {
        return Err(ServeError::Options(
            "HTTP serving does not support a session message limit",
        ));
    }
    let within = |value: Duration, most: u64| {
        value >= Duration::from_secs(1) && value <= Duration::from_secs(most)
    };
    if !(1..=MAX_CONNECTIONS).contains(&http.max_connections)
        || !within(http.read_timeout, 60)
        || !within(http.write_timeout, 300)
        || !within(http.keep_alive, 300)
    {
        return Err(ServeError::Options(
            "HTTP connection and time limits are out of range",
        ));
    }
    #[cfg(feature = "authorization-server")]
    if let Some(server) = &http.authorization_server {
        let Some(authorization) = &http.authorization else {
            return Err(ServeError::Options(
                "an embedded authorization server needs bearer token protection",
            ));
        };
        let resource = &authorization.resource;
        let issued_here = resource
            .authorization_servers()
            .iter()
            .any(|issuer| issuer == server.issuer());
        // Its routes run first, including every path under the interaction
        // path, so none of them may cover the endpoint or the resource metadata.
        let collides = server.paths().any(|path| {
            path == http.path || resource.metadata_paths().any(|metadata| metadata == path)
        }) || server.routes(&http.path)
            || resource
                .metadata_paths()
                .any(|metadata| server.routes(metadata));
        if !issued_here || collides {
            return Err(ServeError::Options(
                "the authorization server's issuer must be listed by the resource and its paths must not collide",
            ));
        }
    }
    Ok(())
}

/// The address `shutdown` connects to; an unspecified bind becomes loopback.
fn wake_address(address: SocketAddr) -> SocketAddr {
    let ip = match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, address.port())
}

/// State the accept and connection threads share with the dispatcher.
struct Shared {
    endpoint: Endpoint,
    verifier: Option<Arc<dyn TokenVerifier>>,
    policy: Option<Arc<dyn ScopePolicy>>,
    #[cfg(feature = "authorization-server")]
    oauth: Option<Arc<crate::oauth::AuthorizationServer>>,
    notifications: HashSet<String>,
    events: SyncSender<Event>,
    dispatcher: Wakeup,
    next_id: AtomicU64,
    live: AtomicUsize,
    #[cfg(feature = "tower")]
    cancelled: AtomicBool,
    max_connections: usize,
    read_timeout: Duration,
    write_timeout: Duration,
    keep_alive: Duration,
}

impl Shared {
    /// Sends an event to the dispatcher; false once it has stopped.
    fn send(&self, event: Event) -> bool {
        let sent = self.events.send(event).is_ok();
        self.dispatcher.wake();
        sent
    }
}

/// Counts one live connection until dropped.
struct Live(Arc<Shared>);

impl Live {
    fn new(shared: &Arc<Shared>) -> Self {
        shared.live.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(shared))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
        self.0.dispatcher.wake();
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>, shutdown: &Shutdown) {
    for stream in listener.incoming() {
        if shutdown.requested() {
            break;
        }
        let Ok(stream) = stream else {
            // Back off from a persistent failure, such as a full descriptor table.
            thread::sleep(Duration::from_millis(10));
            continue;
        };
        // Count before the second check, so a stopping dispatcher that saw no
        // live connection never misses this one.
        let live = Live::new(shared);
        if shutdown.requested() {
            break;
        }
        if shared.live.load(Ordering::SeqCst) > shared.max_connections {
            drop(live);
            connection::refuse_busy(&stream);
            continue;
        }
        // A connection whose thread cannot start is closed; its count drops with it.
        let _ = thread::Builder::new()
            .name("mcp-http".into())
            .spawn(move || {
                let shared = Arc::clone(&live.0);
                connection::handle(&stream, &shared);
                drop(live);
            });
    }
}

/// A message from a connection thread to the dispatcher.
enum Event {
    /// An admitted request with its server-unique ID and reply mailbox.
    Submit {
        id: u64,
        admitted: Admitted,
        mailbox: Arc<Mailbox>,
        /// The verified grant, when authorization is configured.
        grant: Option<Arc<Grant>>,
        /// The operation scope check, computed on the connection thread and
        /// applied only once the session admits the request.
        scopes: Result<(), Response>,
    },
    /// A product notification the session options list, with its grant.
    Notification(Value, Option<Arc<Grant>>),
    /// The client closed the connection before its reply.
    Closed(u64),
}

/// What a connection writes after its events.
enum Last {
    /// The final JSON-RPC reply and its error code.
    Reply(Vec<u8>, Option<i32>),
    /// An interim reply with cleanup armed until its socket write succeeds.
    Interim(Vec<u8>, stdio::PendingInput),
    /// A complete refusal written instead of a reply.
    Response(Response),
}

impl Last {
    // An error before the first stream event keeps its original HTTP status.
    fn keeps_status(&self) -> bool {
        match self {
            Self::Response(_) => true,
            Self::Reply(_, Some(code)) => super::status_for(*code) != 200,
            _ => false,
        }
    }

    fn into_response(self) -> (Response, Option<stdio::PendingInput>) {
        match self {
            Self::Reply(bytes, code) => (Response::reply(bytes, code), None),
            Self::Interim(bytes, interim) => (Response::reply(bytes, None), Some(interim)),
            Self::Response(response) => (response, None),
        }
    }
}

/// The dispatcher's bounded handoff to one connection thread.
#[derive(Default)]
struct Mailbox {
    state: Mutex<MailboxState>,
    ready: Condvar,
    #[cfg(feature = "tower")]
    output: tokio::sync::Notify,
    #[cfg(feature = "tower")]
    cancelled: AtomicBool,
}

#[derive(Default)]
struct MailboxState {
    events: VecDeque<Vec<u8>>,
    last: Option<Last>,
    ended: bool,
}

impl Mailbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, MailboxState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self) {
        self.ready.notify_one();
        #[cfg(feature = "tower")]
        self.output.notify_one();
    }

    /// Queues an event unless `bound` events are pending.
    fn event(&self, bytes: Vec<u8>, bound: usize) -> bool {
        let mut state = self.lock();
        if state.events.len() >= bound {
            return false;
        }
        state.events.push_back(bytes);
        drop(state);
        self.wake();
        true
    }

    /// Sets the final message; it always has room.
    fn finish(&self, last: Last) {
        self.lock().last = Some(last);
        self.wake();
    }

    /// Ends a stream without a final message.
    fn end(&self) {
        self.lock().ended = true;
        self.wake();
    }

    /// Waits for output and swaps pending events into the empty writer queue.
    fn wait(&self, events: &mut VecDeque<Vec<u8>>, timeout: Duration) -> (Option<Last>, bool) {
        debug_assert!(events.is_empty());
        let mut state = self.lock();
        if state.events.is_empty() && state.last.is_none() && !state.ended {
            state = self
                .ready
                .wait_timeout(state, timeout)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if !state.events.is_empty() {
            std::mem::swap(events, &mut state.events);
        }
        (state.last.take(), state.ended)
    }
}

/// A request awaiting its reply.
struct Pending {
    client: Value,
    mailbox: Arc<Mailbox>,
    listen: bool,
    grant: Option<Arc<Grant>>,
}

/// The dispatcher: the one session, the scheduler and every pending reply.
struct Dispatcher<H> {
    handler: Arc<H>,
    session: Session,
    scheduler: Scheduler,
    changes: Option<stdio::ChangeReceiver>,
    pending: HashMap<u64, Pending>,
    limit: usize,
    stopping: bool,
    error: Option<crate::ConfigurationError>,
}

/// The start of every encoded reply envelope, up to its ID.
const REPLY_PREFIX: &[u8] = br#"{"jsonrpc":"2.0","id":"#;

impl<H: Handler> Dispatcher<H> {
    fn run(&mut self, events: &Receiver<Event>, shared: &Shared, shutdown: &Shutdown) {
        loop {
            #[cfg(feature = "tower")]
            if shared.cancelled.swap(false, Ordering::AcqRel) {
                let abandoned: Vec<_> = self
                    .pending
                    .iter()
                    .filter_map(|(id, pending)| {
                        pending
                            .mailbox
                            .cancelled
                            .load(Ordering::Acquire)
                            .then_some(*id)
                    })
                    .collect();
                for id in abandoned {
                    self.closed(id);
                }
            }
            let outgoing = self.scheduler.settle(&mut self.session);
            self.deliver(outgoing);
            if !self.stopping {
                let expired = self.session.expire_subscriptions(Instant::now());
                self.subscription_frames(expired);
                self.publish_changes();
                if self.error.is_some() {
                    // Stop accepting too, or steady traffic keeps `serve` running.
                    shutdown.shutdown();
                }
                if shutdown.requested() {
                    self.stop();
                }
            }
            if self.stopping && shared.live.load(Ordering::SeqCst) == 0 && self.scheduler.idle() {
                return;
            }
            if let Ok(event) = events.try_recv() {
                self.event(event);
                continue;
            }
            shared.dispatcher.wait(
                [self.scheduler.next_wake(), self.session.subscription_wait()]
                    .into_iter()
                    .flatten()
                    .min(),
            );
        }
    }

    fn stop(&mut self) {
        self.stopping = true;
        self.changes = None;
        let ended = self.session.end_subscriptions();
        self.subscription_frames(ended);
        let outgoing = self.scheduler.disconnect(&mut self.session);
        self.deliver(outgoing);
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Submit {
                id,
                admitted,
                mailbox,
                grant,
                scopes,
            } => self.submit(
                id,
                admitted,
                Pending {
                    client: Value::Null,
                    mailbox,
                    listen: false,
                    grant,
                },
                scopes,
            ),
            Event::Notification(message, grant) => {
                if self.stopping {
                    return;
                }
                let inbound = self.session.receive_value(message);
                if let Ok(work) = stdio::scheduled(&self.session, inbound)
                    && work.id.is_none()
                {
                    self.schedule(work, grant);
                }
            }
            Event::Closed(id) => self.closed(id),
        }
    }

    fn submit(
        &mut self,
        id: u64,
        admitted: Admitted,
        mut pending: Pending,
        scopes: Result<(), Response>,
    ) {
        #[cfg(feature = "tower")]
        if pending.mailbox.cancelled.load(Ordering::Acquire) {
            return;
        }
        if self.stopping {
            let error = RpcError::new(rpc::REQUEST_CANCELLED, "Server is shutting down");
            let reply = serde_json::to_vec(&rpc::failure(admitted.id, &error)).unwrap_or_default();
            pending.mailbox.finish(Last::Reply(reply, Some(error.code)));
            return;
        }
        // Checked now, while the body is at hand, but applied only once the
        // session admits the call: metadata and method refusals (steps 9 and
        // 12) come first, argument validation after.
        let parameters = admitted.check_parameters(self.session.catalog());
        let Admitted {
            id: client,
            mut message,
            ..
        } = admitted;
        message["id"] = json!(id);
        pending.client = client;
        let inbound = self
            .session
            .receive_with_grant(message, pending.grant.as_deref());
        self.pending.insert(id, pending);
        if let (
            Err(response),
            Inbound::Tool { id: key, .. } | Inbound::InvalidArguments { id: key, .. },
        ) = (parameters, &inbound)
        {
            self.session.finish(key);
            if let Some(pending) = self.pending.remove(&id) {
                pending.mailbox.finish(Last::Response(response));
            }
            return;
        }
        // Operation scopes (step 13a) follow the session's own refusals, which
        // keep their replies; anything it admitted is released unanswered.
        let refused = match &inbound {
            Inbound::Reply(reply) => reply.get("error").is_some(),
            Inbound::Fatal { .. } => true,
            _ => false,
        };
        if let (Err(response), false) = (scopes, refused) {
            let key = json!(id);
            if matches!(inbound, Inbound::Subscription { .. }) {
                let _ = self.session.end_subscription(&key);
            } else {
                self.session.finish(&key);
            }
            if let Some(pending) = self.pending.remove(&id) {
                pending.mailbox.finish(Last::Response(response));
            }
            return;
        }
        let inbound = match stdio::scheduled(&self.session, inbound) {
            Ok(work) => {
                let grant = self
                    .pending
                    .get(&id)
                    .and_then(|pending| pending.grant.clone());
                return self.schedule(work, grant);
            }
            Err(inbound) => *inbound,
        };
        match inbound {
            Inbound::Subscription {
                id: key,
                acknowledged,
            } => {
                self.acknowledge(id, &key, acknowledged);
            }
            Inbound::InvalidArguments {
                id: key,
                call,
                error,
            } => self.invalid_arguments(id, &key, &call, &error),
            Inbound::Reply(reply) | Inbound::Fatal { reply, .. } => self.answer(id, reply),
            // The modern path never yields these for a request; answer rather than hang.
            _ => {
                let key = json!(id);
                self.session.finish(&key);
                let error = RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found");
                self.answer(id, rpc::failure(key, &error));
            }
        }
    }

    fn schedule(&mut self, work: stdio::Scheduled, grant: Option<Arc<Grant>>) {
        let context = work
            .id
            .as_ref()
            .and_then(|key| self.session.request_context(key));
        let admission = self
            .handler
            .admit_context(&work.request, context.as_deref());
        let deadline = self.handler.deadline_messages(&work.request);
        let outgoing = self.scheduler.admit(
            &mut self.session,
            Submission {
                trace: Trace::default(),
                id: work.id,
                grant,
                request: work.request,
                admission,
                deadline,
                read_only: work.read_only,
                progress_token: work.progress_token,
            },
        );
        self.deliver(outgoing);
    }

    fn invalid_arguments(
        &mut self,
        id: u64,
        key: &Value,
        call: &ToolCall,
        error: &crate::schema::ArgumentError,
    ) {
        let result = self.handler.invalid_arguments(call, error);
        let encoded = self
            .session
            .request_context(key)
            .map(|context| context.encode_success(key, &result, self.limit, &|| Ok(())));
        self.session.finish(key);
        if let Some(Ok(bytes)) = encoded {
            self.answer_bytes(&bytes, None);
        } else {
            let error = RpcError::new(rpc::INTERNAL_ERROR, "Cannot encode tool result");
            self.answer(id, rpc::failure(key.clone(), &error));
        }
    }

    fn acknowledge(&mut self, id: u64, key: &Value, mut acknowledged: Value) {
        let Some(pending) = self.pending.get_mut(&id) else {
            let _ = self.session.end_subscription(key);
            return;
        };
        pending.listen = true;
        if let Some(expires_at) = pending.grant.as_ref().and_then(|grant| grant.expires_at()) {
            // The stream ends with its final result when its token expires.
            let left = expires_at
                .duration_since(SystemTime::now())
                .unwrap_or_default();
            self.session.limit_subscription(key, Instant::now() + left);
        }
        acknowledged["params"]["_meta"][SUBSCRIPTION_KEY] = pending.client.clone();
        if let Ok(bytes) = json::encode(&acknowledged, self.limit) {
            pending.mailbox.event(bytes, LISTEN_BUFFER);
        } else {
            self.session.finish(key);
            let error = RpcError::new(
                rpc::INTERNAL_ERROR,
                "Subscription acknowledgement exceeds output limit",
            );
            self.answer(id, rpc::failure(key.clone(), &error));
        }
    }

    fn closed(&mut self, id: u64) {
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        let key = json!(id);
        if pending.listen {
            let _ = self.session.end_subscription(&key);
        } else if self.session.finish(&key) {
            let outgoing = self
                .scheduler
                .cancel(&mut self.session, &key, &Trace::default());
            self.deliver(outgoing);
        }
    }

    fn publish_changes(&mut self) {
        for _ in 0..CHANGE_BUFFER {
            let Some(frames) = self
                .changes
                .as_ref()
                .and_then(|changes| self.scheduler.publish_next(changes, &mut self.session))
            else {
                break;
            };
            match frames {
                Ok(frames) => self.subscription_frames(frames),
                Err(error) => {
                    self.error = Some(error);
                    return;
                }
            }
        }
    }

    /// Routes listen stream notifications and final results to their streams.
    fn subscription_frames(&mut self, frames: Vec<Value>) {
        for mut frame in frames {
            if let Some(id) = frame.get("id").and_then(Value::as_u64) {
                self.answer(id, frame);
                continue;
            }
            let Some(id) = frame["params"]["_meta"][SUBSCRIPTION_KEY].as_u64() else {
                continue;
            };
            let Some(pending) = self.pending.get(&id) else {
                continue;
            };
            frame["params"]["_meta"][SUBSCRIPTION_KEY] = pending.client.clone();
            let delivered = json::encode(&frame, self.limit)
                .is_ok_and(|bytes| pending.mailbox.event(bytes, LISTEN_BUFFER));
            if !delivered {
                // A slow listener, or an oversized notification, ends its stream
                // without a final result so the others keep receiving.
                if let Some(pending) = self.pending.remove(&id) {
                    pending.mailbox.end();
                }
                let _ = self.session.end_subscription(&json!(id));
            }
        }
    }

    fn deliver(&mut self, outgoing: Vec<Outgoing>) {
        for frame in outgoing {
            self.route(frame, None);
        }
    }

    fn route(&mut self, frame: Outgoing, progress: Option<u64>) {
        match frame {
            Outgoing::Observed(frame, _, _) => self.route(*frame, progress),
            Outgoing::Routed(id, frame) => {
                if let Some(id) = id.as_u64() {
                    self.route(*frame, Some(id));
                }
            }
            Outgoing::Value(value) => match progress {
                Some(id) => self.progress(id, &value),
                // Server requests and their notices have string IDs and never
                // occur for modern calls; nothing else lacks a numeric ID.
                None => {
                    if let Some(id) = value.get("id").and_then(Value::as_u64) {
                        self.answer(id, value);
                    }
                }
            },
            Outgoing::Bytes(bytes) => self.answer_bytes(&bytes, None),
            Outgoing::Interim(bytes, interim) => self.answer_bytes(&bytes, Some(interim)),
        }
    }

    fn progress(&self, id: u64, notification: &Value) {
        if let Some(pending) = self.pending.get(&id).filter(|pending| !pending.listen)
            && let Ok(bytes) = json::encode(notification, self.limit)
        {
            // Progress beyond the buffer is dropped, as on stdio.
            pending.mailbox.event(bytes, PROGRESS_BUFFER);
        }
    }

    /// Delivers a reply value to request `id` with the client's ID restored.
    fn answer(&mut self, id: u64, mut reply: Value) {
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        let mut code = reply["error"]["code"]
            .as_i64()
            .and_then(|code| i32::try_from(code).ok());
        reply["id"] = pending.client.clone();
        if pending.listen && reply["result"].is_object() {
            reply["result"]["_meta"][SUBSCRIPTION_KEY] = pending.client.clone();
        }
        let bytes = match stdio::encode_frame(&reply, self.limit) {
            Ok(bytes) => bytes,
            Err(Some(fallback)) => {
                code = Some(rpc::INTERNAL_ERROR);
                fallback
            }
            Err(None) => return,
        };
        pending.mailbox.finish(Last::Reply(bytes, code));
    }

    /// Delivers an encoded reply, replacing the server ID after its envelope
    /// prefix with the client's ID without reparsing the result.
    fn answer_bytes(&mut self, bytes: &[u8], interim: Option<stdio::PendingInput>) {
        let Some(rest) = bytes.strip_prefix(REPLY_PREFIX) else {
            return;
        };
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        let Some(id) = std::str::from_utf8(&rest[..digits])
            .ok()
            .and_then(|digits| digits.parse::<u64>().ok())
        else {
            return;
        };
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        let (reply, code) = with_client_id(&pending.client, &rest[digits..], self.limit);
        let last = match (code, interim) {
            (None, Some(interim)) => Last::Interim(reply, interim),
            (code, abandoned) => {
                drop(abandoned);
                Last::Reply(reply, code)
            }
        };
        pending.mailbox.finish(last);
    }
}

/// An encoded reply with `client` as its ID before `rest`, and its error code.
///
/// The worker bounded the reply with the short server ID, so the result is
/// measured again: over `limit`, it becomes the internal-error reply for
/// `client`, which fits any valid limit because IDs are at most 128 bytes.
fn with_client_id(client: &Value, rest: &[u8], limit: usize) -> (Vec<u8>, Option<i32>) {
    let id = serde_json::to_vec(client).unwrap_or_default();
    if REPLY_PREFIX.len() + id.len() + rest.len() > limit {
        let error = RpcError::new(rpc::INTERNAL_ERROR, "Response exceeds output limit");
        let fallback =
            serde_json::to_vec(&rpc::failure(client.clone(), &error)).unwrap_or_default();
        return (fallback, Some(error.code));
    }
    let mut reply = Vec::with_capacity(REPLY_PREFIX.len() + id.len() + rest.len());
    reply.extend_from_slice(REPLY_PREFIX);
    reply.extend_from_slice(&id);
    reply.extend_from_slice(rest);
    (reply, error_code(rest))
}

/// The error code of an encoded envelope's remainder after its ID.
fn error_code(rest: &[u8]) -> Option<i32> {
    let code = rest.strip_prefix(br#","error":{"code":"#)?;
    let length = code
        .iter()
        .enumerate()
        .take_while(|(index, byte)| byte.is_ascii_digit() || (*index == 0 && **byte == b'-'))
        .count();
    std::str::from_utf8(&code[..length]).ok()?.parse().ok()
}
