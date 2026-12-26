//! A loopback OAuth authorization server for MCP session tests: metadata,
//! auto-approving authorization with PKCE, rotating refresh tokens with reuse
//! detection, revocation and dynamic registration.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Prefix of every access token, so leak tests can search for it.
pub(crate) const ACCESS_PREFIX: &str = "acme-fixture-access-";
/// Prefix of every refresh token.
pub(crate) const REFRESH_PREFIX: &str = "acme-fixture-refresh-";
/// Seconds an access token stays valid; tests expire them explicitly.
const ACCESS_LIFETIME: u64 = 3600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Validity {
    Valid,
    Expired,
    Invalid,
}

struct Code {
    client_id: String,
    redirect_uri: String,
    challenge: String,
    resource: Option<String>,
    scope: Option<String>,
}

struct Grant {
    client_id: String,
    resource: Option<String>,
    scope: Option<String>,
    revoked: bool,
    /// The refresh token currently valid for this grant.
    current_refresh: String,
}

struct Access {
    grant: usize,
    issued: Instant,
    lifetime: u64,
}

#[derive(Default)]
struct Data {
    codes: HashMap<String, Code>,
    grants: Vec<Grant>,
    access: HashMap<String, Access>,
    /// Every refresh token ever issued, mapped to its grant.
    refresh: HashMap<String, usize>,
    revoked: Vec<String>,
}

/// Shared state; cloneable so an MCP fixture can validate bearer tokens.
#[derive(Clone)]
pub(crate) struct State(Arc<Inner>);

struct Inner {
    url: String,
    counter: AtomicU64,
    authorize: AtomicUsize,
    refreshes: AtomicUsize,
    reused: AtomicUsize,
    drop_refresh_reply: AtomicBool,
    data: Mutex<Data>,
}

impl State {
    fn data(&self) -> std::sync::MutexGuard<'_, Data> {
        self.0
            .data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn token(&self, prefix: &str) -> String {
        let n = self.0.counter.fetch_add(1, Ordering::SeqCst);
        let mut hash = Sha256::new();
        hash.update(self.0.url.as_bytes());
        hash.update(n.to_le_bytes());
        hash.update(prefix.as_bytes());
        format!("{prefix}{}", &hex(&hash.finalize())[..24])
    }

    /// Whether an access token authorizes requests now.
    pub(crate) fn validate(&self, token: &str) -> Validity {
        let data = self.data();
        let Some(access) = data.access.get(token) else {
            return Validity::Invalid;
        };
        if data.grants[access.grant].revoked || data.revoked.iter().any(|t| t == token) {
            return Validity::Invalid;
        }
        if access.issued.elapsed() >= Duration::from_secs(access.lifetime) {
            return Validity::Expired;
        }
        Validity::Valid
    }

    pub(crate) fn url(&self) -> &str {
        &self.0.url
    }

    /// Whether an access token's grant includes `scope`.
    pub(crate) fn has_scope(&self, token: &str, scope: &str) -> bool {
        let data = self.data();
        data.access.get(token).is_some_and(|access| {
            data.grants[access.grant]
                .scope
                .as_deref()
                .is_some_and(|granted| granted.split_whitespace().any(|s| s == scope))
        })
    }
}

pub(crate) struct AuthorizationServer {
    state: State,
    stop: Arc<AtomicBool>,
    port: u16,
    thread: Option<JoinHandle<()>>,
}

impl AuthorizationServer {
    /// Lose one reply after consuming and rotating the presented token.
    pub(crate) fn drop_next_refresh_reply(&self) {
        self.state
            .0
            .drop_refresh_reply
            .store(true, Ordering::SeqCst);
    }

    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind authorization server");
        let port = listener.local_addr().expect("address").port();
        let state = State(Arc::new(Inner {
            url: format!("http://127.0.0.1:{port}"),
            counter: AtomicU64::new(0),
            authorize: AtomicUsize::new(0),
            refreshes: AtomicUsize::new(0),
            reused: AtomicUsize::new(0),
            drop_refresh_reply: AtomicBool::new(false),
            data: Mutex::new(Data::default()),
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let state = state.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(stream) = stream else { continue };
                    let state = state.clone();
                    thread::spawn(move || handle(&state, stream));
                }
            })
        };
        Self {
            state,
            stop,
            port,
            thread: Some(thread),
        }
    }

    /// The issuer, such as `http://127.0.0.1:PORT`.
    pub(crate) fn url(&self) -> String {
        self.state.0.url.clone()
    }

    pub(crate) fn state(&self) -> State {
        self.state.clone()
    }

    pub(crate) fn authorize_count(&self) -> usize {
        self.state.0.authorize.load(Ordering::SeqCst)
    }

    pub(crate) fn refresh_count(&self) -> usize {
        self.state.0.refreshes.load(Ordering::SeqCst)
    }

    /// How many times an already-rotated refresh token was presented.
    pub(crate) fn reused_refresh_tokens(&self) -> usize {
        self.state.0.reused.load(Ordering::SeqCst)
    }

    /// Tokens revoked through the revocation endpoint.
    pub(crate) fn revoked(&self) -> Vec<String> {
        self.state.data().revoked.clone()
    }

    /// Revoke every grant issued to `client_id`.
    pub(crate) fn revoke_grant_for(&self, client_id: &str) {
        for grant in &mut self.state.data().grants {
            if grant.client_id == client_id {
                grant.revoked = true;
            }
        }
    }

    /// Expire every access token issued so far; refresh tokens stay valid.
    pub(crate) fn expire_access_tokens(&self) {
        for access in self.state.data().access.values_mut() {
            access.lifetime = 0;
        }
    }

    pub(crate) fn revoke_all(&self) {
        for grant in &mut self.state.data().grants {
            grant.revoked = true;
        }
    }
}

impl Drop for AuthorizationServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

pub(crate) struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

pub(crate) fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    let end = loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if data.len() > 64 * 1024 {
            return None;
        }
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let target = first.next()?.to_owned();
    let headers: HashMap<String, String> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        })
        .collect();
    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = data[end + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    Some(Request {
        method,
        path: path.to_owned(),
        query: url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect(),
        headers,
        body,
    })
}

fn respond(stream: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &str) {
    let mut response = format!(
        "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        let _ = std::fmt::Write::write_fmt(&mut response, format_args!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(body);
    let _ = stream.write_all(response.as_bytes());
}

fn json_reply(stream: &mut TcpStream, status: u16, value: &Value) {
    respond(
        stream,
        status,
        &[
            ("Content-Type", "application/json".into()),
            ("Cache-Control", "no-store".into()),
        ],
        &value.to_string(),
    );
}

fn oauth_error(stream: &mut TcpStream, status: u16, code: &str) {
    json_reply(stream, status, &json!({"error": code}));
}

fn handle(state: &State, mut stream: TcpStream) {
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    let url = state.0.url.clone();
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/.well-known/oauth-authorization-server") => {
            let metadata = json!({
                "issuer": url,
                "authorization_endpoint": format!("{url}/authorize"),
                "token_endpoint": format!("{url}/token"),
                "revocation_endpoint": format!("{url}/revoke"),
                "registration_endpoint": format!("{url}/register"),
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["none"],
                "scopes_supported": ["read", "write"],
            });
            json_reply(&mut stream, 200, &metadata);
        }
        ("GET", "/authorize") => authorize(state, &mut stream, &request),
        ("POST", "/token") => token(state, &mut stream, &request),
        ("POST", "/revoke") => revoke(state, &mut stream, &request),
        ("POST", "/register") => register(state, &mut stream, &request),
        _ => respond(&mut stream, 404, &[], ""),
    }
}

fn authorize(state: &State, stream: &mut TcpStream, request: &Request) {
    state.0.authorize.fetch_add(1, Ordering::SeqCst);
    let q = &request.query;
    let field = |name: &str| q.get(name).cloned().unwrap_or_default();
    let redirect_uri = field("redirect_uri");
    let valid = field("response_type") == "code"
        // Any non-empty client ID counts as preregistered.
        && !field("client_id").is_empty()
        && redirect_uri.starts_with("http://")
        && field("code_challenge_method") == "S256"
        && field("code_challenge").len() == 43
        && !field("state").is_empty();
    if !valid {
        return respond(stream, 400, &[], "invalid authorization request");
    }
    let code = state.token("acme-fixture-code-");
    state.data().codes.insert(
        code.clone(),
        Code {
            client_id: field("client_id"),
            redirect_uri: redirect_uri.clone(),
            challenge: field("code_challenge"),
            resource: q.get("resource").cloned(),
            scope: q.get("scope").cloned(),
        },
    );
    let mut location = url::Url::parse(&redirect_uri).expect("redirect URI");
    location
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &field("state"));
    respond(stream, 302, &[("Location", location.to_string())], "");
}

fn issue(state: &State, data: &mut Data, grant: usize) -> Value {
    let access = state.token(ACCESS_PREFIX);
    let lifetime = ACCESS_LIFETIME;
    data.access.insert(
        access.clone(),
        Access {
            grant,
            issued: Instant::now(),
            lifetime,
        },
    );
    let refresh = state.token(REFRESH_PREFIX);
    data.refresh.insert(refresh.clone(), grant);
    data.grants[grant].current_refresh.clone_from(&refresh);
    let mut reply = json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": lifetime,
        "refresh_token": refresh,
        "name": "Acme Developer",
    });
    if let Some(scope) = &data.grants[grant].scope {
        reply["scope"] = json!(scope);
    }
    reply
}

fn client_of(request: &Request, form: &HashMap<String, String>) -> String {
    form.get("client_id").cloned().unwrap_or_else(|| {
        request
            .headers
            .get("authorization")
            .and_then(|value| value.strip_prefix("Basic "))
            .and_then(|value| base64::engine::general_purpose::STANDARD.decode(value).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|pair| pair.split(':').next().map(ToOwned::to_owned))
            .unwrap_or_default()
    })
}

fn token(state: &State, stream: &mut TcpStream, request: &Request) {
    let form: HashMap<String, String> = url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect();
    let client_id = client_of(request, &form);
    let field = |name: &str| form.get(name).cloned().unwrap_or_default();
    match field("grant_type").as_str() {
        "authorization_code" => {
            let mut data = state.data();
            let Some(code) = data.codes.remove(&field("code")) else {
                return oauth_error(stream, 400, "invalid_grant");
            };
            let challenge =
                URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier").as_bytes()));
            if code.client_id != client_id
                || code.redirect_uri != field("redirect_uri")
                || code.challenge != challenge
                || code.resource != form.get("resource").cloned()
            {
                return oauth_error(stream, 400, "invalid_grant");
            }
            data.grants.push(Grant {
                client_id,
                resource: code.resource,
                scope: code.scope,
                revoked: false,
                current_refresh: String::new(),
            });
            let grant = data.grants.len() - 1;
            let reply = issue(state, &mut data, grant);
            drop(data);
            json_reply(stream, 200, &reply);
        }
        "refresh_token" => {
            state.0.refreshes.fetch_add(1, Ordering::SeqCst);
            let mut data = state.data();
            let presented = field("refresh_token");
            let Some(&grant) = data.refresh.get(&presented) else {
                return oauth_error(stream, 400, "invalid_grant");
            };
            if data.grants[grant].revoked
                || data.grants[grant].client_id != client_id
                || data.revoked.contains(&presented)
            {
                return oauth_error(stream, 400, "invalid_grant");
            }
            if let Some(resource) = form.get("resource")
                && data.grants[grant].resource.as_ref() != Some(resource)
            {
                return oauth_error(stream, 400, "invalid_target");
            }
            if data.grants[grant].current_refresh != presented {
                // Reuse of a rotated token revokes the whole grant.
                state.0.reused.fetch_add(1, Ordering::SeqCst);
                data.grants[grant].revoked = true;
                return oauth_error(stream, 400, "invalid_grant");
            }
            let reply = issue(state, &mut data, grant);
            drop(data);
            if state.0.drop_refresh_reply.swap(false, Ordering::SeqCst) {
                return;
            }
            json_reply(stream, 200, &reply);
        }
        _ => oauth_error(stream, 400, "unsupported_grant_type"),
    }
}

fn revoke(state: &State, stream: &mut TcpStream, request: &Request) {
    let form: HashMap<String, String> = url::form_urlencoded::parse(&request.body)
        .into_owned()
        .collect();
    let Some(token) = form.get("token") else {
        return oauth_error(stream, 400, "invalid_request");
    };
    let mut data = state.data();
    // Revoking a refresh token ends its grant (RFC 7009 section 2.1).
    if let Some(&grant) = data.refresh.get(token) {
        data.grants[grant].revoked = true;
    }
    data.revoked.push(token.clone());
    drop(data);
    respond(stream, 200, &[], "");
}

fn register(state: &State, stream: &mut TcpStream, request: &Request) {
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return oauth_error(stream, 400, "invalid_client_metadata");
    };
    let Some(redirects) = body["redirect_uris"].as_array().filter(|r| !r.is_empty()) else {
        return oauth_error(stream, 400, "invalid_redirect_uri");
    };
    let client_id = state.token("acme-fixture-client-");
    json_reply(
        stream,
        201,
        &json!({
            "client_id": client_id,
            "redirect_uris": redirects,
            "token_endpoint_auth_method": "none",
        }),
    );
}

/// A minimal HTTP GET without redirects: the status and any `Location`.
pub(crate) fn get(url: &str) -> (u16, Option<String>) {
    let parsed = url::Url::parse(url).expect("URL");
    let host = parsed.host_str().expect("host");
    let host = if host == "localhost" {
        "127.0.0.1"
    } else {
        host
    };
    let port = parsed.port_or_known_default().expect("port");
    let mut stream = TcpStream::connect((host, port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("timeout");
    let target = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n"
    )
    .expect("write");
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let location = response.split("\r\n").find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("location")
            .then(|| value.trim().to_owned())
    });
    (status, location)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(url: &str, form: &[(&str, &str)]) -> (u16, Value) {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .build()
            .into();
        let mut response = agent.post(url).send_form(form.iter().copied()).unwrap();
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_string().unwrap();
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    #[test]
    fn rotation_detects_reuse_and_revokes_the_grant() {
        let server = AuthorizationServer::start();
        let callback = TcpListener::bind("127.0.0.1:0").unwrap();
        let redirect = format!(
            "http://127.0.0.1:{}/callback",
            callback.local_addr().unwrap().port()
        );
        let verifier = "dBjftJeZ4CVP-mB92K1uhbF0eozpOXOrjXPhyfHyO2t8";
        let mut authorize = url::Url::parse(&format!("{}/authorize", server.url())).unwrap();
        authorize
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", "1234.5678")
            .append_pair("redirect_uri", &redirect)
            .append_pair(
                "code_challenge",
                "rWxUGVNQhW5Q2_fxs7qfF_EvfcFxyfgZvA_hxmcnWgk",
            )
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", "s")
            .append_pair("resource", "http://127.0.0.1:9/mcp");
        let (status, location) = get(authorize.as_str());
        assert_eq!(status, 302);
        let location = url::Url::parse(&location.unwrap()).unwrap();
        let code = location
            .query_pairs()
            .find(|(name, _)| name == "code")
            .unwrap()
            .1
            .into_owned();
        let token_url = format!("{}/token", server.url());
        let (status, tokens) = post(
            &token_url,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &redirect),
                ("code_verifier", verifier),
                ("client_id", "1234.5678"),
                ("resource", "http://127.0.0.1:9/mcp"),
            ],
        );
        assert_eq!(status, 200);
        let access = tokens["access_token"].as_str().unwrap().to_owned();
        let first = tokens["refresh_token"].as_str().unwrap().to_owned();
        assert!(access.starts_with(ACCESS_PREFIX) && first.starts_with(REFRESH_PREFIX));
        assert_eq!(server.state().validate(&access), Validity::Valid);
        let refresh = |token: &str| {
            post(
                &token_url,
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", token),
                    ("client_id", "1234.5678"),
                    ("resource", "http://127.0.0.1:9/mcp"),
                ],
            )
        };
        let (status, rotated) = refresh(&first);
        assert_eq!(status, 200);
        assert_ne!(rotated["refresh_token"].as_str().unwrap(), first);
        let (status, error) = refresh(&first);
        assert_eq!(
            (status, error["error"].as_str()),
            (400, Some("invalid_grant"))
        );
        assert_eq!(server.reused_refresh_tokens(), 1);
        assert_eq!(server.refresh_count(), 2);
        let (status, _) = refresh(rotated["refresh_token"].as_str().unwrap());
        assert_eq!(status, 400, "reuse revoked the whole grant");
        assert_eq!(server.state().validate(&access), Validity::Invalid);
        assert_eq!(server.authorize_count(), 1);
    }
}
