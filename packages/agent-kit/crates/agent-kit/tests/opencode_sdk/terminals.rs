use super::super::inventory::read;
use super::*;
use canonic_agent_kit::opencode::api::terminal::Record;

fn check_ticket(ticket: &Value) {
    assert!(
        ticket["ticket"].as_str().is_some_and(|v| !v.is_empty())
            && ticket["expires_in"].as_u64().unwrap() > 0,
        "attachment ticket"
    );
}

async fn create(host: &mut Host, directory: &Path, input: &Value) -> Value {
    let mapper = directory.join("failure.mjs");
    std::fs::write(
        &mapper,
        include_bytes!("../fixtures/opencode-pty-failure.mjs"),
    )
    .unwrap();
    let ticket = host
        .start(
            Target::Operation("experimental.persistentPty.create"),
            Input::Json(input),
            &Headers::new(),
        )
        .await
        .unwrap();
    let (outcome, class) = host
        .poll_with_failure(&ticket, 12_000, &mapper)
        .await
        .unwrap();
    observe(&ticket, &outcome);
    let Poll::Complete(Output::Json(record)) = outcome else {
        let root = directory.parent().unwrap().join("s/opencode/pty");
        let registered = std::fs::read_dir(&root).is_ok_and(|paths| {
            paths
                .flatten()
                .any(|p| p.path().join("service.json").is_file())
        });
        panic!("daemon creation failed {class:?}, registration {registered}");
    };
    record
}

pub(in super::super) async fn handoff(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    directory: &Path,
) {
    use canonic_agent_kit::opencode::api::terminal::prepare_restart;
    use std::time::{SystemTime, UNIX_EPOCH};
    let Mode::EmbeddedWithOptions {
        options,
        plugins,
        transport,
    } = mode
    else {
        panic!("embedded host")
    };
    let mut first = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let session = read(
        &mut first,
        "session.create",
        &json!({"location":{"directory":directory}}),
    )
    .await;
    let id = session["id"].as_str().unwrap();
    let initial = json!({"command":"/bin/sh","args":["-c","echo ready && exec /bin/sleep 45"],"cwd":directory,"title":"service","env":{},"sessionID":id,"size":{"cols":80,"rows":24}});
    let mut record = Record::bind(Some(id), create(&mut first, directory, &initial).await).unwrap();
    let key = record.key();
    let previous = screen(&mut first, &mut record).await;
    let Output::Json(mut response) = offline_request(
        &mut first,
        "experimental.persistentPty.handoff",
        Input::Omitted,
    )
    .await
    else {
        panic!("handoff")
    };
    first.close().await.unwrap();
    let mut next = options.clone();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap();
    let root = directory.parent().unwrap().join("s");
    prepare_restart(
        &mut next,
        response["handoff"].take(),
        now,
        |path, instance| {
            let Ok(service) = Path::new(path).canonicalize() else {
                return false;
            };
            if service.parent() != Some(root.join("opencode/pty").as_path())
                || service != Path::new(path)
            {
                return false;
            }
            let data = std::fs::read(service.join("service.json")).unwrap();
            let registration: Value = serde_json::from_slice(&data).unwrap();
            registration["instance_id"] == instance
                && Path::new(registration["socket"].as_str().unwrap())
                    .canonicalize()
                    .is_ok_and(|p| p.starts_with(&root))
        },
    )
    .expect("private daemon admission");
    let next_mode = Mode::EmbeddedWithOptions {
        options: &next,
        plugins,
        transport,
    };
    let mut second = Host::open(command(), module, next_mode, 2, limits())
        .await
        .unwrap();
    drop(next);
    let restored = read(&mut second, "experimental.persistentPty.get", &key).await;
    assert!(restored["status"] == "running");
    record.refresh(restored).expect("same process and session");
    let current = screen(&mut second, &mut record).await;
    assert!(current == previous, "recovered terminal contents");
    assert!(
        offline_request(
            &mut second,
            "experimental.persistentPty.shutdown",
            Input::Omitted
        )
        .await
            == Output::Undefined
    );
    second.close().await.unwrap();
}

async fn screen(host: &mut Host, record: &mut Record) -> String {
    let key = record.key();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let data = read(host, "experimental.persistentPty.snapshot", &key).await;
            let snapshot = record.snapshot(data, 1024 * 1024).unwrap();
            if snapshot.text.contains("ready") {
                assert!(!snapshot.checkpoint.is_empty());
                break snapshot.text;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("terminal contents")
}

impl Project<'_> {
    pub(super) async fn terminal(&mut self, directory: &Path) {
        let input =
            json!({"command":"/bin/sleep","args":["15"],"cwd":directory,"title":"one","env":{}});
        let mut record = Record::bind(None, self.data("pty.create", &input).await).unwrap();
        let key = record.key();
        let list = self.data("pty.list", &json!({})).await;
        assert!(list.as_array().unwrap().contains(record.info()));
        let before = self.data("pty.get", &key).await;
        let args = record
            .edit(&before, json!({"title":"two","size":{"cols":90,"rows":31}}))
            .unwrap();
        record
            .refresh(self.data("pty.update", &args).await)
            .unwrap();
        assert!(record.info()["title"] == "two" && record.info()["status"] == "running");
        let mut request = key.clone();
        request["x-opencode-ticket"] = "1".into();
        check_ticket(&self.data("pty.connect.token", &request).await);
        let fresh = self.data("pty.get", &key).await;
        self.empty("pty.remove", &record.removal(&fresh).unwrap())
            .await;
        let list = self.data("pty.list", &json!({})).await;
        assert!(list.as_array().unwrap().is_empty());
    }

    pub(super) async fn persistent(&mut self, directory: &Path) {
        let session = read(
            self.host,
            "session.create",
            &json!({"location":{"directory":directory}}),
        )
        .await;
        let id = session["id"].as_str().unwrap();
        let scope = json!({"sessionID":id});
        let input = json!({"command":"/bin/sh","args":["-c","echo ready && exec /bin/sleep 15"],"cwd":directory,"title":"one","env":{},"sessionID":id,"size":{"cols":80,"rows":24}});
        let created = create(self.host, directory, &input).await;
        let mut record = Record::bind(Some(id), created).unwrap();
        let key = record.key();
        let list = read(self.host, "experimental.persistentPty.list", &scope).await;
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["id"] == key["ptyID"] && entry["sessionID"] == id)
        );
        let before = read(self.host, "experimental.persistentPty.get", &key).await;
        let edit = record.edit(&before, json!({"title":"changed"})).unwrap();
        record
            .refresh(read(self.host, "experimental.persistentPty.update", &edit).await)
            .unwrap();
        assert!(record.info()["userTitle"] == "changed");
        let mut ticket = key.clone();
        ticket["x-opencode-ticket"] = "1".into();
        check_ticket(
            &read(
                self.host,
                "experimental.persistentPty.connectToken",
                &ticket,
            )
            .await,
        );
        screen(self.host, &mut record).await;
        // No controller has selected a current terminal in this session.
        let recent = read(self.host, "experimental.persistentPty.read", &scope).await;
        assert!(recent.is_null());
        let latest = read(self.host, "experimental.persistentPty.get", &key).await;
        let args = record.removal(&latest).unwrap();
        assert!(
            offline_call(self.host, "experimental.persistentPty.remove", &args).await
                == Output::Undefined
        );
        let Output::Json(reply) = offline_request(
            self.host,
            "experimental.persistentPty.handoff",
            Input::Omitted,
        )
        .await
        else {
            panic!("handoff")
        };
        let handoff = &reply["handoff"];
        assert!(
            handoff["ticket"]
                .as_str()
                .is_some_and(|token| !token.is_empty())
        );
        let service = Path::new(handoff["directory"].as_str().unwrap())
            .canonicalize()
            .unwrap();
        assert!(service.starts_with(directory.parent().unwrap()));
        // Registration contains a private token. Check only the socket's
        // canonical location and never format the registration itself.
        let data = std::fs::read(service.join("service.json")).unwrap();
        let registration: Value = serde_json::from_slice(&data).unwrap();
        let socket = Path::new(registration["socket"].as_str().unwrap())
            .canonicalize()
            .unwrap();
        assert!(socket.starts_with(directory.parent().unwrap().join("s")));
        assert!(
            offline_request(
                self.host,
                "experimental.persistentPty.shutdown",
                Input::Omitted
            )
            .await
                == Output::Undefined
        );
    }
}
