//! The loopback HTTP passthrough native agents connect to. It serves their
//! OAuth login as a local authorization server, then forwards each MCP request
//! to the remote server with the real access token in place of the local one.
//! Every other header, the body, SSE streams and status codes pass through.

mod address;
mod authorization;
mod catalog;
pub(super) mod challenge;
mod peer;
mod workspace;

pub(crate) use crate::integrations::mcp_auth::passthrough::address::{Address, origin};

use super::{
    http::{self, Connections},
    oauth,
    protocol::MESSAGE_LIMIT,
    sessions::{Bearer, Need},
};
#[cfg(target_os = "macos")]
use crate::execution::process::{model::Native, native};
use crate::integrations::{
    agent_config::{managed_catalog, model::RouteReference},
    workspace_mcp,
};
use canonic_process_kit::core::Admission;
use std::{
    collections::HashMap,
    fmt::Write as _,
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const HEAD_LIMIT: usize = 64 * 1024;
/// How long an idle kept-alive connection waits for its next request.
const IDLE: Duration = Duration::from_mins(2);
/// How long each read of a request that has started may wait.
const READ_WAIT: Duration = Duration::from_secs(10);
/// Open connections the passthrough serves at once. Any local account can
/// connect, so each costs a thread only within this bound; further connections
/// get `503` and close.
const CONNECTION_LIMIT: usize = 128;
const ACCEPT_POLL: Duration = Duration::from_millis(50);
/// How often expired codes and remote logins are dropped.
const SWEEP: Duration = Duration::from_mins(1);
/// Request headers that describe the agent's hop, not the request itself.
const HOP_HEADERS: [&str; 14] = [
    "host",
    "authorization",
    "connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
    "origin",
    "user-agent",
    workspace_mcp::BINDING_HEADER,
];

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One HTTP request from an agent or browser.
pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) target: String,
    headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Request {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or_default()
    }

    pub(crate) fn query(&self) -> HashMap<String, String> {
        self.target
            .split_once('?')
            .map_or_default(|(_, query)| form(query.as_bytes()))
    }

    fn keep_alive(&self) -> bool {
        !self
            .header("connection")
            .is_some_and(|value| value.eq_ignore_ascii_case("close"))
    }
}

/// Decode an `application/x-www-form-urlencoded` body or query.
pub(crate) fn form(bytes: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(bytes).into_owned().collect()
}

/// What happens to the connection after a response.
#[derive(PartialEq, Eq)]
pub(crate) enum After {
    KeepAlive,
    Close,
}

pub(crate) struct Passthrough {
    port: u16,
    auth_home: Option<super::home::Home>,
    sessions: Arc<super::access::Access>,
    client: Arc<http::Client>,
    admission: Admission,
    /// Remote connections, closed when the manager drains.
    connections: Arc<Connections>,
    authorization: authorization::State,
    catalog: catalog::State,
    workspace_catalog: workspace::State,
    stopping: AtomicBool,
    /// Connections being served, at most [`CONNECTION_LIMIT`].
    open: Arc<AtomicUsize>,
    /// Separate from streams: consent and token requests must settle before
    /// inventory validation, including the gap after a credential RPC reply.
    authorization_gate: Admission,
    /// Workspace callers can reuse the native connection between requests.
    /// Remember the socket-owning process until it exits, even without OAuth.
    #[cfg(target_os = "macos")]
    workspace_clients: Mutex<HashMap<u32, Native>>,
}

/// One served connection's place under [`CONNECTION_LIMIT`], given back on drop.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(open: &Arc<AtomicUsize>) -> Option<Self> {
        open.try_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
            (count < CONNECTION_LIMIT).then_some(count + 1)
        })
        .ok()
        .map(|_| Self(Arc::clone(open)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Passthrough {
    /// Listen on the loopback port and serve until [`Passthrough::stop`].
    #[cfg(test)]
    pub(crate) fn start(
        port: u16,
        sessions: Arc<super::sessions::Sessions>,
        client: Arc<http::Client>,
        admission: Admission,
    ) -> io::Result<Arc<Self>> {
        Self::start_access(
            port,
            super::access::Access::local(sessions, admission.clone()),
            client,
            admission,
            None,
        )
    }

    pub(super) fn start_access(
        port: u16,
        sessions: Arc<super::access::Access>,
        client: Arc<http::Client>,
        admission: Admission,
        auth_home: Option<super::home::Home>,
    ) -> io::Result<Arc<Self>> {
        let listener = TcpListener::bind(("127.0.0.1", port))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let authorization_gate = Admission::new();
        authorization_gate.ready();
        let passthrough = Arc::new(Self {
            port,
            auth_home,
            sessions,
            client,
            admission,
            connections: Connections::new(),
            authorization: authorization::State::default(),
            catalog: catalog::State::default(),
            workspace_catalog: workspace::State::default(),
            stopping: AtomicBool::new(false),
            open: Arc::new(AtomicUsize::new(0)),
            authorization_gate,
            #[cfg(target_os = "macos")]
            workspace_clients: Mutex::default(),
        });
        let serving = Arc::clone(&passthrough);
        thread::Builder::new()
            .name("hub-passthrough".into())
            .spawn(move || serving.accept(&listener))?;
        Ok(passthrough)
    }

    /// Stop accepting connections, close remote ones and abandon remote
    /// logins, which no browser can finish once the listener stops.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.connections.close();
        self.authorization.cancel();
    }

    fn accept(self: &Arc<Self>, listener: &TcpListener) {
        let mut swept = Instant::now();
        while !self.stopping.load(Ordering::SeqCst) {
            // Remote logins whose browser never returns expire on time, so
            // their holds release the manager without another login.
            if swept.elapsed() >= SWEEP {
                swept = Instant::now();
                self.authorization.expire(swept);
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let Some(slot) = Slot::take(&self.open) else {
                        refuse_busy(stream);
                        continue;
                    };
                    let passthrough = Arc::clone(self);
                    let spawned = thread::Builder::new()
                        .name("hub-passthrough-connection".into())
                        .spawn(move || {
                            passthrough.serve(stream);
                            drop(slot);
                        });
                    if let Err(error) = spawned {
                        eprintln!("hub mcp auth manager: passthrough thread failed: {error}");
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(ACCEPT_POLL);
                }
                Err(error) => {
                    eprintln!("hub mcp auth manager: passthrough accept failed: {error}");
                    thread::sleep(ACCEPT_POLL);
                }
            }
        }
    }

    fn serve(&self, stream: TcpStream) {
        let Ok(_connection) = self.connections.register(&stream) else {
            return;
        };
        if stream.set_nonblocking(false).is_err() || stream.set_nodelay(true).is_err() {
            return;
        }
        let Ok(writer) = stream.try_clone() else {
            return;
        };
        let mut writer = writer;
        let mut reader = BufReader::new(stream);
        let peer = peer::Connection::default();
        while !self.stopping.load(Ordering::SeqCst) {
            // Wait up to IDLE for a request to start, then READ_WAIT per read.
            if reader.get_ref().set_read_timeout(Some(IDLE)).is_err() {
                return;
            }
            match reader.fill_buf() {
                Ok([]) | Err(_) => return,
                Ok(_) => {}
            }
            if reader.get_ref().set_read_timeout(Some(READ_WAIT)).is_err() {
                return;
            }
            let request = match read_request(&mut reader) {
                Ok(Some(request)) => request,
                Ok(None) => return,
                Err(_) => {
                    let _ = respond_text(&mut writer, 400, "Bad request");
                    return;
                }
            };
            let keep_alive = request.keep_alive();
            let after = match self.admission.hold() {
                Ok(_hold) => self.handle(&request, &mut writer, &peer),
                Err(_) => respond_text(&mut writer, 503, "Hub's manager is stopping")
                    .map(|()| After::Close),
            };
            match after {
                Ok(After::KeepAlive) if keep_alive => {}
                _ => return,
            }
        }
    }

    fn handle(
        &self,
        request: &Request,
        out: &mut TcpStream,
        peer: &peer::Connection,
    ) -> io::Result<After> {
        if !self.trusted(request) {
            respond_text(out, 403, "Requests must come from this host")?;
            return Ok(After::Close);
        }
        let path = request.path();
        if let Some(encoded) = path.strip_prefix(workspace_mcp::PROXY_PATH) {
            return self.forward_workspace(request, out, peer, encoded, None);
        }
        if let Some((locator, encoded)) = path
            .strip_prefix('/')
            .and_then(|rest| rest.strip_prefix(managed_catalog::PREFIX))
            .and_then(|rest| rest.split_once(workspace_mcp::PROXY_PATH))
        {
            let Some(route) = managed_catalog::Route::decode(locator) else {
                respond_text(out, 404, "Unknown managed MCP route")?;
                return Ok(After::KeepAlive);
            };
            return self.forward_workspace(request, out, peer, encoded, Some(route));
        }
        if path.starts_with("/p/") || path.starts_with("/u/") {
            return self.forward(request, out, peer);
        }
        let Ok(_permit) = self.authorization_gate.enter(false) else {
            respond_text(out, 503, "Credential authority is changing")?;
            return Ok(After::KeepAlive);
        };
        authorization::handle(self, request, out, peer)
    }

    fn forward_workspace(
        &self,
        request: &Request,
        out: &mut TcpStream,
        peer: &peer::Connection,
        encoded: &str,
        managed: Option<managed_catalog::Route>,
    ) -> io::Result<After> {
        if !peer.same_user(out) {
            return respond_text(out, 403, "Workspace MCP requires a same-user connection")
                .map(|()| After::Close);
        }
        let binding = request
            .header(workspace_mcp::BINDING_HEADER)
            .filter(|value| value.len() <= 8192)
            .and_then(|value| workspace_mcp::unpack::<workspace_mcp::Binding>(value).ok());
        let Some(binding) = binding else {
            return respond_text(
                out,
                400,
                "Workspace MCP checkout binding is missing or invalid",
            )
            .map(|()| After::Close);
        };
        if managed
            .as_ref()
            .is_some_and(|route| !route.belongs_to(&binding.checkout))
        {
            return respond_text(out, 503, "Managed MCP route belongs to a different checkout. Run `hub setup` here and reconnect this server.")
                .map(|()| After::KeepAlive);
        }
        #[cfg(target_os = "macos")]
        if let Some(process) = peer.process(out) {
            let mut clients = lock(&self.workspace_clients);
            if clients.len() >= CONNECTION_LIMIT && !clients.contains_key(&process.pid) {
                clients.retain(|_, client| native::running(client).unwrap_or(false));
                if clients.len() >= CONNECTION_LIMIT {
                    return respond_text(out, 503, "Workspace MCP client capacity reached")
                        .map(|()| After::Close);
                }
            }
            clients.insert(process.pid, process.clone());
        }
        if let Some(encoded) = encoded.strip_prefix(workspace_mcp::catalog::PREFIX) {
            return self.workspace_catalog(request, out, binding, encoded, managed);
        }
        if encoded.starts_with("catalog/") {
            return respond_text(out, 503, "This workspace MCP catalog entry predates approval binding. Run `hub setup` and reload the server in your agent.")
                .map(|()| After::KeepAlive);
        }
        let Ok(route) = workspace_mcp::unpack::<RouteReference>(encoded) else {
            return respond_text(out, 400, "Invalid Hub workspace MCP route")
                .map(|()| After::Close);
        };
        if route.catalog || route.validate("workspace MCP route").is_err() {
            return respond_text(out, 400, "Invalid Hub workspace MCP route")
                .map(|()| After::Close);
        }
        let endpoint = match workspace_mcp::route_endpoint(&binding, &route) {
            Ok(target) => target,
            Err(error) => {
                return respond_text(out, 503, &crate::escape_controls(&error.to_string()))
                    .map(|()| After::KeepAlive);
            }
        };
        let gateway = endpoint.gateway.is_some();
        if managed.is_none()
            && let Some(after) = Self::check_legacy_retirement(
                out,
                &managed_catalog::LegacyAddress::workspace(&route).retired(&binding.checkout),
            )?
        {
            return Ok(after);
        }
        let std::ops::ControlFlow::Continue(exchange) =
            self.catalog.admit(managed, request, out)?
        else {
            return Ok(After::KeepAlive);
        };
        match self.send(request, &endpoint.url, None, exchange.is_some()) {
            Ok(response)
                if gateway
                    && response.status == 404
                    && response
                        .headers("x-hub-gateway")
                        .any(|value| value == "route_unknown") =>
            {
                respond_text(out, 503, "Workspace MCP route is unavailable")
                    .map(|()| After::KeepAlive)
            }
            Ok(response) => relay(out, response, exchange.as_ref()),
            Err(_) if gateway => respond_text(out, 503, "Workspace MCP route is unavailable")
                .map(|()| After::KeepAlive),
            Err(_) => respond_text(out, 502, "Workspace MCP fallback is unreachable")
                .map(|()| After::KeepAlive),
        }
    }

    fn check_legacy_retirement(
        out: &mut TcpStream,
        retired: &anyhow::Result<bool>,
    ) -> io::Result<Option<After>> {
        let message = match retired {
            Ok(false) => return Ok(None),
            Ok(true) => "Hub retired this MCP route. Run `hub setup` and reconnect this server.",
            Err(_) => "Hub cannot read its MCP route retirement state.",
        };
        respond_text(out, 503, message)?;
        Ok(Some(After::KeepAlive))
    }

    /// Only requests addressed to the loopback origin, from no web page or
    /// from the origin itself, are served, so other sites cannot reach the
    /// passthrough through the browser.
    fn trusted(&self, request: &Request) -> bool {
        let hosts = [
            format!("127.0.0.1:{}", self.port),
            format!("localhost:{}", self.port),
        ];
        let host_ok = request.header("host").is_some_and(|host| {
            hosts
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(host))
        });
        let origin_ok = request.header("origin").is_none_or(|value| {
            hosts
                .iter()
                .any(|allowed| value.eq_ignore_ascii_case(&format!("http://{allowed}")))
        });
        host_ok && origin_ok
    }

    pub(crate) fn origin(&self) -> String {
        origin(self.port)
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(super) fn listening_port(&self) -> Option<u16> {
        (!self.stopping.load(Ordering::SeqCst)).then_some(self.port)
    }

    pub(super) fn pending_logins(&self) -> usize {
        self.authorization.waiting()
    }

    /// Whether a workspace caller's process still holds a native connection.
    /// Only macOS identifies those callers; elsewhere there are none.
    #[cfg(target_os = "macos")]
    pub(super) fn has_workspace_clients(&self) -> bool {
        let mut clients = lock(&self.workspace_clients);
        clients.retain(|_, client| native::running(client).unwrap_or(false));
        !clients.is_empty()
    }

    pub(super) fn prepare_authorization(
        &self,
    ) -> anyhow::Result<canonic_process_kit::core::Quiescence> {
        let q = self.authorization_gate.quiesce()?;
        anyhow::ensure!(
            q.ready() && self.pending_logins() == 0,
            "Authorization requests or pending consent must settle before handover"
        );
        Ok(q)
    }

    pub(super) fn sessions(&self) -> &Arc<super::access::Access> {
        &self.sessions
    }

    pub(crate) fn authorization(&self) -> &authorization::State {
        &self.authorization
    }

    /// The challenge that sends an agent to its own login for `address`.
    fn challenge(&self, address: &Address, error: Option<&str>) -> String {
        // The query is part of the resource (RFC 9728 §3.1); without it the
        // metadata would describe another resource. A canonical URL encodes
        // `"` but may keep `\`, so both are escaped for the quoted string.
        let metadata = format!(
            "{}/.well-known/oauth-protected-resource{}",
            self.origin(),
            address.path()
        )
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
        match error {
            Some(error) => format!("Bearer error=\"{error}\", resource_metadata=\"{metadata}\""),
            None => format!("Bearer resource_metadata=\"{metadata}\""),
        }
    }

    fn unauthorized(
        &self,
        out: &mut TcpStream,
        address: &Address,
        error: Option<&str>,
    ) -> io::Result<After> {
        let challenge = self.challenge(address, error);
        let body: &[u8] = if error.is_some() {
            br#"{"error":"invalid_token"}"#
        } else {
            b"{}"
        };
        respond(
            out,
            401,
            &[
                ("Content-Type", "application/json"),
                ("WWW-Authenticate", challenge.as_str()),
            ],
            body,
        )?;
        Ok(After::KeepAlive)
    }

    /// Forward one MCP request to the remote server.
    #[expect(
        clippy::too_many_lines,
        reason = "Preserve request routing and the bounded authentication retry beside response forwarding"
    )]
    fn forward(
        &self,
        request: &Request,
        out: &mut TcpStream,
        peer: &peer::Connection,
    ) -> io::Result<After> {
        let Some(address) = Address::parse(&request.target) else {
            respond_text(out, 404, "Unknown passthrough address")?;
            return Ok(After::KeepAlive);
        };
        if address.managed.is_none()
            && let Some(home) = &self.auth_home
            && let Some(after) = Self::check_legacy_retirement(
                out,
                &managed_catalog::LegacyAddress::OAuth(address.path()).retired(home.dir()),
            )?
        {
            return Ok(after);
        }
        let presented = request
            .header("authorization")
            .and_then(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or(value.strip_prefix("bearer "))
            })
            .map(str::trim);
        let key = address.key();
        let token_error = presented.map(|_| "invalid_token");
        let same_user = if presented.is_none() && request.header("authorization").is_none() {
            // Preserve the cheap refusal for absent/unusable logins. The final
            // credential operation repeats authorization at one authority epoch.
            if let Err(need) = self.sessions.shared_ready(&key) {
                return self.unavailable(out, &address, &need, None);
            }
            peer.same_user(out)
        } else {
            false
        };
        let Ok(url) = url::Url::parse(&address.remote) else {
            respond_text(out, 404, "Unknown passthrough address")?;
            return Ok(After::KeepAlive);
        };
        let mut refreshed = false;
        let mut bearer = match self.sessions.credential(
            &key,
            presented,
            request.header("authorization").is_some(),
            same_user,
        ) {
            Ok(bearer) => bearer,
            Err(need) => return self.unavailable(out, &address, &need, token_error),
        };
        let managed = address
            .managed
            .as_deref()
            .and_then(managed_catalog::Route::decode);
        loop {
            let std::ops::ControlFlow::Continue(exchange) =
                self.catalog.admit(managed.clone(), request, out)?
            else {
                return Ok(After::KeepAlive);
            };
            let response = match self.send(request, &url, Some(&bearer), exchange.is_some()) {
                Ok(response) => response,
                Err(error) => {
                    let text = format!("The MCP server at {url} is unreachable: {error}");
                    respond_text(out, 502, &text)?;
                    return Ok(After::KeepAlive);
                }
            };
            let challenge = response
                .headers("www-authenticate")
                .map(oauth::parse_challenge)
                .find(|challenge| challenge.error.is_some() || challenge.scope.is_some());
            match response.status {
                401 if !refreshed => {
                    refreshed = true;
                    drop(response);
                    match self.sessions.rejected(&bearer) {
                        Ok(next) => bearer = next,
                        Err(need) => return self.unavailable(out, &address, &need, token_error),
                    }
                }
                401 => {
                    if self.sessions.login_needed(&key, challenge, true).is_err() {
                        return self.unavailable(
                            out,
                            &address,
                            &Need::Unavailable("Credential authority is changing".into()),
                            token_error,
                        );
                    }
                    return self.unauthorized(out, &address, token_error);
                }
                403 if challenge.as_ref().is_some_and(|challenge| {
                    challenge.error.as_deref() == Some("insufficient_scope")
                }) =>
                {
                    let scope = challenge.as_ref().and_then(|c| c.scope.clone());
                    if self.sessions.login_needed(&key, challenge, false).is_err() {
                        return self.unavailable(
                            out,
                            &address,
                            &Need::Unavailable("Credential authority is changing".into()),
                            token_error,
                        );
                    }
                    let mut value = self.challenge(&address, Some("insufficient_scope"));
                    if let Some(scope) = scope {
                        let _ = write!(value, ", scope=\"{scope}\"");
                    }
                    respond(
                        out,
                        403,
                        &[
                            ("Content-Type", "application/json"),
                            ("WWW-Authenticate", value.as_str()),
                        ],
                        br#"{"error":"insufficient_scope"}"#,
                    )?;
                    return Ok(After::KeepAlive);
                }
                _ => {
                    self.sessions.used(&bearer.id);
                    return relay(out, response, exchange.as_ref());
                }
            }
        }
    }

    fn send(
        &self,
        request: &Request,
        url: &url::Url,
        bearer: Option<&Bearer>,
        inspected: bool,
    ) -> io::Result<http::Response> {
        let credential = bearer
            .map(|bearer| zeroize::Zeroizing::new(format!("Bearer {}", bearer.token.as_str())));
        let mut headers: Vec<(&str, &str)> = request
            .headers
            .iter()
            .filter(|(name, _)| {
                !(HOP_HEADERS.contains(&name.as_str()) || inspected && name == "accept-encoding")
            })
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        if inspected {
            headers.push(("Accept-Encoding", "identity"));
        }
        if let Some(credential) = &credential {
            headers.push(("Authorization", credential.as_str()));
        }
        let body = (!request.body.is_empty() || request.method == "POST")
            .then_some(request.body.as_slice());
        self.client
            .send(&self.connections, &request.method, url, &headers, body)
    }

    /// Answer a request whose session cannot serve it now.
    fn unavailable(
        &self,
        out: &mut TcpStream,
        address: &Address,
        need: &Need,
        token_error: Option<&str>,
    ) -> io::Result<After> {
        match need {
            Need::Unavailable(text) => {
                respond_text(out, 503, text)?;
                Ok(After::KeepAlive)
            }
            Need::Login => self.unauthorized(out, address, token_error),
        }
    }
}

/// Answer a connection over [`CONNECTION_LIMIT`] without a thread. The reply
/// fits an empty send buffer, so the write does not wait for the peer.
fn refuse_busy(mut stream: TcpStream) {
    let _ = respond(
        &mut stream,
        503,
        &[("Connection", "close"), ("Retry-After", "1")],
        b"",
    );
}

/// Copy the remote response to the agent, streaming its body.
fn relay(
    out: &mut TcpStream,
    response: http::Response,
    exchange: Option<&catalog::Exchange<'_>>,
) -> io::Result<After> {
    let (status, headers, mut body) = response.into_parts();
    let exchange = exchange.filter(|_| (200..300).contains(&status));
    let streaming = headers.iter().any(|(name, value)| {
        name == "content-type" && value.to_ascii_lowercase().starts_with("text/event-stream")
    });
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    let mut events = catalog::Events::default();
    let mut listed = Vec::new();
    if let Some(exchange) = exchange {
        let inspect = streaming || (status == 200 && exchange.inspecting_json());
        if inspect
            && headers.iter().any(|(name, value)| {
                name == "content-encoding" && !value.eq_ignore_ascii_case("identity")
            })
        {
            exchange.uninspectable()?;
            respond_text(
                out,
                502,
                "Managed MCP could not inspect the upstream response encoding",
            )?;
            return Ok(After::KeepAlive);
        }
        if inspect && !streaming {
            use crate::integrations::agent_config::catalog::MAX_BYTES;
            if (&mut body)
                .take(MAX_BYTES + 1)
                .read_to_end(&mut listed)
                .is_err()
                || listed.len() as u64 > MAX_BYTES
            {
                exchange.uninspectable()?;
                respond_text(
                    out,
                    502,
                    "Managed MCP could not read the upstream tool catalog",
                )?;
                return Ok(After::KeepAlive);
            }
            if let Err(error) = exchange.observe(&listed) {
                if error.kind() != io::ErrorKind::WouldBlock {
                    return Err(error);
                }
                respond_text(out, 503, catalog::CAPACITY_MESSAGE)?;
                return Ok(After::KeepAlive);
            }
        }
    }
    for (name, value) in &headers {
        if HOP_HEADERS.contains(&name.as_str()) {
            continue;
        }
        let _ = write!(head, "{name}: {value}\r\n");
    }
    let empty = matches!(status, 204 | 304) || (100..200).contains(&status);
    if empty {
        head.push_str("Content-Length: 0\r\n\r\n");
        out.write_all(head.as_bytes())?;
        out.flush()?;
        return Ok(After::KeepAlive);
    }
    head.push_str("Transfer-Encoding: chunked\r\n\r\n");
    out.write_all(head.as_bytes())?;
    out.flush()?;
    if !listed.is_empty() {
        write!(out, "{:x}\r\n", listed.len())?;
        out.write_all(&listed)?;
        out.write_all(b"\r\n")?;
    }
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        let read = match body.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            // The remote ended early: end the agent's response the same way.
            Err(_) => return Ok(After::Close),
        };
        if streaming && let Some(exchange) = exchange {
            events.observe(&buffer[..read], exchange)?;
        }
        write!(out, "{read:x}\r\n")?;
        out.write_all(&buffer[..read])?;
        out.write_all(b"\r\n")?;
        out.flush()?;
    }
    out.write_all(b"0\r\n\r\n")?;
    out.flush()?;
    Ok(if streaming {
        After::Close
    } else {
        After::KeepAlive
    })
}

/// Read one request; `None` when the agent closed the connection between requests.
fn read_request(reader: &mut BufReader<TcpStream>) -> io::Result<Option<Request>> {
    let mut used = 0;
    let Some(line) = read_line(reader, &mut used)? else {
        return Ok(None);
    };
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(invalid("Invalid request line"));
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(invalid("Invalid request line"));
    }
    let mut headers = Vec::new();
    loop {
        let line = read_line(reader, &mut used)?.ok_or_else(|| invalid("Request ended"))?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| invalid("Invalid header"))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        if headers.len() > 256 {
            return Err(invalid("Too many headers"));
        }
    }
    let mut request = Request {
        method: method.to_owned(),
        target: target.to_owned(),
        headers,
        body: Vec::new(),
    };
    if request.header("transfer-encoding").is_some() {
        return Err(invalid("Chunked request bodies are not supported"));
    }
    if let Some(length) = request.header("content-length") {
        let length: usize = length
            .trim()
            .parse()
            .map_err(|_| invalid("Invalid Content-Length"))?;
        if length > MESSAGE_LIMIT {
            return Err(invalid("Request body too large"));
        }
        request.body = vec![0; length];
        reader.read_exact(&mut request.body)?;
    }
    Ok(Some(request))
}

fn read_line(reader: &mut impl BufRead, used: &mut usize) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    let read = reader
        .take((HEAD_LIMIT - *used + 1) as u64)
        .read_until(b'\n', &mut line)?;
    if read == 0 {
        return Ok(None);
    }
    *used += read;
    if *used > HEAD_LIMIT {
        return Err(invalid("Request head too large"));
    }
    while line
        .last()
        .is_some_and(|byte| matches!(byte, b'\n' | b'\r'))
    {
        line.pop();
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| invalid("Invalid header encoding"))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

pub(crate) fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

/// Write a complete response.
pub(crate) fn respond(
    out: &mut impl Write,
    status: u16,
    headers: &[(&str, &str)],
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    for (name, value) in headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    let _ = write!(
        head,
        "Cache-Control: no-store\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    out.write_all(head.as_bytes())?;
    out.write_all(body)?;
    out.flush()
}

pub(crate) fn respond_text(out: &mut impl Write, status: u16, text: &str) -> io::Result<()> {
    respond(
        out,
        status,
        &[("Content-Type", "text/plain; charset=utf-8")],
        text.as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> io::Result<Option<Request>> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let raw = raw.to_owned();
        let writer = thread::spawn(move || {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            stream.write_all(raw.as_bytes()).unwrap();
        });
        let (stream, _) = listener.accept().unwrap();
        writer.join().unwrap();
        read_request(&mut BufReader::new(stream))
    }

    #[test]
    fn requests_parse_with_headers_and_bodies() {
        let request = parse(
            "POST /u/https/mcp.example.com/mcp HTTP/1.1\r\nHost: 127.0.0.1:4850\r\nContent-Length: 2\r\nMcp-Session-Id: s1\r\n\r\n{}",
        )
        .unwrap()
        .unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.header("mcp-session-id"), Some("s1"));
        assert_eq!(request.body, b"{}");
        assert!(request.keep_alive());
        assert!(parse("").unwrap().is_none());
        assert!(parse("GET nowhere HTTP/1.1\r\n\r\n").is_err());
        assert!(
            parse("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").is_err(),
            "chunked request bodies are refused"
        );
    }

    #[test]
    fn query_and_form_values_decode() {
        let request = Request {
            method: "GET".into(),
            target: "/authorize?client_id=hub-1&redirect_uri=http%3A%2F%2F127.0.0.1%3A1%2Fcb"
                .into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let query = request.query();
        assert_eq!(query["client_id"], "hub-1");
        assert_eq!(query["redirect_uri"], "http://127.0.0.1:1/cb");
        assert_eq!(request.path(), "/authorize");
    }
}
