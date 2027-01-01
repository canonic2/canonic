//! Hub-held MCP OAuth sessions end to end through the loopback passthrough: a
//! real manager, started by `hub mcp auth headers`, against loopback
//! authorization and MCP servers, with a test-owned `~/.hub/`, a test port and
//! an in-process credential store. The test acts as a standards-conforming
//! native client over plain HTTP, and as the browser for the remote consent.

use crate::mcp_fixtures::{
    authorization::{self, ACCESS_PREFIX, AuthorizationServer, REFRESH_PREFIX},
    mcp_server::McpServer,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{LazyLock, Mutex},
    thread,
    time::{Duration, Instant},
};

const PROJECT: &str = "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";
const WAIT: Duration = Duration::from_secs(20);
/// The redirect address the test client registers; nothing listens there,
/// because the client reads the code from Hub's redirect.
const REDIRECT: &str = "http://127.0.0.1:1/callback";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K1uhbF0eozpOXOrjXPhyfHyO2t8";

mod handover;
#[cfg(all(target_os = "macos", hub_managed_proxy_tests))]
pub(crate) use handover::Vault as TestVault;
#[cfg(unix)]
mod proxy;
mod relay;
#[cfg(target_os = "macos")]
mod workspace;

fn hub_command() -> PathBuf {
    assert_cmd::cargo::cargo_bin!("hub").to_path_buf()
}

/// The longest socket path the manager creates, below the test directory.
#[cfg(unix)]
const SOCKET_SUFFIX: &str = "/.hub/run/t/control.sock";
/// macOS allows 104 bytes for a Unix socket path, Linux 108.
#[cfg(unix)]
const SOCKET_PATH_LIMIT: usize = 103;

/// A new test-owned directory in the system's temporary directory (`TMPDIR`),
/// or in `/tmp` when the manager's socket path would not fit there.
fn test_dir() -> PathBuf {
    #[cfg(windows)]
    {
        tempfile::tempdir().expect("fixture test dir").keep()
    }
    #[cfg(unix)]
    {
        let mut bytes = [0u8; 6];
        getrandom::fill(&mut bytes).expect("random bytes");
        let mut name = String::from("hub-it-");
        for byte in bytes {
            std::fmt::Write::write_fmt(&mut name, format_args!("{byte:02x}")).expect("a hex digit");
        }
        // Measured resolved, as macOS's /var is a link to /private/var.
        let fits = |dir: &std::path::Path| {
            fs::canonicalize(dir).is_ok_and(|real| {
                real.as_os_str().len() + name.len() + 1 + SOCKET_SUFFIX.len() <= SOCKET_PATH_LIMIT
            })
        };
        let temp = std::env::temp_dir();
        let base = if fits(&temp) {
            temp
        } else {
            PathBuf::from("/tmp")
        };
        let dir = base.join(name);
        fs::create_dir(&dir).expect("create the test directory");
        dir
    }
}

/// Reserved test-port range kept outside every host's ephemeral range
/// (Linux 32768..60999, macOS/Windows 49152..65535) and above Hub's default
/// passthrough port (4850), so kernel `bind(:0)` and outbound sockets never
/// claim a port between fixture setup and Hub's bind.
const TEST_PORT_START: u16 = 20_000;
const TEST_PORT_COUNT: u16 = 12_000;

static HELD_TEST_PORTS: LazyLock<Mutex<HashSet<u16>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Cross-process lease on a loopback port outside the kernel ephemeral range.
///
/// The OS file lock coordinates parallel `nextest` processes without holding
/// the TCP socket itself (so Hub—or a deliberate squatter test—can bind it),
/// and is released automatically when dropped or if the test process exits.
struct PortLease {
    port: u16,
    lock: Option<File>,
}

impl PortLease {
    fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for PortLease {
    fn drop(&mut self) {
        // Release the OS file lock before allowing another thread in this
        // process to try acquiring the same port.
        self.lock.take();
        if let Ok(mut held) = HELD_TEST_PORTS.lock() {
            held.remove(&self.port);
        }
    }
}

fn port_lock_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("canonic-hub-mcp-auth-test-ports");
    fs::create_dir_all(&dir).expect("create test port lock directory");
    dir
}

fn try_reserve_port(lock_dir: &Path, port: u16) -> Option<PortLease> {
    {
        let mut held = HELD_TEST_PORTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !held.insert(port) {
            return None;
        }
    }
    let mut lease = PortLease { port, lock: None };
    let lock_path = lock_dir.join(format!("port-{port}.lock"));
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok()?;
    lock.try_lock().ok()?;
    lease.lock = Some(lock);
    // Skip ports currently bound by unrelated processes on the host.
    TcpListener::bind(("127.0.0.1", port)).ok()?;
    Some(lease)
}

/// Reserve a loopback port outside the kernel ephemeral range for the lifetime
/// of the returned [`PortLease`].
fn reserve_port() -> PortLease {
    let lock_dir = port_lock_dir();
    let mut seed = [0u8; 2];
    getrandom::fill(&mut seed).expect("random port seed");
    let start = u16::from_le_bytes(seed) % TEST_PORT_COUNT;
    for offset in 0..TEST_PORT_COUNT {
        let port = TEST_PORT_START + (start + offset) % TEST_PORT_COUNT;
        if let Some(lease) = try_reserve_port(&lock_dir, port) {
            return lease;
        }
    }
    panic!(
        "no free test port in {TEST_PORT_START}..{}",
        TEST_PORT_START + TEST_PORT_COUNT
    );
}

/// A loopback port no listener holds right now, for one-off test nonces.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free loopback port")
        .port()
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// One HTTP response, with a chunked body already decoded.
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("a JSON body, got {}: {}", self.status, self.text()))
    }

    /// The query parameters of a redirect's `Location`.
    fn location(&self) -> url::Url {
        url::Url::parse(self.header("location").expect("a redirect")).expect("a redirect URL")
    }
}

fn param(url: &url::Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let end = data
            .windows(2)
            .position(|window| window == b"\r\n")
            .expect("a chunk size line");
        let size = std::str::from_utf8(&data[..end]).expect("a text chunk size line");
        let size = usize::from_str_radix(size.trim(), 16).expect("a hex chunk size");
        data = &data[end + 2..];
        if size == 0 {
            return body;
        }
        body.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

/// Send one request over a new connection and read the whole response.
fn send(
    host: &str,
    port: u16,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Response {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream.set_read_timeout(Some(WAIT)).expect("timeout");
    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .expect("write the request");
    stream.write_all(body).expect("write the body");
    let mut data = Vec::new();
    stream.read_to_end(&mut data).expect("read the response");
    parse_response(&data)
}

fn parse_response(data: &[u8]) -> Response {
    let end = data
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("a response head");
    let text = String::from_utf8_lossy(&data[..end]).into_owned();
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .expect("a status");
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let rest = &data[end + 4..];
    let chunked = headers
        .iter()
        .any(|(name, value)| name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked"));
    let body = if chunked {
        decode_chunked(rest)
    } else {
        rest.to_vec()
    };
    Response {
        status,
        headers,
        body,
    }
}

fn form(pairs: &[(&str, &str)]) -> Vec<u8> {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
        .into_bytes()
}

/// Local tokens Hub issued to the test client.
struct Tokens {
    access: String,
    refresh: String,
}

struct Harness {
    trace: Option<PathBuf>,
    empty_grace_ms: Option<u64>,
    dir: PathBuf,
    port: u16,
    _port_lease: PortLease,
    auth: AuthorizationServer,
    mcp: McpServer,
    /// The query of the remote MCP URL, such as `?tenant=acme`, or empty.
    query: String,
    system_store: bool,
    workspace_project: Option<PathBuf>,
    executable: PathBuf,
    vault: Option<handover::Vault>,
}

impl Harness {
    /// A harness whose remote MCP URL carries `query`, such as `?tenant=acme`.
    fn with_query(query: &str) -> Self {
        let mut harness = Self::new();
        query.clone_into(&mut harness.query);
        harness.trace = Some(harness.dir.join("query-startup-trace.jsonl"));
        harness
    }

    fn new() -> Self {
        Self::new_in(test_dir())
    }

    fn new_in(dir: PathBuf) -> Self {
        let port_lease = reserve_port();
        let port = port_lease.port();
        // The user directory must be private, as Hub creates it.
        let user = dir.join(".hub");
        #[cfg(unix)]
        {
            let mut builder = fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(&user).expect("create the user directory");
        }
        #[cfg(windows)]
        canonic_supervisor_kit::endpoint::Root::explicit(&user)
            .expect("fixture new in")
            .prepare()
            .expect("fixture new in");
        fs::write(
            user.join("settings.yml"),
            format!("schema_version: 1\nmcp_auth:\n  port: {port}\n"),
        )
        .expect("write the test settings");
        let auth = AuthorizationServer::start();
        let mcp = McpServer::start(auth.state());
        Self {
            trace: None,
            empty_grace_ms: None,
            dir,
            port,
            _port_lease: port_lease,
            auth,
            mcp,
            query: String::new(),
            system_store: false,
            workspace_project: None,
            executable: hub_command(),
            vault: None,
        }
    }

    fn user_dir(&self) -> PathBuf {
        self.dir.join(".hub")
    }

    /// A suite run from a Hub terminal must not hand fixture managers to that
    /// terminal's session owner.
    fn configure(&self, command: &mut Command) {
        command.env_remove("_HUB_SESSION_OWNER");
        if let Some(path) = &self.trace {
            command.env("HUB_TRACE", path);
        }
        if let Some(milliseconds) = self.empty_grace_ms {
            command.env("HUB_TEST_AUTH_EMPTY_GRACE_MS", milliseconds.to_string());
        }
        command
            .env("HUB_TEST_USER_DIR", self.user_dir())
            .env("HUB_TEST_AGENT_HOME", self.dir.join("home"));
        if self.system_store {
            command.env_remove("HUB_TEST_CREDENTIAL_STORE");
        } else if let Some(vault) = &self.vault {
            vault.configure(command);
        } else {
            command.env("HUB_TEST_CREDENTIAL_STORE", "memory");
        }
    }

    fn hub_command(&self, args: &[&str]) -> Output {
        let mut command = Command::new(&self.executable);
        command
            .args(args)
            .current_dir(&self.dir)
            .stdin(Stdio::null());
        self.configure(&mut command);
        command.output().expect("run hub")
    }

    /// Run the headers helper, as an agent does before connecting.
    fn headers(&self) {
        let output = self.hub_command(&["mcp", "auth", "headers"]);
        assert!(
            output.status.success(),
            "{}; startup trace: {}",
            String::from_utf8_lossy(&output.stderr),
            self.trace
                .as_ref()
                .and_then(|path| fs::read_to_string(path).ok())
                .unwrap_or_default()
        );
        assert_eq!(output.stdout, b"{}\n");
    }

    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn origin(&self) -> String {
        format!("http://{}", self.host())
    }

    /// The passthrough path of the fixture MCP server for the test project.
    fn path(&self) -> String {
        let remote = self.mcp.url();
        format!(
            "/p/{PROJECT}/http/{}{}",
            remote
                .strip_prefix("http://")
                .expect("the fixture serves plain http"),
            self.query
        )
    }

    fn address(&self) -> String {
        format!("{}{}", self.origin(), self.path())
    }

    fn get(&self, target: &str) -> Response {
        send(&self.host(), self.port, "GET", target, &[], b"")
    }

    fn post_form(&self, target: &str, pairs: &[(&str, &str)]) -> Response {
        send(
            &self.host(),
            self.port,
            "POST",
            target,
            &[("Content-Type", "application/x-www-form-urlencoded")],
            &form(pairs),
        )
    }

    /// One MCP message to the passthrough address.
    fn mcp(&self, token: Option<&str>, session: Option<&str>, message: &Value) -> Response {
        let bearer = token.map(|token| format!("Bearer {token}"));
        let mut headers = vec![
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("MCP-Protocol-Version", "2025-06-18"),
        ];
        if let Some(bearer) = &bearer {
            headers.push(("Authorization", bearer));
        }
        if let Some(session) = session {
            headers.push(("Mcp-Session-Id", session));
        }
        send(
            &self.host(),
            self.port,
            "POST",
            &self.path(),
            &headers,
            message.to_string().as_bytes(),
        )
    }

    fn register(&self) -> String {
        let response = send(
            &self.host(),
            self.port,
            "POST",
            "/register",
            &[("Content-Type", "application/json")],
            json!({"client_name":"Acme Agent","redirect_uris":[REDIRECT]})
                .to_string()
                .as_bytes(),
        );
        assert_eq!(response.status, 201, "{}", response.text());
        let client = response.json()["client_id"]
            .as_str()
            .expect("a registered client ID")
            .to_owned();
        assert!(client.starts_with("hub-"), "{client}");
        client
    }

    /// The agent's authorization request; Hub answers with a redirect.
    fn authorize(&self, client: &str, state: &str) -> Response {
        let mut url = url::Url::parse(&format!("{}/authorize", self.origin()))
            .expect("Hub's authorization address");
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", client)
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("code_challenge", &challenge(VERIFIER))
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("resource", &self.address());
        let query = url.query().expect("authorization parameters");
        let target = format!("{}?{query}", url.path());
        let response = self.get(&target);
        assert_eq!(response.status, 302, "{}", response.text());
        response
    }

    /// Follow the remote consent as the browser: the fixture approves and
    /// returns to Hub's callback, which redirects to the agent.
    fn consent(&self, remote: &url::Url) -> url::Url {
        assert!(
            remote.as_str().starts_with(&self.auth.url()),
            "Hub did not send the browser to the remote consent page: {remote}"
        );
        let (status, callback) = authorization::get(remote.as_str());
        assert_eq!(status, 302, "the remote consent refused");
        let callback = callback.expect("the consent redirects back");
        let callback = url::Url::parse(&callback).expect("a callback address");
        assert_eq!(
            callback.as_str().split('?').next(),
            Some(format!("{}/callback", self.origin()).as_str())
        );
        let query = callback.query().expect("callback parameters");
        let target = format!("{}?{query}", callback.path());
        let back = self.get(&target);
        assert_eq!(back.status, 302, "{}", back.text());
        back.location()
    }

    /// Exchange the code from Hub's redirect for local tokens.
    fn exchange(&self, client: &str, redirect: &url::Url, state: &str, verifier: &str) -> Response {
        assert_eq!(redirect.as_str().split('?').next(), Some(REDIRECT));
        assert_eq!(param(redirect, "state").as_deref(), Some(state));
        assert_eq!(param(redirect, "iss"), Some(self.origin()));
        let code = param(redirect, "code").unwrap_or_else(|| panic!("no code in {redirect}"));
        self.post_form(
            "/token",
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", REDIRECT),
                ("client_id", client),
                ("code_verifier", verifier),
            ],
        )
    }

    fn tokens(response: &Response) -> Tokens {
        assert_eq!(response.status, 200, "{}", response.text());
        let body = response.json();
        assert_eq!(body["token_type"], "Bearer");
        assert!(
            body["expires_in"]
                .as_u64()
                .is_some_and(|seconds| seconds > 0)
        );
        Tokens {
            access: body["access_token"]
                .as_str()
                .expect("a local access token")
                .to_owned(),
            refresh: body["refresh_token"]
                .as_str()
                .expect("a local refresh token")
                .to_owned(),
        }
    }

    /// A full native login when Hub has no session: discovery from the
    /// challenge, registration, remote consent and the token exchange.
    fn first_login(&self) -> (String, Tokens) {
        let client = self.register();
        let redirect = self.authorize(&client, "first").location();
        let back = self.consent(&redirect);
        let tokens = Self::tokens(&self.exchange(&client, &back, "first", VERIFIER));
        (client, tokens)
    }

    /// Initialize an MCP session with `token` and return its ID.
    fn initialize(&self, token: &str) -> String {
        let response = self.mcp(
            Some(token),
            None,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"acme-agent","version":"1.0"}}}),
        );
        assert_eq!(response.status, 200, "{}", response.text());
        assert_eq!(response.json()["result"]["serverInfo"]["name"], "acme");
        response
            .header("mcp-session-id")
            .expect("the remote session ID passes through")
            .to_owned()
    }

    fn echo(&self, token: &str, session: &str, text: &str) -> Response {
        self.mcp(
            Some(token),
            Some(session),
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"echo","arguments":{"text":text}}}),
        )
    }

    fn status(&self) -> Value {
        let output = self.hub_command(&["mcp", "auth", "manager", "status", "--json"]);
        assert!(
            output.status.success(),
            "status {}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        command_result(&output.stdout)
    }

    /// Every file under the test's Hub directory, as text.
    fn stored_text(&self) -> String {
        let mut text = String::new();
        let mut pending = vec![self.user_dir()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if let Ok(bytes) = fs::read(&path) {
                    text.push_str(&String::from_utf8_lossy(&bytes));
                }
            }
        }
        text
    }

    /// Drain only this fixture's current owners and retain their socket paths
    /// until every lease settles, including across transient source retirement.
    fn stop_manager(&self) -> Result<(), String> {
        use canonic_supervisor_kit::{client, endpoint::Root, protocol::Control};
        let until = Instant::now() + Duration::from_secs(40);
        loop {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining < Duration::from_millis(4) {
                return Err("Fixture owners did not release all leases after cleanup".into());
            }
            let options = client::Options {
                io: Duration::from_millis(100).min(remaining / 16),
                readiness: Duration::from_millis(100).min(remaining / 16),
                ..client::Options::default()
            };
            for suffix in ["run", "run/c", "run/t"] {
                let root = Root::explicit(self.user_dir().join(suffix))
                    .map_err(|error| error.to_string())?;
                if let Ok(identity) = client::connect(&root, None, &options) {
                    // Cleanup is idempotent and confined to this fresh fixture.
                    let _ = client::control(
                        &root,
                        &Control {
                            control_version: 1,
                            request_id: "fixture-cleanup".into(),
                            requires: vec![],
                            manager_id: Some(identity.manager_id),
                            action: "drain".into(),
                            arguments: Value::Null,
                        },
                        &options,
                    );
                }
            }
            let mut settled = true;
            for suffix in ["run", "run/w", "run/c", "run/t"] {
                settled &= !Root::explicit(self.user_dir().join(suffix))
                    .map_err(|error| error.to_string())?
                    .leased()
                    .map_err(|error| error.to_string())?;
            }
            if settled {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(project) = &self.workspace_project {
            let _ = self.hub_command(&[
                "--project",
                project.to_str().expect("UTF-8 fixture project"),
                "manager",
                "drain",
            ]);
        }
        let credential_cleanup = if self.system_store {
            let project = self.dir.join("store-project");
            let _ = fs::create_dir_all(&project);
            let entry = json!({"mcpServers":{"acme":{
                "type":"http", "url":self.address(),
                "headersHelper":"hub mcp auth headers"
            }}});
            let _ = fs::write(project.join(".mcp.json"), entry.to_string());
            let output = self.hub_command(&[
                "mcp",
                "auth",
                "logout",
                "acme",
                "--project",
                &project.display().to_string(),
            ]);
            output.status.success().then_some(()).ok_or_else(|| {
                format!(
                    "fixture credential cleanup failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
            })
        } else {
            Ok(())
        };
        if thread::panicking() {
            let log =
                fs::read_to_string(self.user_dir().join("logs/manager.log")).unwrap_or_default();
            eprintln!("manager log:\n{log}");
        }
        // Stop the detached manager this test started, then remove its files.
        let stopped = self.stop_manager();
        self.vault.take();
        if stopped.is_ok() && credential_cleanup.is_ok() {
            let _ = fs::remove_dir_all(&self.dir);
        } else {
            eprintln!(
                "Preserved failed fixture for cleanup: {}",
                self.dir.display()
            );
        }
        if let Err(message) = stopped.and(credential_cleanup)
            && !thread::panicking()
        {
            panic!("{message}");
        }
    }
}

#[cfg(windows)]
#[test]
#[ignore = "uses a uniquely scoped fixture login in Windows Credential Manager"]
fn windows_credential_manager_login_survives_manager_restart() {
    let mut harness = Harness::new();
    harness.system_store = true;
    harness.headers();
    let (_, tokens) = harness.first_login();
    let session = harness.initialize(&tokens.access);
    assert_eq!(
        harness
            .echo(&tokens.access, &session, "before restart")
            .status,
        200
    );
    harness.stop_manager().unwrap();
    harness.headers();
    let session = harness.initialize(&tokens.access);
    assert_eq!(
        harness
            .echo(&tokens.access, &session, "after restart")
            .status,
        200
    );
    assert!(!harness.stored_text().contains(ACCESS_PREFIX));
    assert!(!harness.stored_text().contains(REFRESH_PREFIX));
}

fn command_result(bytes: &[u8]) -> Value {
    let result: Value = serde_json::from_slice(bytes).expect("Hub command JSON");
    assert_eq!(result["version"], 2, "{result}");
    assert_eq!(result["ok"], true, "{result}");
    result["data"].clone()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one native login followed through every passthrough step it enables"
)]
fn a_native_client_logs_in_through_hub_and_its_requests_carry_the_real_token() {
    let harness = Harness::new();
    assert_eq!(
        harness.status()["running"],
        false,
        "inspection starts nothing"
    );
    harness.headers();
    let status = harness.status();
    assert_eq!(status["running"], true, "the helper started no manager");
    assert_eq!(status["passthrough_port"], harness.port);

    // An unauthenticated request is challenged with Hub's resource metadata.
    let challenged = harness.mcp(
        None,
        None,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    );
    assert_eq!(challenged.status, 401);
    let metadata_url = format!(
        "{}/.well-known/oauth-protected-resource{}",
        harness.origin(),
        harness.path()
    );
    let challenge = challenged.header("www-authenticate").unwrap();
    assert!(!challenge.contains("error="), "{challenge}");
    assert!(challenged.json().get("error").is_none());
    assert!(
        challenge.contains(&format!("resource_metadata=\"{metadata_url}\"")),
        "{challenge}"
    );
    assert!(
        harness.mcp.seen().is_empty(),
        "an unauthenticated request was forwarded"
    );
    let resource = harness.get(metadata_url.strip_prefix(&harness.origin()).unwrap());
    assert_eq!(resource.status, 200, "{}", resource.text());
    assert_eq!(resource.json()["resource"], harness.address());
    assert_eq!(
        resource.json()["authorization_servers"],
        json!([harness.origin()])
    );
    let server = harness
        .get("/.well-known/oauth-authorization-server")
        .json();
    assert_eq!(server["issuer"], harness.origin());
    assert_eq!(server["code_challenge_methods_supported"], json!(["S256"]));
    assert_eq!(
        server["registration_endpoint"],
        format!("{}/register", harness.origin())
    );

    // Registration, the remote consent through Hub's callback, and PKCE.
    let (client, tokens) = harness.first_login();
    assert_eq!(harness.auth.authorize_count(), 1);
    for token in [&tokens.access, &tokens.refresh] {
        assert!(!token.starts_with(ACCESS_PREFIX) && !token.starts_with(REFRESH_PREFIX));
    }

    // MCP traffic reaches the server with the real token, never the local one.
    let session = harness.initialize(&tokens.access);
    let echoed = harness.echo(&tokens.access, &session, "acme");
    assert_eq!(echoed.status, 200, "{}", echoed.text());
    assert_eq!(echoed.json()["result"]["content"][0]["text"], "acme");
    let listed = harness.mcp(
        Some(&tokens.access),
        Some(&session),
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}),
    );
    assert!(listed.text().contains("\"echo\""), "{}", listed.text());
    let seen = harness.mcp.seen();
    assert!(seen.len() >= 3);
    assert!(seen.iter().all(|request| {
        request
            .bearer
            .as_deref()
            .is_some_and(|token| token.starts_with(ACCESS_PREFIX))
            && request.bearer.as_deref() != Some(tokens.access.as_str())
    }));
    assert!(seen.iter().skip(1).all(|request| request.session.as_deref()
        == Some(session.as_str())
        && request.protocol.as_deref() == Some("2025-06-18")));
    let closed = send(
        &harness.host(),
        harness.port,
        "DELETE",
        &harness.path(),
        &[
            ("Authorization", &format!("Bearer {}", tokens.access)),
            ("Mcp-Session-Id", &session),
        ],
        b"",
    );
    assert_eq!(closed.status, 200, "{}", closed.text());
    assert_eq!(harness.mcp.deletes(), 1);

    // A local refresh issues new local tokens without contacting the remote.
    let refreshed = Harness::tokens(&harness.post_form(
        "/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &tokens.refresh),
            ("client_id", &client),
        ],
    ));
    assert_eq!(harness.auth.refresh_count(), 0);
    assert_eq!(
        harness
            .mcp(Some(&tokens.access), Some(&session), &json!({}))
            .status,
        401
    );
    let session = harness.initialize(&refreshed.access);

    // A remote 401 makes Hub refresh the real token once and retry.
    harness.auth.expire_access_tokens();
    let retried = harness.echo(&refreshed.access, &session, "after refresh");
    assert_eq!(retried.status, 200, "{}", retried.text());
    assert_eq!(
        retried.json()["result"]["content"][0]["text"],
        "after refresh"
    );
    assert_eq!(harness.auth.refresh_count(), 1);
    assert_eq!(harness.auth.reused_refresh_tokens(), 0);

    // A revoked local grant gets the invalid_token challenge, and so does its refresh.
    let revoked = harness.post_form("/revoke", &[("token", &refreshed.access)]);
    assert_eq!(revoked.status, 200);
    let refused = harness.echo(&refreshed.access, &session, "acme");
    assert_eq!(refused.status, 401);
    assert!(
        refused
            .header("www-authenticate")
            .unwrap()
            .contains("error=\"invalid_token\"")
    );
    let refresh = harness.post_form(
        "/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refreshed.refresh),
            ("client_id", &client),
        ],
    );
    assert_eq!(
        (refresh.status, refresh.json()["error"].as_str()),
        (400, Some("invalid_grant"))
    );

    // No real token reached a file, and the session record stays.
    let stored = harness.stored_text();
    for secret in [ACCESS_PREFIX, REFRESH_PREFIX] {
        assert!(!stored.contains(secret), "a real token reached a file");
    }
    assert!(
        !stored.contains(&tokens.access),
        "a local token reached a file"
    );
    assert_eq!(harness.status()["sessions"], 1);
}

#[test]
fn shared_peer_lookups_follow_connections_not_request_count() {
    let harness = Harness::new();
    let trace = harness.dir.join("trace.jsonl");
    let mut start = Command::new(hub_command());
    harness.configure(&mut start);
    let output = start
        .args(["mcp", "auth", "headers"])
        .env("HUB_TRACE", &trace)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},
        "clientInfo":{"name":"acme-agent","version":"1.0"}}});
    // Separate cold connections with no login must not scan processes at all.
    for _ in 0..8 {
        assert_eq!(harness.mcp(None, None, &initialize).status, 401);
    }
    harness.first_login();
    // Eight requests on one retained TCP connection need one peer lookup.
    let mut stream = TcpStream::connect(("127.0.0.1", harness.port)).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let body = initialize.to_string();
    for index in 0..8 {
        let connection = if index == 7 { "close" } else { "keep-alive" };
        write!(stream, "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nConnection: {connection}\r\nContent-Length: {}\r\n\r\n{body}", harness.path(), harness.host(), body.len()).unwrap();
    }
    let mut responses = String::new();
    stream.read_to_string(&mut responses).unwrap();
    assert_eq!(responses.matches("HTTP/1.1 200 ").count(), 8, "{responses}");
    // A different connection must verify its own peer.
    assert_eq!(harness.mcp(None, None, &initialize).status, 200);
    harness.stop_manager().unwrap();
    let until = Instant::now() + WAIT;
    let report = loop {
        let reports = fs::read_to_string(&trace).unwrap_or_default();
        if let Some(report) = reports
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|report| report["counts"]["mcp_peer_lookups"].is_number())
        {
            break report;
        }
        assert!(
            Instant::now() < until,
            "manager wrote no peer lookup report: {reports}"
        );
        thread::sleep(Duration::from_millis(20));
    };
    // Four native OAuth endpoints, then one lookup per warm connection.
    assert_eq!(report["counts"]["mcp_peer_lookups"], 6, "{report}");
}

#[test]
fn shared_sessions_connect_without_another_local_login() {
    let harness = Harness::new();
    harness.headers();
    let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},
        "clientInfo":{"name":"acme-agent","version":"1.0"}}});
    assert_eq!(harness.mcp(None, None, &initialize).status, 401);
    let (_, tokens) = harness.first_login();
    let first = harness.initialize(&tokens.access);
    let second = harness.mcp(None, None, &initialize);
    assert_eq!(second.status, 200, "{}", second.text());
    let session = second.header("mcp-session-id").unwrap();
    assert_ne!(session, first);
    let listed = harness.mcp(
        None,
        Some(session),
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    assert_eq!(listed.status, 200, "{}", listed.text());
    assert!(listed.text().contains("\"echo\""));
    assert_eq!(harness.auth.authorize_count(), 1);

    // Explicit invalid credentials never fall back to the shared session.
    assert_eq!(harness.mcp(Some("invalid"), None, &initialize).status, 401);
    let other = harness
        .path()
        .replace(PROJECT, "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a914");
    assert_eq!(
        send(
            &harness.host(),
            harness.port,
            "POST",
            &other,
            &[("Content-Type", "application/json")],
            initialize.to_string().as_bytes()
        )
        .status,
        401
    );

    // Refresh remains owned by Hub when an agent has no local grant.
    harness.auth.expire_access_tokens();
    assert_eq!(
        harness
            .mcp(
                None,
                Some(session),
                &json!({"jsonrpc":"2.0","id":3,"method":"tools/list"})
            )
            .status,
        200
    );
    assert_eq!(harness.auth.refresh_count(), 1);
    assert!(harness.mcp.seen().iter().all(|request| {
        request
            .bearer
            .as_deref()
            .is_some_and(|token| token.starts_with(ACCESS_PREFIX))
    }));

    fs::write(
        harness.dir.join(".mcp.json"),
        serde_json::to_vec(&json!({"mcpServers":{"acme":{"type":"http","url":harness.address()}}}))
            .unwrap(),
    )
    .unwrap();
    let logged_out = harness.hub_command(&[
        "mcp",
        "auth",
        "logout",
        "acme",
        "--json",
        "--project",
        harness.dir.to_str().unwrap(),
    ]);
    assert!(
        logged_out.status.success(),
        "{} {}",
        String::from_utf8_lossy(&logged_out.stderr),
        String::from_utf8_lossy(&logged_out.stdout)
    );
    assert_eq!(harness.mcp(None, None, &initialize).status, 401);
    // A new remote login does not revive another agent's obsolete local grant.
    harness.first_login();
    assert_eq!(
        harness.mcp(Some(&tokens.access), None, &initialize).status,
        401
    );
    assert_eq!(harness.mcp(None, None, &initialize).status, 200);
}

#[test]
fn native_session_mode_requires_each_agents_local_grant() {
    let harness = Harness::new();
    fs::write(
        harness.user_dir().join("settings.yml"),
        format!(
            "schema_version: 1\nmcp_auth:\n  port: {}\n  session_mode: native\n",
            harness.port
        ),
    )
    .unwrap();
    harness.headers();
    let (_, tokens) = harness.first_login();
    harness.initialize(&tokens.access);
    assert_eq!(
        harness
            .mcp(
                None,
                None,
                &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
            )
            .status,
        401
    );
    let second = harness.register();
    let redirect = harness.authorize(&second, "second").location();
    assert_eq!(redirect.as_str().split('?').next(), Some(REDIRECT));
    let tokens = Harness::tokens(&harness.exchange(&second, &redirect, "second", VERIFIER));
    harness.initialize(&tokens.access);
    assert_eq!(harness.auth.authorize_count(), 1);
}

#[test]
fn pending_first_consent_keeps_the_credential_manager_past_empty_grace() {
    let harness = Harness::new();
    harness.headers();
    let client = harness.register();
    let redirect = harness.authorize(&client, "slow-consent").location();
    let source = harness.status()["pid"].clone();
    thread::sleep(Duration::from_secs(12));
    let status = harness.status();
    assert_eq!(status["running"], true);
    assert_eq!(status["pid"], source);
    let callback = harness.consent(&redirect);
    let tokens = Harness::tokens(&harness.exchange(&client, &callback, "slow-consent", VERIFIER));
    harness.initialize(&tokens.access);
}

#[test]
fn a_second_client_logs_in_without_consent_and_a_revoked_remote_grant_needs_login() {
    let harness = Harness::new();
    harness.headers();
    let (_, first) = harness.first_login();

    // The second agent's login completes at once from Hub's session.
    let second = harness.register();
    let redirect = harness.authorize(&second, "second").location();
    assert_eq!(redirect.as_str().split('?').next(), Some(REDIRECT));
    assert_eq!(
        harness.auth.authorize_count(),
        1,
        "a second consent page opened"
    );
    // Its code needs the agent's own PKCE verifier and is used once.
    let wrong = harness.exchange(&second, &redirect, "second", "acme-wrong-verifier");
    assert_eq!(
        (wrong.status, wrong.json()["error"].as_str()),
        (400, Some("invalid_grant"))
    );
    let again = harness.exchange(&second, &redirect, "second", VERIFIER);
    assert_eq!(again.status, 400, "a used code was accepted");
    let redirect = harness.authorize(&second, "second").location();
    let tokens = Harness::tokens(&harness.exchange(&second, &redirect, "second", VERIFIER));
    let a = harness.initialize(&first.access);
    let b = harness.initialize(&tokens.access);
    assert_ne!(a, b, "each client keeps its own MCP session");

    // The remote grant is revoked: the refresh fails, every local grant ends
    // with invalid_token, and Hub opens nothing itself.
    harness.auth.revoke_all();
    let refused = harness.echo(&tokens.access, &b, "acme");
    assert_eq!(refused.status, 401, "{}", refused.text());
    assert!(
        refused
            .header("www-authenticate")
            .unwrap()
            .contains("error=\"invalid_token\"")
    );
    assert_eq!(harness.echo(&first.access, &a, "acme").status, 401);
    let refresh = harness.post_form(
        "/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &tokens.refresh),
            ("client_id", &second),
        ],
    );
    assert_eq!(refresh.json()["error"], "invalid_grant");
    assert_eq!(harness.auth.authorize_count(), 1);

    // The agent's own login restores the session through a new remote consent.
    let redirect = harness.authorize(&second, "again").location();
    let back = harness.consent(&redirect);
    let restored = Harness::tokens(&harness.exchange(&second, &back, "again", VERIFIER));
    assert_eq!(harness.auth.authorize_count(), 2);
    let session = harness.initialize(&restored.access);
    assert_eq!(harness.echo(&restored.access, &session, "back").status, 200);
}

#[test]
fn foreign_hosts_and_origins_are_refused() {
    let harness = Harness::new();
    harness.headers();
    let host = harness.host();
    let foreign = format!("evil.example.com:{}", harness.port);
    for (sent_host, origin) in [
        ("evil.example.com", None),
        (foreign.as_str(), None),
        (host.as_str(), Some("http://evil.example.com")),
        (host.as_str(), Some("null")),
    ] {
        let mut headers = vec![("Content-Type", "application/json")];
        if let Some(origin) = origin {
            headers.push(("Origin", origin));
        }
        for target in [
            harness.path(),
            "/.well-known/oauth-authorization-server".to_owned(),
            "/register".to_owned(),
        ] {
            let response = send(sent_host, harness.port, "POST", &target, &headers, b"{}");
            assert_eq!(response.status, 403, "{sent_host} {origin:?} {target}");
        }
    }
    // The passthrough's own origin is accepted.
    let own = send(
        &host,
        harness.port,
        "GET",
        "/.well-known/oauth-authorization-server",
        &[("Origin", &harness.origin())],
        b"",
    );
    assert_eq!(own.status, 200);
    assert_eq!(harness.mcp.seen().len(), 0);
}

#[test]
fn commands_show_list_and_log_out_by_the_passthrough_entry_key() {
    let harness = Harness::new();
    harness.headers();
    let (_, tokens) = harness.first_login();
    let project = harness.dir.join("acme");
    fs::create_dir(&project).unwrap();
    let entry = json!({"mcpServers":{"acme":{
        "type":"http",
        "url":format!("http://127.0.0.1:4850{}", harness.path()),
        "headersHelper":"hub mcp auth headers"
    }}});
    fs::write(project.join(".mcp.json"), entry.to_string()).unwrap();
    let project_arg = project.display().to_string();

    let show = harness.hub_command(&[
        "mcp",
        "auth",
        "show",
        "acme",
        "--project",
        &project_arg,
        "--json",
    ]);
    let show: Value = command_result(&show.stdout);
    assert_eq!(show["session"]["state"], "ready");
    assert_eq!(show["session"]["account"], "Acme Developer");
    assert_eq!(show["session"]["key"]["project_id"], PROJECT);
    assert_eq!(show["session"]["grants"], 1);
    assert!(show["session"]["next_refresh"].is_u64());
    let list = harness.hub_command(&["mcp", "auth", "list", "--project", &project_arg, "--json"]);
    let listed = command_result(&list.stdout);
    assert_eq!(listed["items"][0]["account"], "Acme Developer");
    assert!(listed["next_cursor"].is_null(), "{listed}");
    for args in [
        vec!["mcp", "auth", "list", "--project", &project_arg],
        vec!["mcp", "auth", "show", "acme", "--project", &project_arg],
    ] {
        let output = harness.hub_command(&args);
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("Acme Developer"));
    }
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);

    let logout = harness.hub_command(&["mcp", "auth", "logout", "acme", "--project", &project_arg]);
    let stdout = String::from_utf8_lossy(&logout.stdout);
    assert!(
        logout.status.success(),
        "{}",
        String::from_utf8_lossy(&logout.stderr)
    );
    assert!(stdout.contains("codex mcp login acme"), "{stdout}");
    assert!(!stdout.contains("hub mcp auth login"), "{stdout}");
    // The manager revokes after answering, so a slow provider cannot delay it.
    let until = Instant::now() + WAIT;
    while harness.auth.revoked().is_empty() {
        assert!(Instant::now() < until, "the tokens were not revoked");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        fs::read_dir(harness.user_dir().join("state/mcp-auth"))
            .unwrap()
            .next()
            .is_none(),
        "a record remains"
    );
    assert_eq!(
        harness.mcp(Some(&tokens.access), None, &json!({})).status,
        401
    );
    assert_eq!(
        fs::read_to_string(project.join(".mcp.json")).unwrap(),
        entry.to_string(),
        "logout changed the agent entry"
    );
}

#[test]
fn a_waiting_login_reports_its_store_failure_to_commands_clients_and_the_log() {
    const REASON: &str = "no usable credential store";
    let harness = Harness::new();
    harness.headers();
    let (_, tokens) = harness.first_login();
    let session = harness.initialize(&tokens.access);
    let project = harness.dir.join("acme");
    fs::create_dir(&project).unwrap();
    let entry = json!({"mcpServers":{"acme":{
        "type":"http",
        "url":format!("http://127.0.0.1:4850{}", harness.path()),
        "headersHelper":"hub mcp auth headers"
    }}});
    fs::write(project.join(".mcp.json"), entry.to_string()).unwrap();
    let project_arg = project.display().to_string();
    let show = ["mcp", "auth", "show", "acme", "--project", &project_arg];
    let ready = harness.hub_command(&[&show[..], &["--json"]].concat());
    assert!(command_result(&ready.stdout)["store_failure"].is_null());

    // The next manager looks for a fixture vault that does not exist.
    harness.stop_manager().unwrap();
    let mut command = Command::new(&harness.executable);
    harness.configure(&mut command);
    let started = command
        .args(["mcp", "auth", "headers"])
        .env("HUB_TEST_CREDENTIAL_STORE", "fixture:absent")
        .output()
        .unwrap();
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );

    let waiting = command_result(
        &harness
            .hub_command(&[&show[..], &["--json"]].concat())
            .stdout,
    );
    assert_eq!(waiting["session"]["state"], "waiting_for_store");
    assert!(
        waiting["store_failure"].as_str().unwrap().contains(REASON),
        "{waiting}"
    );
    let text = harness.hub_command(&show);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(REASON), "{text}");
    assert!(text.contains("hub mcp auth logout acme"), "{text}");
    let refused = harness.echo(&tokens.access, &session, "store unavailable");
    assert_eq!(refused.status, 503);
    assert!(refused.text().contains(REASON), "{}", refused.text());
    let log = fs::read_to_string(harness.user_dir().join("logs/manager.log")).unwrap();
    assert!(log.contains(REASON), "{log}");
}

#[test]
fn setup_writes_passthrough_entries_names_native_logins_and_starts_nothing() {
    let harness = Harness::new();
    let project = harness.dir.join("fresh");
    fs::create_dir(&project).unwrap();
    let project_arg = project.display().to_string();
    let url = harness.mcp.url();
    let setup = harness.hub_command(&[
        "mcp",
        "auth",
        "setup",
        &url,
        "--name",
        "acme",
        "--agent",
        "claude",
        "--agent",
        "codex",
        "--project",
        &project_arg,
        "--yes",
    ]);
    let stdout = String::from_utf8_lossy(&setup.stdout);
    assert!(
        setup.status.success(),
        "{}",
        String::from_utf8_lossy(&setup.stderr)
    );
    assert!(stdout.contains("codex mcp login acme"), "{stdout}");
    assert_eq!(
        stdout.matches("If prompted, sign in once").count(),
        1,
        "{stdout}"
    );
    assert!(!stdout.contains("hub mcp auth login"), "{stdout}");
    let claude: Value =
        serde_json::from_slice(&fs::read(project.join(".mcp.json")).unwrap()).unwrap();
    let acme = &claude["mcpServers"]["acme"];
    assert_eq!(acme["type"], "http");
    assert_eq!(acme["headersHelper"], "hub mcp auth headers");
    assert!(
        acme["url"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:4850/p/")
    );
    let codex = fs::read_to_string(project.join(".codex/config.toml")).unwrap();
    assert!(
        codex.contains("http_headers_helper = \"hub mcp auth headers\""),
        "{codex}"
    );
    assert_eq!(harness.auth.authorize_count(), 0, "setup started a login");
    assert_eq!(
        harness.status()["running"],
        false,
        "setup started a manager"
    );

    // The review under --json without --yes refuses to write.
    let other = harness.dir.join("other");
    fs::create_dir(&other).unwrap();
    let refused = harness.hub_command(&[
        "mcp",
        "auth",
        "setup",
        &url,
        "--name",
        "acme",
        "--agent",
        "claude",
        "--project",
        &other.display().to_string(),
        "--json",
    ]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(!other.join(".mcp.json").exists());

    // --remove restores the direct URL from the address.
    let removed = harness.hub_command(&[
        "mcp",
        "auth",
        "setup",
        "acme",
        "--remove",
        "--agent",
        "claude",
        "--project",
        &project_arg,
        "--yes",
    ]);
    assert!(
        removed.status.success(),
        "{}",
        String::from_utf8_lossy(&removed.stderr)
    );
    let claude: Value =
        serde_json::from_slice(&fs::read(project.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(
        claude["mcpServers"]["acme"],
        json!({"type":"http","url":url})
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "The same project verifies native settings before and after changing one managed definition"
)]
fn setup_switches_a_managed_definition_and_publishes_only_that_server() {
    let base = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let fixture = tempfile::tempdir_in(base).unwrap();
    let project = fixture.path().join("managed");
    let home = fixture.path().join("home");
    let user_dir = fixture.path().join("u");
    fs::create_dir(&home).unwrap();
    let run = |args: &[&str]| {
        Command::new(hub_command())
            .args(args)
            .current_dir(&project)
            .env("HUB_TEST_USER_DIR", &user_dir)
            .env("HUB_TEST_AGENT_HOME", &home)
            .env("HUB_TEST_CREDENTIAL_STORE", "memory")
            .output()
            .unwrap()
    };
    let sources = project.join(".config/hub/mcp");
    fs::create_dir_all(&sources).unwrap();
    fs::write(
        project.join(".config/hub/config.yml"),
        "schema_version: 1\n",
    )
    .unwrap();
    let definition = sources.join("tracker.yml");
    let source = "schema_version: 1\nconnection:\n  transport: http\n  url: https://mcp.example.com/mcp\ntargets:\n  codex:\n    alias: acme-tracker\n";
    fs::write(&definition, source).unwrap();
    let other = sources.join("other.yml");
    fs::write(
        &other,
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: acme-tool\n",
    )
    .unwrap();
    let project = project.to_str().unwrap();
    let initial = run(&[
        "--project",
        project,
        "setup",
        "--agent",
        "codex",
        "--yes",
        "--json",
    ]);
    assert!(
        initial.status.success(),
        "{}",
        String::from_utf8_lossy(&initial.stdout)
    );
    let native = Path::new(project).join(".codex/config.toml");
    let direct = fs::read_to_string(&native).unwrap();
    assert!(direct.contains("[mcp_servers.acme-tracker]"), "{direct}");
    // A pending source edit to another server must stay outside this publication.
    fs::write(
        &other,
        "schema_version: 1\nconnection:\n  transport: stdio\n  command: queued-tool\n",
    )
    .unwrap();
    let command = |more: &[&str]| {
        let mut args = vec![
            "--project",
            project,
            "--json",
            "mcp",
            "auth",
            "setup",
            "acme-tracker",
        ];
        args.extend_from_slice(more);
        let output = run(&args);
        let report = serde_json::from_slice::<Value>(&output.stdout).expect("auth setup envelope");
        (output.status.success(), report)
    };
    let (ok, preview) = command(&["--dry-run"]);
    assert!(ok, "{preview}");
    assert_eq!(preview["data"]["owner"], "hub");
    assert_eq!(preview["data"]["source"], ".config/hub/mcp/tracker.yml");
    assert_eq!(preview["data"]["applied"], false);
    assert_eq!(fs::read_to_string(&definition).unwrap(), source);
    assert_eq!(fs::read_to_string(&native).unwrap(), direct);
    assert!(!command(&[]).0);
    assert_eq!(fs::read_to_string(&definition).unwrap(), source);

    let (ok, report) = command(&["--yes"]);
    assert!(ok, "{report}");
    assert_eq!(report["data"]["sign_in"]["mode"], "one");
    assert_eq!(
        report["data"]["sign_in"]["steps"][0]["instruction"],
        "codex mcp login acme-tracker"
    );
    let bridged_source = fs::read_to_string(&definition).unwrap();
    assert!(bridged_source.contains("owner: hub"), "{bridged_source}");
    let bridged = fs::read_to_string(&native).unwrap();
    assert!(bridged.contains("http://127.0.0.1:4850/p/"), "{bridged}");
    assert!(
        bridged.contains("acme-tool") && !bridged.contains("queued-tool"),
        "{bridged}"
    );
    let (ok, repeat) = command(&[]);
    assert!(ok, "{repeat}");
    assert_eq!(repeat["data"]["changed"], false);
    assert_eq!(fs::read_to_string(&native).unwrap(), bridged);
    assert_eq!(fs::read_to_string(&definition).unwrap(), bridged_source);

    fs::write(
        &native,
        bridged.replace("mcp.example.com", "changed.example.com"),
    )
    .unwrap();
    assert!(
        !command(&["--remove", "--yes"]).0,
        "manual native edit should refuse"
    );
    assert_eq!(fs::read_to_string(&definition).unwrap(), bridged_source);
    fs::write(&native, &bridged).unwrap();
    let (ok, restored) = command(&["--remove", "--yes"]);
    assert!(ok, "{restored}");
    assert_eq!(restored["data"]["owner"], "native");
    assert_eq!(restored["data"]["sign_in"]["mode"], "each");
    assert_eq!(fs::read_to_string(&native).unwrap(), direct);
    assert!(
        !fs::read_to_string(&definition)
            .unwrap()
            .contains("method: oauth")
    );
    let status = run(&["--json", "mcp", "auth", "manager", "status"]);
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["data"]["running"], false, "{status}");
    assert!(!user_dir.join("state/mcp-auth").exists());
}

#[test]
fn a_remote_url_with_a_query_keeps_it_through_discovery_login_and_forwarding() {
    let harness = Harness::with_query("?tenant=acme");
    harness.headers();
    // The challenge names the metadata of the whole resource, query included.
    let unauthorized = harness.mcp(
        None,
        None,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    );
    assert_eq!(unauthorized.status, 401);
    let challenge = unauthorized
        .header("www-authenticate")
        .expect("a challenge");
    let metadata_url = format!(
        "{}/.well-known/oauth-protected-resource{}",
        harness.origin(),
        harness.path()
    );
    assert!(
        challenge.contains(&format!("resource_metadata=\"{metadata_url}\"")),
        "{challenge}"
    );
    let metadata = harness.get(&metadata_url[harness.origin().len()..]);
    assert_eq!(metadata.json()["resource"], harness.address());

    // Hub's remote discovery keeps the query too, and the local token
    // authorizes requests to the same address.
    let (_, tokens) = harness.first_login();
    let session = harness.initialize(&tokens.access);
    let echoed = harness.echo(&tokens.access, &session, "tenant");
    assert_eq!(echoed.status, 200, "{}", echoed.text());
    assert_eq!(echoed.json()["result"]["content"][0]["text"], "tenant");
}

#[test]
fn a_scope_step_up_login_goes_to_remote_consent_with_the_challenged_scopes() {
    let harness = Harness::new();
    harness.headers();
    let (client, tokens) = harness.first_login();
    let session = harness.initialize(&tokens.access);
    let admin = |token: &str| {
        harness.mcp(
            Some(token),
            Some(&session),
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"admin","arguments":{}}}),
        )
    };
    let refused = admin(&tokens.access);
    assert_eq!(refused.status, 403, "{}", refused.text());
    let challenge = refused.header("www-authenticate").expect("a challenge");
    assert!(
        challenge.contains("insufficient_scope") && challenge.contains("scope=\"read admin\""),
        "{challenge}"
    );
    // Other requests keep working until the step-up completes.
    assert_eq!(harness.echo(&tokens.access, &session, "still").status, 200);

    // The agent's step-up login must reach the remote consent, not reuse the
    // login that lacks the scope.
    let redirect = harness.authorize(&client, "step-up").location();
    assert!(
        redirect.as_str().starts_with(&harness.auth.url()),
        "the step-up login reused the existing grant: {redirect}"
    );
    let scopes = param(&redirect, "scope").unwrap_or_default();
    assert!(
        scopes.split_whitespace().any(|scope| scope == "admin"),
        "{scopes}"
    );
    let back = harness.consent(&redirect);
    let stepped = Harness::tokens(&harness.exchange(&client, &back, "step-up", VERIFIER));
    assert_eq!(admin(&stepped.access).status, 200);
    assert_eq!(harness.auth.authorize_count(), 2);

    // With the scope granted, the next login reuses the login again.
    let again = harness.authorize(&client, "again").location();
    assert!(again.as_str().starts_with(REDIRECT), "{again}");
    assert_eq!(harness.auth.authorize_count(), 2);
}

#[test]
fn idle_connections_beyond_the_limit_are_refused_and_their_slots_return() {
    // The passthrough's connection limit.
    const LIMIT: usize = 128;
    let harness = Harness::new();
    harness.headers();
    let idle: Vec<TcpStream> = (0..LIMIT)
        .map(|_| TcpStream::connect(("127.0.0.1", harness.port)).expect("connect"))
        .collect();
    // A connection over the limit is answered at once, before it sends
    // anything; one under it waits for a request. Retry until the passthrough
    // has accepted every idle connection.
    let until = Instant::now() + WAIT;
    loop {
        let mut probe = TcpStream::connect(("127.0.0.1", harness.port)).expect("connect");
        probe
            .set_read_timeout(Some(Duration::from_millis(300)))
            .expect("timeout");
        let mut data = Vec::new();
        if probe.read_to_end(&mut data).is_ok() && data.starts_with(b"HTTP/1.1 503") {
            break;
        }
        assert!(Instant::now() < until, "no refusal over the limit");
    }
    drop(idle);
    let until = Instant::now() + WAIT;
    loop {
        let response = send(
            &harness.host(),
            harness.port,
            "GET",
            "/.well-known/oauth-authorization-server",
            &[],
            b"",
        );
        if response.status == 200 {
            break;
        }
        assert_eq!(response.status, 503);
        assert!(
            Instant::now() < until,
            "closed connections kept their slots"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_helper_refuses_a_port_another_program_holds() {
    let harness = Harness::new();
    let _squatter = TcpListener::bind(("127.0.0.1", harness.port)).expect("bind");
    let output = harness.hub_command(&["mcp", "auth", "headers"]);
    assert!(
        !output.status.success(),
        "the helper must not vouch for the port"
    );
    assert!(
        output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("another program holds the port"),
        "{stderr}"
    );
    assert!(
        stderr.contains("rerun `hub setup` for workspace HTTP MCP entries"),
        "{stderr}"
    );
}

/// A stopped manager with an `auth-handover.json` the strict reader rejects:
/// the helper still starts the manager, whose cold start moves the record
/// aside with its bytes intact.
#[cfg(unix)]
#[test]
fn the_helper_recovers_from_unusable_handover_records() {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let harness = Harness::new();
    let user = harness.user_dir();
    let run = user.join("run");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&run)
        .expect("create the run directory");
    let binding = serde_json::to_value(
        canonic_supervisor_kit::endpoint::Root::explicit(&user)
            .expect("user root")
            .identity()
            .expect("user root identity"),
    )
    .expect("binding");
    let own_home = user.canonicalize().expect("user directory");
    let records = [
        ("foreign", harness.dir.join("previous-home")),
        ("invalid", own_home),
    ];
    let path = run.join("auth-handover.json");
    for (kind, home) in records {
        let record = json!({
            "version": 1,
            "home": home,
            "binding": binding,
            "phase": "failed",
            "digest": "short",
        });
        let published = record.to_string().into_bytes();
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .and_then(|mut file| file.write_all(&published))
            .expect("write the handover record");
        harness.headers();
        assert!(!path.exists(), "{kind} record left in place");
        let prefix = format!("auth-handover.{kind}-");
        let archived = fs::read_dir(&run)
            .expect("list the run directory")
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .unwrap_or_else(|| panic!("no preserved {kind} record"));
        assert_eq!(fs::read(archived.path()).expect("archived"), published);
        harness.stop_manager().expect("stop the manager");
    }
}

/// A running manager and an `auth-handover.json` the strict reader rejects:
/// the helper attaches normally and leaves the record for cold startup.
#[cfg(unix)]
#[test]
fn the_helper_attaches_to_a_running_manager_beside_an_unusable_handover_record() {
    use std::os::unix::fs::OpenOptionsExt;
    let harness = Harness::new();
    harness.headers();
    let user = harness.user_dir();
    let record = json!({
        "version": 1,
        "home": user.canonicalize().expect("user directory"),
        "binding": canonic_supervisor_kit::endpoint::Root::explicit(&user)
            .expect("user root")
            .identity()
            .expect("user root identity"),
        "phase": "failed",
        "digest": "short",
    });
    let published = record.to_string().into_bytes();
    let path = user.join("run").join("auth-handover.json");
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| file.write_all(&published))
        .expect("write the handover record");
    harness.headers();
    assert_eq!(fs::read(&path).expect("record left in place"), published);
    harness.stop_manager().expect("stop the manager");
}

#[test]
fn drain_stops_a_manager_with_stored_sessions() {
    let harness = Harness::new();
    let stop = harness.hub_command(&["mcp", "auth", "manager", "stop"]);
    assert!(
        stop.status.success(),
        "stop against no manager reports it stopped"
    );
    harness.headers();
    harness.first_login();
    // The helper returns at once while the manager runs.
    harness.headers();
    let drain = harness.hub_command(&["mcp", "auth", "manager", "drain", "--json"]);
    assert_eq!(command_result(&drain.stdout)["running"], false);
    assert_eq!(harness.status()["running"], false);
    // The next helper run starts a manager that loads the stored session;
    // its in-memory test store is empty, so the agent must log in again.
    harness.headers();
    let list = harness.hub_command(&["mcp", "auth", "list", "--json"]);
    let listed = command_result(&list.stdout);
    assert_eq!(listed["items"][0]["state"], "needs_login", "{listed}");
    assert!(listed["next_cursor"].is_null(), "{listed}");
}

#[cfg(target_os = "macos")]
#[test]
fn credential_manager_started_inside_a_session_survives_its_workspace_closure() {
    credential_session_survives_closure(false);
}

#[cfg(target_os = "macos")]
fn launch_credential_session(
    harness: &Harness,
    project: &str,
) -> (
    crate::owned_child::OwnedChild,
    std::io::BufReader<std::process::ChildStdout>,
) {
    use std::io::{BufRead, BufReader};
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/credential-session.py");
    let mut command = Command::new(&harness.executable);
    let store = harness.vault.as_ref().map_or_else(
        || "memory".to_owned(),
        |vault| format!("fixture:{}", vault.nonce),
    );
    let stderr_path = harness.dir.join("credential-session-stderr.log");
    let stderr = fs::File::create(&stderr_path).expect("capture credential session stderr");
    harness.configure(&mut command);
    let mut launcher = crate::owned_child::OwnedChild(
        command
            .args([
                "--project",
                project,
                "shell",
                "--workspace",
                "acme",
                "--",
                "python3",
                fixture
                    .to_str()
                    .expect("fixture credential session survives closure"),
                harness
                    .executable
                    .to_str()
                    .expect("fixture credential session survives closure"),
                project,
                harness
                    .user_dir()
                    .to_str()
                    .expect("fixture credential session survives closure"),
                &store,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .expect("fixture credential session survives closure"),
    );
    let mut stdout = BufReader::new(
        launcher
            .0
            .stdout
            .take()
            .expect("fixture credential session survives closure"),
    );
    let mut ready = String::new();
    stdout
        .read_line(&mut ready)
        .expect("fixture credential session survives closure");
    assert_eq!(
        ready,
        "credential-manager-ready\n",
        "credential session stderr:\n{}",
        fs::read_to_string(stderr_path).unwrap_or_default()
    );
    (launcher, stdout)
}

#[cfg(target_os = "macos")]
fn credential_session_survives_closure(replace: bool) {
    let mut harness = Harness::new_in(
        tempfile::tempdir_in("/private/tmp")
            .expect("fixture credential session survives closure")
            .keep(),
    );
    if replace {
        handover::configure_session_handover(&mut harness);
    }
    let project = harness.dir.join("project");
    harness.workspace_project = Some(project.clone());
    let checkout = harness.dir.join("checkout");
    fs::create_dir(&project).expect("fixture credential session survives closure");
    fs::create_dir(&checkout).expect("fixture credential session survives closure");
    fs::write(project.join("hub.yml"), "version: 2\n")
        .expect("fixture credential session survives closure");
    let project = project
        .to_str()
        .expect("fixture credential session survives closure");
    let attached = harness.hub_command(&[
        "--json",
        "--project",
        project,
        "workspace",
        "attach",
        "acme",
        checkout
            .to_str()
            .expect("fixture credential session survives closure"),
    ]);
    assert!(attached.status.success(), "{attached:?}");
    let workspace = command_result(&attached.stdout)["workspace"]["id"]
        .as_str()
        .expect("fixture credential session survives closure")
        .to_owned();
    let (mut launcher, _stdout) = launch_credential_session(&harness, project);
    let (_, tokens) = harness.first_login();
    let project_status =
        harness.hub_command(&["--project", project, "manager", "status", "--json"]);
    assert!(project_status.status.success());
    let project_manager = command_result(&project_status.stdout)["manager_id"].clone();
    assert!(project_manager.is_string());
    if replace {
        handover::replace_session_manager(&mut harness);
    }
    let project_status =
        harness.hub_command(&["--project", project, "manager", "status", "--json"]);
    assert!(project_status.status.success());
    assert_eq!(
        command_result(&project_status.stdout)["manager_id"],
        project_manager
    );
    let before = harness.status();
    assert_eq!(before["running"], true);
    launcher
        .0
        .stdin
        .take()
        .expect("fixture credential session survives closure")
        .write_all(b"close\n")
        .expect("fixture credential session survives closure");
    assert!(
        launcher
            .0
            .wait()
            .expect("fixture credential session survives closure")
            .success()
    );
    let status = harness.hub_command(&[
        "--json",
        "--project",
        project,
        "workspace",
        "show",
        "-w",
        &workspace,
    ]);
    assert_eq!(
        command_result(&status.stdout)["closure"]["state"],
        "succeeded"
    );
    let after = harness.status();
    assert_eq!(after["running"], true);
    assert_eq!(
        after["pid"], before["pid"],
        "credential manager was replaced"
    );
    let session = harness.initialize(&tokens.access);
    assert_eq!(
        harness.echo(&tokens.access, &session, "survived").status,
        200
    );
    let stopped = harness.hub_command(&["--project", project, "manager", "stop"]);
    assert!(stopped.status.success(), "{stopped:?}");
}

#[test]
fn reserved_test_ports_stay_outside_ephemeral_range_and_respect_leases_and_listeners() {
    let lease = reserve_port();
    let port = lease.port();
    assert!(
        (TEST_PORT_START..TEST_PORT_START + TEST_PORT_COUNT).contains(&port),
        "reserved port {port} should stay outside kernel ephemeral ranges"
    );
    let lock_dir = port_lock_dir();
    assert!(
        try_reserve_port(&lock_dir, port).is_none(),
        "an active lease must block re-reserving port {port}"
    );
    drop(lease);

    // Once released, an external listener on that port blocks reservation until dropped.
    let squatter = TcpListener::bind(("127.0.0.1", port)).expect("bind released test port");
    assert!(
        try_reserve_port(&lock_dir, port).is_none(),
        "an active listener must block reserving port {port}"
    );
    drop(squatter);

    let reacquired = try_reserve_port(&lock_dir, port).expect("reacquire released test port");
    assert_eq!(reacquired.port(), port);
}
