use super::*;
use canonic_mcp_kit::worker::installation::{Image, receipt_path};
use std::{fs, process::Command};

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one installed worker carries the same registry and project across reconnects"
)]
fn installed_mcp_worker_prepares_pack_updates_after_reconnect() {
    let project = assert_fs::TempDir::new().unwrap();
    let registry = assert_fs::TempDir::new().unwrap();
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

    let mut releases = Vec::new();
    let mut release = |version: &str| {
        let path = format!("pack-{version}.json");
        let pack = json!({"schema_version":2,"kind":"pack","id":"acme/tools","version":version,
            "description":"Acme tools","license":"UNLICENSED","maintainers":["Acme"],
            "engines":{"shield":"*"},"capabilities":["structured-rules-v1"],"rules":[]})
        .to_string();
        let digest = crate::operator::fixture_digest(pack.as_bytes());
        fs::write(registry.path().join(&path), &pack).unwrap();
        releases.push(json!({"id":"acme/tools","version":version,"path":path,"sha256":digest}));
        fs::write(
            registry.path().join("catalog.json"),
            json!({"schema_version":1,"packs":releases}).to_string(),
        )
        .unwrap();
        digest
    };
    let installed_digest = release("1.0.0");
    enroll(&project);
    for (args, answers) in [
        (["mcp", "setup", "--agent", "codex"].as_slice(), "\nyes\n"),
        (
            &["registry", "add", "acme", registry.path().to_str().unwrap()],
            "yes\n",
        ),
        (&["pack", "add", "acme/acme/tools"], "yes\n"),
    ] {
        let result = crate::operator::interactive(&project, args, answers);
        assert_eq!(result["code"], 0, "{result}");
    }
    let connect = || {
        let mut command = Command::new(&anchor);
        let home = crate::fixture_home(project.path());
        command
            .args(["mcp", "serve", "--agent", "codex", "--debug-log-dir"])
            .arg(project.path().join("diagnostics"))
            .current_dir(project.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("LOCALAPPDATA", &home);
        let mut server = Server::spawn(&mut command);
        server.initialize();
        server
    };
    let disconnect = |mut server: Server| {
        server.child.stdin.take();
        assert!(server.child.wait().unwrap().success());
    };
    disconnect(connect());
    let update_digest = release("1.1.0");

    let mut server = connect();
    for (id, arguments) in [(2, json!({"reference":"acme/tools"})), (4, json!({}))] {
        server.send(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"pack_update","arguments":arguments}}));
        let response = server.receive();
        assert_eq!(response["result"]["isError"], false, "{response}");
        let data = &response["result"]["structuredContent"]["data"];
        assert!(data["proposal_id"].is_string(), "{response}");
        assert_eq!(data["status"], "pending", "{response}");

        let uri = data["report_resources"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|link| link["uri"].as_str())
            .find(|uri| uri.ends_with("/changes"))
            .expect("retained changes report");
        server.send(
            &json!({"jsonrpc":"2.0","id":id + 1,"method":"resources/read",
            "params":{"uri":uri}}),
        );
        let report = server.receive();
        let evidence: Value = serde_json::from_str(
            report["result"]["contents"][0]["text"]
                .as_str()
                .unwrap_or_else(|| panic!("missing retained report: {report}")),
        )
        .unwrap();
        assert_eq!(evidence["proposal_id"], data["proposal_id"]);
        let changes = evidence["data"]["changes"].as_array().unwrap();
        assert!(
            changes.iter().any(|change| {
                change["kind"] == "pack"
                    && change["change"] == "updated"
                    && change["id"] == "acme/tools"
                    && change["from"] == "1.0.0"
                    && change["version"] == "1.1.0"
                    && change["digest"] == update_digest
            }),
            "{evidence}"
        );
    }
    let packs = crate::operator::query(&project, &["pack", "list"]);
    assert_eq!(packs["packs"][0]["version"], "1.0.0", "{packs}");
    assert_eq!(packs["packs"][0]["digest"], installed_digest, "{packs}");
    assert!(packs["packs"][0].get("profile").is_none(), "{packs}");
    disconnect(server);
    let worker_plans = fs::read_dir(project.path().join("diagnostics"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .map(|path| {
            fs::read_to_string(path)
                .unwrap()
                .lines()
                .filter(|line| {
                    let record: Value = serde_json::from_str(line).unwrap();
                    record["event"] == "request_end"
                        && record["fields"]["counts"]["pack.update.worker_plan"] == 1
                })
                .count()
        })
        .sum::<usize>();
    assert_eq!(
        worker_plans, 2,
        "both preparations must receive a worker plan"
    );

    let receipt = receipt_path(&anchor.canonicalize().unwrap());
    let image: Image = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
    fs::remove_file(image.image).unwrap();
    let mut degraded = connect();
    degraded.send(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":"doctor","arguments":{}}}));
    let doctor = degraded.receive();
    let checks = doctor["result"]["structuredContent"]["data"]["checks"]
        .as_array()
        .unwrap();
    assert!(
        checks
            .iter()
            .any(|check| check["check"] == "mcp_worker_startup"),
        "{doctor}"
    );
    disconnect(degraded);
}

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
        // Hooks run the installed version, so the older session says so.
        server.send(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"status","arguments":{"compact":true}}}));
        let status = server.receive();
        let data = &status["result"]["structuredContent"]["data"];
        assert_eq!(
            data["newer_shield"]["installed"],
            json!(update.build),
            "{status}"
        );
        assert_ne!(data["state"], "configured", "{status}");
    }
    server.child.stdin.take();
    assert!(server.child.wait().unwrap().success());
    reader.join().unwrap();
}
