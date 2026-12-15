//! `hub mcp auth relay`: the stdio MCP server that agents without a headers
//! helper run for a Hub-owned login. It starts the manager and checks the
//! passthrough port as the helper does, then relays newline-delimited JSON-RPC
//! between the agent and one passthrough address over Streamable HTTP. It holds
//! no token and adds no `Authorization` header: the passthrough serves the
//! relay's requests from a shared same-user login.

use super::{commands, http, passthrough::Address};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const ACCEPT: &str = "application/json, text/event-stream";
/// JSON-RPC's internal error, for failures between the relay and the server.
const RELAY_ERROR: i64 = -32603;
/// The largest JSON reply, SSE line or SSE event the relay forwards.
const MESSAGE_LIMIT: usize = 32 * 1024 * 1024;
/// The `GET` stream reconnects after this delay, doubling to `STREAM_RETRY_MAX`.
const STREAM_RETRY: Duration = Duration::from_millis(500);
const STREAM_RETRY_MAX: Duration = Duration::from_secs(30);
/// A stream that stayed open this long resets the reconnect delay.
const STREAM_HEALTHY: Duration = Duration::from_mins(1);
/// How long the closing `DELETE` may take before the relay exits anyway.
const DELETE_WAIT: Duration = Duration::from_secs(2);
/// How long messages in flight when input ends may take to finish.
const FINISH_WAIT: Duration = Duration::from_secs(5);

/// Relay standard input and output to the passthrough `address`.
pub(crate) fn run(address: &str) -> Result<()> {
    let address_url =
        url::Url::parse(address).with_context(|| format!("Invalid URL: {address}"))?;
    let remote = Address::from_url(address)?.remote;
    let target = address_url.port_or_known_default();
    // Every start, including a restart, checks that Hub holds the port this
    // entry names, so a request never goes to another program on it.
    let start = move || {
        let port = commands::ensure_headers_listener(None, false)?;
        if target != Some(port) {
            bail!(
                "This relay entry targets port {} but Hub's passthrough listens on {port} (mcp_auth.port). Make them match; entries from `hub setup` use port {}. Then restart the agent",
                target.map_or_else(|| "none".to_owned(), |port| port.to_string()),
                crate::integrations::mcp_config::bridge::PORT
            );
        }
        Ok(())
    };
    start()?;
    let relay = Relay::new(address_url, remote, Box::new(io::stdout()), Box::new(start))?;
    relay.serve(io::stdin().lock());
    Ok(())
}

type Restart = Box<dyn Fn() -> Result<()> + Send + Sync>;

/// The MCP session the agent's `initialize` opened.
#[derive(Clone, Default)]
struct Session {
    id: Option<String>,
    protocol: Option<String>,
}

/// Holds messages back while an `initialize` waits for its result, so they
/// carry the session it opens. Only messages with a method wait: the agent's
/// answers to server requests made during initialization must pass.
#[derive(Default)]
struct Gate {
    initializing: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn set(&self, initializing: bool) {
        *self
            .initializing
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = initializing;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let mut initializing = self
            .initializing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while *initializing {
            initializing = self
                .changed
                .wait(initializing)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

struct Relay {
    url: url::Url,
    /// The remote server, for messages.
    remote: String,
    client: http::Client,
    connections: Arc<http::Connections>,
    out: Mutex<Box<dyn Write + Send>>,
    session: Mutex<Session>,
    gate: Gate,
    /// Whether a `GET` stream is held open or reconnecting.
    listening: AtomicBool,
    /// Starts the manager again after its port stopped answering.
    restart: Restart,
}

/// How a message from the agent is sent. The stdin reader never waits on the
/// network, so it sees every answer, cancellation and the end of input.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// On its own thread, holding later messages until its result arrives.
    Initialize,
    /// On its own thread after initialization, so later messages such as a
    /// cancellation reach the server while it runs.
    Request,
    /// Notifications, one at a time in order on the sender thread.
    InOrder,
    /// Answers to server requests, sent at once.
    Answer,
}

fn route(message: &Value) -> Route {
    let request = |message: &Value| message.get("method").is_some() && message.get("id").is_some();
    let items = message
        .as_array()
        .map_or(std::slice::from_ref(message), Vec::as_slice);
    if items.iter().any(request) {
        if !message.is_array() && message["method"] == "initialize" {
            Route::Initialize
        } else {
            Route::Request
        }
    } else if items.iter().any(|item| item.get("method").is_some()) {
        Route::InOrder
    } else {
        Route::Answer
    }
}

/// The IDs of the requests in a message or batch, each owed an answer.
fn request_ids(message: &Value) -> Vec<Value> {
    let items = message
        .as_array()
        .map_or(std::slice::from_ref(message), Vec::as_slice);
    items
        .iter()
        .filter(|item| item.get("method").is_some())
        .filter_map(|item| item.get("id").cloned())
        .collect()
}

fn is_event_stream(response: &http::Response) -> bool {
    response
        .headers("content-type")
        .next()
        .is_some_and(|kind| kind.to_ascii_lowercase().starts_with("text/event-stream"))
}

impl Relay {
    fn new(
        url: url::Url,
        remote: String,
        out: Box<dyn Write + Send>,
        restart: Restart,
    ) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            url,
            remote,
            client: http::Client::new()?,
            connections: http::Connections::new(),
            out: Mutex::new(out),
            session: Mutex::new(Session::default()),
            gate: Gate::default(),
            listening: AtomicBool::new(false),
            restart,
        }))
    }

    /// Relay every line of `input`, then end the session when it closes.
    fn serve(self: &Arc<Self>, mut input: impl BufRead) {
        let (queue, ordered) = mpsc::channel::<Value>();
        let sender = {
            let relay = Arc::clone(self);
            thread::spawn(move || {
                for message in ordered {
                    relay.gate.wait();
                    relay.post(&message);
                    if message["method"] == "notifications/initialized"
                        && !relay.listening.swap(true, Ordering::SeqCst)
                    {
                        let listener = Arc::clone(&relay);
                        // Not joined: it may be waiting to reconnect at exit.
                        thread::spawn(move || listener.listen());
                    }
                }
            })
        };
        let mut workers = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            // Bytes, not `lines()`: invalid UTF-8 is a parse error, not the end.
            match input.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if line.trim_ascii().is_empty() {
                continue;
            }
            let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                self.write(&json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}));
                continue;
            };
            let relay = Arc::clone(self);
            match route(&message) {
                Route::Initialize => {
                    self.gate.set(true);
                    workers.push(thread::spawn(move || {
                        relay.post(&message);
                        relay.gate.set(false);
                    }));
                }
                Route::Request => workers.push(thread::spawn(move || {
                    relay.gate.wait();
                    relay.post(&message);
                })),
                Route::Answer => workers.push(thread::spawn(move || relay.post(&message))),
                Route::InOrder => {
                    let _ = queue.send(message);
                }
            }
            workers.retain(|worker| !worker.is_finished());
        }
        drop(queue);
        // Messages already read, such as a piped request followed at once by
        // the end of input, get `FINISH_WAIT` to complete before the
        // connections close and cut them off.
        let until = Instant::now() + FINISH_WAIT;
        while !(sender.is_finished() && workers.iter().all(thread::JoinHandle::is_finished))
            && Instant::now() < until
        {
            thread::sleep(Duration::from_millis(10));
        }
        self.end();
        let _ = sender.join();
        for worker in workers {
            let _ = worker.join();
        }
    }

    /// End the session at the server, waiting at most `DELETE_WAIT` for it,
    /// then close every connection. Exit must not depend on the server
    /// answering: closing interrupts a `DELETE` still waiting.
    fn end(self: &Arc<Self>) {
        let (done, finished) = mpsc::channel();
        let relay = Arc::clone(self);
        let delete = thread::spawn(move || {
            relay.delete();
            let _ = done.send(());
        });
        let _ = finished.recv_timeout(DELETE_WAIT);
        self.connections.close();
        // A closed connection is shut down, so the `DELETE` returns.
        let _ = delete.join();
    }

    /// Send one message. Every request in it that gets no answer, because
    /// the exchange failed or the reply ended early, is answered with an
    /// error: the agent would otherwise wait for it forever.
    fn post(&self, message: &Value) {
        if self.connections.is_closed() {
            return;
        }
        let mut pending = request_ids(message);
        let reason = match self.exchange(message, &mut pending) {
            Ok(()) => {
                "The server's reply ended without answering this request; retry it".to_owned()
            }
            Err(error) => {
                eprintln!("hub: {error:#}");
                format!("{error:#}")
            }
        };
        for id in pending {
            self.write(&json!({"jsonrpc":"2.0","id":id,"error":{
                "code":RELAY_ERROR,"message":reason}}));
        }
    }

    fn exchange(&self, message: &Value, pending: &mut Vec<Value>) -> Result<()> {
        let body = serde_json::to_vec(message)?;
        let initialize = message["method"] == "initialize";
        // A new `initialize` opens a new session, so it never carries the
        // previous one's ID or protocol version.
        let session = if initialize {
            Session::default()
        } else {
            self.current()
        };
        let mut headers = vec![("Content-Type", "application/json"), ("Accept", ACCEPT)];
        session.headers(&mut headers);
        let response = self.send("POST", &headers, Some(&body))?;
        if initialize && (200..300).contains(&response.status) {
            *self.lock_session() = Session {
                id: response.headers("mcp-session-id").next().map(str::to_owned),
                protocol: None,
            };
        }
        self.forward(response, initialize, session.id.is_some(), pending)
    }

    /// Send a request, starting the manager again when nothing listens on its
    /// port. A refused connection carried nothing, so resending it is safe.
    fn send(
        &self,
        method: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<http::Response> {
        let response = match self
            .client
            .send(&self.connections, method, &self.url, headers, body)
        {
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                (self.restart)()?;
                self.client
                    .send(&self.connections, method, &self.url, headers, body)
            }
            result => result,
        };
        response.context("Hub's passthrough did not answer")
    }

    fn forward(
        &self,
        response: http::Response,
        initialize: bool,
        in_session: bool,
        pending: &mut Vec<Value>,
    ) -> Result<()> {
        let status = response.status;
        let sse = is_event_stream(&response);
        let (_, _, body) = response.into_parts();
        match status {
            202 => Ok(()),
            200..=299 if sse => events(body, |data| self.deliver(data, initialize, pending))
                .context("The server's event stream failed"),
            200..=299 => {
                let data = read_limited(body)?;
                if !data.iter().all(u8::is_ascii_whitespace) {
                    self.deliver(&data, initialize, pending);
                }
                Ok(())
            }
            401 => bail!(
                "{} needs a Hub-held login. Log in once from Claude Code (`/mcp`) or Codex (`codex mcp login SERVER`), then retry. Relayed agents reuse that login only in shared session mode, Hub's default",
                self.remote
            ),
            403 => bail!(
                "{} needs more access than its Hub-held login grants. Log in again from Claude Code (`/mcp`) or Codex (`codex mcp login SERVER`) to grant it, then retry",
                self.remote
            ),
            404 if in_session => {
                bail!("The server ended this MCP session; reconnect the agent to this server")
            }
            _ => {
                let detail = read_limited(body).unwrap_or_default();
                let detail: String = String::from_utf8_lossy(&detail)
                    .trim()
                    .chars()
                    .take(500)
                    .collect();
                let separator = if detail.is_empty() { "" } else { ": " };
                bail!("Hub's passthrough answered HTTP {status}{separator}{detail}")
            }
        }
    }

    /// Hold the optional `GET` stream open for server messages, reconnecting
    /// with backoff until the relay closes. A server without one answers `405`.
    /// It never starts the manager: only the agent's own requests do, so a
    /// drained or stopped manager stays stopped while the agent is idle.
    fn listen(&self) {
        let mut delay = STREAM_RETRY;
        while !self.connections.is_closed() {
            let session = self.current();
            let mut headers = vec![("Accept", "text/event-stream")];
            session.headers(&mut headers);
            let started = Instant::now();
            match self
                .client
                .send(&self.connections, "GET", &self.url, &headers, None)
            {
                Ok(response) if response.status == 200 && is_event_stream(&response) => {
                    let (_, _, body) = response.into_parts();
                    let _ = events(body, |data| self.deliver(data, false, &mut Vec::new()));
                }
                Ok(_) => break,
                Err(_) => {}
            }
            if started.elapsed() >= STREAM_HEALTHY {
                delay = STREAM_RETRY;
            }
            if self.connections.is_closed() {
                break;
            }
            thread::sleep(delay);
            delay = (delay * 2).min(STREAM_RETRY_MAX);
        }
        // A later `notifications/initialized`, after a new `initialize`,
        // opens the stream again.
        self.listening.store(false, Ordering::SeqCst);
    }

    /// End the session at the server once the agent closed standard input.
    fn delete(&self) {
        let session = self.current();
        if session.id.is_none() {
            return;
        }
        let mut headers = Vec::new();
        session.headers(&mut headers);
        let _ = self
            .client
            .send(&self.connections, "DELETE", &self.url, &headers, None);
    }

    /// Write one server message to the agent and strike the requests it
    /// answers from `pending`. The answer to `initialize` records the
    /// protocol version and releases the messages held back for it.
    fn deliver(&self, data: &[u8], initialize: bool, pending: &mut Vec<Value>) {
        let Ok(message) = serde_json::from_slice::<Value>(data) else {
            eprintln!("hub: skipped a server message that is not JSON");
            return;
        };
        let items = message
            .as_array()
            .map_or(std::slice::from_ref(&message), Vec::as_slice);
        let mut answered = false;
        for answer in items.iter().filter(|item| item.get("method").is_none()) {
            if let Some(id) = answer.get("id") {
                pending.retain(|pending| pending != id);
                answered = true;
            }
            if initialize && let Some(version) = answer["result"]["protocolVersion"].as_str() {
                self.lock_session().protocol = Some(version.to_owned());
            }
        }
        if initialize && answered {
            self.gate.set(false);
        }
        self.write(&message);
    }

    fn write(&self, message: &Value) {
        let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
        // The agent may have closed its end; there is no one left to tell.
        let _ = serde_json::to_writer(&mut *out, message);
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }

    fn current(&self) -> Session {
        self.lock_session().clone()
    }

    fn lock_session(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Session {
    fn headers<'a>(&'a self, headers: &mut Vec<(&'a str, &'a str)>) {
        if let Some(id) = &self.id {
            headers.push(("Mcp-Session-Id", id));
        }
        if let Some(protocol) = &self.protocol {
            headers.push(("MCP-Protocol-Version", protocol));
        }
    }
}

fn read_limited(body: impl Read) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    body.take(MESSAGE_LIMIT as u64 + 1)
        .read_to_end(&mut data)
        .context("The server's reply failed")?;
    anyhow::ensure!(
        data.len() <= MESSAGE_LIMIT,
        "The server's reply exceeds {} MiB",
        MESSAGE_LIMIT >> 20
    );
    Ok(data)
}

/// Pass the data of each complete server-sent event to `deliver`. An event
/// cut off by the end of the stream is dropped, as the SSE format requires.
/// Lines and events are both bounded by `MESSAGE_LIMIT`.
fn events(body: impl Read, deliver: impl FnMut(&[u8])) -> io::Result<()> {
    events_within(body, MESSAGE_LIMIT, deliver)
}

fn events_within(body: impl Read, limit: usize, mut deliver: impl FnMut(&[u8])) -> io::Result<()> {
    let too_large = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "A server event exceeds the relay's size limit",
        )
    };
    let mut reader = BufReader::new(body);
    let mut line = Vec::new();
    let mut data = Vec::new();
    let mut has_data = false;
    loop {
        line.clear();
        let read = (&mut reader)
            .take(limit as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        if line.len() > limit {
            return Err(too_large());
        }
        let text = line.strip_suffix(b"\n").unwrap_or(&line);
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        if text.is_empty() {
            if has_data {
                deliver(&data);
            }
            data.clear();
            has_data = false;
        } else if text == b"data" || text.starts_with(b"data:") {
            let part = text.get(5..).unwrap_or_default();
            if has_data {
                data.push(b'\n');
            }
            data.extend_from_slice(part.strip_prefix(b" ").unwrap_or(part));
            has_data = true;
        }
        if data.len() > limit {
            return Err(too_large());
        }
    }
}

#[cfg(test)]
mod tests;
