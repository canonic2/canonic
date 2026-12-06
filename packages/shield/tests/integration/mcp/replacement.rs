use super::*;
use canonic_mcp_kit::worker::installation::{Image, receipt_path};
use std::{fs, process::Command};

#[test]
fn installed_mcp_serves_while_incompatible_worker_requests_reconnect() {
    let project = assert_fs::TempDir::new().unwrap();
    enroll(&project);
    let installation = tempfile::tempdir().unwrap();
    let anchor = installation.path().join("shield");
    fs::copy(assert_cmd::cargo::cargo_bin!("shield"), &anchor).unwrap();
    assert!(
        Command::new(&anchor)
            .args(["mcp", "serve", "--publish-installation"])
            .arg(&anchor)
            .status()
            .unwrap()
            .success()
    );
    let mut command = Command::new(&anchor);
    // A shared log directory can emit an unrelated warning before the reconnect notice.
    command
        .args(["mcp", "serve", "--debug-log-dir"])
        .arg(project.path().join("diagnostics"))
        .current_dir(project.path())
        .env("HOME", crate::fixture_home(project.path()));
    let mut server = Server::spawn_with_stderr(&mut command, Stdio::piped());
    let stderr = server.child.stderr.take().unwrap();
    let (send, diagnostics) = sync_channel(8);
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            if send.try_send(line).is_err() {
                break;
            }
        }
    });
    server.initialize();
    let docs = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"docs_list","arguments":{}}});
    server.send(&docs);
    let first = server.receive();
    assert_eq!(first["result"]["isError"], false, "{first}");

    let receipt = receipt_path(&anchor.canonicalize().unwrap());
    let original: Image = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    for update in [
        Image {
            build: "999.0.0".into(),
            resident: "incompatible-fixture".into(),
            ..original.clone()
        },
        Image {
            build: "999.0.1".into(),
            wire: original.wire + 1,
            ..original
        },
    ] {
        let mut pending = tempfile::NamedTempFile::new_in(installation.path()).unwrap();
        serde_json::to_writer(&mut pending, &update).unwrap();
        pending.persist(&receipt).unwrap();
        let diagnostic = diagnostics
            .recv_timeout(Duration::from_secs(8))
            .unwrap()
            .unwrap();
        assert!(
            diagnostic.contains("Reconnect the Shield MCP session"),
            "{diagnostic}"
        );
        server.send(&docs);
        assert_eq!(server.receive(), first);
    }
    server.child.stdin.take();
    assert!(server.child.wait().unwrap().success());
    reader.join().unwrap();
}
