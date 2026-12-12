//! The optional loopback HTTP gateway: generation-bound browser routes to verified upstreams.
//!
//! The manager owns one gateway per project. Routes are registered by the runtime
//! driver only after readiness and endpoint ownership succeed, and every update or
//! removal names its generation, so stale cleanup cannot affect a replacement.
//! The gateway forwards one request per non-upgrade client connection and splices
//! upgraded connections, holding at most fixed-size buffers per connection.

mod http;
pub(crate) use http::{DISPATCH_HEADER, GENERATION_HEADER};
#[cfg(unix)]
pub(crate) mod proxy;
pub(crate) mod worker;
#[cfg(unix)]
pub(crate) use worker::Gateway;
#[cfg(not(unix))]
pub(crate) type Gateway = Relay;
#[cfg(test)]
#[cfg(unix)]
mod tests;

use crate::execution::process::model::Native;
use crate::workspaces::model::{Error, Result};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Default gateway listener port for `hub process gateway enable`.
pub(crate) const DEFAULT_PORT: u16 = 4780;
/// Concurrent client connections; excess connections receive 503.
pub(crate) const MAX_CONNECTIONS: usize = 256;
/// Total time a client has to send its whole request head.
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// Total time and bytes a refused request's unread input is drained before closing.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const DRAIN_BYTES: usize = 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const BUFFER: usize = 16 * 1024;
/// How long a finished response waits for the client to close before a forced close.
const LINGER: Duration = Duration::from_secs(2);
const STACK: usize = 256 * 1024;

/// Returns a workspace service's stable browser host name.
#[cfg(unix)]
pub(crate) fn host(service: &str, workspace_id: &str) -> String {
    format!("{service}.s{}.localhost", &workspace_id[..12])
}

struct Entry {
    workspace_id: String,
    generation_id: String,
    upstream: Option<worker::Upstream>,
    connections: BTreeMap<u64, Box<dyn FnOnce() + Send>>,
}

impl Entry {
    #[cfg(unix)]
    fn close(&mut self) {
        for close in std::mem::take(&mut self.connections).into_values() {
            close();
        }
    }
}

struct Listener {
    port: u16,
    closed: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct State {
    listener: Option<Listener>,
    error: Option<(u16, String)>,
}

/// Generation-bound route table and optional loopback listener.
#[derive(Default)]
pub(crate) struct Relay {
    routes: Mutex<BTreeMap<String, Entry>>,
    checks: Mutex<BTreeMap<String, Native>>,
    inspecting: AtomicUsize,
    state: Mutex<State>,
    active: AtomicUsize,
    sequence: AtomicU64,
}

fn guard<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| Error::new("gateway_failed", "gateway state is unavailable"))
}

enum Target {
    Unknown,
    Unavailable,
    Upstream(worker::Upstream, String, Option<Native>),
}

impl Relay {
    #[cfg(unix)]
    pub(crate) fn snapshot(&self) -> Result<worker::Snapshot> {
        // Same lock order as status/listen; connection membership is deliberately
        // excluded because forwarding continues while route authority is fenced.
        let state = guard(&self.state)?;
        let routes = guard(&self.routes)?;
        if routes.len() > 4096 {
            return Err(Error::new(
                "gateway_capacity",
                "gateway route inventory exceeds handover capacity",
            ));
        }
        Ok(worker::Snapshot {
            port: state.listener.as_ref().map(|listener| listener.port),
            routes: routes
                .iter()
                .map(|(host, entry)| worker::Route {
                    host: host.clone(),
                    workspace: entry.workspace_id.clone(),
                    generation: entry.generation_id.clone(),
                    upstream: entry.upstream,
                })
                .collect(),
        })
    }

    #[cfg(unix)]
    pub(crate) fn command(self: &Arc<Self>, value: Value) -> Result<Value> {
        use worker::Command;
        let command: Command = serde_json::from_value(value)
            .map_err(|_| Error::new("gateway_protocol", "invalid gateway command"))?;
        match command {
            Command::Capabilities => {
                return Ok(
                    json!({"ipv6_upstream":true,"generation_fence":true,"dispatch_refusal":true}),
                );
            }
            Command::CheckEndpoints { guards } => *guard(&self.checks)? = guards,
            Command::Listen { port } => self.listen(port)?,
            Command::Close => self.close()?,
            Command::Set {
                host,
                workspace,
                generation,
                upstream: Some(upstream),
            } => self.publish(&host, &workspace, &generation, upstream)?,
            Command::Set {
                host,
                workspace,
                generation,
                upstream: None,
            } => self.reserve(&host, &workspace, &generation)?,
            Command::Suspend { host, generation } => self.suspend(&host, &generation)?,
            Command::Withdraw { generation } => self.withdraw(&generation)?,
            Command::Status { configured } => return self.status(configured),
            Command::Live { host, generation } => return Ok(json!(self.live(&host, &generation))),
        }
        Ok(Value::Null)
    }
    /// Binds the loopback listener, replacing this gateway's previous listener only after success.
    pub(crate) fn listen(self: &Arc<Self>, port: u16) -> Result<()> {
        let mut state = guard(&self.state)?;
        if state.listener.as_ref().is_some_and(|l| l.port == port) {
            return Ok(());
        }
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
            Ok(listener) => listener,
            Err(error) => {
                let code = if error.kind() == ErrorKind::AddrInUse {
                    "gateway_port_occupied"
                } else {
                    "gateway_listen"
                };
                state.error = Some((port, code.into()));
                return Err(Error::new(
                    code,
                    format!(
                        "gateway cannot listen on 127.0.0.1:{port}: {error}; the occupant was not changed"
                    ),
                ));
            }
        };
        if let Some(previous) = state.listener.take() {
            stop(previous);
        }
        let closed = Arc::new(AtomicBool::new(false));
        let owner = Arc::clone(self);
        let flag = Arc::clone(&closed);
        let thread = std::thread::Builder::new()
            .name("hub-gateway".into())
            .spawn(move || owner.accept(&listener, &flag))?;
        state.listener = Some(Listener {
            port,
            closed,
            thread,
        });
        state.error = None;
        Ok(())
    }

    /// Closes the listener. Registered routes remain for a later listener.
    pub(crate) fn close(&self) -> Result<()> {
        let mut state = guard(&self.state)?;
        state.error = None;
        if let Some(listener) = state.listener.take() {
            stop(listener);
        }
        Ok(())
    }

    /// Returns the bound listener port, if any.
    #[cfg(any(test, not(unix)))]
    pub(crate) fn listening_port(&self) -> Option<u16> {
        guard(&self.state)
            .ok()
            .and_then(|state| state.listener.as_ref().map(|l| l.port))
    }

    /// Inspects listener and route-table state without exposing upstream connections.
    pub(crate) fn status(&self, configured: Option<u16>) -> Result<Value> {
        let state = guard(&self.state)?;
        let routes = guard(&self.routes)?;
        Ok(json!({
            "configured_port": configured,
            "listening": state.listener.as_ref().map(|l| format!("127.0.0.1:{}", l.port)),
            "error": state.error.as_ref().map(|(port, code)| json!({"port":port,"code":code})),
            "routes": routes.len(),
            "published": routes.values().filter(|e| e.upstream.is_some()).count(),
            "connections": self.active.load(Ordering::SeqCst),
        }))
    }

    /// Registers a known host that is not ready yet; requests receive 503.
    #[cfg(unix)]
    pub(crate) fn reserve(&self, host: &str, workspace: &str, generation: &str) -> Result<()> {
        self.set(host, workspace, generation, None)
    }

    /// Publishes a verified upstream for an exact workspace generation.
    #[cfg(unix)]
    pub(crate) fn publish(
        &self,
        host: &str,
        workspace: &str,
        generation: &str,
        upstream: impl Into<worker::Upstream>,
    ) -> Result<()> {
        self.set(host, workspace, generation, Some(upstream.into()))
    }

    #[cfg(unix)]
    fn set(
        &self,
        host: &str,
        workspace: &str,
        generation: &str,
        upstream: Option<worker::Upstream>,
    ) -> Result<()> {
        let mut routes = guard(&self.routes)?;
        if let Some(entry) = routes.get_mut(host) {
            if entry.workspace_id != workspace {
                return Err(Error::new(
                    "route_collision",
                    "another workspace already owns this route name",
                ));
            }
            if entry.generation_id != generation || entry.upstream != upstream {
                entry.close();
            }
            entry.generation_id = generation.into();
            entry.upstream = upstream;
            // Publication follows a fresh manager-owned endpoint proof.
            guard(&self.checks)?.remove(host);
            return Ok(());
        }
        guard(&self.checks)?.remove(host);
        routes.insert(
            host.into(),
            Entry {
                workspace_id: workspace.into(),
                generation_id: generation.into(),
                upstream,
                connections: BTreeMap::new(),
            },
        );
        Ok(())
    }

    /// Marks an exact generation's route unavailable and ends its proxied connections.
    #[cfg(unix)]
    pub(crate) fn suspend(&self, host: &str, generation: &str) -> Result<()> {
        let mut routes = guard(&self.routes)?;
        if let Some(entry) = routes.get_mut(host)
            && entry.generation_id == generation
        {
            entry.upstream = None;
            entry.close();
        }
        Ok(())
    }

    /// Removes every route of one generation; a replacement generation's routes remain.
    #[cfg(unix)]
    pub(crate) fn withdraw(&self, generation: &str) -> Result<()> {
        let mut routes = guard(&self.routes)?;
        let mut checks = guard(&self.checks)?;
        routes.retain(|host, entry| {
            if entry.generation_id == generation {
                checks.remove(host);
                entry.close();
                false
            } else {
                true
            }
        });
        Ok(())
    }

    /// Returns whether this exact generation currently serves the host.
    pub(crate) fn live(&self, host: &str, generation: &str) -> bool {
        let Target::Upstream(port, _, proof) = self.target(host, None, Some(generation)) else {
            return false;
        };
        self.verified(port, proof.as_ref())
    }

    fn accept(self: Arc<Self>, listener: &TcpListener, closed: &AtomicBool) {
        for incoming in listener.incoming() {
            if closed.load(Ordering::SeqCst) {
                break;
            }
            let Ok(client) = incoming else {
                continue;
            };
            if self
                .active
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                    (count < MAX_CONNECTIONS).then_some(count + 1)
                })
                .is_err()
            {
                let _ = client.set_write_timeout(Some(Duration::from_millis(200)));
                let _ = (&client).write_all(&http::response(503, "gateway_capacity", None));
                continue;
            }
            let owner = Arc::clone(&self);
            let spawned = std::thread::Builder::new()
                .name("hub-gateway-connection".into())
                .stack_size(STACK)
                .spawn(move || {
                    owner.connection(client);
                    owner.active.fetch_sub(1, Ordering::SeqCst);
                });
            if spawned.is_err() {
                self.active.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    fn target(&self, host: &str, workspace: Option<&str>, generation: Option<&str>) -> Target {
        let Ok(routes) = guard(&self.routes) else {
            return Target::Unavailable;
        };
        let Some(entry) = routes.get(host) else {
            return Target::Unknown;
        };
        if workspace.is_some_and(|workspace| entry.workspace_id != workspace)
            || generation.is_some_and(|generation| entry.generation_id != generation)
        {
            return Target::Unavailable;
        }
        let Some(upstream) = entry.upstream else {
            return Target::Unavailable;
        };
        let Ok(checks) = guard(&self.checks) else {
            return Target::Unavailable;
        };
        let proof = checks.get(host).cloned();
        Target::Upstream(upstream, entry.generation_id.clone(), proof)
    }

    fn release(&self, host: &str, generation: &str, id: u64) {
        if let Ok(mut routes) = guard(&self.routes)
            && let Some(entry) = routes.get_mut(host)
            && entry.generation_id == generation
        {
            entry.connections.remove(&id);
        }
    }

    fn connection(&self, mut client: TcpStream) {
        let Ok(peer) = client.peer_addr() else {
            return;
        };
        let mut buffer = Vec::with_capacity(4096);
        let length = match read_head(&mut client, &mut buffer, Instant::now() + HEAD_TIMEOUT) {
            Ok(length) => length,
            Err(status) => {
                refuse(
                    &client,
                    status,
                    if status == 431 {
                        "request_head_too_large"
                    } else {
                        "request_invalid"
                    },
                    None,
                );
                return;
            }
        };
        let Ok(head) = http::rewrite(&buffer[..length], peer.ip()) else {
            return refuse(&client, 400, "request_invalid", None);
        };
        let (server, generation, id) =
            match self.connect_route(&client, &head.host, (None, head.generation.as_deref())) {
                Ok(value) => value,
                Err((status, code)) => {
                    return refuse(&client, status, code, head.dispatch.as_deref());
                }
            };
        let _ = client.set_read_timeout(None);
        let _ = server.set_nodelay(true);
        if (&server).write_all(&head.bytes).is_ok()
            && (&server).write_all(&buffer[length..]).is_ok()
        {
            splice(&client, &server);
        }
        let _ = client.shutdown(Shutdown::Both);
        let _ = server.shutdown(Shutdown::Both);
        self.release(&head.host, &generation, id);
    }

    fn connect_route<C: RelayClient>(
        &self,
        client: &C,
        host: &str,
        expected: (Option<&str>, Option<&str>),
    ) -> std::result::Result<(TcpStream, String, u64), (u16, &'static str)> {
        let unavailable = (503, "route_unavailable");
        let (workspace, generation) = expected;
        let (upstream, generation, proof) = match self.target(host, workspace, generation) {
            Target::Unknown => return Err((404, "route_unknown")),
            Target::Unavailable => return Err(unavailable),
            Target::Upstream(port, generation, proof) => (port, generation, proof),
        };
        if !self.verified(upstream, proof.as_ref()) {
            return Err(unavailable);
        }
        let address = upstream.address();
        let Ok(server) = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) else {
            return Err((502, "upstream_unreachable"));
        };
        // Prove the listener after connect as well: rebinding between the first
        // sample and connect must never receive the HTTP head or buffered body.
        if !self.verified(upstream, proof.as_ref()) {
            return Err(unavailable);
        }
        // Register both sockets so suspension or withdrawal ends this connection.
        let id = self.sequence.fetch_add(1, Ordering::SeqCst);
        let registered = match (client.try_clone(), server.try_clone()) {
            (Ok(a), Ok(b)) => {
                let mut routes = guard(&self.routes).map_err(|_| unavailable)?;
                match routes.get_mut(host) {
                    Some(entry)
                        if entry.generation_id == generation
                            && entry.upstream == Some(upstream)
                            && workspace
                                .is_none_or(|workspace| entry.workspace_id == workspace) =>
                    {
                        entry.connections.insert(
                            id,
                            Box::new(move || {
                                let _ = a.shutdown(Shutdown::Both);
                                let _ = b.shutdown(Shutdown::Both);
                            }),
                        );
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if !registered {
            let _ = server.shutdown(Shutdown::Both);
            return Err(unavailable);
        }
        Ok((server, generation, id))
    }

    fn verified(&self, upstream: worker::Upstream, proof: Option<&Native>) -> bool {
        let Some(proof) = proof else {
            return true;
        };
        if self
            .inspecting
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                (count < 8).then_some(count + 1)
            })
            .is_err()
        {
            return false;
        }
        #[cfg(unix)]
        let verified =
            crate::execution::process::probes::ownership(upstream.address().port(), proof)
                .is_ok_and(|status| upstream.matches_proof(status));
        #[cfg(not(unix))]
        let verified = {
            let _ = (upstream, proof);
            false
        };
        self.inspecting.fetch_sub(1, Ordering::SeqCst);
        verified
    }
}

fn stop(listener: Listener) {
    listener.closed.store(true, Ordering::SeqCst);
    // Wake the blocking accept so the thread observes closure and drops the socket.
    let _ = TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, listener.port)),
        Duration::from_millis(500),
    );
    let _ = listener.thread.join();
}

fn refuse(client: &TcpStream, status: u16, code: &str, dispatch: Option<&str>) {
    let _ = client.set_write_timeout(Some(Duration::from_secs(2)));
    let mut stream = client;
    let _ = stream.write_all(&http::response(status, code, dispatch));
    let _ = client.shutdown(Shutdown::Write);
    // Closing with unread request bytes would reset the connection before the
    // client reads the response, so drain a bounded amount briefly first.
    drain(client, Instant::now() + DRAIN_TIMEOUT);
}

/// Discards at most `DRAIN_BYTES` of input until EOF or `deadline`, however
/// slowly the client sends.
fn drain(mut client: &TcpStream, deadline: Instant) {
    let mut buffer = [0; 4096];
    let mut drained = 0;
    while drained < DRAIN_BYTES {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || client.set_read_timeout(Some(remaining)).is_err() {
            break;
        }
        match client.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => drained += read,
        }
    }
}

/// Reads a request head that must be complete by `deadline`, so a client
/// trickling bytes cannot hold a connection slot longer.
fn read_head(
    client: &mut TcpStream,
    buffer: &mut Vec<u8>,
    deadline: Instant,
) -> std::result::Result<usize, u16> {
    let mut chunk = [0; 4096];
    loop {
        if let Some(length) = http::head_length(buffer) {
            return Ok(length);
        }
        if buffer.len() >= http::MAX_HEAD {
            return Err(431);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(400);
        }
        client
            .set_read_timeout(Some(remaining))
            .map_err(|_| 400u16)?;
        let read = client.read(&mut chunk).map_err(|_| 400u16)?;
        if read == 0 {
            return Err(400);
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// Copies both directions with fixed buffers until the upstream finishes.
fn splice<C: RelayClient>(client: &C, server: &TcpStream)
where
    for<'a> &'a C: Read + Write,
{
    let (Ok(reader), Ok(writer)) = (client.try_clone(), server.try_clone()) else {
        return;
    };
    let (done, finished) = std::sync::mpsc::channel();
    let upload = std::thread::Builder::new()
        .name("hub-gateway-upload".into())
        .stack_size(STACK)
        .spawn(move || {
            copy(&reader, &writer);
            let _ = writer.shutdown(Shutdown::Write);
            let _ = done.send(());
        });
    copy(server, client);
    // Half-close first: an immediate full close with unread client input can
    // reset the connection and discard response bytes that are still in flight.
    let _ = client.shutdown(Shutdown::Write);
    if finished.recv_timeout(LINGER).is_err() {
        let _ = client.shutdown(Shutdown::Both);
    }
    let _ = server.shutdown(Shutdown::Both);
    if let Ok(upload) = upload {
        let _ = upload.join();
    }
}

fn copy(mut from: impl Read, mut to: impl Write) {
    let mut buffer = vec![0; BUFFER];
    loop {
        match from.read(&mut buffer) {
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Ok(0) | Err(_) => return,
            Ok(read) => {
                if to.write_all(&buffer[..read]).is_err() {
                    return;
                }
            }
        }
    }
}

trait RelayClient: Sized + Send + 'static {
    fn try_clone(&self) -> std::io::Result<Self>;
    fn shutdown(&self, how: Shutdown) -> std::io::Result<()>;
}

impl RelayClient for TcpStream {
    fn try_clone(&self) -> std::io::Result<Self> {
        TcpStream::try_clone(self)
    }
    fn shutdown(&self, how: Shutdown) -> std::io::Result<()> {
        TcpStream::shutdown(self, how)
    }
}

#[cfg(unix)]
impl RelayClient for std::os::unix::net::UnixStream {
    fn try_clone(&self) -> std::io::Result<Self> {
        Self::try_clone(self)
    }
    fn shutdown(&self, how: Shutdown) -> std::io::Result<()> {
        Self::shutdown(self, how)
    }
}
