//! The real Rust HTTPS edge and connector against Hub-owned Compose receivers.

use super::{super::routing::Routed, *};
use crate::owned_child::OwnedChild;
use canonic_hub_proxy_protocol::POLL_PATH;
use rustls::{
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _},
};
use sha2::{Digest as _, Sha256};
use std::{
    net::TcpListener,
    os::fd::OwnedFd,
    path::PathBuf,
    process::{Child, Stdio},
    sync::Arc,
    thread,
};
use ureq::tls::{Certificate, RootCerts, TlsConfig};

#[cfg(hub_managed_proxy_tests)]
mod managed {
    include!("proxy/labs/managed.rs");
}

const CALLBACK: &str = "receivers-callback";
const WEBHOOK: &str = "receivers-webhook";
const GRANT_TOKEN: &str = "synthetic-grant-token-for-hub-proxy-fixture";
const CONTROL_TOKEN: &str = "synthetic-control-token-for-hub-proxy-fixture";

struct Workspace(Routed);

impl Drop for Workspace {
    fn drop(&mut self) {
        for workspace in ["acme", "beta"] {
            let result = thread::scope(|scope| {
                scope
                    .spawn(|| cleanup_runtime(&self.0.runtime, workspace))
                    .join()
            });
            if !thread::panicking() {
                result.unwrap();
            }
        }
    }
}

struct Edge {
    origin: String,
    certificate: PathBuf,
    client: ureq::Agent,
    _child: OwnedChild,
}

enum EdgeConfig<'a> {
    Seeded {
        workspace: &'a str,
    },
    #[cfg(hub_managed_proxy_tests)]
    Managed {
        database: String,
    },
}

fn edge_certificate(directory: &Path) -> (PathBuf, PathBuf) {
    let certificate = directory.join("edge.crt");
    let key = directory.join("edge.key");
    let cert = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,DNS:*.proxy.example.test",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-out",
        ])
        .arg(&certificate)
        .arg("-keyout")
        .arg(&key)
        .output()
        .unwrap();
    assert!(
        cert.status.success(),
        "{}",
        String::from_utf8_lossy(&cert.stderr)
    );
    (certificate, key)
}

impl Edge {
    fn start(directory: &Path, workspace: &str) -> Self {
        Self::configured(directory, &EdgeConfig::Seeded { workspace })
    }

    fn configured(directory: &Path, config: &EdgeConfig<'_>) -> Self {
        let binary = std::env::var_os("HUB_TEST_PROXY_EDGE").map_or_else(
            || {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../../hub-proxy/target/debug")
                    .join(format!("hub-proxy{}", std::env::consts::EXE_SUFFIX))
            },
            PathBuf::from,
        );
        let reservation = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        reservation.set_nonblocking(true).unwrap();
        let address = reservation.local_addr().unwrap();
        let port = address.port();
        let authority = format!("localhost:{port}");
        let origin = format!("https://{authority}");
        let (certificate, key) = edge_certificate(directory);
        let mut command = Command::new(&binary);
        command
            .args(["--listen", &address.to_string(), "--inherit-listener"])
            .stdin(Stdio::from(OwnedFd::from(reservation)))
            .arg("--certificate")
            .arg(&certificate)
            .arg("--key")
            .arg(&key);
        match config {
            EdgeConfig::Seeded { workspace } => {
                let seed = json!({
                "version":1, "control_authority":authority, "control_token_sha256":digest(CONTROL_TOKEN),
                "gateways":[{
                    "id":"gateway", "project_id":"fixture-project",
                    "grant":{"id":"grant", "workspace_id":workspace, "token_sha256":digest(GRANT_TOKEN),
                        "services":[CALLBACK, WEBHOOK]},
                    "routes":[
                        {"id":"callback", "authority":authority, "method":"GET", "path":"/callback",
                            "service":CALLBACK, "paused":false},
                        {"id":"webhook", "authority":authority, "method":"POST", "path":"/webhook",
                            "service":WEBHOOK, "paused":false},
                        {"id":"stripe", "authority":authority, "method":"POST", "path":"/webhook/stripe",
                            "service":WEBHOOK, "paused":false},
                        {"id":"paypal", "authority":authority, "method":"POST", "path":"/webhook/paypal",
                            "service":WEBHOOK, "paused":false},
                        {"id":"paused", "authority":authority, "method":"GET", "path":"/paused",
                            "service":CALLBACK, "paused":true}
                    ]
                }]
                });
                let path = directory.join("seed.json");
                fs::write(&path, serde_json::to_vec(&seed).unwrap()).unwrap();
                command.arg("--seed").arg(path);
            }
            #[cfg(hub_managed_proxy_tests)]
            EdgeConfig::Managed { database } => {
                let database_file = directory.join("database.url");
                let token_file = directory.join("controller.token");
                fs::write(&database_file, database).unwrap();
                fs::write(&token_file, CONTROL_TOKEN).unwrap();
                command
                    .arg("--database-file")
                    .arg(database_file)
                    .arg("--control-token-file")
                    .arg(token_file)
                    .args(["--control-authority", &authority])
                    .args(["--public-domain", &format!("proxy.example.test:{port}")]);
            }
        }
        let root = Certificate::from_pem(&fs::read(&certificate).unwrap()).unwrap();
        let client = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(8)))
            .http_status_as_error(false)
            .tls_config(
                TlsConfig::builder()
                    .unversioned_rustls_crypto_provider(Arc::new(aws_lc_rs::default_provider()))
                    .root_certs(RootCerts::from([root]))
                    .build(),
            )
            .build()
            .new_agent();
        let mut child = OwnedChild(command.spawn().unwrap_or_else(|error| {
            panic!(
                "start the private hub-proxy edge at {}: {error}. Build it from packages/hub-proxy with cargo build --locked, or set HUB_TEST_PROXY_EDGE to its executable.",
                binary.display()
            )
        }));
        let deadline = Instant::now() + Duration::from_secs(30);
        while !client
            .get(format!("{origin}/healthz"))
            .call()
            .is_ok_and(|response| response.status().as_u16() == 204)
        {
            assert!(child.0.try_wait().unwrap().is_none(), "proxy edge exited");
            assert!(Instant::now() < deadline, "proxy edge did not become ready");
            thread::sleep(Duration::from_millis(25));
        }
        Self {
            origin,
            certificate,
            client,
            _child: child,
        }
    }

    fn get(&self, path: &str) -> (u16, String) {
        let mut response = self
            .client
            .get(format!("{}{path}", self.origin))
            .call()
            .unwrap();
        (
            response.status().as_u16(),
            response.body_mut().read_to_string().unwrap(),
        )
    }

    fn view(&self) -> Value {
        self.project_view("fixture-project")
    }

    fn project_view(&self, project: &str) -> Value {
        let mut response = self
            .client
            .get(format!("{}/v1/projects/{project}/gateway", self.origin))
            .header("authorization", format!("Bearer {CONTROL_TOKEN}"))
            .call()
            .unwrap();
        assert_eq!(response.status().as_u16(), 200);
        serde_json::from_str(&response.body_mut().read_to_string().unwrap()).unwrap()
    }

    fn refuse_attachment(&self, project: &str, workspace: &str) {
        let response = self
            .client
            .post(format!("{}{POLL_PATH}", self.origin))
            .header("authorization", format!("Bearer {GRANT_TOKEN}"))
            .header("content-type", "application/json")
            .send(
                json!({"project_id":project,"workspace_id":workspace,
                "grant_id":"grant","session_id":"foreign"})
                .to_string()
                .as_bytes(),
            )
            .unwrap();
        assert_eq!(response.status().as_u16(), 403);
    }
}

struct Connector(Child);

impl Connector {
    fn start(runtime: &Runtime, origin: &str, token: &Path, root: &Path) -> Self {
        Self(
            Command::new(env!("CARGO_BIN_EXE_hub-proxy-connector"))
                .envs(scope_env(&runtime.manager.root))
                .arg("--project")
                .arg(&runtime.manager.project)
                .args([
                    "--workspace",
                    "acme",
                    "--project-id",
                    "fixture-project",
                    "--grant",
                    "grant",
                    "--service",
                    CALLBACK,
                    "--service",
                    WEBHOOK,
                    "--edge",
                    origin,
                ])
                .arg("--token-file")
                .arg(token)
                .arg("--root-ca")
                .arg(root)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }

    fn assert_refused(&mut self, message: &str) {
        use std::io::Read as _;

        let deadline = Instant::now() + Duration::from_secs(8);
        let status = loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "connector did not report {message}"
            );
            thread::sleep(Duration::from_millis(25));
        };
        let mut stderr = String::new();
        self.0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        assert!(
            !status.success() && stderr.contains(message),
            "{status}: {stderr}"
        );
    }
}

impl Drop for Connector {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn digest(value: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(value)
        .iter()
        .fold(String::new(), |mut digest, byte| {
            write!(digest, "{byte:02x}").unwrap();
            digest
        })
}

fn current_routes(routed: &Routed) -> [String; 2] {
    let urls = routed.urls("acme");
    [CALLBACK, WEBHOOK].map(|route| {
        assert_eq!(urls["routes"][route]["state"], "published", "{urls}");
        urls["routes"][route]["direct_url"]
            .as_str()
            .unwrap()
            .to_owned()
    })
}

fn connector_routes(edge: &Edge, connector: &mut Connector, ids: &[&str]) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            connector.0.try_wait().unwrap().is_none(),
            "connector exited"
        );
        let view = edge.view();
        let public_routes = view["routes"].as_array().unwrap();
        if ids.iter().all(|id| {
            public_routes
                .iter()
                .any(|route| route["id"] == *id && route["status"] == "ready")
        }) {
            return view;
        }
        assert!(
            Instant::now() < deadline,
            "connector never attached: {view}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn verify(routed: &Routed, edge: &Edge, urls: &[String; 2], paypal_key: Option<&Path>) -> String {
    let result = Command::new(node())
        .current_dir(&routed.runtime.manager.checkout)
        .env("NODE_EXTRA_CA_CERTS", &edge.certificate)
        .arg("verify.mjs")
        .args(urls)
        .args(paypal_key)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn hub_proxy_connector_refuses_an_untrusted_edge() {
    let directory = TempDir::new().unwrap();
    let (other_certificate, _) = edge_certificate(directory.path());
    let (_, config) = fixture_tls(aws_lc_rs::default_provider());
    assert_connector_refuses(&other_certificate, config);
}

#[test]
fn hub_proxy_connector_refuses_a_classical_only_edge() {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![aws_lc_rs::kx_group::X25519];
    let (ca, config) = fixture_tls(provider);
    assert_connector_refuses(&ca, config);
}

fn assert_connector_refuses(ca: &Path, config: Arc<rustls::ServerConfig>) {
    let runtime = Runtime::new(json!({"version":2}));
    let directory = TempDir::new().unwrap();
    let token = directory.path().join("grant.token");
    fs::write(&token, GRANT_TOKEN).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let origin = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let mut connector = Connector::start(&runtime, &origin, &token, ca);
    listener.set_nonblocking(true).unwrap();
    let mut stream = accept_connector(&listener, &mut connector);
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    assert!(
        rustls::ServerConnection::new(config)
            .unwrap()
            .complete_io(&mut stream)
            .is_err()
    );
    connector.assert_refused("edge TLS verification failed");
}

fn fixture_tls(provider: rustls::crypto::CryptoProvider) -> (PathBuf, Arc<rustls::ServerConfig>) {
    let tls = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/auth-tls");
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_file(tls.join("server.pem")).unwrap()],
                PrivateKeyDer::from_pem_file(tls.join("server-key.pem")).unwrap(),
            )
            .unwrap(),
    );
    (tls.join("ca.pem"), config)
}

fn accept_connector(listener: &TcpListener, connector: &mut Connector) -> std::net::TcpStream {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match listener.accept() {
            Ok((stream, _)) => return stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    connector.0.try_wait().unwrap().is_none(),
                    "connector exited before polling"
                );
                assert!(Instant::now() < deadline, "connector did not poll");
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) => panic!("cannot accept connector: {error}"),
        }
    }
}

#[test]
fn hub_proxy_connector_polls_again_after_a_truncated_delivery() {
    use std::io::{BufRead, BufReader, Read as _, Write as _};

    let runtime = Runtime::new(json!({"version":2}));
    let directory = TempDir::new().unwrap();
    let token = directory.path().join("grant.token");
    fs::write(&token, GRANT_TOKEN).unwrap();
    let (ca, config) = fixture_tls(aws_lc_rs::default_provider());
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let mut connector = Connector::start(&runtime, &origin, &token, &ca);
    for response in [
        "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    ] {
        let stream = accept_connector(&listener, &mut connector);
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let stream = rustls::StreamOwned::new(
            rustls::ServerConnection::new(config.clone()).unwrap(),
            stream,
        );
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, format!("POST {POLL_PATH} HTTP/1.1\r\n"));
        let connection = &reader.get_ref().conn;
        assert_eq!(
            connection.protocol_version(),
            Some(rustls::ProtocolVersion::TLSv1_3)
        );
        assert_eq!(
            connection.negotiated_key_exchange_group().unwrap().name(),
            rustls::NamedGroup::X25519MLKEM768
        );
        let mut length = None;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        reader.read_exact(&mut vec![0; length.unwrap()]).unwrap();
        reader.get_mut().write_all(response.as_bytes()).unwrap();
        reader.get_mut().flush().unwrap();
    }
    connector.assert_refused("edge refused connector attachment (403 Forbidden)");
}

#[test]
#[ignore = "requires the private hub-proxy edge, Node and OpenSSL"]
fn hub_proxy_connector_delivers_through_private_gateway_ingress() {
    let recipe = json!({"version":2,"services":{(CALLBACK):{
        "kind":"process", "command":[node(),"receiver.mjs"],
        "ports":{"PROXY_PORT":{"protocol":"tcp"}},
        "ready":{"http":{"url":"http://127.0.0.1:${hub.ports.PROXY_PORT}/ready"}},
        "route":{"port":"PROXY_PORT"}
    }}});
    let workspace = Workspace(Routed::with(
        &recipe,
        &[(
            "receiver.mjs",
            r"
import { createServer } from 'node:http';
createServer((request, response) => {
  if (request.url === '/callback?state=fixture-stall') {
    response.writeHead(200, { 'content-length': 64 });
    response.write('partial-response');
    return;
  }
  response.end(request.url);
}).listen(Number(process.env.PROXY_PORT), '127.0.0.1');
",
        )],
    ));
    let routed = &workspace.0;
    routed.runtime.call(&["process", "gateway", "disable"]);
    routed.start_target("acme", CALLBACK);
    let acme = routed.runtime.call(&["workspace", "show", "-w", "acme"]);
    let directory = TempDir::new().unwrap();
    let edge = Edge::start(directory.path(), acme["id"].as_str().unwrap());
    let token = directory.path().join("grant.token");
    fs::write(&token, GRANT_TOKEN).unwrap();
    let mut connector = Connector::start(&routed.runtime, &edge.origin, &token, &edge.certificate);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            connector.0.try_wait().unwrap().is_none(),
            "connector exited"
        );
        let view = edge.view();
        if view["routes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|route| route["id"] == "callback" && route["status"] == "ready")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "callback route did not become ready"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let target = "/callback?state=a%2Fb+c&state=second";
    assert_eq!(edge.get(target), (200, target.into()));
    assert_eq!(
        edge.get("/callback?state=fixture-stall"),
        (504, "delivery_timeout".into())
    );
    assert_eq!(edge.get(target), (200, target.into()));
    let view = edge.view();
    assert_redacted_deliveries(&view, &[("callback", 200), ("callback", 200)]);
    let timeout = view["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["outcome"] == "timeout")
        .expect("the slow upstream has a redacted timeout record");
    assert_eq!(timeout["path"], "/callback");
    assert_eq!(timeout["workspace_id"], acme["id"]);
    assert_eq!(timeout["status"], 504);
    assert_eq!(timeout["response_bytes"], 0);
    assert_eq!(routed.stop("acme")["state"], "stopped");
    assert_eq!(edge.get(target).0, 503);
}

#[test]
#[ignore = "requires the private hub-proxy edge, desktop-linux Docker, fixture images, Node and OpenSSL"]
fn hub_proxy_reuses_https_urls_after_compose_ports_change() {
    let recipe =
        serde_saphyr::from_str(include_str!("../../../../fixtures/proxy/hub.yml")).unwrap();
    let workspace = Workspace(Routed::with(
        &recipe,
        &[
            (
                "compose.yaml",
                include_str!("../../../../fixtures/proxy/compose.yaml"),
            ),
            (
                "receiver.mjs",
                include_str!("../../../../fixtures/proxy/receiver.mjs"),
            ),
            (
                "verify.mjs",
                include_str!("../../../../fixtures/proxy/verify.mjs"),
            ),
        ],
    ));
    let routed = &workspace.0;
    // A hosted connector uses Hub's private generation admission and must work
    // without exposing the optional local browser listener.
    routed.runtime.call(&["process", "gateway", "disable"]);
    let acme = routed.runtime.call(&["workspace", "show", "-w", "acme"]);
    let beta = routed.runtime.call(&["workspace", "show", "-w", "beta"]);
    let id = acme["id"].as_str().unwrap();
    let directory = TempDir::new().unwrap();
    let edge = Edge::start(directory.path(), id);
    let public = ["callback", "webhook"].map(|path| format!("{}/{path}", edge.origin));
    assert_eq!(edge.get("/callback"), (503, "connector_offline".into()));
    assert_eq!(edge.get("/paused"), (503, "route_paused".into()));
    assert_eq!(edge.get("/webhook"), (404, "route_not_found".into()));
    edge.refuse_attachment("other-project", id);
    edge.refuse_attachment("fixture-project", beta["id"].as_str().unwrap());
    assert_eq!(edge.get("/v1/projects/fixture-project/gateway").0, 403);

    routed.start_target("acme", "receivers");
    let initial = current_routes(routed);
    let route_view = routed.urls("acme");
    for route in [CALLBACK, WEBHOOK] {
        assert!(route_view["routes"][route]["gateway_url"].is_null());
    }
    let token = directory.path().join("grant.token");
    fs::write(&token, GRANT_TOKEN).unwrap();
    let mut connector = Connector::start(&routed.runtime, &edge.origin, &token, &edge.certificate);
    let ids = ["callback", "webhook"];
    let view = connector_routes(&edge, &mut connector, &ids);
    let public_routes = view["routes"].as_array().unwrap();
    for (id, url) in ids.into_iter().zip(&public) {
        let entry = public_routes
            .iter()
            .find(|route| route["id"] == id)
            .unwrap();
        assert_eq!(&entry["url"], url);
    }
    verify(routed, &edge, &public, None);

    assert_eq!(routed.stop("acme")["state"], "stopped");
    assert_eq!(edge.get("/callback"), (503, "route_offline".into()));
    // Keep the old ports unavailable so this check cannot pass through reuse.
    let deadline = Instant::now() + Duration::from_secs(5);
    let _previous_ports = initial.each_ref().map(|url| {
        let address = url.strip_prefix("http://").unwrap().trim_end_matches('/');
        loop {
            match TcpListener::bind(address) {
                Ok(listener) => break listener,
                Err(error)
                    if error.kind() == std::io::ErrorKind::AddrInUse
                        && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(error) => panic!("could not reserve released receiver port {address}: {error}"),
            }
        }
    });
    routed.start_target("acme", "receivers");
    let replacement = current_routes(routed);
    assert!(replacement.iter().all(|url| !initial.contains(url)));
    verify(routed, &edge, &public, None);

    assert_redacted_deliveries(
        &edge.view(),
        &[
            ("callback", 200),
            ("webhook", 202),
            ("callback", 200),
            ("webhook", 202),
        ],
    );
    assert_eq!(routed.stop("acme")["state"], "stopped");
}

fn paypal_fixture_key(directory: &Path) -> (PathBuf, PathBuf) {
    let paypal_key = directory.join("paypal-private.pem");
    let paypal_public_key = directory.join("paypal-public.pem");
    let generated = Command::new("openssl")
        .args([
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
            "-out",
        ])
        .arg(&paypal_key)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let exported = Command::new("openssl")
        .args(["pkey", "-in"])
        .arg(&paypal_key)
        .args(["-pubout", "-out"])
        .arg(&paypal_public_key)
        .output()
        .unwrap();
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    (paypal_key, paypal_public_key)
}

#[test]
#[ignore = "requires the private hub-proxy edge, desktop-linux Docker, fixture images, Node and OpenSSL"]
fn hub_proxy_relays_stripe_and_paypal_fixtures_with_compose_secrets() {
    let directory = TempDir::new().unwrap();
    let config = directory.path().join("provider.json");
    fs::write(
        &config,
        r#"{"stripe_signing_secret":"whsec_proxyfixture","paypal_webhook_id":"fixture-webhook"}"#,
    )
    .unwrap();
    let (paypal_key, paypal_public_key) = paypal_fixture_key(directory.path());
    let mut recipe: Value =
        serde_saphyr::from_str(include_str!("../../../../fixtures/proxy/hub.yml")).unwrap();
    recipe["env"] = json!({"PROXY_FIXTURE_CONFIG_FILE": config, "PROXY_FIXTURE_PAYPAL_KEY_FILE": paypal_public_key});
    recipe["services"]["receivers"]["files"] = json!([
        "compose.yaml",
        "compose.providers.yaml",
        "compose.providers.local.yaml"
    ]);
    let workspace = Workspace(Routed::with(
        &recipe,
        &[
            (
                "compose.yaml",
                include_str!("../../../../fixtures/proxy/compose.yaml"),
            ),
            (
                "compose.providers.yaml",
                include_str!("../../../../fixtures/proxy/compose.providers.yaml"),
            ),
            (
                "compose.providers.local.yaml",
                include_str!("../../../../fixtures/proxy/compose.providers.local.yaml"),
            ),
            (
                "receiver.mjs",
                include_str!("../../../../fixtures/proxy/receiver.mjs"),
            ),
            (
                "provider-receiver.mjs",
                include_str!("../../../../fixtures/proxy/provider-receiver.mjs"),
            ),
            (
                "provider-receiver.local.mjs",
                include_str!("../../../../fixtures/proxy/provider-receiver.local.mjs"),
            ),
            (
                "verify.mjs",
                include_str!("../../../../fixtures/proxy/verify.mjs"),
            ),
        ],
    ));
    let routed = &workspace.0;
    routed.start_target("acme", "receivers");
    let acme = routed.runtime.call(&["workspace", "show", "-w", "acme"]);
    let workspace_id = acme["id"].as_str().unwrap();
    let edge = Edge::start(directory.path(), workspace_id);
    let token = directory.path().join("grant.token");
    fs::write(&token, GRANT_TOKEN).unwrap();
    let mut connector = Connector::start(&routed.runtime, &edge.origin, &token, &edge.certificate);

    connector_routes(&edge, &mut connector, &["stripe", "paypal"]);
    let public = ["/callback", "/webhook/stripe"].map(|path| format!("{}{path}", edge.origin));
    let evidence = verify(routed, &edge, &public, Some(&paypal_key));

    let view = edge.view();
    assert_redacted_deliveries(
        &view,
        &[("callback", 200), ("stripe", 202), ("paypal", 202)],
    );
    for provider in ["stripe", "paypal"] {
        let receipt = format!("Verified {provider} fixture delivery ");
        let delivery_id = evidence
            .lines()
            .find_map(|line| line.split_once(&receipt).map(|(_, id)| id.trim()))
            .expect("the verified receiver reported a delivery ID");
        let record = view["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["id"] == delivery_id)
            .unwrap();
        assert_eq!(record["path"], format!("/webhook/{provider}"));
        assert_eq!(record["workspace_id"], workspace_id);
        assert_eq!(record["status"], 202);
        assert_eq!(record["outcome"], "delivered");
    }
    assert_eq!(routed.stop("acme")["state"], "stopped");
}

fn assert_redacted_deliveries(view: &Value, expected: &[(&str, u64)]) {
    let deliveries = view["deliveries"].as_array().unwrap();
    let allowed = [
        "id",
        "at",
        "method",
        "path",
        "route_id",
        "grant_id",
        "workspace_id",
        "outcome",
        "status",
        "request_bytes",
        "response_bytes",
        "latency_ms",
    ];
    for record in deliveries {
        let record = record.as_object().unwrap();
        assert!(
            record.len() == allowed.len() && allowed.iter().all(|key| record.contains_key(*key)),
            "unexpected fields in delivery record"
        );
        assert!(matches!(
            record["path"].as_str(),
            Some(
                "/callback"
                    | "/webhook"
                    | "/webhook/stripe"
                    | "/webhook/paypal"
                    | "/paused"
                    | "[unmatched]"
            )
        ));
        assert!(record["outcome"].is_string());
        assert!(record["status"].is_u64());
        assert!(record["request_bytes"].is_u64());
    }
    let delivered: Vec<_> = deliveries
        .iter()
        .filter(|record| record["outcome"] == "delivered")
        .map(|record| {
            (
                record["route_id"].as_str().unwrap(),
                record["status"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(delivered, expected);
    let redacted = serde_json::to_string(view).unwrap();
    for forbidden in [
        "state=",
        "synthetic",
        "signature",
        "v1=",
        "127.0.0.1",
        "evt_proxyfixture",
        "WH-proxyfixture",
        "private-body",
    ] {
        assert!(
            !redacted.contains(forbidden),
            "gateway view exposed {forbidden}"
        );
    }
}
