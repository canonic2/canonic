//! A headless disposable browser. Never open a desktop profile or capture
//! the host display. Only the local fixture is rendered.
use super::*;
use std::process::Child;

pub(super) struct Browser(Child);
impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn launch(root: &Path) -> Command {
    let mut command = Command::new("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
    command
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .args([
            "--headless",
            "--disable-background-networking",
            "--disable-sync",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-component-update",
            "--disable-crash-reporter",
        ])
        .arg(format!("--user-data-dir={}", root.display()))
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

pub(super) fn private_page(root: &Path, canary: &str) -> (Browser, SocketAddr) {
    let html = root.join("fixture.html");
    fs::write(&html, format!("<title>Fixture</title><p>{canary}</p>")).expect("page");
    let page = url::Url::from_file_path(html).expect("fixture URL");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut browser = Browser(
        launch(root)
            .args([
                "--remote-debugging-address=127.0.0.1",
                "--remote-debugging-port=0",
            ])
            .arg(page.as_str())
            .spawn()
            .expect("headless Chrome required"),
    );
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(2)))
        .build()
        .into();
    loop {
        assert!(
            browser.0.try_wait().expect("status").is_none(),
            "browser exited early"
        );
        if let Some(port) = fs::read_to_string(root.join("DevToolsActivePort"))
            .ok()
            .and_then(|value| value.lines().next()?.parse::<u16>().ok())
        {
            let target = SocketAddr::from(([127, 0, 0, 1], port));
            if let Some(id) = fixture_page(&agent, target, &page) {
                screenshot(root, target, &id);
                return (browser, target);
            }
        }
        assert!(Instant::now() < deadline, "private browser timeout");
        thread::sleep(Duration::from_millis(50));
    }
}

// Only probe the loopback port published inside this test's new profile.
// Never follow an advertised WebSocket URL or select a pre-existing page.
fn fixture_page(agent: &ureq::Agent, target: SocketAddr, page: &url::Url) -> Option<String> {
    let data = agent
        .get(format!("http://{target}/json/list"))
        .call()
        .ok()?
        .body_mut()
        .with_config()
        .limit(65536)
        .read_to_vec()
        .ok()?;
    let pages: Vec<serde_json::Value> = serde_json::from_slice(&data).ok()?;
    let entry = pages
        .iter()
        .find(|p| p["type"] == "page" && p["url"] == page.as_str() && p["title"] == "Fixture")?;
    let id = entry["id"].as_str()?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| id.to_owned())
}

fn screenshot(root: &Path, target: SocketAddr, id: &str) {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use tungstenite::Message;
    let timeout = Duration::from_secs(5);
    let socket = TcpStream::connect_timeout(&target, timeout).expect("controller debug access");
    socket.set_read_timeout(Some(timeout)).expect("timeout");
    socket.set_write_timeout(Some(timeout)).expect("timeout");
    let (mut channel, _) = tungstenite::client(format!("ws://{target}/devtools/page/{id}"), socket)
        .expect("controller handshake");
    channel
        .send(Message::text(
            r#"{"id":1,"method":"Page.captureScreenshot","params":{"format":"png"}}"#,
        ))
        .expect("capture fixture");
    let reply = channel.read().expect("screenshot response");
    let body: serde_json::Value = serde_json::from_slice(&reply.into_data()).expect("response");
    assert_eq!(body["id"], 1);
    let png = STANDARD
        .decode(body["result"]["data"].as_str().expect("screenshot"))
        .expect("PNG");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    fs::write(root.join("screen.png"), png).expect("private screenshot");
    let _ = channel.close(None);
}
