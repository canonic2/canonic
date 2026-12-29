//! A fixture CA is trusted only by this in-process HTTP client; no host trust changes.
use super::*;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;

const CA: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/auth-tls/ca.pem"
));
const CERT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/auth-tls/server.pem"
));
const KEY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/auth-tls/server-key.pem"
));

struct TlsServer {
    port: u16,
    send: Option<mpsc::Sender<String>>,
    task: Option<thread::JoinHandle<()>>,
}
impl TlsServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (send, receive) = mpsc::channel::<String>();
        let task = thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
            tcp.set_write_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            let config =
                rustls::ServerConfig::builder_with_provider(crate::integrations::tls::provider())
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .with_no_client_auth()
                    .with_single_cert(
                        vec![CertificateDer::from_pem_slice(CERT).unwrap()],
                        PrivateKeyDer::from_pem_slice(KEY).unwrap(),
                    )
                    .unwrap();
            let mut tls = rustls::StreamOwned::new(
                rustls::ServerConnection::new(Arc::new(config)).unwrap(),
                tcp,
            );
            let mut reader = BufReader::new(&mut tls);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_ne!(line, "");
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            assert!(request.starts_with("GET /mcp HTTP/1.1"));
            assert!(request.contains("Authorization: Bearer fixture-only"));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("mcp-session-id: retained-tls")
            );
            drop(reader);
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: ready\n\n").unwrap();
            tls.flush().unwrap();
            while let Ok(event) = receive.recv_timeout(Duration::from_secs(20)) {
                if tls
                    .write_all(format!("data: {event}\n\n").as_bytes())
                    .is_err()
                {
                    break;
                }
                tls.flush().unwrap();
            }
        });
        Self {
            port,
            send: Some(send),
            task: Some(task),
        }
    }
}
impl Drop for TlsServer {
    fn drop(&mut self) {
        self.send.take();
        // Wake accept if setup failed before the downstream request.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

struct Credentials {
    owner: String,
    nonce: String,
}
struct CredentialServer {
    gate: Admission,
    task: Option<thread::JoinHandle<()>>,
}
impl Drop for CredentialServer {
    fn drop(&mut self) {
        let _ = self.gate.drain();
        if let Some(task) = self.task.take() {
            task.join().unwrap();
        }
    }
}
impl Handler for Credentials {
    fn call(&self, _: &Request, _: &server::Context<'_>) -> Result<Value, ProductError> {
        unreachable!()
    }
    fn open(&self, r: &Request, _: &server::Context<'_>) -> Result<Handoff, ProductError> {
        let authority = &r.payload["auth_authority"];
        assert_eq!(authority["owner"], self.owner);
        assert_eq!(authority["nonce"], self.nonce);
        let reply = match authority["operation"]["op"].as_str().unwrap() {
            "credential" => json!({"Ok":{"Ok":{"id":"tls-fixture","token":"fixture-only"}}}),
            "used" => json!({"Ok":null}),
            op => panic!("unexpected fixture operation: {op}"),
        };
        Ok(Handoff::new(Value::Null, move |connection| {
            canonic_supervisor_kit::frame::write_json(
                &mut connection.stream(),
                &reply,
                super::super::super::access::FRAME,
            )
            .unwrap();
        }))
    }
}

fn next(reader: &mut BufReader<TcpStream>) -> String {
    let mut size = String::new();
    reader.read_line(&mut size).unwrap();
    let size = usize::from_str_radix(size.trim(), 16).unwrap();
    let mut event = vec![0; size];
    reader.read_exact(&mut event).unwrap();
    reader.read_exact(&mut [0; 2]).unwrap();
    String::from_utf8(event).unwrap()
}

#[test]
fn a_live_upstream_tls_session_survives_two_transport_authority_changes() {
    let upstream = TlsServer::start();
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(CA).unwrap())
        .unwrap();
    let mut f = Fixture::with_http("", None, http::Client::with_roots(roots).unwrap());
    let resource = super::super::super::manager::root(&f.state.home, true).unwrap();
    let lease = Lease::acquire(&resource, Duration::ZERO).unwrap();
    let credential_gate = Admission::new();
    let gate = credential_gate.clone();
    let mut identity = Identity::new(
        "fixture".into(),
        super::super::super::protocol::PROTOCOL,
        vec![
            super::super::super::protocol::CAPABILITY.into(),
            super::super::super::access::CAP.into(),
        ],
    )
    .unwrap();
    identity.manager_id.clone_from(&f.source);
    let credentials = Arc::new(Credentials {
        owner: f.source.clone(),
        nonce: f.credential_nonce.clone(),
    });
    let credential_task = thread::spawn(move || {
        server::serve(
            lease,
            identity,
            gate,
            credentials,
            &Explicit,
            server::Options::default(),
        )
        .unwrap();
    });
    let _credentials = CredentialServer {
        gate: credential_gate,
        task: Some(credential_task),
    };
    let until = Instant::now() + Duration::from_secs(5);
    while client::connect(&resource, None, &options()).is_err() {
        assert!(Instant::now() < until);
        thread::yield_now();
    }
    let source = f.client();
    let port = f.state.passthrough.listening_port().unwrap();
    let mut downstream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    downstream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    write!(downstream, "GET /u/https/localhost:{}/mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer local-fixture\r\nMcp-Session-Id: retained-tls\r\n\r\n", upstream.port).unwrap();
    let mut reader = BufReader::new(downstream);
    let mut status = String::new();
    reader.read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        assert_ne!(line, "");
    }
    assert!(next(&mut reader).contains("ready"));
    let mut owner = source;
    for n in 1..=2 {
        owner
            .prepare("attempt", &f.destination.owner, Instant::now() + WINDOW)
            .unwrap();
        owner.fence("attempt").unwrap();
        f.commit();
        owner = f.adopt().unwrap();
        upstream
            .send
            .as_ref()
            .unwrap()
            .send(format!("after-{n}"))
            .unwrap();
        assert!(next(&mut reader).contains(&format!("after-{n}")));
        f.source.clone_from(&f.destination.owner);
        f.successor = Identity::new("fixture".into(), 1, vec![]).unwrap();
        f.destination = Destination {
            owner: f.successor.manager_id.clone(),
            nonce: id().unwrap(),
        };
    }
    drop(reader);
    f.state.stop();
}
