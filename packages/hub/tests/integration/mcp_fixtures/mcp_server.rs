//! A loopback MCP server over Streamable HTTP that accepts bearer tokens from
//! the fixture authorization server and records what each request carried.

use super::authorization;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
};

/// What one HTTP request to `/mcp` carried.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) method: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) protocol: Option<String>,
    pub(crate) bearer: Option<String>,
}

struct Inner {
    base: String,
    auth: authorization::State,
    sessions: AtomicU64,
    seen: Mutex<Vec<Seen>>,
    deletes: AtomicUsize,
    open: Mutex<Vec<TcpStream>>,
    catalog: Mutex<Option<Vec<Value>>>,
    resumed_catalog: Mutex<Option<ResumedCatalog>>,
    anonymous: AtomicBool,
}

struct ResumedCatalog {
    event_id: String,
    result: Value,
    request_id: Option<Value>,
}

pub(crate) struct McpServer {
    inner: Arc<Inner>,
    stop: Arc<AtomicBool>,
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl McpServer {
    pub(crate) fn start(auth: authorization::State) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind MCP server");
        let port = listener.local_addr().expect("address").port();
        let inner = Arc::new(Inner {
            base: format!("http://127.0.0.1:{port}"),
            auth,
            sessions: AtomicU64::new(0),
            seen: Mutex::new(Vec::new()),
            deletes: AtomicUsize::new(0),
            open: Mutex::new(Vec::new()),
            catalog: Mutex::new(None),
            resumed_catalog: Mutex::new(None),
            anonymous: AtomicBool::new(false),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let inner = Arc::clone(&inner);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(stream) = stream else { continue };
                    let inner = Arc::clone(&inner);
                    thread::spawn(move || handle(&inner, stream));
                }
            })
        };
        Self {
            inner,
            stop,
            port,
            thread: Some(thread),
        }
    }

    /// The MCP endpoint, `http://127.0.0.1:PORT/mcp`.
    pub(crate) fn url(&self) -> String {
        format!("{}/mcp", self.inner.base)
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.inner.seen.lock().expect("seen").clone()
    }

    pub(crate) fn deletes(&self) -> usize {
        self.inner.deletes.load(Ordering::SeqCst)
    }

    pub(crate) fn initializations(&self) -> u64 {
        self.inner.sessions.load(Ordering::SeqCst)
    }

    pub(crate) fn notify(&self, text: &str) {
        self.emit(
            &json!({"jsonrpc":"2.0","method":"notifications/message","params":{"data":text}}),
        );
    }

    pub(crate) fn emit(&self, message: &Value) {
        let bytes = event(message);
        self.inner
            .open
            .lock()
            .expect("open")
            .retain_mut(|stream| stream.write_all(bytes.as_bytes()).is_ok());
    }

    pub(crate) fn open_streams(&self) -> usize {
        self.inner.open.lock().expect("open").len()
    }

    pub(crate) fn catalog_pages(&self, pages: Vec<Value>) {
        *self.inner.catalog.lock().expect("catalog") = Some(pages);
    }

    pub(crate) fn resume_catalog(&self, event_id: &str, result: Value) {
        *self.inner.resumed_catalog.lock().expect("resumed catalog") = Some(ResumedCatalog {
            event_id: event_id.into(),
            result,
            request_id: None,
        });
    }

    pub(crate) fn allow_anonymous(&self) {
        self.inner.anonymous.store(true, Ordering::SeqCst);
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for stream in self.inner.open.lock().expect("open").drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':')?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        headers,
        body,
    })
}

fn respond(stream: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &[u8]) {
    let mut head = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        let _ = std::fmt::Write::write_fmt(&mut head, format_args!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn event(message: &Value) -> String {
    format!("event: message\ndata: {message}\n\n")
}

fn handle(inner: &Inner, mut stream: TcpStream) {
    let Some(request) = read_request(&stream) else {
        return;
    };
    // A query is part of the resource, such as `/mcp?tenant=acme`.
    let (path, query) = match request.path.split_once('?') {
        Some((path, query)) => (path, format!("?{query}")),
        None => (request.path.as_str(), String::new()),
    };
    if let Some(tail) = request
        .path
        .strip_prefix("/.well-known/oauth-protected-resource")
    {
        // RFC 9728 §3.1: the document for a resource sits at the well-known
        // prefix followed by the resource's path and query.
        let metadata = json!({
            "resource": format!("{}{tail}", inner.base),
            "authorization_servers": [inner.auth.url()],
            "scopes_supported": ["read", "write"],
        });
        return respond(
            &mut stream,
            200,
            &[("Content-Type", "application/json".into())],
            metadata.to_string().as_bytes(),
        );
    }
    if path != "/mcp" {
        return respond(&mut stream, 404, &[], b"");
    }
    let bearer = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_owned);
    let message: Option<Value> = serde_json::from_slice(&request.body).ok();
    let seen = Seen {
        method: message
            .as_ref()
            .and_then(|message| message["method"].as_str())
            .map(str::to_owned),
        session: request.header("mcp-session-id").map(str::to_owned),
        protocol: request.header("mcp-protocol-version").map(str::to_owned),
        bearer: bearer.clone(),
    };
    let validity = bearer
        .as_deref()
        .map_or(authorization::Validity::Invalid, |token| {
            inner.auth.validate(token)
        });
    if validity != authorization::Validity::Valid && !inner.anonymous.load(Ordering::SeqCst) {
        inner.seen.lock().expect("seen").push(seen);
        let mut challenge = format!(
            "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp{query}\"",
            inner.base
        );
        if bearer.is_some() {
            challenge.push_str(", error=\"invalid_token\"");
        }
        return respond(&mut stream, 401, &[("WWW-Authenticate", challenge)], b"");
    }
    match request.method.as_str() {
        "DELETE" => {
            inner.deletes.fetch_add(1, Ordering::SeqCst);
            inner.seen.lock().expect("seen").push(seen);
            respond(&mut stream, 200, &[], b"");
        }
        "GET" => get(inner, &mut stream, seen, request.header("last-event-id")),
        "POST" => {
            let Some(message) = message else {
                return respond(&mut stream, 400, &[], b"");
            };
            post(inner, &mut stream, &message, seen);
        }
        _ => respond(&mut stream, 405, &[], b""),
    }
}

/// The `GET` stream: a greeting, then held open until either side closes it.
fn get(inner: &Inner, stream: &mut TcpStream, seen: Seen, last_event: Option<&str>) {
    inner.seen.lock().expect("seen").push(seen);
    if let Some(last_event) = last_event {
        let mut resume = inner.resumed_catalog.lock().expect("resumed catalog");
        if resume
            .as_ref()
            .is_some_and(|saved| saved.event_id == last_event)
        {
            let saved = resume.take().expect("matched event ID");
            let id = saved.request_id.expect("original tools/list request");
            let message = json!({"jsonrpc":"2.0","id":id,"result":saved.result});
            return respond(
                stream,
                200,
                &[("Content-Type", "text/event-stream".into())],
                event(&message).as_bytes(),
            );
        }
        return respond(stream, 404, &[], b"");
    }
    stream_events(inner, stream);
}

fn stream_events(inner: &Inner, stream: &mut TcpStream) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
    let hello = json!({"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"hello from acme"}});
    if stream.write_all(head.as_bytes()).is_err()
        || stream.write_all(event(&hello).as_bytes()).is_err()
    {
        return;
    }
    if let Ok(clone) = stream.try_clone() {
        inner.open.lock().expect("open").push(clone);
    }
    let mut buffer = [0; 64];
    while matches!(stream.read(&mut buffer), Ok(read) if read > 0) {}
}

/// The `admin` tool needs the `admin` scope: without it, answer `403` asking
/// for it, as a server asks for a step-up. Returns whether it answered.
fn step_up(inner: &Inner, stream: &mut TcpStream, bearer: Option<&str>) -> bool {
    if bearer.is_some_and(|token| inner.auth.has_scope(token, "admin")) {
        return false;
    }
    let challenge = format!(
        "Bearer error=\"insufficient_scope\", scope=\"read admin\", resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
        inner.base
    );
    respond(stream, 403, &[("WWW-Authenticate", challenge)], b"");
    true
}

fn catalog_page(inner: &Inner, message: &Value) -> Option<Value> {
    let catalog = inner.catalog.lock().expect("catalog");
    let pages = catalog.as_ref()?;
    let index = message["params"]["cursor"].as_str().map_or(0, |cursor| {
        pages
            .iter()
            .position(|page| page["nextCursor"].as_str() == Some(cursor))
            .expect("fixture cursor")
            + 1
    });
    Some(pages.get(index).expect("fixture page").clone())
}

#[expect(
    clippy::too_many_lines,
    reason = "The HTTP fixture keeps its request dispatch and response controls in one match"
)]
fn post(inner: &Inner, stream: &mut TcpStream, message: &Value, seen: Seen) {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str);
    if method == Some("initialize") {
        let session = format!(
            "acme-session-{}",
            inner.sessions.fetch_add(1, Ordering::SeqCst)
        );
        inner.seen.lock().expect("seen").push(seen);
        let result = json!({"jsonrpc":"2.0","id":id,"result":{
            "protocolVersion":"2025-06-18",
            "capabilities":{"tools":{}},
            "serverInfo":{"name":"acme","version":"1.0.0"}
        }});
        return respond(
            stream,
            200,
            &[
                ("Content-Type", "application/json".into()),
                ("Mcp-Session-Id", session),
            ],
            result.to_string().as_bytes(),
        );
    }
    if seen.session.is_none() {
        inner.seen.lock().expect("seen").push(seen);
        return respond(stream, 400, &[], b"");
    }
    let bearer = seen.bearer.clone();
    inner.seen.lock().expect("seen").push(seen);
    let (Some(id), Some(method)) = (id, method) else {
        return respond(stream, 202, &[], b"");
    };
    match method {
        "tools/list" => {
            if let Some(resume) = inner
                .resumed_catalog
                .lock()
                .expect("resumed catalog")
                .as_mut()
            {
                resume.request_id = Some(id);
                let body = format!("id: {}\ndata:\n\n", resume.event_id);
                return respond(
                    stream,
                    200,
                    &[("Content-Type", "text/event-stream".into())],
                    body.as_bytes(),
                );
            }
            if let Some(result) = catalog_page(inner, message) {
                let body = json!({"jsonrpc":"2.0","id":id,"result":result});
                return respond(
                    stream,
                    200,
                    &[("Content-Type", "application/json".into())],
                    body.to_string().as_bytes(),
                );
            }
            let note = json!({"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"listing"}});
            let result = json!({"jsonrpc":"2.0","id":id,"result":{"tools":[
                {"name":"echo","inputSchema":{"type":"object"}}
            ]}});
            let body = format!("{}{}", event(&note), event(&result));
            respond(
                stream,
                200,
                &[("Content-Type", "text/event-stream".into())],
                body.as_bytes(),
            );
        }
        "tools/call" => {
            let name = message.pointer("/params/name").and_then(Value::as_str);
            if name == Some("stream") {
                return stream_events(inner, stream);
            }
            if name == Some("bulk") {
                return respond(
                    stream,
                    200,
                    &[("Content-Type", "application/octet-stream".into())],
                    &vec![0x5a; 16 * 1024 * 1024],
                );
            }
            if name == Some("admin") && step_up(inner, stream, bearer.as_deref()) {
                return;
            }
            let text = message
                .pointer("/params/arguments/text")
                .and_then(Value::as_str)
                .unwrap_or("done");
            let result =
                json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":text}]}});
            respond(
                stream,
                200,
                &[("Content-Type", "application/json".into())],
                result.to_string().as_bytes(),
            );
        }
        _ => {
            let error = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}});
            respond(
                stream,
                200,
                &[("Content-Type", "application/json".into())],
                error.to_string().as_bytes(),
            );
        }
    }
}
