//! Native acceptance for one approved macOS binary. The ordinary case
//! exercises the same supervisor and HTTP client against a loopback fixture.
use super::{Network, confined};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use canonic_agent_kit::opencode::{
    api::{Api, Error, Request, Response, session::Action},
    cli::{self, Listener, Password, Pipe, Running, Startup},
    config::Settings,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs,
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc::{SyncSender, sync_channel},
    time::{Duration, Instant},
};
use url::Url;

struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        use nix::{
            sys::signal::{Signal, killpg},
            unistd::Pid,
        };
        if let Ok(pid) = i32::try_from(self.0.id()) {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn drain(mut source: impl Read + Send + 'static, pipe: Pipe, tx: SyncSender<(Pipe, Vec<u8>)>) {
    std::thread::spawn(move || {
        let mut bytes = [0; 4096];
        while let Ok(n @ 1..) = source.read(&mut bytes) {
            if tx.send((pipe, bytes[..n].to_vec())).is_err() {
                let _ = std::io::copy(&mut source, &mut std::io::sink());
                break;
            }
        }
    });
}

fn owns(pid: u32, url: &Url) -> bool {
    let Some(port) = url.port_or_known_default() else {
        return false;
    };
    let expected = format!("n127.0.0.1:{port}");
    let result = Command::new("/usr/sbin/lsof")
        .env_clear()
        .args([
            "-nP",
            "-a",
            "-p",
            &pid.to_string(),
            "-iTCP",
            "-sTCP:LISTEN",
            "-Fn",
        ])
        .output()
        .expect("local socket owner");
    result.status.success()
        && String::from_utf8_lossy(&result.stdout)
            .lines()
            .any(|line| line == expected)
}

fn send(url: &Url, password: Option<&Password>, request: &Request) -> Result<Response, Error> {
    let connect = request
        .path
        .strip_prefix("/auth/connect/")
        .is_some_and(|code| {
            !code.is_empty()
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && request.method == "GET"
                && request.query.is_empty()
                && request.body.is_none()
        });
    let valid = if password.is_some() {
        request.path.starts_with("/api/")
    } else {
        connect
    };
    if !valid {
        return Err(Error::Parameters);
    }
    let mut address = url.clone();
    address.set_path(&request.path);
    if !request.query.is_empty() {
        let recent = request.method == "GET"
            && request.path.starts_with("/api/session/ses")
            && request.path.ends_with("/message")
            && matches!(request.query.as_slice(),[(order,desc),(limit,count)] if
                order=="order" && desc=="desc" && limit=="limit" && count=="2");
        if !recent
            && !matches!(request.query.as_slice(),[(key,value)] if
            (key=="order" && value=="desc") ||
            (request.path == "/api/session" && key == "parentID" && value == "ses_peer") ||
            (request.path == "/api/session/ses_peer/interrupt" && key == "resume" && value == "false") ||
            (matches!(request.path.as_str(),"/api/model"|"/api/location"|"/api/plugin"|
                "/api/rpc/experimental.browser/attach"|"/api/rpc/experimental.browser/tunnel.ticket")
                && key=="location[directory]" && Path::new(value).is_absolute()))
        {
            return Err(Error::Parameters);
        }
        address.query_pairs_mut().extend_pairs(&request.query);
        // The router shares this location with WebSocket and RPC handlers.
        // Express a space as %20 even for parsers without form decoding.
        let query = address.query().unwrap().replace('+', "%20");
        address.set_query(Some(&query));
    }
    let mut command = Command::new("/usr/bin/curl");
    command.env_clear().args([
        "--disable",
        "--silent",
        "--noproxy",
        "*",
        "--proto",
        "=http",
        "--max-time",
        "12",
        "--max-filesize",
        "2097152",
        "--write-out",
        "\n%{http_code}",
        "--globoff",
        "--config",
        "-",
        "--request",
        request.method,
    ]);
    // Keep one-use URLs, ephemeral passwords and synthetic keys off argv.
    let mut config = format!(
        "url = {}\nheader = \"Accept: application/json\"\n",
        json!(address.as_str())
    );
    if let Some(password) = password {
        writeln!(
            config,
            "header = \"Authorization: {}\"",
            password.authorization()
        )
        .unwrap();
    }
    if let Some(body) = &request.body {
        config.push_str("header = \"Content-Type: application/json\"\n");
        writeln!(config, "data-binary = {}", json!(body.to_string())).unwrap();
    }
    let mut transfer = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Error::Transport)?;
    let mut input = transfer.stdin.take().ok_or(Error::Transport)?;
    let sent = input.write_all(config.as_bytes());
    drop(input);
    let output = transfer.wait_with_output().map_err(|_| Error::Transport)?;
    if !output.status.success() || sent.is_err() {
        return Err(Error::Transport);
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| Error::Response)?;
    let (body, status) = text.rsplit_once('\n').ok_or(Error::Response)?;
    let status = status.parse().map_err(|_| Error::Response)?;
    let body = if body.is_empty() {
        None
    } else {
        Some(serde_json::from_str(body).map_err(|_| Error::Response)?)
    };
    Ok(Response { status, body })
}

struct Server {
    process: Owned,
    peer: Running,
}

impl Server {
    fn start(mut command: Command, api: &Api<'_>, version: &str) -> Self {
        let listener = Listener {
            bind: "127.0.0.1:0".parse().expect("loopback"),
            cors: &[],
        };
        listener.arguments().expect("serve").apply(&mut command);
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).expect("ephemeral password");
        let password = Password::new(URL_SAFE_NO_PAD.encode(bytes)).expect("password");
        password.apply(&mut command);
        let mut process = Owned(
            command
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("private server"),
        );
        let pid = process.0.id();
        let (tx, rx) = sync_channel(8);
        drain(
            process.0.stdout.take().expect("stdout"),
            Pipe::Stdout,
            tx.clone(),
        );
        drain(process.0.stderr.take().expect("stderr"), Pipe::Stderr, tx);
        let mut startup = Startup::new(&listener, Some(password), 16_384, 262_144);
        let started = Instant::now();
        while !startup.can_probe() {
            let remaining = Duration::from_secs(45)
                .checked_sub(started.elapsed())
                .expect("startup timeout");
            let (pipe, bytes) = rx.recv_timeout(remaining).expect("startup banner");
            startup
                .push(pipe, &bytes)
                .expect("consistent private banner");
        }
        drop(rx);
        let peer = startup
            .confirm(
                pid,
                |url| owns(pid, url),
                |url, password| {
                    api.server_info(|request| send(url, Some(password), &request))
                        .map_err(|_| cli::Error::Output)
                },
                |info| info["version"] == version,
            )
            .expect("version and server identity");
        Self { process, peer }
    }

    fn call(&self, request: &Request) -> Result<Response, Error> {
        if !owns(self.process.0.id(), &self.peer.url) {
            return Err(Error::Transport);
        }
        send(&self.peer.url, Some(&self.peer.password), request)
    }

    fn pair(&self, api: &Api<'_>) {
        let settings = Settings::resolve([]).unwrap();
        let pid = self.process.0.id();
        let grant = api
            .pair(
                "loopback",
                settings.policies(),
                |peer| peer == "loopback",
                |seconds| {
                    assert_eq!(seconds, 300);
                    Duration::from_secs(30)
                },
                |request| self.call(&request),
            )
            .expect("private invitation");
        let session = grant
            .redeem(|request, accept| {
                if accept != ("accept", "application/json") || !owns(pid, &self.peer.url) {
                    return Err(Error::Transport);
                }
                send(&self.peer.url, None, &request)
            })
            .expect("JSON pairing");
        let temporary = Password::new(session.into_token()).unwrap();
        let info = api
            .server_info(|request| {
                if !owns(pid, &self.peer.url) {
                    return Err(Error::Transport);
                }
                send(&self.peer.url, Some(&temporary), &request)
            })
            .expect("paired local identity");
        assert!(info["pid"] == pid);
    }
}

fn exercise(binary: &Path, script: Option<&str>, schema: &Value, version: &str) {
    assert!(binary.is_absolute());
    let program = binary.canonicalize().expect("program");
    let home = dirs::home_dir()
        .expect("home")
        .canonicalize()
        .expect("resolved home");
    let temp = tempfile::tempdir().expect("profile");
    let root = temp.path().canonicalize().expect("private root");
    assert!(!root.starts_with(&home));
    let project = root.join("project");
    fs::create_dir(&project).expect("workspace");
    let entry = root.join("server.mjs");
    if let Some(source) = script {
        fs::write(&entry, source).expect("fixture");
    }
    let api = Api::discover(schema).expect("operation catalog");
    let start = || {
        let mut command = confined(&root, &project, &program, &home, Network::Offline);
        if script.is_some() {
            command.arg(&entry);
        }
        Server::start(command, &api, version)
    };
    let first = start();
    if script.is_some() || std::env::var("AGENT_KIT_LIVE_PAIR").as_deref() == Ok("1") {
        first.pair(&api);
    }
    let location = json!({"directory":project});
    let session = api
        .create_session(json!({"location":location}), |request| first.call(&request))
        .expect("create");
    let id = session.id().to_owned();
    drop(first);
    let second = start();
    let restored = api
        .open_session(&id, |request| second.call(&request))
        .expect("reopen");
    assert_eq!(
        restored.info()["location"]["directory"],
        location["directory"]
    );
    assert!(
        restored
            .try_fork(None, |request| second.call(&request))
            .expect("empty history refusal")
            .is_none()
    );
    restored
        .apply(Action::SwitchAgent("plan"), |request| second.call(&request))
        .expect("record agent selection");
    let fork = restored
        .fork(None, |request| second.call(&request))
        .expect("fork");
    assert_eq!(fork.info()["fork"]["boundary"]["type"], "through");
    fork.remove(|request| second.call(&request))
        .expect("remove fork");
    if script.is_none() && version == "2.7.0" {
        cross::exercise(&second, &api, &restored);
    }
    restored
        .remove(|request| second.call(&request))
        .expect("remove source");
}

#[test]
#[ignore = "requires explicit local OpenCode server scope, AGENT_KIT_LIVE_BINARY and AGENT_KIT_LIVE_OPENAPI"]
fn isolated_server_session_survives_process_replacement() {
    let binary = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").unwrap());
    let (schema, version) = reference_schema();
    exercise(&binary, None, &schema, version);
}

fn reference_schema() -> (Value, &'static str) {
    let reference = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_OPENAPI").unwrap());
    assert!(reference.is_absolute());
    let bytes = fs::read(reference).unwrap();
    let mut digest = String::new();
    for byte in Sha256::digest(&bytes) {
        write!(digest, "{byte:02x}").unwrap();
    }
    let (version, count) = match digest.as_str() {
        "63b71d6283074cbd3e0340794dff3908da81e5a7212c2bb1a77a61fd6f3831b7" => ("2.6.7", 214),
        "49f93571eb6bb5e4974926a0f9b25da4c1150d37c61c6bbd03a820409abcc7b6" => ("2.7.0", 216),
        _ => panic!("unrecognized API document"),
    };
    let schema = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(Api::discover(&schema).unwrap().operations().count(), count);
    (schema, version)
}

#[path = "accounts.rs"]
mod accounts;

#[path = "server/cross.rs"]
mod cross;
#[path = "server/event_watch.rs"]
mod event_watch;

fn session_routes() -> Value {
    json!({"paths":{
        "/api/location":{"get":{"operationId":"location.get"}},
        "/api/plugin":{"get":{"operationId":"plugin.list",
            "parameters":[{"name":"location","in":"query","schema":{"type":"object"}}],
            "responses":{"200":{"content":{"application/json":{"schema":{"type":"object"}}}}}}},
        "/api/rpc/{rpcID}/{method}":{"post":{"operationId":"rpc.call"}},
        "/api/experimental/browser/tunnel":{"get":{"operationId":"experimental.browser.tunnel"}},
        "/api/info":{"get":{"operationId":"server.info","responses":{"200":{"content":{"application/json":{"schema":{"type":"object"}}}}}}},
        "/api/pair":{"post":{"operationId":"server.pair","responses":{"200":{"content":{"application/json":{"schema":{"type":"object"}}}}}}},
        "/auth/connect/{code}":{"get":{"operationId":"server.connect","parameters":[{"name":"code","in":"path","required":true,"schema":{"type":"string"}}],"responses":{"200":{"content":{"application/json":{"schema":{"type":"object"}}}}}}},
        "/api/session":{"post":{"operationId":"session.create"},
            "get":{"operationId":"session.list",
                "parameters":[{"name":"parentID","in":"query","schema":{"type":"string"}}],
                "responses":{"200":{"content":{"application/json":{"schema":{"type":"object"}}}}}}},
        "/api/session/{sessionID}/prompt":{"post":{"operationId":"session.prompt"}},
        "/api/session/{sessionID}/inbox":{"get":{"operationId":"session.inbox.list"}},
        "/api/session/{sessionID}/interrupt":{"post":{"operationId":"session.interrupt"}},
        "/api/session/{sessionID}":{"get":{"operationId":"session.get"},"delete":{"operationId":"session.remove"}},
        "/api/session/{sessionID}/agent":{"post":{"operationId":"session.switchAgent"}},
        "/api/session/{sessionID}/fork":{"post":{"operationId":"session.fork"}}
    }})
}

#[test]
#[ignore = "requires isolated loopback, native server and the published client"]
fn isolated_client_mcp_registers_calls_and_retires_on_disconnect() {
    socket_client(BrowserClient::Mcp);
}

#[test]
#[ignore = "requires isolated loopback, native server and a disposable local PTY"]
fn isolated_local_terminal_resizes_and_replays_by_cursor() {
    socket_client(BrowserClient::Local);
}

#[test]
#[ignore = "requires isolated loopback, native server, daemon and the published client"]
fn isolated_persistent_terminal_replays_transfers_control_and_exits() {
    socket_client(BrowserClient::Persistent);
}

#[path = "browser.rs"]
mod browser;

#[test]
#[ignore = "requires a standalone server and an isolated private WebSocket"]
fn isolated_browser_attachment_ends_on_socket_close() {
    socket_client(BrowserClient::Desktop);
}

enum BrowserClient {
    Desktop,
    Mcp,
    Local,
    Persistent,
}

fn socket_client(case: BrowserClient) {
    use canonic_agent_kit::sessions::NativeProcess;
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let approved = |name: &str| {
        let path = PathBuf::from(std::env::var_os(name).unwrap());
        assert!(path.is_absolute());
        let path = path.canonicalize().unwrap();
        assert!(!path.starts_with(&home));
        path
    };
    let program = approved("AGENT_KIT_LIVE_BINARY");
    let runtime = approved("AGENT_KIT_LIVE_RUNTIME");
    let module = approved(match case {
        BrowserClient::Desktop => "AGENT_KIT_LIVE_BROWSER_SOCKET",
        BrowserClient::Mcp => "AGENT_KIT_LIVE_CLIENT_MCP",
        BrowserClient::Local => "AGENT_KIT_LIVE_LOCAL_PTY",
        BrowserClient::Persistent => "AGENT_KIT_LIVE_PERSISTENT",
    });
    let daemon = matches!(case, BrowserClient::Persistent);
    let private = if daemon {
        // Leave room for the daemon UUID in the Unix socket path.
        tempfile::tempdir_in("/private/tmp").unwrap()
    } else {
        tempfile::tempdir().unwrap()
    };
    let root = private.path().canonicalize().unwrap();
    assert!(!root.starts_with(&home));
    let project = root.join("project one");
    fs::create_dir(&project).unwrap();
    let routes = session_routes();
    let api = Api::discover(&routes).unwrap();
    let network = if daemon {
        Network::PrivateDaemon
    } else {
        Network::Offline
    };
    let mut command = confined(&root, &project, &program, &home, network);
    if daemon {
        use std::os::unix::fs::DirBuilderExt;
        let sockets = root.join("s");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(sockets.join("opencode/pty"))
            .unwrap();
        command
            .env("OPENCODE_PTY_BIN", approved("AGENT_KIT_LIVE_PTY"))
            .env("XDG_STATE_HOME", &sockets)
            .env("OPENCODE_PTY_SOCKET_DIR", &sockets);
    }
    if matches!(case, BrowserClient::Mcp) {
        command.env(
            "OPENCODE_CONFIG_CONTENT",
            json!({"experimental":{"mcp_apps":true}}).to_string(),
        );
    }
    if matches!(case, BrowserClient::Desktop) {
        command.env(
            "OPENCODE_CONFIG_CONTENT",
            json!({"experimental":{"browser_stream_tunnel":true}}).to_string(),
        );
    }
    let server = Server::start(command, &api, "2.7.0");
    let mut options = json!({"location":{"directory":project}});
    if matches!(case, BrowserClient::Mcp) {
        options["permissions"] =
            json!([{"action":"fixture_lookup","resource":"*","effect":"allow"}]);
    }
    let session = (!matches!(case, BrowserClient::Local))
        .then(|| api.create_session(options, |r| server.call(&r)).unwrap());
    let mut client = confined(&root, &project, &runtime, &home, Network::ClientLoopback);
    client.arg(module);
    if matches!(case, BrowserClient::Desktop) {
        let desktop = session.unwrap();
        browser::compare(&server, &api, desktop.id(), &project, client);
        desktop.remove(|r| server.call(&r)).unwrap();
        return;
    }
    assert!(owns(server.process.0.id(), &server.peer.url));
    let input = serde_json::to_vec(&json!({
        "origin":server.peer.url.origin().ascii_serialization(),
        "directory":project,
        "sessionID":session.as_ref().map(canonic_agent_kit::opencode::api::session::Session::id),
        "authorization":server.peer.password.authorization()
    }))
    .unwrap();
    let (status, output) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            NativeProcess::spawn(client.into())
                .unwrap()
                .capture(input, super::prompt::limits())
                .await
                .unwrap()
        });
    let stage = std::str::from_utf8(&output).unwrap_or_default().trim();
    if !status.success() || stage != "complete" {
        let reason = match stage {
            "input" | "issuance" | "discovery" | "tool" | "refusal" | "disconnect" | "takeover"
            | "checkpoint" | "keepalive" | "create" | "attach" | "resize" | "write" | "replay"
            | "exit" | "cleanup" => stage,
            _ => "client",
        };
        panic!("socket {reason} failed");
    }
    if let Some(session) = session {
        session.remove(|r| server.call(&r)).unwrap();
    }
}

#[test]
#[ignore = "requires a standalone OpenCode 2.7.0 binary and isolated loopback"]
fn isolated_server_with_local_session_routes() {
    let binary = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").unwrap());
    exercise(&binary, None, &session_routes(), "2.7.0");
}

#[test]
fn disposable_peer_checks_real_loopback_authentication_and_recovery() {
    let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("node"))
        .find(|candidate| candidate.is_absolute() && candidate.is_file())
        .unwrap();
    exercise(
        &node,
        Some(include_str!("../fixtures/opencode-server.mjs")),
        &session_routes(),
        "fixture",
    );
}
