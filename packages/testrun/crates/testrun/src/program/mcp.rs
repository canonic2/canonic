//! `mcp` targets: an MCP client over stdio (newline-delimited JSON-RPC) or
//! Streamable HTTP.
//!
//! Testrun negotiates the protocol (the `initialize` handshake for dated
//! versions up to 2025-11-25, per-request `_meta` for 2026-07-28 and later),
//! records every message in both directions, answers server requests
//! (`ping`, `roots/list`, elicitation from queued answers) and classifies
//! each failure as `transport`, `auth`, `protocol`, `tool`, `schema` or
//! `timeout`. Results are observations, never Testrun errors, so a goal or
//! agent can assert on a failing server.

use super::{Exit, Shared, transcript::Source};
use crate::error::{Error, Result};
use crate::isolation::Prepared;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// The newest dated version that uses the `initialize` handshake.
pub(crate) const LEGACY_PROTOCOL: &str = "2025-11-25";
/// The first version with per-request negotiation.
pub(crate) const MODERN_PROTOCOL: &str = "2026-07-28";
/// Versions Testrun speaks.
pub(crate) const PROTOCOLS: [&str; 3] = ["2025-06-18", LEGACY_PROTOCOL, MODERN_PROTOCOL];
/// Largest message Testrun accepts from a server.
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// Server messages kept for `wait`.
const MAX_MESSAGES: usize = 1000;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an HTTP message waits for the previous one's response headers
/// before it is posted anyway: long enough to keep messages in order, short
/// enough that a slow reply never blocks the next message for long.
const POST_ORDER_WAIT: Duration = Duration::from_secs(2);
/// The longest a GET stream read blocks, so its thread sees `closed` and
/// ends soon after `stop()` even when the server sends nothing.
const LISTEN_POLL: Duration = Duration::from_millis(500);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The failure classes of an MCP exchange.
pub(crate) const CLASSES: [&str; 6] =
    ["transport", "auth", "protocol", "tool", "schema", "timeout"];

enum Transport {
    Stdio {
        outbound: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
        group: Arc<crate::isolation::group::Group>,
        done: tokio::sync::watch::Receiver<bool>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
        agent: ureq::Agent,
        account_timeout: Option<Duration>,
        session: Mutex<Option<String>>,
        /// The queue of the one thread that posts messages in order.
        posts: std::sync::OnceLock<std::sync::mpsc::Sender<Value>>,
    },
}

// A named account is bound directly to one endpoint for a bounded action.
// Apply that policy to POST, the optional GET stream and session DELETE.
fn http_agent(account_timeout: Option<Duration>, listen: bool) -> ureq::Agent {
    let mut config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(10)))
        .tls_config(crate::tls::ureq());
    if listen {
        config = config.timeout_per_read(Some(LISTEN_POLL));
    }
    if let Some(timeout) = account_timeout {
        config = config.proxy(None).timeout_global(Some(timeout));
    }
    config.build().new_agent()
}

#[derive(Default)]
struct Server {
    protocol: Option<String>,
    info: Value,
    capabilities: Value,
    instructions: Option<String>,
    /// Output schemas by tool name, from the last `tools/list`.
    output_schemas: Option<HashMap<String, Value>>,
}

struct Message {
    value: Value,
    consumed: bool,
}

struct Inner {
    shared: Arc<Shared>,
    transport: Transport,
    pending: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Exchange>>>,
    next_id: AtomicU64,
    modern: AtomicBool,
    server: Mutex<Server>,
    messages: Mutex<VecDeque<Message>>,
    /// Elicitation requests waiting for an `answer` action.
    elicitations: Mutex<VecDeque<Value>>,
    /// Answers queued before the server asked.
    answers: Mutex<VecDeque<Value>>,
    counts: Mutex<BTreeMap<&'static str, u64>>,
    closed: AtomicBool,
    last_failure: Mutex<Option<Value>>,
}

/// The outcome of one exchange.
type Exchange = std::result::Result<Value, Failure>;

/// A failed exchange, before it becomes an observation.
#[derive(Clone, Debug)]
struct Failure {
    class: &'static str,
    message: String,
    detail: Value,
}

impl Failure {
    fn new(class: &'static str, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
            detail: Value::Null,
        }
    }
}

/// A connected MCP server.
pub(crate) struct Client {
    inner: Arc<Inner>,
}

impl Inner {
    fn new(shared: Arc<Shared>, transport: Transport) -> Arc<Self> {
        Arc::new(Self {
            shared,
            transport,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            modern: AtomicBool::new(false),
            server: Mutex::new(Server::default()),
            messages: Mutex::new(VecDeque::new()),
            elicitations: Mutex::new(VecDeque::new()),
            answers: Mutex::new(VecDeque::new()),
            counts: Mutex::new(BTreeMap::new()),
            closed: AtomicBool::new(false),
            last_failure: Mutex::new(None),
        })
    }

    fn count(&self, name: &'static str) {
        *self
            .counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(name)
            .or_default() += 1;
    }

    fn log(&self, direction: &str, message: &Value) {
        let mut line = format!("{direction} {message}");
        line.push('\n');
        self.shared.output(Source::Message, line.as_bytes());
    }

    /// Sends one message without waiting for a reply.
    fn send(self: &Arc<Self>, message: Value) {
        self.log("->", &message);
        match &self.transport {
            Transport::Stdio { outbound, .. } => {
                let mut bytes = serde_json::to_vec(&message).unwrap_or_default();
                bytes.push(b'\n');
                let _ = outbound.send(bytes);
            }
            Transport::Http { posts, .. } => {
                if let Some(posts) = posts.get() {
                    let _ = posts.send(message);
                }
            }
        }
    }

    /// Starts the thread that posts HTTP messages in the order they were
    /// sent. Each message waits until the previous one's response headers
    /// arrive (the server has taken it), up to `POST_ORDER_WAIT`; posting
    /// each from its own thread let `notifications/initialized` reach the
    /// server after the next request. Response bodies are read on their own
    /// threads, so a streamed reply never blocks later messages, such as an
    /// answer to a request the server sent on that stream.
    fn start_posting(self: &Arc<Self>) {
        let Transport::Http { posts, .. } = &self.transport else {
            return;
        };
        let (sender, receiver) = std::sync::mpsc::channel::<Value>();
        if posts.set(sender).is_err() {
            return;
        }
        // A weak reference: the queue lives in `Inner`, so the thread ends
        // when the client and its readers are gone.
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || {
            while let Ok(message) = receiver.recv() {
                let Some(inner) = weak.upgrade() else { return };
                if inner.closed.load(Ordering::SeqCst) {
                    continue;
                }
                let (sent, delivered) = std::sync::mpsc::channel::<()>();
                std::thread::spawn(move || inner.post(&message, sent));
                let _ = delivered.recv_timeout(POST_ORDER_WAIT);
            }
        });
    }

    /// Posts one message over Streamable HTTP and feeds the response in.
    /// Dropping `sent` tells the posting thread the server answered.
    fn post(self: &Arc<Self>, message: &Value, sent: std::sync::mpsc::Sender<()>) {
        let Transport::Http {
            url,
            headers,
            agent,
            session,
            ..
        } = &self.transport
        else {
            return;
        };
        let id = message
            .get("id")
            .and_then(Value::as_u64)
            .filter(|_| message.get("method").is_some());
        let fail = |failure: Failure| {
            if let Some(id) = id {
                self.resolve(id, Err(failure));
            } else {
                self.record_failure(&failure);
            }
        };
        let mut request = agent
            .post(url.as_str())
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if let Some(session) = session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            request = request.header("mcp-session-id", session.as_str());
        }
        if let Some(protocol) = self.protocol_header() {
            request = request.header("mcp-protocol-version", protocol.as_str());
        }
        let body = serde_json::to_vec(message).unwrap_or_default();
        let mut response = match request.send(&body[..]) {
            Ok(response) => response,
            Err(error) => {
                return fail(Failure::new(
                    "transport",
                    format!("HTTP request failed: {error}"),
                ));
            }
        };
        let status = response.status().as_u16();
        if let Some(value) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(value.to_owned());
        }
        // The next message needs the session ID the server may have just set.
        drop(sent);
        if status == 401 || status == 403 {
            let challenge = response
                .headers()
                .get("www-authenticate")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let mut failure = Failure::new(
                "auth",
                format!("The server refused the request with HTTP {status}"),
            );
            failure.detail = json!({"status":status,"wwwAuthenticate":challenge});
            return fail(failure);
        }
        if status == 202 || status == 204 {
            return;
        }
        if !(200..300).contains(&status) {
            let mut failure =
                Failure::new("transport", format!("The server answered HTTP {status}"));
            failure.detail = json!({"status":status});
            return fail(failure);
        }
        let event_stream = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let mut reader = response
            .body_mut()
            .with_config()
            .limit(MAX_MESSAGE as u64)
            .reader();
        if event_stream {
            self.read_events(reader);
        } else {
            let mut bytes = Vec::new();
            if std::io::Read::read_to_end(&mut reader, &mut bytes).is_err() {
                return fail(Failure::new("transport", "Cannot read the HTTP response"));
            }
            self.receive_bytes(&bytes);
        }
    }

    /// Reads server-sent events until the stream ends or the client closes.
    /// A read timeout only lets the loop check `closed`; a partly read line
    /// stays in `bytes` and the next read completes it.
    fn read_events(self: &Arc<Self>, reader: impl std::io::Read) {
        let mut reader = std::io::BufReader::new(reader);
        let mut data = String::new();
        let mut bytes = Vec::new();
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return;
            }
            match reader.read_until(b'\n', &mut bytes) {
                Ok(0) => break,
                Ok(_) => {}
                Err(error) if is_timeout(&error) => continue,
                Err(_) => break,
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            bytes.clear();
            let line = text.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !data.is_empty() {
                    self.receive_bytes(data.as_bytes());
                    data.clear();
                }
            } else if let Some(rest) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            }
        }
        if !data.is_empty() {
            self.receive_bytes(data.as_bytes());
        }
    }

    /// Opens the optional GET stream for server-initiated messages.
    fn listen(self: &Arc<Self>) {
        let Transport::Http {
            url,
            headers,
            account_timeout,
            session,
            ..
        } = &self.transport
        else {
            return;
        };
        // Reads time out while the stream is idle so the thread sees
        // `closed` and ends after `stop()`; without it, a silent stream kept
        // the thread and its connection for as long as the server held it.
        let agent = http_agent(*account_timeout, true);
        let limit = if account_timeout.is_some() {
            MAX_MESSAGE as u64
        } else {
            u64::MAX
        };
        let (url, mut headers) = (url.clone(), headers.clone());
        if let Some(session) = session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            headers.insert("mcp-session-id".into(), session);
        }
        if let Some(protocol) = self.protocol_header() {
            headers.insert("mcp-protocol-version".into(), protocol);
        }
        let inner = self.clone();
        std::thread::spawn(move || {
            while !inner.closed.load(Ordering::SeqCst) {
                let mut request = agent
                    .get(url.as_str())
                    .header("accept", "text/event-stream");
                for (name, value) in &headers {
                    request = request.header(name.as_str(), value.as_str());
                }
                match request.call() {
                    Ok(mut response) => {
                        if response.status().as_u16() == 200 {
                            let reader = response.body_mut().with_config().limit(limit).reader();
                            inner.read_events(reader);
                        }
                        return;
                    }
                    // Headers slower than one read: ask again unless closed.
                    Err(ureq::Error::Timeout(_)) => {}
                    Err(_) => return,
                }
            }
        });
    }

    fn protocol_header(&self) -> Option<String> {
        self.server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .protocol
            .clone()
    }

    fn receive_bytes(self: &Arc<Self>, bytes: &[u8]) {
        match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Array(batch)) => batch.into_iter().for_each(|m| self.receive(m)),
            Ok(message) => self.receive(message),
            Err(error) => {
                let text = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).into_owned();
                self.shared
                    .output(Source::Message, format!("<- (invalid) {text}\n").as_bytes());
                let mut failure =
                    Failure::new("protocol", format!("The server sent invalid JSON: {error}"));
                failure.detail = json!({"received":text});
                self.record_failure(&failure);
            }
        }
    }

    fn record_failure(&self, failure: &Failure) {
        *self
            .last_failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(json!({"class":failure.class,"message":failure.message,"detail":failure.detail}));
        self.count("failures");
    }

    fn resolve(&self, id: u64, outcome: Exchange) {
        if let Some(sender) = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id)
        {
            let _ = sender.send(outcome);
        }
    }

    /// Handles one message from the server.
    fn receive(self: &Arc<Self>, message: Value) {
        self.log("<-", &message);
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let id = message.get("id").cloned().filter(|id| !id.is_null());
        match (method, id) {
            (None, Some(id)) => {
                let Some(id) = id.as_u64() else {
                    return self.record_failure(&Failure::new(
                        "protocol",
                        format!("The server answered unknown id {id}"),
                    ));
                };
                self.count("responses");
                let outcome = if let Some(error) = message.get("error") {
                    let code = error["code"].as_i64().unwrap_or(0);
                    // Reserved JSON-RPC codes are protocol faults; others are
                    // the server's own errors, reported as tool failures.
                    let class = if (-32700..=-32600).contains(&code) {
                        "protocol"
                    } else {
                        "tool"
                    };
                    let mut failure = Failure::new(
                        class,
                        error["message"]
                            .as_str()
                            .unwrap_or("The server returned an error")
                            .to_owned(),
                    );
                    failure.detail = error.clone();
                    Err(failure)
                } else if let Some(result) = message.get("result") {
                    Ok(result.clone())
                } else {
                    Err(Failure::new(
                        "protocol",
                        "The response has neither result nor error",
                    ))
                };
                self.resolve(id, outcome);
            }
            (Some(method), Some(id)) => {
                self.count("serverRequests");
                self.remember(&message);
                let reply = match method.as_str() {
                    "ping" => Some(Ok(json!({}))),
                    "roots/list" => Some(Ok(json!({"roots":[]}))),
                    "elicitation/create" => {
                        let queued = self
                            .answers
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .pop_front();
                        match queued {
                            Some(answer) => Some(Ok(answer)),
                            None => {
                                self.elicitations
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .push_back(message.clone());
                                None
                            }
                        }
                    }
                    _ => Some(Err(
                        json!({"code":-32601,"message":format!("Testrun does not support {method}")}),
                    )),
                };
                match reply {
                    Some(Ok(result)) => self.send(json!({"jsonrpc":"2.0","id":id,"result":result})),
                    Some(Err(error)) => self.send(json!({"jsonrpc":"2.0","id":id,"error":error})),
                    None => {}
                }
            }
            (Some(_), None) => {
                self.count("notifications");
                self.remember(&message);
            }
            (None, None) => {
                self.record_failure(&Failure::new(
                    "protocol",
                    "The server sent a message without method or id",
                ));
            }
        }
    }

    fn remember(&self, message: &Value) {
        {
            let mut messages = self
                .messages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            messages.push_back(Message {
                value: message.clone(),
                consumed: false,
            });
            while messages.len() > MAX_MESSAGES {
                messages.pop_front();
            }
        }
        self.shared.notify();
    }

    /// Sends a request and waits for its result.
    async fn request(
        self: &Arc<Self>,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Exchange {
        if self.closed.load(Ordering::SeqCst) || self.shared.lock().exit.is_some() {
            return Err(Failure::new("transport", "The server has exited"));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, sender);
        let mut message = json!({"jsonrpc":"2.0","id":id,"method":method});
        let mut params = params.unwrap_or_else(|| json!({}));
        if self.modern.load(Ordering::SeqCst) && params.is_object() {
            params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(MODERN_PROTOCOL);
            params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = client_capabilities();
            params["_meta"]["io.modelcontextprotocol/clientInfo"] = client_info();
        }
        message["params"] = params;
        self.count("requests");
        self.send(message);
        let mut exits = self.shared.subscribe();
        let exited = async {
            loop {
                if self.shared.lock().exit.is_some() {
                    // Let a reply written just before exit arrive first.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    return;
                }
                if exits.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        };
        let outcome = tokio::select! {
            outcome = receiver => outcome.unwrap_or_else(|_| Err(Failure::new("transport", "The connection closed before the reply"))),
            () = tokio::time::sleep(timeout) => Err(Failure::new("timeout", format!("No reply to {method} within {} ms", timeout.as_millis()))),
            () = exited => Err(Failure::new("transport", "The server exited before replying")),
        };
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
        if let Err(failure) = &outcome {
            self.record_failure(failure);
        }
        outcome
    }

    /// Negotiates the protocol.
    async fn handshake(self: &Arc<Self>, protocol: Option<&str>) -> Result<()> {
        if let Some(version) = protocol
            && !PROTOCOLS.contains(&version)
        {
            return Err(Error::invalid(format!(
                "Unknown MCP protocol `{version}`; use one of {}",
                PROTOCOLS.join(", ")
            )));
        }
        if protocol == Some(MODERN_PROTOCOL) {
            return self.modern_discovery().await;
        }
        let version = protocol.unwrap_or(LEGACY_PROTOCOL);
        let params = json!({"protocolVersion":version,"capabilities":client_capabilities(),"clientInfo":client_info()});
        match self
            .request("initialize", Some(params), HANDSHAKE_TIMEOUT)
            .await
        {
            Ok(result) => {
                {
                    let mut server = self
                        .server
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    server.protocol = result["protocolVersion"].as_str().map(str::to_owned);
                    server.info = result["serverInfo"].clone();
                    server.capabilities = result["capabilities"].clone();
                    server.instructions = result["instructions"].as_str().map(str::to_owned);
                }
                self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
                self.listen();
                Ok(())
            }
            // A server without `initialize` speaks per-request negotiation.
            Err(failure) if protocol.is_none() && failure.detail["code"] == -32601 => {
                self.modern_discovery().await
            }
            Err(failure) => Err(handshake_error(&failure)),
        }
    }

    async fn modern_discovery(self: &Arc<Self>) -> Result<()> {
        self.modern.store(true, Ordering::SeqCst);
        self.server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .protocol = Some(MODERN_PROTOCOL.into());
        match self
            .request("server/discover", None, HANDSHAKE_TIMEOUT)
            .await
        {
            Ok(result) => {
                let mut server = self
                    .server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                server.info = result["serverInfo"].clone();
                server.capabilities = result["capabilities"].clone();
                server.instructions = result["instructions"].as_str().map(str::to_owned);
            }
            // Discovery is optional; requests still carry negotiation.
            Err(failure) if failure.detail["code"] == -32601 => {}
            Err(failure) => return Err(handshake_error(&failure)),
        }
        self.listen();
        Ok(())
    }
}

/// Whether a body read failed only because it timed out.
fn is_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) || error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
        .is_some_and(|inner| matches!(inner, ureq::Error::Timeout(_)))
}

fn handshake_error(failure: &Failure) -> Error {
    Error::new(
        "MCP_HANDSHAKE",
        format!(
            "The MCP handshake failed ({}): {}",
            failure.class, failure.message
        ),
    )
    .details(json!({"class":failure.class,"detail":failure.detail}))
}

fn client_capabilities() -> Value {
    json!({"roots":{"listChanged":false},"elicitation":{"form":{}}})
}

fn client_info() -> Value {
    json!({"name":"testrun","version":env!("CARGO_PKG_VERSION")})
}

/// The observation of one exchange.
fn exchange(method: &str, started: Instant, outcome: Exchange) -> Value {
    let duration = started.elapsed().as_millis() as u64;
    match outcome {
        Ok(result) => {
            json!({"method":method,"ok":true,"result":result,"errorClass":null,"durationMs":duration})
        }
        Err(failure) => json!({
            "method":method,"ok":false,"errorClass":failure.class,
            "error":{"message":failure.message,"detail":failure.detail},"durationMs":duration,
        }),
    }
}

impl Client {
    /// Starts a stdio server and negotiates the protocol.
    pub(crate) async fn connect_stdio(
        prepared: Prepared,
        protocol: Option<&str>,
        shared: Arc<Shared>,
    ) -> Result<Self> {
        let (mut child, group, started) = super::command::spawn_piped(&prepared)?;
        let (outbound, mut queue) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let (done_tx, done) = tokio::sync::watch::channel(false);
        let inner = Inner::new(
            shared.clone(),
            Transport::Stdio {
                outbound,
                group: group.clone(),
                done,
            },
        );
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                while let Some(bytes) = queue.recv().await {
                    if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                        break;
                    }
                }
            });
        }
        let stdout_reader = child.stdout.take().map(|stdout| {
            let inner = inner.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(stdout);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match lines.read_until(b'\n', &mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed = line.trim_ascii();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if trimmed.len() > MAX_MESSAGE {
                                inner.record_failure(&Failure::new(
                                    "protocol",
                                    "The server sent a message over 8 MiB",
                                ));
                                continue;
                            }
                            // Stdout carries only protocol messages; anything
                            // else is a protocol fault worth seeing.
                            inner.receive_bytes(trimmed);
                        }
                    }
                }
            })
        });
        let stderr_reader = child.stderr.take().map(|stderr| {
            tokio::spawn(super::command::pump(stderr, Source::Stderr, shared.clone()))
        });
        super::command::monitor(
            child,
            [stdout_reader, stderr_reader],
            group,
            prepared,
            shared,
            started,
            done_tx,
        );
        let client = Self { inner };
        if let Err(error) = client.inner.handshake(protocol).await {
            client.stop().await;
            return Err(error);
        }
        Ok(client)
    }

    /// Connects to a Streamable HTTP server and negotiates the protocol.
    pub(crate) async fn connect_http(
        url: &str,
        headers: &BTreeMap<String, String>,
        protocol: Option<&str>,
        shared: Arc<Shared>,
    ) -> Result<Self> {
        Self::connect_remote(url, headers, protocol, shared, None).await
    }

    /// Use an ephemeral transport for one account-authorized tool call.
    pub(crate) async fn connect_account(
        url: &str,
        headers: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<Self> {
        Self::connect_remote(url, headers, None, Shared::new(), Some(timeout)).await
    }

    async fn connect_remote(
        url: &str,
        headers: &BTreeMap<String, String>,
        protocol: Option<&str>,
        shared: Arc<Shared>,
        account_timeout: Option<Duration>,
    ) -> Result<Self> {
        let parsed = url::Url::parse(url)
            .map_err(|error| Error::invalid(format!("Invalid MCP URL `{url}`: {error}")))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(Error::invalid("An MCP URL must use http or https"));
        }
        let inner = Inner::new(
            shared,
            Transport::Http {
                url: url.to_owned(),
                headers: headers.clone(),
                agent: http_agent(account_timeout, false),
                account_timeout,
                session: Mutex::new(None),
                posts: std::sync::OnceLock::new(),
            },
        );
        inner.start_posting();
        let client = Self { inner };
        let protocol = protocol.map(str::to_owned);
        client.inner.handshake(protocol.as_deref()).await?;
        Ok(client)
    }

    /// Sends a raw request and returns the exchange observation.
    pub(crate) async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        if method.is_empty() {
            return Err(Error::invalid("Give the JSON-RPC method"));
        }
        let started = Instant::now();
        let outcome = self.inner.request(method, params, timeout).await;
        if method == "tools/list"
            && let Ok(result) = &outcome
        {
            self.remember_tools(result);
        }
        Ok(exchange(method, started, outcome))
    }

    fn remember_tools(&self, result: &Value) {
        let schemas = result["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| {
                Some((
                    tool["name"].as_str()?.to_owned(),
                    tool.get("outputSchema").cloned()?,
                ))
            })
            .collect();
        self.inner
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .output_schemas = Some(schemas);
    }

    /// Lists every page of `tools`, `resources`, `prompts` or
    /// `resources/templates`.
    pub(crate) async fn list_all(&self, what: &str, timeout: Duration) -> Result<Value> {
        let (method, field) = match what {
            "tools" => ("tools/list", "tools"),
            "resources" => ("resources/list", "resources"),
            "prompts" => ("prompts/list", "prompts"),
            "templates" | "resources/templates" => {
                ("resources/templates/list", "resourceTemplates")
            }
            other => {
                return Err(Error::invalid(format!(
                    "Cannot list `{other}`; use tools, resources, prompts or templates"
                )));
            }
        };
        let started = Instant::now();
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..100 {
            let params = cursor.as_ref().map(|c| json!({"cursor":c}));
            match self.inner.request(method, params, timeout).await {
                Ok(page) => {
                    items.extend(page[field].as_array().cloned().unwrap_or_default());
                    cursor = page["nextCursor"].as_str().map(str::to_owned);
                    if cursor.is_none() {
                        break;
                    }
                }
                Err(failure) => return Ok(exchange(method, started, Err(failure))),
            }
        }
        let result = json!({field:items});
        if what == "tools" {
            self.remember_tools(&result);
        }
        Ok(exchange(method, started, Ok(result)))
    }

    /// Calls a tool and classifies the result, validating structured
    /// content against the tool's output schema.
    pub(crate) async fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<Value> {
        if tool.is_empty() {
            return Err(Error::invalid("Give the tool name"));
        }
        let known = self
            .inner
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .output_schemas
            .is_some();
        if !known {
            // The output schema comes from the tool list; fetch it once.
            let _ = self.list_all("tools", timeout).await?;
        }
        let schema = self
            .inner
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .output_schemas
            .as_ref()
            .and_then(|schemas| schemas.get(tool).cloned());
        let started = Instant::now();
        let outcome = self
            .inner
            .request(
                "tools/call",
                Some(json!({"name":tool,"arguments":arguments})),
                timeout,
            )
            .await
            .and_then(|result| classify_tool_result(result, schema.as_ref()));
        if let Err(failure) = &outcome
            && matches!(failure.class, "tool" | "schema")
        {
            self.inner.record_failure(failure);
        }
        let mut observation = exchange("tools/call", started, outcome);
        observation["tool"] = json!(tool);
        Ok(observation)
    }

    /// Answers the oldest pending elicitation, or queues the answer for the
    /// next one.
    pub(crate) fn answer(&self, decision: &str, content: Option<Value>) -> Result<Value> {
        let result = match decision {
            "accept" => json!({"action":"accept","content":content.unwrap_or_else(|| json!({}))}),
            "decline" | "cancel" => json!({"action":decision}),
            other => {
                return Err(Error::invalid(format!(
                    "Unknown answer `{other}`; use accept, decline or cancel"
                )));
            }
        };
        let pending = self
            .inner
            .elicitations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front();
        match pending {
            Some(request) => {
                self.inner
                    .send(json!({"jsonrpc":"2.0","id":request["id"],"result":result}));
                Ok(json!({"answered":request["id"],"decision":decision}))
            }
            None => {
                self.inner
                    .answers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push_back(result);
                Ok(json!({"queued":true,"decision":decision}))
            }
        }
    }

    /// Waits for the first unconsumed server message with `method`.
    pub(crate) async fn wait_message(&self, method: &str, deadline: Instant) -> Option<Value> {
        let take = || {
            let mut messages = self
                .inner
                .messages
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            messages
                .iter_mut()
                .find(|m| !m.consumed && m.value["method"] == method)
                .map(|m| {
                    m.consumed = true;
                    m.value.clone()
                })
        };
        let mut changes = self.inner.shared.subscribe();
        loop {
            changes.borrow_and_update();
            if let Some(message) = take() {
                return Some(message);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || self.inner.shared.lock().exit.is_some() {
                return None;
            }
            if tokio::time::timeout(remaining, changes.changed())
                .await
                .is_err()
            {
                return take();
            }
        }
    }

    /// Connection state for observations.
    pub(crate) fn status(&self) -> Value {
        let server = self
            .inner
            .server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let transport = match &self.inner.transport {
            Transport::Stdio { .. } => "stdio",
            Transport::Http { .. } => "http",
        };
        let pending: Vec<Value> = self
            .inner
            .elicitations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|r| json!({"id":r["id"],"method":r["method"],"params":r["params"]}))
            .collect();
        let unread = self
            .inner
            .messages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|m| !m.consumed)
            .count();
        json!({
            "transport":transport,"protocolVersion":server.protocol,"negotiation":if self.inner.modern.load(Ordering::SeqCst) {"per-request"} else {"initialize"},
            "server":server.info,"capabilities":server.capabilities,"instructions":server.instructions,
            "pendingRequests":pending,"unreadMessages":unread,
            "counts":*self.inner.counts.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            "lastFailure":*self.inner.last_failure.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            "observedAtMs":now_ms(),
        })
    }

    /// Closes the connection and stops a stdio server.
    pub(crate) async fn stop(&self) {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        match &self.inner.transport {
            Transport::Stdio { group, done, .. } => {
                if *done.borrow() {
                    return;
                }
                let mut done = done.clone();
                self.inner.shared.mark_killed();
                group.kill();
                let _ = tokio::time::timeout(Duration::from_secs(10), done.wait_for(|d| *d)).await;
            }
            Transport::Http {
                url,
                headers,
                agent,
                session,
                ..
            } => {
                let session = session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                if let Some(session) = session {
                    let (url, headers, agent) = (url.clone(), headers.clone(), agent.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        let mut request = agent
                            .delete(url.as_str())
                            .header("mcp-session-id", session.as_str());
                        for (name, value) in &headers {
                            request = request.header(name.as_str(), value.as_str());
                        }
                        let _ = request.call();
                    })
                    .await;
                }
                self.inner.shared.exited(Exit {
                    killed: true,
                    ..Exit::default()
                });
            }
        }
    }
}

/// A client dropped without `stop()` (a connect abandoned mid-handshake by a
/// goal timeout or cancellation) still ends its server: the exit monitor owns
/// the child, so without this the server would keep running after its goal.
impl Drop for Client {
    fn drop(&mut self) {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Transport::Stdio { group, done, .. } = &self.inner.transport
            && !*done.borrow()
        {
            self.inner.shared.mark_killed();
            group.kill();
        }
    }
}

/// Classifies a `tools/call` result: `isError` is a tool failure, and
/// structured content must match a declared output schema.
fn classify_tool_result(result: Value, schema: Option<&Value>) -> Exchange {
    if result["isError"] == true {
        let text = result["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let mut failure = Failure::new(
            "tool",
            if text.is_empty() {
                "The tool reported an error".into()
            } else {
                text
            },
        );
        failure.detail = result;
        return Err(failure);
    }
    if let Some(schema) = schema {
        let Some(structured) = result.get("structuredContent") else {
            let mut failure = Failure::new(
                "schema",
                "The tool declares an output schema but returned no structuredContent",
            );
            failure.detail = result;
            return Err(failure);
        };
        if let Err(error) = crate::schema::validate_at(schema, structured, "structuredContent") {
            let mut failure = Failure::new("schema", error.message.clone());
            failure.detail = result;
            return Err(failure);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_tool_results() {
        let schema =
            json!({"type":"object","properties":{"count":{"type":"integer"}},"required":["count"]});
        assert!(
            classify_tool_result(
                json!({"content":[],"structuredContent":{"count":1}}),
                Some(&schema)
            )
            .is_ok()
        );
        let error = classify_tool_result(
            json!({"content":[],"structuredContent":{"count":"x"}}),
            Some(&schema),
        )
        .unwrap_err();
        assert_eq!(error.class, "schema");
        let missing = classify_tool_result(json!({"content":[]}), Some(&schema)).unwrap_err();
        assert_eq!(missing.class, "schema");
        let tool = classify_tool_result(
            json!({"isError":true,"content":[{"type":"text","text":"boom"}]}),
            None,
        )
        .unwrap_err();
        assert_eq!((tool.class, tool.message.as_str()), ("tool", "boom"));
        assert!(classify_tool_result(json!({"content":[]}), None).is_ok());
    }

    /// A connect abandoned during the handshake, as a goal timeout does,
    /// stops the server instead of leaving it running.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_abandoned_handshake_stops_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let prepared = Prepared {
            argv: vec!["/bin/sh".into(), "-c".into(), "exec sleep 30".into()],
            env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
            cwd: dir.path().to_owned(),
            applied: crate::isolation::Applied {
                tier: "environment",
                write_guard: "off",
                violation_reporting: false,
                network: "unrestricted",
                reason: None,
            },
            findings: crate::isolation::Findings::default(),
            monitor: None,
            proxy: None,
            container: None,
        };
        let shared = super::super::Shared::new();
        let connect = Client::connect_stdio(prepared, None, shared.clone());
        assert!(
            tokio::time::timeout(Duration::from_millis(300), connect)
                .await
                .is_err(),
            "the server never answers"
        );
        // The exit monitor records the real exit, with a code or signal.
        let ended = || {
            shared
                .lock()
                .exit
                .as_ref()
                .is_some_and(|exit| exit.code.is_some() || exit.signal.is_some())
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ended() {
            assert!(
                Instant::now() < deadline,
                "the server outlived the abandoned connect"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Streamable HTTP: a notification reaches the server before the next
    /// request even when the server takes it slowly, and a silent GET stream
    /// does not keep the client alive after `stop()`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_messages_arrive_in_order_and_the_stream_ends_with_the_client() {
        type Log = Arc<Mutex<Vec<String>>>;
        async fn post(
            axum::extract::State(log): axum::extract::State<Log>,
            body: String,
        ) -> axum::response::Response {
            use axum::response::IntoResponse;
            let message: Value = serde_json::from_str(&body).unwrap();
            let method = message["method"].as_str().unwrap_or_default().to_owned();
            if method == "notifications/initialized" {
                // A server that takes its time with the notification.
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            log.lock().unwrap().push(method.clone());
            let Some(id) = message.get("id") else {
                return axum::http::StatusCode::ACCEPTED.into_response();
            };
            let result = match method.as_str() {
                "initialize" => {
                    json!({"protocolVersion":LEGACY_PROTOCOL,"capabilities":{},"serverInfo":{"name":"acme"}})
                }
                _ => json!({"tools":[]}),
            };
            (
                [("mcp-session-id", "acme-session")],
                axum::Json(json!({"jsonrpc":"2.0","id":id,"result":result})),
            )
                .into_response()
        }
        async fn get() -> axum::response::Response {
            // An event stream that stays open and silent.
            let stream =
                futures_util::stream::pending::<std::result::Result<Vec<u8>, std::io::Error>>();
            axum::response::Response::builder()
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from_stream(stream))
                .unwrap()
        }
        let log: Log = Arc::default();
        let app = axum::Router::new()
            .route(
                "/mcp",
                axum::routing::post(post)
                    .get(get)
                    .delete(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED }),
            )
            .with_state(log.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let client =
            Client::connect_http(&url, &BTreeMap::new(), None, super::super::Shared::new())
                .await
                .unwrap();
        let listed = client
            .request("tools/list", None, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(listed["ok"], true, "{listed}");
        assert_eq!(
            *log.lock().unwrap(),
            ["initialize", "notifications/initialized", "tools/list"]
        );
        let inner = Arc::downgrade(&client.inner);
        client.stop().await;
        drop(client);
        let deadline = Instant::now() + Duration::from_secs(5);
        while inner.strong_count() > 0 {
            assert!(
                Instant::now() < deadline,
                "a thread still holds the stopped client"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[test]
    fn exchanges_carry_the_error_class() {
        let started = Instant::now();
        let ok = exchange("ping", started, Ok(json!({})));
        assert_eq!(ok["errorClass"], Value::Null);
        let failed = exchange("ping", started, Err(Failure::new("timeout", "late")));
        assert_eq!(failed["errorClass"], "timeout");
        assert!(CLASSES.contains(&"auth"));
    }
}
