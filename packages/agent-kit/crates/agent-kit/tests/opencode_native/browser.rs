//! Verify the control lifecycle with a local socket and no browser traffic.
use super::*;
use canonic_agent_kit::{opencode::api::media::browser::End, sessions::NativeProcess};

fn exchange(server: &Server, request: &Request, stage: &str) -> Result<Response, Error> {
    let response = server
        .call(request)
        .inspect_err(|e| eprintln!("{stage} exchange {e:?}"))?;
    if response.status != 200 {
        let body = response.body.as_ref().unwrap_or(&Value::Null);
        let kind = match body["type"].as_str() {
            Some(
                k @ ("rpc.unavailable"
                | "rpc.method_not_found"
                | "rpc.invalid_input"
                | "rpc.invalid_output"
                | "rpc.internal"
                | "unavailable"),
            ) => k,
            _ => "other",
        };
        let reason = match body["message"].as_str() {
            Some("Session not found.") => "missing session",
            Some("Session belongs to another location.") => "location",
            Some("Browser permissions could not be granted.") => "permissions",
            _ => "other",
        };
        let tag = match body["_tag"].as_str() {
            Some(
                t @ ("RpcError" | "InvalidRequestError" | "HttpApiDecodeError" | "BadRequest"),
            ) => t,
            _ => "other",
        };
        eprintln!("{stage} status {} {kind} {reason} {tag}", response.status);
    }
    Ok(response)
}

pub(super) fn compare(
    server: &Server,
    api: &Api<'_>,
    session: &str,
    project: &Path,
    client: Command,
) {
    let directory = project.to_str().unwrap();
    let location = api
        .location(Some(directory), |r| server.call(&r))
        .expect("browser location");
    let started = Instant::now();
    loop {
        let plugins = location
            .plugins(|r| server.call(&r))
            .expect("browser plugin inventory");
        let entry = plugins
            .records()
            .iter()
            .find(|item| item["id"] == "opencode.browser");
        if let Some(plugin) = entry {
            assert_ne!(plugin["state"]["status"], "failed", "browser plugin failed");
            if plugin["state"]["status"] == "active" {
                break;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "browser plugin unavailable"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let (control, attach) = location
        .browser(session, "private-desktop", |l, id, _| {
            l.directory() == directory && id == session
        })
        .unwrap();
    std::thread::scope(|scope| {
        let pending = scope.spawn(|| control.finish(exchange(server, &attach, "attach")));
        let started = Instant::now();
        let grant = loop {
            assert!(!pending.is_finished(), "control ended before upgrade");
            if let Some(grant) = control
                .ticket(Duration::from_secs(5), |r| exchange(server, &r, "ticket"))
                .expect("browser ticket request")
            {
                break grant;
            }
            assert!(
                started.elapsed() < Duration::from_secs(4),
                "browser stream unavailable"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        grant
            .connect(|request, headers| {
                assert!(owns(server.process.0.id(), &server.peer.url));
                assert_eq!(
                    request.query,
                    [("location[directory]".into(), directory.to_owned())]
                );
                let input = serde_json::to_vec(&json!({
                    "origin":server.peer.url.origin().ascii_serialization(),
                    "directory":directory,"path":request.path,"headers":headers
                }))
                .unwrap();
                let (status, output) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(async {
                        NativeProcess::spawn(client.into())
                            .unwrap()
                            .capture(input, super::super::prompt::limits())
                            .await
                            .unwrap()
                    });
                let result = std::str::from_utf8(&output).unwrap_or_default().trim();
                if !status.success() || result != "complete" {
                    let stage = match result {
                        "input" | "upgrade" | "heartbeat" | "close" => result,
                        _ => "child",
                    };
                    panic!("browser socket {stage}");
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(
            pending.join().unwrap().expect("control response"),
            End::Closed
        );
        assert!(
            control
                .ticket(Duration::from_secs(1), |_| panic!())
                .is_err()
        );
    });
}
