//! Native Hub Proxy OAuth through the Hub executable and the test-owned vault.

use super::{Harness, WAIT, challenge, handover::Vault};
use crate::owned_child::OwnedChild;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use url::Url;

struct Request {
    path: String,
    headers: BTreeMap<String, String>,
    form: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn read_http(stream: &mut TcpStream) -> Request {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let path = line.split_ascii_whitespace().nth(1).unwrap().to_owned();
    let mut headers = BTreeMap::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        let (key, value) = line.split_once(':').unwrap();
        headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
    }
    let length = headers
        .get("content-length")
        .map_or(0, |length| length.parse::<usize>().unwrap());
    assert!(length <= 16 * 1024);
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let form = url::form_urlencoded::parse(&body).into_owned().collect();
    Request {
        path,
        headers,
        form,
        body,
    }
}

fn respond(stream: &mut TcpStream, status: u16, body: &Value) {
    let body = body.to_string();
    write!(stream, "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
}

fn tokens(suffix: &str) -> Value {
    json!({"access_token":format!("access-{suffix}"),"refresh_token":format!("refresh-{suffix}"),
        "token_type":"Bearer","expires_in":3600,"scope":"projects:read proxy:read proxy:write"})
}

fn set_endpoint_enabled(request: &Request) -> Value {
    assert_eq!(request.headers["authorization"], "Bearer access-rotated");
    let change: Value = serde_json::from_slice(&request.body).unwrap();
    let revision = change["revision"].as_u64().unwrap();
    assert!(revision == 1 || revision == 2);
    assert_eq!(change["enabled"], revision == 2);
    json!({"id":"endpoint-1","revision":revision+1,"enabled":change["enabled"]})
}

struct Issuer {
    origin: String,
    expected_browser: Arc<Mutex<Option<(String, String)>>>,
    done: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<usize>>,
}

impl Issuer {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let resource = format!("{origin}/api/v1");
        let verification = format!("{origin}/device");
        let expected_browser: Arc<Mutex<Option<(String, String)>>> = Arc::default();
        let expected = expected_browser.clone();
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let worker = thread::spawn(move || {
            let mut calls = 0;
            let mut device_polls = 0;
            while !stop.load(Ordering::Acquire) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("fixture accept: {error}"),
                };
                calls += 1;
                let request = read_http(&mut stream);
                if request.path.starts_with("/oauth/") {
                    assert_eq!(request.form["client_id"], "hub-cli");
                }
                let (status, body) = match request.path.as_str() {
                    "/oauth/token" => match request.form["grant_type"].as_str() {
                        "authorization_code" => {
                            let (redirect, verifier) = expected.lock().unwrap().take().unwrap();
                            assert_eq!(request.form["resource"], resource);
                            assert_eq!(request.form["redirect_uri"], redirect);
                            assert_eq!(request.form["code"], "fixture-code");
                            assert_eq!(challenge(&request.form["code_verifier"]), verifier);
                            (200, tokens("browser"))
                        }
                        "refresh_token" => {
                            assert_eq!(request.form["resource"], resource);
                            assert_eq!(request.form["refresh_token"], "refresh-browser");
                            (200, tokens("rotated"))
                        }
                        "urn:ietf:params:oauth:grant-type:device_code" => {
                            assert_eq!(request.form["device_code"], "synthetic-device-code");
                            device_polls += 1;
                            if device_polls == 1 {
                                (400, json!({"error":"authorization_pending"}))
                            } else {
                                (200, tokens("device"))
                            }
                        }
                        _ => panic!("unexpected fixture token operation"),
                    },
                    "/oauth/device_authorization" => {
                        assert_eq!(request.form["resource"], resource);
                        assert_eq!(
                            request.form["scope"],
                            "projects:read proxy:read proxy:write"
                        );
                        (
                            200,
                            json!({"device_code":"synthetic-device-code","user_code":"BCDF-GHJK",
                            "verification_uri":verification,"expires_in":30,"interval":1}),
                        )
                    }
                    "/oauth/revoke" => {
                        assert!(matches!(
                            request.form["token"].as_str(),
                            "refresh-rotated" | "refresh-device"
                        ));
                        (200, json!({}))
                    }
                    "/api/v1/projects" => match request.headers["authorization"].as_str() {
                        "Bearer access-browser" => {
                            (401, json!({"error":{"code":"token_required"}}))
                        }
                        "Bearer access-rotated" | "Bearer access-device" => {
                            (200, json!({"projects":[{"id":"project-1"}]}))
                        }
                        _ => panic!("unexpected fixture bearer"),
                    },
                    "/api/v1/projects/project-1/proxy/endpoints/endpoint-1" => {
                        (200, set_endpoint_enabled(&request))
                    }
                    _ => panic!("unexpected fixture request"),
                };
                respond(&mut stream, status, &body);
            }
            calls
        });
        Self {
            origin,
            expected_browser,
            done,
            worker: Some(worker),
        }
    }

    fn finish(&mut self) -> usize {
        self.done.store(true, Ordering::Release);
        self.worker.take().unwrap().join().unwrap()
    }
}

impl Drop for Issuer {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn browser_login(hub: &Harness, issuer: &Issuer) {
    let mut command = Command::new(&hub.executable);
    command
        .args([
            "proxy",
            "login",
            "--show-url",
            "--controller",
            &issuer.origin,
            "--json",
        ])
        .current_dir(&hub.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hub.configure(&mut command);
    let mut child = OwnedChild(command.spawn().unwrap());
    let stderr = child.0.stderr.take().unwrap();
    let (output, printed) = std::sync::mpsc::sync_channel(1);
    let reader = thread::spawn(move || {
        let address = BufReader::new(stderr).lines().find_map(|line| {
            let line = line.ok()?;
            line.starts_with("http").then_some(line)
        });
        let _ = output.send(address);
    });
    let address = printed
        .recv_timeout(WAIT)
        .unwrap()
        .expect("Hub printed an authorization address");
    reader.join().unwrap();
    let address = Url::parse(&address).unwrap();
    assert_eq!(address.path(), "/oauth/authorize");
    let query: BTreeMap<_, _> = address.query_pairs().into_owned().collect();
    assert_eq!(query["client_id"], "hub-cli");
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["resource"], format!("{}/api/v1", issuer.origin));
    *issuer.expected_browser.lock().unwrap() = Some((
        query["redirect_uri"].clone(),
        query["code_challenge"].clone(),
    ));
    let mut callback = Url::parse(&query["redirect_uri"]).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("state", &query["state"])
        .append_pair("iss", &issuer.origin)
        .append_pair("code", "fixture-code");
    assert_eq!(
        ureq::get(callback.as_str())
            .call()
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success(), "browser login failed");
            break;
        }
        assert!(Instant::now() < deadline, "browser login did not finish");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn hub_proxy_native_pkce_refresh_and_device_login_use_the_controller_contract() {
    let mut hub = Harness::new();
    hub.vault = Some(Vault::start(&hub));
    let mut issuer = Issuer::start();
    browser_login(&hub, &issuer);

    let call = |args: &[&str]| {
        let arguments: Vec<_> = ["--json", "proxy"]
            .into_iter()
            .chain(args.iter().copied())
            .chain(["--controller", issuer.origin.as_str()])
            .collect();
        let output = hub.hub_command(&arguments);
        let value: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "Hub returned no proxy result for {args:?}: {error}; {}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
        assert_eq!(value["ok"], output.status.success(), "{value}");
        value
    };
    for _ in 0..2 {
        assert_eq!(
            call(&["projects"])["data"]["projects"][0]["id"],
            "project-1"
        );
    }
    for (operation, revision, expected) in [("pause", "1", false), ("resume", "2", true)] {
        let endpoint = call(&[
            "endpoint",
            "--remote-project",
            "project-1",
            operation,
            "endpoint-1",
            "--revision",
            revision,
        ]);
        assert_eq!(endpoint["data"]["enabled"], expected);
    }
    assert_eq!(call(&["logout"])["data"]["logged_out"], true);
    assert_eq!(call(&["projects"])["ok"], false);
    assert_eq!(call(&["login", "--device"])["data"]["logged_in"], true);
    assert_eq!(
        call(&["projects"])["data"]["projects"][0]["id"],
        "project-1"
    );
    assert_eq!(call(&["logout"])["data"]["logged_out"], true);
    assert_eq!(issuer.finish(), 13);
}
