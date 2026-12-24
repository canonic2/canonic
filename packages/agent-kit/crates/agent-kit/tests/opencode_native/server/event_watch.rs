//! A replacement stdio publisher refuses an initial poll without the
//! saved cursor. Both servers and the model run in a private sandbox.
use super::super::prompt;
use super::*;
use canonic_agent_kit::{
    opencode::api::automation::{Change, Event, Filter, Snapshot},
    sessions::InputMode,
};

const TIME: &str = "2026-01-01T00:00:00.123Z";

fn pause(server: &Server, api: &Api<'_>, scope: Filter<'_>, run: u64) -> Snapshot {
    let started = Instant::now();
    let send = |req: Request| server.call(&req);
    loop {
        assert!(
            started.elapsed() < Duration::from_secs(12),
            "delivery {run}"
        );
        // This private server contains exactly one project and one watch.
        let mut records = api
            .automations(Filter::default(), send)
            .expect("watch list");
        assert_eq!(records.len(), 1, "local registration");
        let entry = records.pop().expect("one watch");
        let info = entry.info();
        assert!(info["status"] == "active", "inactive watch");
        if info["runCount"] == run && info.get("running").is_none() {
            assert!(info["lastOutcome"] == "fired");
            let id = info["id"].as_str().expect("watch ID");
            let saved = scope.snapshot(id, info.clone()).expect("watch scope");
            let current = saved.reopen(api, send).expect("same delivery");
            let paused = current.change(Change::Pause, send).expect("pause");
            assert!(paused.info()["status"] == "paused" && paused.info()["runCount"] == run);
            return scope
                .snapshot(id, paused.info().clone())
                .expect("paused snapshot");
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

fn verify(page: &Value, watch: &str, payload: &Value) {
    let messages = page["data"].as_array().expect("message page");
    let delivered: Vec<_> = messages
        .iter()
        .rev()
        .filter(|row| row["metadata"]["automation"]["id"] == watch)
        .collect();
    assert_eq!(delivered.len(), 2);
    for (index, id) in ["one", "two"].into_iter().enumerate() {
        let row = delivered[index];
        let receipt = &row["metadata"]["automation"];
        assert!(row["type"] == "synthetic" && receipt["run"] == index + 1);
        assert!(receipt["server"] == "fixture" && receipt["event"] == "updated");
        let event = Event {
            id,
            timestamp: TIME,
            data: payload,
        };
        assert!(
            row["text"]
                == event
                    .opencode_prompt("review changes")
                    .expect("bounded event")
        );
        assert!(row["description"] == event.opencode_description("Watch", "fixture", "updated"));
    }
}

fn configure(
    mut config: Value,
    project: &Path,
    program: &Path,
    marker: &Path,
    payload: &Value,
) -> String {
    let publisher = project.join("publisher.mjs");
    fs::write(
        &publisher,
        include_bytes!("../../fixtures/opencode-watch.mjs"),
    )
    .expect("publisher");
    config["providers"]["offline"]["models"]["sample"]["capabilities"] = json!({"tools":true});
    config["experimental"] = json!({"full_codemode":true,"codemode_repl":false});
    config["permissions"] = json!([
        {"action":"execute","resource":"*","effect":"allow"},
        {"action":"opencode_watch_mcp_event","resource":"fixture","effect":"allow"}
    ]);
    config["mcp"] = json!({"servers":{"fixture":{
        "type":"local","command":[program,publisher,TIME,payload.to_string(),marker],
        "cwd":project,"protocol":"2026-07-28","pool":false
    }}});
    config.to_string()
}

#[test]
#[ignore = "requires the private 2.7.0 server, runtime and loopback model"]
fn isolated_server_resumes_the_watch_after_replacing_the_publisher() {
    let (schema, version) = reference_schema();
    assert_eq!(version, "2.7.0");
    let api = Api::discover(&schema).unwrap();
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let absolute = |variable: &str| {
        let candidate = PathBuf::from(std::env::var_os(variable).unwrap());
        assert!(candidate.is_absolute() && candidate.is_file());
        let path = candidate.canonicalize().unwrap();
        assert!(!path.starts_with(&home));
        path
    };
    let binary = absolute("AGENT_KIT_LIVE_BINARY");
    let program = absolute("AGENT_KIT_LIVE_RUNTIME");
    assert!(!root.starts_with(&home));
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (model, settings, token) = runtime.block_on(prompt::model(&root, &project, &home));
    let payload = json!({"summary":"changed files","text":"review notes"});
    let restarted = root.join("restarted");
    let config = configure(
        serde_json::from_str(&settings).unwrap(),
        &project,
        &program,
        &restarted,
        &payload,
    );
    let start = || {
        let mut cmd = confined(&root, &project, &binary, &home, Network::ClientLoopback);
        cmd.env("OPENCODE_CONFIG_CONTENT", &config)
            .env("FIXTURE_PROVIDER_TOKEN", &token);
        Server::start(cmd, &api, version)
    };
    let first = start();
    let session = api
        .create_session(
            json!({"location":{"directory":project},"title":"watch"}),
            |req| first.call(&req),
        )
        .unwrap();
    let id = session.id();
    let scope = Filter {
        session: Some(id),
        directory: Some(project.to_str().unwrap()),
    };
    api.turn(id, json!({"text":"server-watch-fixture"}), |req| {
        first.call(&req)
    })
    .unwrap();
    let paused = pause(&first, &api, scope, 1);
    session.apply(Action::Wait, |req| first.call(&req)).unwrap();
    let watch = paused.info()["id"].as_str().unwrap().to_owned();
    drop(first);
    fs::write(&restarted, []).unwrap();

    let next = start();
    let send = |req: Request| next.call(&req);
    let restored = paused.reopen(&api, send).expect("recover paused watch");
    restored.change(Change::Resume, send).unwrap();
    // A killed 2.7.0 leader can hold the scheduler lease for 60 seconds.
    // Allow one 30-second election interval, then time delivery separately.
    let takeover = Instant::now();
    let polled = restarted.with_extension("polled");
    while !polled.try_exists().unwrap() {
        assert!(
            takeover.elapsed() < Duration::from_secs(95),
            "no resumed poll with the accepted cursor"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let stopped = pause(&next, &api, scope, 2);
    assert!(stopped.info()["id"] == watch);
    session.apply(Action::Wait, send).unwrap();
    let list = session
        .request(
            "session.message.list",
            &[],
            vec![("order".into(), "desc".into())],
            None,
        )
        .unwrap();
    let page = send(list).unwrap();
    assert_eq!(page.status, 200);
    verify(&page.body.unwrap(), &watch, &payload);
    stopped.reopen(&api, send).unwrap().remove(send).unwrap();
    session.remove(send).unwrap();
    drop(next);
    runtime.block_on(async {
        model
            .exchange(vec![], InputMode::Once, prompt::limits())
            .unwrap()
            .finish()
            .await
            .unwrap();
    });
}
