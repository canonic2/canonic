//! Native two-successor and failure fixtures, using only a RAM credential vault.
mod boundaries;
mod historical;
mod resources;
#[cfg(windows)]
mod windows_store;
use super::*;
use canonic_supervisor_kit::{
    client,
    core::{Admission, Explicit},
    endpoint::{Lease, Root},
    protocol::{Control, Identity, ProductError, Request},
    server::{self, Handler},
};
use std::sync::{Arc, Mutex};

pub(crate) struct Vault {
    pub(super) nonce: String,
    store: Arc<Store>,
    gate: Admission,
    task: Option<thread::JoinHandle<()>>,
}
struct Store {
    nonce: String,
    entries: Mutex<std::collections::HashMap<String, zeroize::Zeroizing<String>>>,
    reads: Mutex<ReadLatency>,
}
#[derive(Default)]
struct ReadLatency {
    remaining: usize,
    delay: Duration,
    completed: usize,
}
impl Handler for Store {
    fn call(&self, r: &Request, _: &server::Context<'_>) -> Result<Value, ProductError> {
        if r.payload["nonce"] != self.nonce {
            return Err(ProductError(json!({"error":"Invalid fixture authority"})));
        }
        let op = &r.payload["operation"];
        let id = op["id"].as_str().expect("fixture call");
        if op["op"] == "read" {
            let delay = {
                let mut reads = self.reads.lock().expect("fixture call");
                if reads.remaining == 0 {
                    Duration::ZERO
                } else {
                    reads.remaining -= 1;
                    reads.delay
                }
            };
            // Model credential-provider latency, not a synchronization barrier.
            thread::sleep(delay);
            self.reads.lock().expect("fixture call").completed += 1;
        }
        let mut entries = self.entries.lock().expect("fixture call");
        let result = match op["op"].as_str().expect("fixture call") {
            "read" => entries.get(id).map_or(Value::Null, |entry| {
                serde_json::from_str(entry).expect("fixture call")
            }),
            "write" => {
                entries.insert(id.into(), zeroize::Zeroizing::new(op["secret"].to_string()));
                Value::Null
            }
            "delete" => {
                entries.remove(id);
                Value::Null
            }
            _ => return Err(ProductError(json!({"error":"Invalid fixture operation"}))),
        };
        Ok(json!({"nonce":self.nonce,"result":result}))
    }
}
impl Vault {
    pub(super) fn start(h: &Harness) -> Self {
        Self::for_user_dir(&h.user_dir())
    }

    pub(crate) fn for_user_dir(directory: &std::path::Path) -> Self {
        let run = Root::explicit(directory.join("run")).expect("fixture start");
        run.prepare().expect("fixture start");
        let root = Root::explicit(directory.join("run/v")).expect("fixture start");
        root.prepare().expect("fixture start");
        let nonce = format!("vault-{}", free_port());
        let lease = Lease::acquire(&root, Duration::ZERO).expect("fixture start");
        let gate = Admission::new();
        let serving = gate.clone();
        let service = Arc::new(Store {
            nonce: nonce.clone(),
            entries: Mutex::default(),
            reads: Mutex::default(),
        });
        let store = service.clone();
        let task = thread::spawn(move || {
            server::serve(
                lease,
                Identity::new("fixture".into(), 1, vec!["hub-auth-fixture-v1".into()])
                    .expect("fixture start"),
                serving,
                service,
                &Explicit,
                server::Options::default(),
            )
            .expect("fixture start");
        });
        let until = Instant::now() + WAIT;
        while client::connect(&root, None, &client::Options::default()).is_err() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(10));
        }
        Self {
            nonce,
            store,
            gate,
            task: Some(task),
        }
    }

    pub(crate) fn configure(&self, command: &mut Command) {
        command.env(
            "HUB_TEST_CREDENTIAL_STORE",
            format!("fixture:{}", self.nonce),
        );
    }
}
impl Drop for Vault {
    fn drop(&mut self) {
        let _ = self.gate.drain();
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

fn control(h: &Harness, identity: &Identity, action: &str, args: Value) -> Value {
    let reply = control_reply(h, identity, action, args).expect("fixture control");
    assert!(reply.code.is_none(), "{reply:?}");
    reply.data
}
fn control_reply(
    h: &Harness,
    identity: &Identity,
    action: &str,
    args: Value,
) -> canonic_supervisor_kit::Result<canonic_supervisor_kit::protocol::Reply> {
    let root = Root::explicit(h.user_dir().join("run")).expect("fixture control reply");
    client::control(
        &root,
        &Control {
            control_version: 1,
            request_id: format!("fixture-{}", free_port()),
            requires: vec!["hub-auth-handover-v1".into()],
            manager_id: Some(identity.manager_id.clone()),
            action: action.into(),
            arguments: args,
        },
        &client::Options::default(),
    )
}
fn identity(h: &Harness) -> Identity {
    client::connect(
        &Root::explicit(h.user_dir().join("run")).expect("fixture identity"),
        None,
        &client::Options::default(),
    )
    .expect("fixture identity")
}
fn version(binary: &std::path::Path) -> String {
    let output = Command::new(binary)
        .arg("--version")
        .output()
        .expect("fixture version");
    assert!(output.status.success());
    String::from_utf8(output.stdout)
        .expect("fixture version")
        .split_whitespace()
        .last()
        .expect("fixture version")
        .into()
}

fn binaries() -> Vec<PathBuf> {
    serde_json::from_str(&std::env::var("HUB_TEST_AUTH_BINARIES").expect("fixture binaries"))
        .expect("fixture binaries")
}
fn fixture() -> Harness {
    let mut h = Harness::new();
    h.executable.clone_from(&binaries()[0]);
    h.vault = Some(Vault::start(&h));
    h.headers();
    h
}

#[cfg(target_os = "macos")]
pub(super) fn configure_session_handover(h: &mut Harness) {
    h.executable.clone_from(&binaries()[0]);
    h.vault = Some(Vault::start(h));
}

#[cfg(target_os = "macos")]
pub(super) fn replace_session_manager(h: &mut Harness) {
    for (n, binary) in binaries().iter().enumerate().skip(1) {
        let source = identity(h);
        let id = format!("session-domain-{n}");
        control(
            h,
            &source,
            "auth_handover_prepare",
            selection_for(h, &id, binary),
        );
        let successor = wait_successor(h, &source);
        assert_eq!(successor.build, version(binary));
    }
    // Keep the project-facing client on its original image; replacement of the
    // per-user authority must not select or replace the project manager.
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "native workspace/auth ownership fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_survive_originating_workspace_closure() {
    super::credential_session_survives_closure(true);
}
fn selection(h: &Harness, id: &str) -> Value {
    let source = identity(h);
    let status = control(h, &source, "auth_handover_status", Value::Null);
    let binary = &binaries()[1];
    json!({"id":id,"revision":status["revision"],"candidate":binary.canonicalize().expect("fixture selection"),"build":version(binary),"fingerprint":status["fingerprint"]})
}
fn private(path: &std::path::Path, value: &Value) {
    let temporary = path.with_extension("fixture.tmp");
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&temporary)
        .expect("fixture private")
        .write_all(value.to_string().as_bytes())
        .expect("fixture private");
    fs::rename(temporary, path).expect("fixture private");
}
fn checkpoint(h: &Harness, id: &str, stage: &str, action: &str) {
    private(
        &h.user_dir().join("run/auth-fault.json"),
        &json!({"id":id,"stage":stage,"action":action}),
    );
}
fn wait_checkpoint(h: &Harness, id: &str, stage: &str) -> u32 {
    let until = Instant::now() + WAIT;
    loop {
        if let Ok(bytes) = fs::read(h.user_dir().join("run/auth-checkpoint.json"))
            && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
            && value["id"] == id
            && value["stage"] == stage
        {
            return value["pid"]
                .as_u64()
                .expect("fixture wait checkpoint")
                .try_into()
                .expect("fixture wait checkpoint");
        }
        assert!(
            Instant::now() < until,
            "Checkpoint was not reached: {}",
            h.stored_text()
        );
        thread::sleep(Duration::from_millis(20));
    }
}
fn wait_successor(h: &Harness, source: &Identity) -> Identity {
    let until = Instant::now() + WAIT;
    loop {
        if let Ok(current) = client::connect(
            &Root::explicit(h.user_dir().join("run")).expect("fixture wait successor"),
            None,
            &client::Options::default(),
        ) && current.manager_id != source.manager_id
        {
            return current;
        }
        assert!(
            Instant::now() < until,
            "Successor did not activate: {}",
            h.stored_text()
        );
        thread::sleep(Duration::from_millis(20));
    }
}
fn kill(pid: u32) {
    #[cfg(unix)]
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid.try_into().expect("fixture kill")),
        nix::sys::signal::Signal::SIGKILL,
    )
    .expect("fixture kill");
    #[cfg(windows)]
    assert!(
        Command::new(
            PathBuf::from(std::env::var_os("SystemRoot").expect("fixture kill"))
                .join("System32/taskkill.exe")
        )
        .args(["/PID", &pid.to_string(), "/F"])
        .status()
        .expect("fixture kill")
        .success()
    );
}

struct Stream(std::io::BufReader<TcpStream>);
impl Stream {
    fn open(h: &Harness, token: &str, session: &str) -> Self {
        Self::request(h, token, session, "GET", b"")
    }
    fn request(h: &Harness, token: &str, session: &str, method: &str, body: &[u8]) -> Self {
        use std::io::BufRead;
        let mut connection = TcpStream::connect(("127.0.0.1", h.port)).expect("fixture request");
        connection
            .set_read_timeout(Some(WAIT))
            .expect("fixture request");
        write!(connection,"{method} {} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nMcp-Session-Id: {session}\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAccept: text/event-stream\r\n\r\n",h.path(),h.host(),body.len()).expect("fixture request");
        connection.write_all(body).expect("fixture request");
        let mut reader = std::io::BufReader::new(connection);
        let mut status = String::new();
        reader.read_line(&mut status).expect("fixture request");
        assert!(status.starts_with("HTTP/1.1 200"), "{status}");
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).expect("fixture request");
            if header == "\r\n" {
                break;
            }
            assert_ne!(header, "");
        }
        let mut stream = Self(reader);
        assert!(stream.next().contains("notifications/message"));
        stream
    }
    fn next(&mut self) -> String {
        use std::io::BufRead;
        let mut size = String::new();
        self.0.read_line(&mut size).expect("fixture next");
        let size = usize::from_str_radix(size.trim(), 16).expect("fixture next");
        assert!(size > 0);
        let mut bytes = vec![0; size];
        self.0.read_exact(&mut bytes).expect("fixture next");
        self.0.read_exact(&mut [0; 2]).expect("fixture next");
        String::from_utf8(bytes).expect("fixture next")
    }
}

fn transport_status(h: &Harness, owner: &Identity) -> Value {
    let ticket: Value = serde_json::from_slice(
        &fs::read(h.user_dir().join("run/auth-handover.json")).expect("fixture transport status"),
    )
    .expect("fixture transport status");
    let reply = client::control(
        &Root::explicit(h.user_dir().join("run/t")).expect("fixture transport status"),
        &Control {
            control_version: 1,
            request_id: "fixture-transport-status".into(),
            requires: vec!["hub-auth-transport-v1".into()],
            manager_id: Some(
                ticket["transport"]["identity"]["manager_id"]
                    .as_str()
                    .expect("fixture transport status")
                    .into(),
            ),
            action: "auth_transport".into(),
            arguments: json!({"owner":owner.manager_id,"nonce":ticket["transport"]["nonce"],"operation":{"op":"status"}}),
        },
        &client::Options::default(),
    )
    .expect("fixture transport status");
    assert!(reply.code.is_none());
    reply.data
}

#[test]
#[ignore = "native dispatch barrier through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_pause_new_credential_dispatch_until_adoption() {
    let h = fixture();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let _stream = Stream::open(&h, &tokens.access, &session);
    let source = identity(&h);
    let id = "credential-dispatch-barrier";
    checkpoint(&h, id, "prepared", "pause");
    control(&h, &source, "auth_handover_prepare", selection(&h, id));
    let _ = wait_checkpoint(&h, id, "prepared");
    let before = h.mcp.seen().len();
    thread::scope(|scope| {
        let (sent, received) = std::sync::mpsc::channel();
        let harness = &h;
        let access = &tokens.access;
        let session = &session;
        scope.spawn(move || {
            let response = harness.echo(access, session, "queued for the successor");
            sent.send(response).unwrap();
        });
        let until = Instant::now() + WAIT;
        while transport_status(&h, &source)["active"].as_u64().unwrap() < 2 {
            if let Ok(response) = received.try_recv() {
                panic!(
                    "Credential request completed before adoption: {}",
                    response.status
                );
            }
            assert!(
                Instant::now() < until,
                "The queued HTTP request was not accepted"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            received.recv_timeout(Duration::from_millis(200)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
        let _ = wait_successor(&h, &source);
        let response = received.recv_timeout(WAIT).unwrap();
        assert_eq!(response.status, 200, "{}", response.text());
    });
    assert_eq!(h.mcp.seen().len(), before + 1);
    assert_eq!(h.auth.authorize_count(), 1);
    assert_eq!(h.auth.reused_refresh_tokens(), 0);
}

#[test]
#[ignore = "build three independent identities through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_keep_one_transport_and_existing_grants() {
    continuity(false);
}

#[test]
#[ignore = "native skipped upgrade through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_skip_intermediate_release_without_reinitializing() {
    continuity(true);
}

fn continuity_successor(h: &Harness, predecessor: &Identity) -> Identity {
    let until = Instant::now() + Duration::from_secs(40);
    loop {
        if let Ok(current) = client::connect(
            &Root::explicit(h.user_dir().join("run")).expect("fixture continuity"),
            None,
            &client::Options::default(),
        ) {
            if current.manager_id != predecessor.manager_id {
                break current;
            }
            match control_reply(h, &current, "auth_handover_status", Value::Null) {
                Ok(reply)
                    if reply.code == Some(canonic_supervisor_kit::protocol::Code::StaleManager)
                        || reply.code == Some(canonic_supervisor_kit::protocol::Code::Product)
                            && reply.data["code"] == "stale_manager" => {}
                Ok(reply) => {
                    assert!(reply.code.is_none(), "{reply:?}");
                    let state = reply.data;
                    let latest = state["attempts"]
                        .as_array()
                        .expect("fixture continuity")
                        .last()
                        .expect("fixture continuity");
                    assert_ne!(latest["phase"], "deferred", "{state}");
                }
                Err(
                    canonic_supervisor_kit::Error::Absent
                    | canonic_supervisor_kit::Error::Starting
                    | canonic_supervisor_kit::Error::Draining
                    | canonic_supervisor_kit::Error::OutcomeUnknown(_),
                ) => {}
                Err(error) => panic!("Auth handover inspection failed: {error}"),
            }
        }
        assert!(
            Instant::now() < until,
            "Auth manager did not activate: {}",
            h.stored_text()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn continuity(skip_intermediate: bool) {
    let binaries: Vec<PathBuf> =
        serde_json::from_str(&std::env::var("HUB_TEST_AUTH_BINARIES").expect("fixture continuity"))
            .expect("fixture continuity");
    let mut h = Harness::new();
    h.executable.clone_from(&binaries[0]);
    h.vault = Some(Vault::start(&h));
    h.headers();
    let (client, mut tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let mut stream = Stream::open(&h, &tokens.access, &session);
    let transport_root = Root::explicit(h.user_dir().join("run/t")).expect("fixture continuity");
    let transport = client::connect(&transport_root, None, &client::Options::default())
        .expect("fixture continuity");
    let mut predecessor = identity(&h);
    for (index, binary) in binaries.iter().enumerate().skip(1) {
        if skip_intermediate && index == 1 {
            continue;
        }
        let waiting_client = h.register();
        let code = h.authorize(&waiting_client, "retained-code").location();
        let status = control(&h, &predecessor, "auth_handover_status", Value::Null);
        let id = format!("native-{index}");
        let prepared = control(
            &h,
            &predecessor,
            "auth_handover_prepare",
            json!({"id":id,"revision":status["revision"],"candidate":binary.canonicalize().expect("fixture continuity"),"build":version(binary),"fingerprint":status["fingerprint"]}),
        );
        assert_eq!(prepared["id"], id);
        let successor = continuity_successor(&h, &predecessor);
        assert_eq!(successor.build, version(binary));
        let _ = Harness::tokens(&h.exchange(&waiting_client, &code, "retained-code", VERIFIER));
        assert_eq!(
            h.exchange(&waiting_client, &code, "retained-code", VERIFIER)
                .status,
            400
        );
        let event = format!("after succession {index}");
        h.mcp.notify(&event);
        assert!(stream.next().contains(&event));
        assert_eq!(
            client::connect(&transport_root, None, &client::Options::default())
                .expect("fixture continuity")
                .manager_id,
            transport.manager_id
        );
        assert_eq!(
            h.echo(&tokens.access, &session, "after manager replacement")
                .status,
            200
        );
        assert_eq!(h.auth.authorize_count(), 1);
        assert_eq!(h.mcp.initializations(), 1);
        h.auth.expire_access_tokens();
        assert_eq!(
            h.echo(&tokens.access, &session, "refresh after replacement")
                .status,
            200
        );
        assert_eq!(h.auth.reused_refresh_tokens(), 0);
        tokens = Harness::tokens(&h.post_form(
            "/token",
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &client),
                ("refresh_token", &tokens.refresh),
            ],
        ));
        predecessor = successor;
        h.executable.clone_from(binary);
    }
    assert!(!h.stored_text().contains(ACCESS_PREFIX));
    assert!(!h.stored_text().contains(REFRESH_PREFIX));
}

#[test]
#[ignore = "native fault fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_reconcile_source_death_after_commit() {
    for stage in ["committed", "writers_released"] {
        let h = fixture();
        let (_, tokens) = h.first_login();
        let session = h.initialize(&tokens.access);
        let mut stream = Stream::open(&h, &tokens.access, &session);
        let source = identity(&h);
        let id = format!("source-{stage}");
        checkpoint(&h, &id, stage, "pause");
        control(&h, &source, "auth_handover_prepare", selection(&h, &id));
        let pid = wait_checkpoint(&h, &id, stage);
        assert_eq!(h.status()["pid"], pid);
        kill(pid);
        fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
        let _successor = wait_successor(&h, &source);
        h.mcp.notify(stage);
        assert!(stream.next().contains(stage));
        assert_eq!(
            h.echo(&tokens.access, &session, "source died after commit")
                .status,
            200
        );
        assert_eq!(h.auth.authorize_count(), 1);
        assert_eq!(h.auth.reused_refresh_tokens(), 0);
    }
}

#[test]
#[ignore = "native fault fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_reconcile_ambiguous_publication() {
    for stage in [
        "publication_renamed",
        "publication_directory_syncing",
        "publication_directory_synced",
    ] {
        let h = fixture();
        let (_, tokens) = h.first_login();
        let session = h.initialize(&tokens.access);
        let source = identity(&h);
        let id = format!("uncertain-{stage}");
        checkpoint(&h, &id, stage, "fail");
        control(&h, &source, "auth_handover_prepare", selection(&h, &id));
        let _successor = wait_successor(&h, &source);
        assert_eq!(
            h.echo(
                &tokens.access,
                &session,
                "committed despite lost publication result"
            )
            .status,
            200
        );
        let record: Value =
            serde_json::from_slice(&fs::read(h.user_dir().join("run/auth-handover.json")).unwrap())
                .unwrap();
        assert_eq!(record["phase"], "active");
    }
}

#[test]
#[ignore = "native fault fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_defer_consent_and_resume_before_fence() {
    let h = fixture();
    let client = h.register();
    let redirect = h.authorize(&client, "pending").location();
    let source = identity(&h);
    let id = "pending-consent";
    control(&h, &source, "auth_handover_prepare", selection(&h, id));
    let until = Instant::now() + WAIT;
    loop {
        let status = control(&h, &source, "auth_handover_status", Value::Null);
        if status["attempts"].as_array().unwrap().last().unwrap()["phase"] == "deferred" {
            break;
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(identity(&h).manager_id, source.manager_id);
    let callback = h.consent(&redirect);
    let tokens = Harness::tokens(&h.exchange(&client, &callback, "pending", VERIFIER));
    h.initialize(&tokens.access);
    assert_eq!(h.auth.authorize_count(), 1);
}

#[test]
#[ignore = "native fault fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_pre_fence_failure_preserves_source() {
    for stage in ["prepared", "exported"] {
        let h = fixture();
        let (_, tokens) = h.first_login();
        let session = h.initialize(&tokens.access);
        let source = identity(&h);
        let id = format!("abort-{stage}");
        checkpoint(&h, &id, stage, "fail");
        control(&h, &source, "auth_handover_prepare", selection(&h, &id));
        let until = Instant::now() + WAIT;
        loop {
            let status = control(&h, &source, "auth_handover_status", Value::Null);
            let latest = status["attempts"].as_array().unwrap().last().unwrap();
            if latest["phase"] == "deferred" {
                assert!(
                    latest["reason"]
                        .as_str()
                        .unwrap()
                        .contains("Injected auth checkpoint failure"),
                    "Preparation refused before reaching the selected fault: {status}"
                );
                break;
            }
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(identity(&h).manager_id, source.manager_id);
        assert_eq!(
            h.echo(&tokens.access, &session, "aborted transfer").status,
            200
        );
    }
}

fn wait_unleased(h: &Harness, suffix: &str, until: Instant) {
    let root = Root::explicit(h.user_dir().join(suffix)).expect("fixture wait unleased");
    while root.leased().expect("fixture wait unleased") {
        assert!(Instant::now() < until, "Owned {suffix} did not settle");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "native resource-owner loss through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_transport_loss_closes_streams_and_settles_authority() {
    for stage in ["serving", "exported", "committed"] {
        transport_loss(stage);
    }
}

fn transport_loss(stage: &str) {
    let h = fixture();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let mut stream = Stream::open(&h, &tokens.access, &session);
    let source = identity(&h);
    let id = format!("transport-{stage}");
    if stage != "serving" {
        checkpoint(&h, &id, stage, "pause");
        control(&h, &source, "auth_handover_prepare", selection(&h, &id));
        let _ = wait_checkpoint(&h, &id, stage);
    }
    let root = Root::explicit(h.user_dir().join("run/t")).expect("fixture transport loss");
    let peer = canonic_supervisor_kit::endpoint::connect(&root, true, WAIT)
        .expect("fixture transport loss");
    let pid = canonic_supervisor_kit::endpoint::peer_pid(&peer).expect("fixture transport loss");
    kill(pid);
    drop(peer);
    if stage != "serving" {
        fs::remove_file(h.user_dir().join("run/auth-fault.json")).expect("fixture transport loss");
    }
    stream
        .0
        .get_mut()
        .set_read_timeout(Some(WAIT))
        .expect("fixture transport loss");
    let closed = stream.0.read(&mut [0]);
    assert!(
        matches!(closed, Ok(0))
            || closed.as_ref().is_err_and(|error| {
                matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                )
            }),
        "Transport loss did not close the downstream stream: {closed:?}"
    );
    let until = Instant::now() + Duration::from_secs(40);
    for suffix in ["run", "run/w", "run/c", "run/t"] {
        wait_unleased(&h, suffix, until);
    }
    assert_eq!(h.auth.authorize_count(), 1);
    assert_eq!(h.auth.reused_refresh_tokens(), 0);
}

#[test]
#[ignore = "native resource-owner loss through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_transport_loss_while_prepared_settles_authority() {
    transport_loss("prepared");
}

#[test]
#[ignore = "native resource-owner loss through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_transport_loss_while_fenced_settles_authority() {
    transport_loss("fenced");
}

#[test]
#[ignore = "native resource-owner loss through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_transport_loss_after_writer_release_settles_authority() {
    transport_loss("writers_released");
}

#[test]
#[ignore = "native resource-owner loss through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_transport_loss_at_successor_lease_settles_authority() {
    transport_loss("successor_lease");
}

#[test]
#[ignore = "native resource-owner loss through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_transport_loss_at_partial_adoption_settles_authority() {
    transport_loss("partial_adoption");
}

#[test]
#[ignore = "native fault fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_cold_recovery_uses_remaining_helper_budget() {
    cold_recovery_with_store_latency(3, true);
}

#[test]
#[ignore = "native fault fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_cold_recovery_keeps_original_helper_deadline() {
    cold_recovery_with_store_latency(6, false);
}

fn stop_source_for_cold_recovery(h: &Harness) {
    let source = identity(h);
    let id = "cold-store-latency";
    checkpoint(h, id, "fenced", "pause");
    control(h, &source, "auth_handover_prepare", selection(h, id));
    kill(wait_checkpoint(h, id, "fenced"));
    fs::remove_file(h.user_dir().join("run/auth-fault.json"))
        .expect("fixture cold recovery with store latency");
    let until = Instant::now() + Duration::from_secs(40);
    for suffix in ["run", "run/w", "run/c", "run/t"] {
        wait_unleased(h, suffix, until);
    }
}

fn cold_recovery_with_store_latency(sessions: usize, succeeds: bool) {
    let mut h = fixture();
    for n in 0..sessions {
        h.query = format!("?tenant=cold-{n}");
        h.first_login();
    }
    stop_source_for_cold_recovery(&h);
    // Exercise today's helper and cold manager, independently of the source images.
    h.executable = hub_command();
    h.trace = Some(h.dir.join("cold-start-trace.jsonl"));
    let store = &h
        .vault
        .as_ref()
        .expect("fixture cold recovery with store latency")
        .store;
    assert_eq!(
        store
            .entries
            .lock()
            .expect("fixture cold recovery with store latency")
            .len(),
        sessions
    );
    *store
        .reads
        .lock()
        .expect("fixture cold recovery with store latency") = ReadLatency {
        remaining: sessions,
        delay: Duration::from_millis(1900),
        completed: 0,
    };
    let began = Instant::now();
    let output = h.hub_command(&["mcp", "auth", "headers"]);
    let elapsed = began.elapsed();
    let completed = store
        .reads
        .lock()
        .expect("fixture cold recovery with store latency")
        .completed;
    assert_eq!(
        output.status.success(),
        succeeds,
        "elapsed={elapsed:?}, completed credential reads={completed}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if succeeds {
        assert_eq!(output.stdout, b"{}\n");
        assert_eq!(completed, sessions);
        assert!(elapsed >= Duration::from_millis(5700));
        assert!(elapsed < Duration::from_secs(10));
        assert_eq!(h.auth.authorize_count(), sessions);
        assert_eq!(h.auth.reused_refresh_tokens(), 0);
        h.stop_manager()
            .expect("fixture cold recovery with store latency");
        wait_credential_load_trace(&h);
    } else {
        let reports = fs::read_to_string(
            h.trace
                .as_ref()
                .expect("fixture cold recovery with store latency"),
        )
        .unwrap_or_default();
        eprintln!("cold headers elapsed={elapsed:?}; startup trace: {reports}");
        assert!(elapsed >= Duration::from_secs(9), "{elapsed:?}");
        assert!(elapsed < Duration::from_secs(11), "{elapsed:?}");
        assert!(completed < sessions);
        assert!(String::from_utf8_lossy(&output.stderr).contains("did not become ready"));
    }
}

fn wait_credential_load_trace(h: &Harness) {
    let until = Instant::now() + WAIT;
    loop {
        let reports = fs::read_to_string(
            h.trace
                .as_ref()
                .expect("fixture cold recovery with store latency"),
        )
        .unwrap_or_default();
        let measured = reports
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|report| {
                report["phases"]
                    .as_array()
                    .expect("fixture cold recovery with store latency")
                    .iter()
                    .any(|phase| {
                        phase["phase"]
                            .as_str()
                            .expect("fixture cold recovery with store latency")
                            .contains("auth.startup.sessions")
                            && phase["calls"] == 1
                            && phase["us"]
                                .as_u64()
                                .expect("fixture cold recovery with store latency")
                                >= 5_700_000
                    })
            });
        if measured {
            break;
        }
        assert!(
            Instant::now() < until,
            "missing credential-load timing in startup trace"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "native fault fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_source_loss_before_commit_cleans_resources() {
    for stage in ["prepared", "exported", "fenced"] {
        let h = fixture();
        let (_, tokens) = h.first_login();
        let session = h.initialize(&tokens.access);
        let source = identity(&h);
        let id = format!("lost-{stage}");
        checkpoint(&h, &id, stage, "pause");
        control(&h, &source, "auth_handover_prepare", selection(&h, &id));
        let pid = wait_checkpoint(&h, &id, stage);
        assert_eq!(h.status()["pid"], pid);
        kill(pid);
        fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
        let until = Instant::now() + Duration::from_secs(40);
        for suffix in ["run", "run/w", "run/c", "run/t"] {
            wait_unleased(&h, suffix, until);
        }
        h.headers();
        assert_eq!(
            h.echo(&tokens.access, &session, "cold recovery").status,
            200
        );
        assert_eq!(h.auth.authorize_count(), 1);
        assert_eq!(h.auth.reused_refresh_tokens(), 0);
    }
}

#[test]
#[ignore = "native fault fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_successor_loss_respects_commit_deadline() {
    for stage in ["committed", "successor_lease", "partial_adoption"] {
        let mut h = fixture();
        let (_, tokens) = h.first_login();
        let session = h.initialize(&tokens.access);
        let source = identity(&h);
        let id = format!("candidate-{stage}");
        let initial = if stage == "committed" {
            "prepared"
        } else {
            stage
        };
        checkpoint(&h, &id, initial, "pause");
        control(&h, &source, "auth_handover_prepare", selection(&h, &id));
        let mut pid = wait_checkpoint(&h, &id, initial);
        if stage == "committed" {
            let candidate = Root::explicit(h.user_dir().join("run/c")).unwrap();
            let wire = canonic_supervisor_kit::endpoint::connect(&candidate, true, WAIT).unwrap();
            pid = canonic_supervisor_kit::endpoint::peer_pid(&wire).unwrap();
            drop(wire);
            checkpoint(&h, &id, stage, "pause");
            wait_checkpoint(&h, &id, stage);
        }
        kill(pid);
        fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
        wait_unleased(&h, "run", Instant::now() + WAIT);
        let refused = h.hub_command(&["mcp", "auth", "headers"]);
        assert!(
            !refused.status.success(),
            "An unrelated activation crossed the committed barrier"
        );
        let record: Value =
            serde_json::from_slice(&fs::read(h.user_dir().join("run/auth-handover.json")).unwrap())
                .unwrap();
        assert_eq!(record["phase"], "committed");
        let expires = record["expires"].as_u64().unwrap();
        let until = Instant::now() + Duration::from_secs(40);
        while std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            <= expires
        {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(50));
        }
        wait_unleased(&h, "run/t", until);
        h.executable = binaries()[1].clone();
        h.headers();
        assert_eq!(
            h.echo(&tokens.access, &session, "recovered after lost candidate")
                .status,
            200
        );
        assert_eq!(h.auth.authorize_count(), 1);
        assert_eq!(h.auth.reused_refresh_tokens(), 0);
    }
}

#[test]
#[ignore = "native automatic-selection fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_concurrent_helpers_keep_streams_and_deadlines() {
    let mut h = fixture();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let mut stream = Stream::open(&h, &tokens.access, &session);
    let transport = client::connect(
        &Root::explicit(h.user_dir().join("run/t")).unwrap(),
        None,
        &client::Options::default(),
    )
    .unwrap();
    for binary in binaries().iter().skip(1) {
        let source = identity(&h);
        h.executable = binary.clone();
        let started = Instant::now();
        let children: Vec<_> = (0..5)
            .map(|_| {
                let mut command = Command::new(binary);
                h.configure(&mut command);
                command
                    .args(["mcp", "auth", "headers"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in children {
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stdout, b"{}\n");
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "Helpers exceeded their original deadline"
        );
        let until = Instant::now() + WAIT;
        loop {
            let response = h.echo(&tokens.access, &session, "request during replacement");
            assert_eq!(
                response.status,
                200,
                "Request failed during handover: {}",
                response.text()
            );
            if let Ok(current) = client::connect(
                &Root::explicit(h.user_dir().join("run")).unwrap(),
                None,
                &client::Options::default(),
            ) && current.manager_id != source.manager_id
            {
                break;
            }
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(20));
        }
        h.mcp.notify("automatic replacement");
        assert!(stream.next().contains("automatic replacement"));
        assert_eq!(
            client::connect(
                &Root::explicit(h.user_dir().join("run/t")).unwrap(),
                None,
                &client::Options::default()
            )
            .unwrap()
            .manager_id,
            transport.manager_id
        );
        assert_eq!(h.auth.authorize_count(), 1);
    }
}

#[test]
#[ignore = "native ambiguous-effect fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_lost_credential_replies_are_not_replayed() {
    let h = fixture();
    let (client, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let owner = identity(&h);
    checkpoint(&h, &owner.manager_id, "remote_refresh_reply", "fail");
    h.auth.expire_access_tokens();
    assert_eq!(
        h.echo(&tokens.access, &session, "unknown refresh reply")
            .status,
        503
    );
    assert_eq!(h.auth.refresh_count(), 1);
    assert_eq!(h.auth.reused_refresh_tokens(), 0);
    assert_eq!(
        h.echo(&tokens.access, &session, "uses committed replacement")
            .status,
        200
    );
    assert_eq!(h.auth.refresh_count(), 1);
    checkpoint(&h, &owner.manager_id, "local_refresh_reply", "fail");
    let refresh = h.post_form(
        "/token",
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &client),
            ("refresh_token", &tokens.refresh),
        ],
    );
    assert_eq!(
        refresh.status, 503,
        "An ambiguous local rotation must not be retried"
    );
    assert_eq!(
        h.post_form(
            "/token",
            &[
                ("grant_type", "refresh_token"),
                ("client_id", &client),
                ("refresh_token", &tokens.refresh)
            ]
        )
        .status,
        400
    );
    assert_eq!(identity(&h).manager_id, owner.manager_id);
    assert!(!h.stored_text().contains(ACCESS_PREFIX));
    assert!(!h.stored_text().contains(REFRESH_PREFIX));
}

#[test]
#[ignore = "native disposable credentials through scripts/check-auth-handover.mjs --store"]
fn auth_handover_native_store_independent_releases_preserve_login_and_exclusive_logout() {
    let binaries = binaries();
    let mut h = Harness::new();
    h.system_store = true;
    h.executable = binaries[0].clone();
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).unwrap();
    h.query = format!("?fixture={}", URL_SAFE_NO_PAD.encode(nonce));
    h.headers();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let mut stream = Stream::open(&h, &tokens.access, &session);
    for (index, binary) in binaries.iter().enumerate().skip(1) {
        let source = identity(&h);
        let id = format!("native-store-{index}");
        control(
            &h,
            &source,
            "auth_handover_prepare",
            selection_for(&h, &id, binary),
        );
        let _successor = wait_successor(&h, &source);
        h.executable = binary.clone();
        h.mcp.notify(&id);
        assert!(stream.next().contains(&id));
        h.auth.expire_access_tokens();
        assert_eq!(
            h.echo(&tokens.access, &session, "native store after handover")
                .status,
            200
        );
        assert_eq!(h.auth.authorize_count(), 1);
        assert_eq!(h.auth.reused_refresh_tokens(), 0);
    }
    let project = h.dir.join("store-project");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join(".mcp.json"),json!({"mcpServers":{"acme":{"type":"http","url":h.address(),"headersHelper":"hub mcp auth headers"}}}).to_string()).unwrap();
    let logout = h.hub_command(&[
        "mcp",
        "auth",
        "logout",
        "acme",
        "--project",
        project.to_str().unwrap(),
    ]);
    assert!(
        logout.status.success(),
        "{}",
        String::from_utf8_lossy(&logout.stderr)
    );
    assert_eq!(
        h.echo(&tokens.access, &session, "logged out by successor")
            .status,
        401
    );
    assert!(!h.stored_text().contains(ACCESS_PREFIX));
    assert!(!h.stored_text().contains(REFRESH_PREFIX));
}

fn selection_for(h: &Harness, id: &str, binary: &std::path::Path) -> Value {
    let source = identity(h);
    let status = control(h, &source, "auth_handover_status", Value::Null);
    json!({"id":id,"revision":status["revision"],"candidate":binary.canonicalize().expect("fixture selection for"),"build":version(binary),"fingerprint":status["fingerprint"]})
}
