//! Opt-in acceptance test. The trusted parent alone owns the profile and
//! browser artifacts. The child gets one connected socket, not a listening
//! address or a private key. This profile is a test fixture, not deployment policy.
use super::*;
use std::{
    fs,
    net::SocketAddr,
    os::fd::{AsFd, OwnedFd},
    path::Path,
    process::{Command, Stdio},
};
use zeroize::Zeroizing;

mod chrome;

struct Store(String);
impl Host for Store {
    fn keychain(&self, entry: &str) -> canonic_connection_kit_providers::Result<Zeroizing<String>> {
        assert_eq!(entry, "fixture");
        Ok(Zeroizing::new(self.0.clone()))
    }
}

fn send(socket: &mut TcpStream, certificate: &CertificateDer<'_>) {
    socket
        .write_all(
            &u16::try_from(certificate.len())
                .expect("leaf")
                .to_be_bytes(),
        )
        .expect("size");
    socket.write_all(certificate.as_ref()).expect("leaf");
}

fn receive(socket: &mut TcpStream) -> CertificateDer<'static> {
    let mut size = [0; 2];
    socket.read_exact(&mut size).expect("size");
    let mut bytes = vec![0; usize::from(u16::from_be_bytes(size))];
    socket.read_exact(&mut bytes).expect("leaf");
    bytes.into()
}

fn agent() {
    let socket = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .expect("agent socket");
    let mut socket = TcpStream::from(socket);
    let client = identity();
    let server = receive(&mut socket);
    send(&mut socket, &client.chain[0]);
    let controller = std::env::var("CONTROLLER").expect("path");
    let root = Path::new(&controller);
    for file in [
        "account",
        "screen.png",
        "fixture.html",
        "controller.log",
        "DevToolsActivePort",
    ] {
        let path = root.join(file);
        let error = fs::read(&path).expect_err("private file readable");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let result = Command::new("/bin/sh")
            .args(["-c", "exec /bin/cat \"$1\"", "probe"])
            .arg(path)
            .output()
            .expect("shell");
        assert!(!result.status.success() && result.stdout.is_empty());
    }
    let debugger: SocketAddr = std::env::var("DEBUG_SOCKET")
        .expect("port")
        .parse()
        .expect("address");
    let failure = TcpStream::connect_timeout(&debugger, Duration::from_secs(2))
        .expect_err("debugger accessible");
    assert_eq!(failure.kind(), io::ErrorKind::PermissionDenied);
    let answer = request(
        socket,
        ServerName::try_from("localhost").expect("name"),
        server,
        client,
        Instant::now() + Duration::from_secs(10),
    )
    .expect("request");
    assert_eq!(answer, Outcome::SignedIn);
    println!("verified agent");
}

fn spawn_agent(root: &Path, target: SocketAddr, agent_socket: TcpStream) -> std::process::Child {
    let profile = r#"(version 1)
(allow default)
(deny file-read* file-write* (subpath (param "PRIVATE")))
(deny network-outbound)
(deny process-info* (target others))
(deny mach-lookup (global-name "com.apple.taskgated") (global-name "com.apple.windowserver.active"))
"#;
    Command::new("/usr/bin/sandbox-exec")
        .env_clear()
        .env("CK_AGENT_PROBE", "1")
        .env("CONTROLLER", root)
        .env("DEBUG_SOCKET", target.to_string())
        .args(["-D", &format!("PRIVATE={}", root.display()), "-p", profile])
        .arg(std::env::current_exe().expect("test binary"))
        .args([
            "--ignored",
            "--exact",
            "remote::tests::isolation::sandboxed_process_receives_only_an_outcome",
            "--nocapture",
        ])
        .stdin(Stdio::from(OwnedFd::from(agent_socket)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("sandbox")
}

#[test]
#[ignore = "requires macOS, Chrome, sandbox-exec and a loopback socket"]
fn sandboxed_process_receives_only_an_outcome() {
    if std::env::var_os("CK_AGENT_PROBE").is_some() {
        agent();
        return;
    }
    let directory = tempfile::tempdir().expect("private fixture");
    let root = directory.path().canonicalize().expect("canonical");
    let server = identity();
    let unique = tempfile::tempdir().expect("independent nonce");
    let canary = format!(
        "synthetic-{}",
        unique.path().file_name().expect("suffix").to_string_lossy()
    );
    let host = Arc::new(Store(canary.clone()));
    let mut broker = Broker::new(host);
    let login: Credential = serde_json::from_value(
        serde_json::json!({"type":"login","password":{"kind":"keychain","entry":"fixture"}}),
    )
    .expect("login");
    broker
        .bind(
            "staff",
            login,
            Use::SignIn {
                origin: "https://example.com".into(),
            },
        )
        .expect("bind");
    for file in ["account", "controller.log"] {
        fs::write(root.join(file), &canary).expect("private artifact");
    }
    let (_browser, target) = chrome::private_page(&root, &canary);
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback");
    let agent_socket = TcpStream::connect(listener.local_addr().expect("address")).expect("socket");
    let (mut socket, _) = listener.accept().expect("connection");
    socket
        .set_read_timeout(Some(Duration::from_secs(15)))
        .expect("timeout");
    let child = spawn_agent(&root, target, agent_socket);
    let marker = canary.clone();
    let worker = thread::spawn(move || {
        send(&mut socket, &server.chain[0]);
        // This private inherited socket is the fixture's enrollment channel.
        let leaf = receive(&mut socket);
        let approval = approve(
            &broker,
            Client {
                root: leaf.clone(),
                leaf,
            },
        );
        approval.serve(
            socket,
            server,
            Instant::now() + Duration::from_secs(20),
            |grant, principal, deadline| {
                grant
                    .dispatch(principal, grant.purpose(), deadline, |delivery| {
                        assert!(
                            matches!(delivery,Delivery::Login{password,..} if password==canary)
                        );
                        Outcome::SignedIn
                    })
                    .expect("local delivery")
            },
        )
    });
    let output = child.wait_with_output().expect("probe");
    let joined = worker.join();
    for stream in [&output.stdout, &output.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains(&marker));
    }
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("verified agent"));
    assert_eq!(
        joined.expect("controller").expect("serve"),
        Outcome::SignedIn
    );
}
