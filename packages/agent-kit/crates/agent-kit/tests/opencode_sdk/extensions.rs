use super::*;

async fn call(client: &mut Host, method: &str, input: &serde_json::Value) -> serde_json::Value {
    let Output::Json(value) = offline_call(client, method, input).await else {
        panic!("missing {method} response")
    };
    value
}

#[cfg(feature = "relay")]
async fn workspace_files(host: &mut Host) {
    use canonic_agent_kit::opencode::api::machine::RemotePath;
    let workspace = call(host, "workspace.create", &json!({"provider":"files"})).await;
    let id = workspace.as_str().unwrap();
    let home = format!("{id}:/home/demo");
    let path = format!("{id}:~/out");
    let folder = RemotePath::review(&path, Some(&home), |_, resolved| {
        resolved == format!("{home}/out")
    })
    .unwrap();
    let result = call(host, "experimental.machine.file.list", &folder.input()).await;
    let rows = folder.entries(result).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0]["type"] == "directory" && rows[0]["path"] == format!("{home}/out/sub"));
    let file = RemotePath::review(&format!("{path}/a + b.bin"), Some(&home), |_, actual| {
        rows[1]["type"] == "file" && rows[1]["path"] == actual
    })
    .unwrap();
    let reply = call(host, "experimental.machine.file.ticket", &file.input()).await;
    let grant = file.ticket(&reply).unwrap();
    for _ in 0..2 {
        let now = u64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap().as_millis()).unwrap();
        let input = grant.input(now).unwrap();
        let output = offline_call(host, "experimental.machine.file.read", &input).await;
        assert!(
            output == Output::Bytes(vec![0, 42, 255]),
            "workspace file read"
        );
    }
    let closed = call(host, "workspace.destroy", &json!({"workspaceID":id})).await;
    assert_eq!(closed["destroyed"], true);
}

pub(super) async fn workspace(
    command: impl Fn() -> Command,
    entry: &Path,
    drivers: &Path,
    mode: Mode<'_>,
    project: &Path,
) {
    let open = || {
        Host::open_with(
            command(),
            Runtime::Effect(entry),
            mode,
            Modules {
                workspace_providers: Some(drivers),
                instances: None,
            },
            2,
            limits(),
        )
    };
    let mut host = open().await.unwrap();
    let create = json!({"provider":"fixture"});
    let id = call(&mut host, "workspace.create", &create).await;
    let expected = format!("{}\n", id.as_str().unwrap());
    let log = project.join("provisioned");
    assert!(!log.exists());
    let key = json!({"workspaceID":id});
    let first = call(&mut host, "workspace.provision", &key).await;
    assert_eq!(first["id"], id);
    assert_eq!(first["provider"], "fixture");
    assert_eq!(first["binding"]["resource"], id);
    host.close().await.unwrap();

    let mut host = open().await.unwrap();
    let saved = call(&mut host, "workspace.provision", &key).await;
    assert_eq!(saved["binding"], first["binding"]);
    let conflict = json!({"id":id,"provider":"other","binding":{"resource":"wrong"}});
    let request = host
        .start(
            Target::Native("workspace.attach"),
            Input::Json(&conflict),
            &Headers::new(),
        )
        .await
        .unwrap();
    assert!(matches!(result(&mut host, &request).await, Poll::Failed));
    let saved = call(&mut host, "workspace.provision", &key).await;
    assert_eq!(saved["binding"], first["binding"]);
    let attach = json!({"id":id,"provider":"fixture","binding":{"resource":"new"}});
    assert_eq!(call(&mut host, "workspace.attach", &attach).await, id);
    let saved = call(&mut host, "workspace.provision", &key).await;
    assert_eq!(saved["binding"], attach["binding"]);
    for destroyed in [true, false] {
        let reply = call(&mut host, "workspace.destroy", &key).await;
        assert_eq!(reply["destroyed"], destroyed);
    }
    #[cfg(feature = "relay")]
    workspace_files(&mut host).await;
    host.close().await.unwrap();
    assert_eq!(std::fs::read_to_string(log).unwrap(), expected);
    assert_eq!(
        std::fs::read_to_string(project.join("destroyed")).unwrap(),
        expected
    );
}

pub(super) async fn lookup(host: &mut Host, target: Target<'_>, name: &str, expected: &str) {
    let input = json!({"name":name});
    let ticket = host
        .start(target, Input::Json(&input), &Headers::new())
        .await
        .unwrap();
    assert!(
        result(host, &ticket).await == Poll::Complete(Output::Json(json!({"name":expected}))),
        "unexpected {name} reply"
    );
}

async fn notification(
    host: &mut Host,
    definition: &Path,
    target: Target<'_>,
    location: &serde_json::Value,
) {
    let feed = Target::RpcEvents {
        definition,
        event: "edited",
    };
    let ticket = host
        .start(feed, Input::Omitted, &Headers::new())
        .await
        .unwrap();
    // The first pull starts the lazy stream. Repeat only the idempotent
    // notification while the SDK establishes its event subscription.
    assert!(host.poll(&ticket, 0).await.unwrap() == Poll::Pending);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            lookup(host, target, "notify", "NOTIFY").await;
            match host.poll(&ticket, 100).await.unwrap() {
                Poll::Pending => {}
                Poll::Item(Output::Json(event)) => {
                    assert_eq!(event["type"], "rpc.notes.edited");
                    assert_eq!(event["location"], *location);
                    assert_eq!(event["data"], json!({"name":"notify"}));
                    break;
                }
                _ => panic!("RPC event stream ended"),
            }
        }
    })
    .await
    .expect("scoped RPC event");
    host.cancel(&ticket).await.unwrap();
}

pub(super) async fn mixed_plugins(
    command: impl Fn() -> Command,
    entry: &Path,
    mode: Mode<'_>,
    project: &Path,
    plugin: &Path,
    definition: &Path,
) {
    let location = json!({"directory":project});
    let target = Target::Rpc {
        definition,
        method: "lookup",
        location: Some(&location),
    };
    let closed = |name: &str| std::fs::read_to_string(project.join(name)).unwrap();
    assert_eq!(closed("notes-closed"), "x");
    for (expected, markers) in [("created", "x"), ("restored", "xx")] {
        let mut host = Host::open_effect(command(), entry, mode, 2, limits())
            .await
            .unwrap();
        host.plugin(&plugin.with_file_name("ledger.mjs"))
            .await
            .unwrap();
        host.promise_plugin(plugin).await.unwrap();
        for id in ["ledger", "notes"] {
            active_plugin(&mut host, &location, id).await;
        }
        notification(&mut host, definition, target, &location).await;
        lookup(&mut host, target, "ledger", expected).await;
        host.close().await.unwrap();
        assert_eq!(closed("ledger-closed"), markers);
        assert_eq!(closed("notes-closed"), format!("x{markers}"));
    }
}

pub(super) async fn instances(
    command: impl Fn() -> Command,
    entry: &Path,
    mode: Mode<'_>,
    project: &Path,
) {
    let selector = project.join("selector.mjs");
    std::fs::write(
        &selector,
        include_bytes!("../fixtures/opencode-instances.mjs"),
    )
    .unwrap();
    let open = || {
        Host::open_with(
            command(),
            Runtime::Promise(entry),
            mode,
            Modules {
                instances: Some(&selector),
                workspace_providers: None,
            },
            2,
            limits(),
        )
    };
    let mut host = open().await.unwrap();
    let input = json!({"location":{"directory":project}});
    let first = call(&mut host, "sessions.create", &input).await;
    let other = call(&mut host, "sessions.create", &input).await;
    let a = first["id"].as_str().unwrap();
    let b = other["id"].as_str().unwrap();
    assert_ne!(a, b);
    for id in [a, a, b] {
        turn(&mut host, id).await;
    }
    host.close().await.unwrap();
    let log = project.join("instance-keys");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!("{a}\n{b}\n")
    );
    let mut host = open().await.unwrap();
    turn(&mut host, a).await;
    host.close().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(log).unwrap(),
        format!("{a}\n{b}\n{a}\n")
    );
}

async fn turn(host: &mut Host, id: &str) {
    let input = json!({"sessionID":id,"text":"fixture question"});
    offline_call(host, "sessions.prompt", &input).await;
    let key = json!({"sessionID":id});
    offline_call(host, "experimental.session.wait", &key).await;
    let saved = call(host, "sessions.get", &key).await;
    assert_eq!(saved["outcome"], "succeeded");
}
