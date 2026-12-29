//! Disposable binaries, manager roots, and command targets only.
use super::Workspace;
use canonic_supervisor_kit::{
    client::{self, Options},
    endpoint::{self, Root},
    protocol::{Code, Control, Request},
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Fixture {
    workspace: Workspace,
    launcher: PathBuf,
    adb: Option<PathBuf>,
}

impl Fixture {
    fn new() -> Self {
        let workspace = Workspace::new();
        let bin = workspace.path().join("bin");
        fs::create_dir(&bin).unwrap();
        Self {
            workspace,
            launcher: bin.join("testrun"),
            adb: None,
        }
    }

    fn select(&self, binary: &Path) -> String {
        let version = Command::new(binary).arg("--version").output().unwrap();
        assert!(version.status.success());
        let version = String::from_utf8(version.stdout).unwrap();
        let version = version.trim().strip_prefix("testrun ").unwrap();
        let target = format!("{}-apple-darwin", std::env::consts::ARCH);
        let package = self
            .workspace
            .path()
            .join("share/testrun/releases")
            .join(format!("testrun-{version}-{target}"));
        fs::create_dir_all(package.join("bin")).unwrap();
        let image = package.join("bin/testrun");
        fs::copy(binary, &image).unwrap();
        let digest = testrun::hex::encode(&Sha256::digest(fs::read(&image).unwrap()));
        fs::write(
            package.join("BUILD.json"),
            json!({"product":"testrun","version":version,"target":target,"binary_sha256":digest})
                .to_string(),
        )
        .unwrap();
        fs::write(
            package.join(".canonic-installation.json"),
            json!({"format":2,"product":"testrun","version":version,"target":target,"archiveSha256":"a".repeat(64),"binarySha256":digest}).to_string(),
        ).unwrap();
        let pending = self.launcher.with_extension("pending");
        symlink(image, &pending).unwrap();
        fs::rename(pending, &self.launcher).unwrap();
        version.into()
    }

    fn cli(&self, args: &[&str]) -> Value {
        let mut command = Command::new(&self.launcher);
        command
            .current_dir(self.workspace.path())
            .env("TESTRUN_DATA_ROOT", self.workspace.data_root())
            .arg("--json")
            .args(args);
        if let Some(adb) = &self.adb {
            command
                .env("TESTRUN_ADB", adb)
                .env("ANDROID_AVD_HOME", super::NO_AVDS);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}: {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn connect(&self) -> String {
        let root = self.workspace.path().to_str().unwrap();
        let result = self.cli(&["connect", "--kind", "command", "--root", root, "--program", "/bin/sh", "--", "-c", "printf 'hello from %s\\n' \"$$\"; while IFS= read -r line; do printf 'reply: %s\\n' \"$line\"; done"]);
        result["targetId"].as_str().unwrap().into()
    }

    fn retained(&self, target: &str) -> Root {
        let generation = Uuid::parse_str(target.split_once(':').unwrap().1).unwrap();
        self.resource(generation)
    }

    fn resource(&self, generation: Uuid) -> Root {
        Root::explicit(
            self.workspace
                .data_root()
                .join("o")
                .join(generation.simple().to_string()),
        )
        .unwrap()
    }

    fn identity(&self, root: &Root) -> (u32, String, String) {
        let identity = client::connect(root, None, &Options::default()).unwrap();
        let socket = endpoint::connect(root, true, Duration::from_secs(2)).unwrap();
        (
            endpoint::peer_pid(&socket).unwrap(),
            identity.manager_id,
            identity.build,
        )
    }

    fn device_fixture(&mut self) -> String {
        let serial = format!("Acme-{}", Uuid::new_v4().simple());
        self.adb = Some(super::android_contract::fake_adb(
            self.workspace.path(),
            &serial,
        ));
        format!("android:{serial}")
    }

    fn device_owner(&self) -> Root {
        let record: Value = serde_json::from_slice(
            &fs::read(self.workspace.target_records().join("selected.json")).unwrap(),
        )
        .unwrap();
        let generation = Uuid::parse_str(record["epoch"].as_str().unwrap()).unwrap();
        self.resource(generation)
    }

    fn browser_fixture(&self, endpoint: &str) -> String {
        let target = self.browser_connect(endpoint);
        self.browser_ready(&target);
        target
    }

    fn browser_connect(&self, endpoint: &str) -> String {
        let opened = self.cli(&[
            "browser",
            "connect",
            "--engine",
            "chrome",
            "--attach",
            endpoint,
            "--adopt-context",
            "acme",
        ]);
        opened["targetId"].as_str().unwrap().into()
    }

    fn browser_ready(&self, target: &str) {
        let ready = self.cli(&[
            "--target",
            target,
            "browser",
            "status",
            "--wait-ms",
            "10000",
        ]);
        assert_eq!(ready["browser"]["phase"], "ready", "{ready}");
    }

    fn browser_operation(&self, target: &str, request: &str) -> Value {
        let submitted = self.cli(&["--target", target, "browser", "send", request]);
        let id = submitted["operation"]["id"].as_str().unwrap();
        let settled = self.cli(&[
            "--target",
            target,
            "browser",
            "status",
            "--operation-id",
            id,
            "--wait-ms",
            "10000",
        ]);
        assert_eq!(settled["operation"]["outcome"], "succeeded", "{settled}");
        settled["operation"]["result"].clone()
    }
}

#[test]
fn android_actor_uses_a_separate_verified_owner_with_the_existing_device_lease() {
    let mut fixture = Fixture::new();
    let target = fixture.device_fixture();
    let build = fixture.select(Path::new(env!("CARGO_BIN_EXE_testrun")));
    let opened = fixture.cli(&["--target", &target, "connect"]);
    assert_eq!(opened["targetId"], target);
    let owner = fixture.device_owner();
    let manager = Root::explicit(fixture.workspace.data_root()).unwrap();
    assert_ne!(fixture.identity(&owner).0, fixture.identity(&manager).0);
    assert_eq!(fixture.identity(&owner).2, build);
    let observation = fixture.cli(&["--target", &target, "observe"]);
    assert!(
        observation
            .as_object()
            .is_some_and(|fields| !fields.is_empty()),
        "{observation}"
    );
    assert_eq!(
        fixture.cli(&["--target", &target, "disconnect"])["closed"],
        true
    );
}

async fn browser_peer(
    ready: Option<tokio::sync::oneshot::Receiver<()>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!(
        "ws://{}/devtools/browser/acme",
        listener.local_addr().unwrap()
    );
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        if let Some(ready) = ready {
            ready.await.unwrap();
        }
        while let Some(Ok(Message::Text(frame))) = socket.next().await {
            let request: Value = serde_json::from_str(&frame).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "Browser.getVersion" => {
                    json!({"protocolVersion":"1.3","product":"Chrome/999.0.0.0","revision":"acme","userAgent":"Acme QA","jsVersion":"fixture"})
                }
                "Target.getBrowserContexts" => json!({"browserContextIds":["acme"]}),
                "Target.createBrowserContext" => json!({"browserContextId":"acme-new"}),
                "Target.getTargets" => json!({"targetInfos":[]}),
                _ => json!({}),
            };
            socket
                .send(Message::Text(
                    json!({"id":request["id"],"result":result})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
        }
    });
    (endpoint, peer)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_worker_retains_a_disposable_protocol_connection() {
    let fixture = Fixture::new();
    let build = fixture.select(Path::new(env!("CARGO_BIN_EXE_testrun")));
    // Browser connections, even to this fixture peer, need a supported macOS release.
    if fixture.cli(&["browser", "doctor", "--engine", "chrome"])["hostSupported"] == false {
        eprintln!("Skipped: this macOS release does not support browser connections");
        return;
    }
    let (endpoint, peer) = browser_peer(None).await;
    let target = fixture.browser_fixture(&endpoint);
    let manager = Root::explicit(fixture.workspace.data_root()).unwrap();
    let owner = fixture.identity(&fixture.retained(&target));
    assert_eq!(owner.2, build);
    assert_ne!(owner.0, fixture.identity(&manager).0);
    assert_eq!(
        fixture.cli(&["--target", &target, "browser", "disconnect"])["closed"],
        true
    );
    tokio::time::timeout(Duration::from_secs(5), peer)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires two local builds with retained browser and device owners"]
async fn new_coordinator_uses_retained_browser_and_device_and_launches_its_own_owners() {
    let mut fixture = Fixture::new();
    let device = fixture.device_fixture();
    let successor = Path::new(env!("CARGO_BIN_EXE_testrun"));
    let predecessor = std::env::var_os("TESTRUN_HANDOVER_PREDECESSOR").map_or_else(
        || successor.with_file_name("testrun-handover-verified-predecessor"),
        PathBuf::from,
    );
    let old_build = fixture.select(&predecessor);
    assert_eq!(
        fixture.cli(&["--target", &device, "connect"])["targetId"],
        device
    );
    let (finish_preparation, ready) = tokio::sync::oneshot::channel();
    let (endpoint, peer) = browser_peer(Some(ready)).await;
    let browser = fixture.browser_connect(&endpoint);
    let manager = Root::explicit(fixture.workspace.data_root()).unwrap();
    let old_manager = fixture.identity(&manager);
    let old_device = fixture.device_owner();
    let old_device_owner = fixture.identity(&old_device);
    let old_browser_owner = fixture.identity(&fixture.retained(&browser));
    assert_eq!(old_device_owner.2, old_build);
    assert_eq!(old_browser_owner.2, old_build);

    let new_build = fixture.select(successor);
    assert_ne!(new_build, old_build);
    let fallback_program = fixture.connect();
    assert_eq!(fixture.identity(&manager), old_manager);
    assert_eq!(
        fixture.identity(&fixture.retained(&fallback_program)).2,
        old_build
    );
    assert_eq!(
        fixture.cli(&["manager", "status"])["handover"]["phase"],
        "deferred"
    );
    finish_preparation.send(()).unwrap();
    fixture.browser_ready(&browser);
    let contexts = fixture.browser_operation(&browser, r#"{"operation":"context_list"}"#);
    assert_eq!(contexts["items"].as_array().unwrap().len(), 1);

    let program = fixture.connect();
    let new_manager = fixture.identity(&manager);
    assert_ne!(
        new_manager.0,
        old_manager.0,
        "{}",
        fixture.cli(&["manager", "status"])
    );
    assert_eq!(new_manager.2, new_build);
    assert_eq!(fixture.identity(&fixture.retained(&program)).2, new_build);
    let observation = fixture.cli(&["--target", &device, "observe"]);
    assert!(
        observation
            .as_object()
            .is_some_and(|fields| !fields.is_empty()),
        "{observation}"
    );
    assert_eq!(fixture.identity(&fixture.device_owner()), old_device_owner);
    assert_eq!(
        fixture.cli(&["--target", &browser, "browser", "status"])["browser"]["phase"],
        "ready"
    );
    assert_eq!(
        fixture.identity(&fixture.retained(&browser)),
        old_browser_owner
    );
    assert_eq!(
        fixture.browser_operation(&browser, r#"{"operation":"context_list"}"#),
        contexts
    );
    let created = fixture.browser_operation(&browser, r#"{"operation":"context_create"}"#);
    assert_eq!(
        created["context"]["connectionId"],
        browser.split_once(':').unwrap().1
    );

    assert_eq!(
        fixture.cli(&["--target", &device, "disconnect"])["closed"],
        true
    );
    assert_eq!(
        fixture.cli(&["--target", &device, "connect"])["targetId"],
        device
    );
    assert_eq!(fixture.identity(&fixture.device_owner()).2, new_build);
    assert_eq!(
        fixture.cli(&["--target", &device, "disconnect"])["closed"],
        true
    );

    verify_browser_replacement(&fixture, &browser, peer, &new_build).await;
    assert_eq!(
        fixture.cli(&["--target", &program, "disconnect"])["closed"],
        true
    );
    assert_eq!(
        fixture.cli(&["--target", &fallback_program, "disconnect"])["closed"],
        true
    );
}

async fn verify_browser_replacement(
    fixture: &Fixture,
    browser: &str,
    peer: tokio::task::JoinHandle<()>,
    new_build: &str,
) {
    assert_eq!(
        fixture.cli(&["--target", browser, "browser", "disconnect"])["closed"],
        true
    );
    tokio::time::timeout(Duration::from_secs(5), peer)
        .await
        .unwrap()
        .unwrap();
    let (endpoint, peer) = browser_peer(None).await;
    let second = fixture.browser_fixture(&endpoint);
    let created = fixture.browser_operation(&second, r#"{"operation":"context_create"}"#);
    assert_eq!(
        created["context"]["connectionId"],
        second.split_once(':').unwrap().1
    );
    assert_ne!(second, browser);
    assert_eq!(fixture.identity(&fixture.retained(&second)).2, new_build);
    assert_eq!(
        fixture.cli(&["--target", &second, "browser", "disconnect"])["closed"],
        true
    );
    tokio::time::timeout(Duration::from_secs(5), peer)
        .await
        .unwrap()
        .unwrap();
}

fn request(id: &str, name: &str, args: Value) -> Request {
    Request {
        protocol: 8,
        request_id: id.into(),
        requires: vec![],
        payload: json!({"kind":"call","requestId":id,"name":name,"args":args}),
    }
}

fn settled(root: &Root, request: &Request) -> Value {
    let reply = client::call(root, request, &Options::default()).unwrap();
    assert_eq!(reply.code, None, "{:?}", reply.data);
    reply.data
}

#[test]
fn isolated_program_owner_authenticates_the_manager_and_preserves_the_program() {
    let fixture = Fixture::new();
    let build = fixture.select(Path::new(env!("CARGO_BIN_EXE_testrun")));
    let target = fixture.connect();
    let manager = Root::explicit(fixture.workspace.data_root()).unwrap();
    let owner = fixture.retained(&target);
    let (manager_pid, incarnation, _) = fixture.identity(&manager);
    let (owner_pid, worker, owner_build) = fixture.identity(&owner);
    assert_ne!(owner_pid, manager_pid);
    assert_eq!(owner_build, build);

    let forged = client::call(&owner, &Request {
        protocol: 1,
        request_id: "acme-forged".into(),
        requires: vec!["testrun_program_owner_v1".into()],
        payload: json!({"owner":worker,"coordinator":incarnation,"name":"program_disconnect","args":{"targetId":target}}),
    }, &Options::default()).unwrap();
    assert_eq!(forged.data["code"], "OWNER_UNAVAILABLE");
    let drain = client::control(
        &owner,
        &Control {
            control_version: 1,
            request_id: "acme-forged-drain".into(),
            action: "drain".into(),
            manager_id: Some(worker),
            requires: vec![],
            arguments: Value::Null,
        },
        &Options::default(),
    )
    .unwrap();
    assert_eq!(drain.code, Some(Code::UnknownAction));
    waiters_leave_capacity_for_input(&manager, &target);
    let result = fixture.cli(&["--target", &target, "observe"]);
    assert_eq!(result["targetId"], target);
    assert_eq!(
        fixture.cli(&["--target", &target, "disconnect"])["closed"],
        true
    );
}

fn waiters_leave_capacity_for_input(manager: &Root, target: &str) {
    std::thread::scope(|threads| {
        let (send, replies) = mpsc::channel();
        for index in 0..8 {
            let waiting = client::submit(
                manager,
                &request(
                    &format!("acme-wait-{index}"),
                    "program_wait",
                    json!({"targetId":target,"text":"reply: ping","timeoutMs":15000}),
                ),
                &Options::default(),
            )
            .unwrap();
            let send = send.clone();
            threads.spawn(move || {
                let result = waiting.result_with_timeout(Some(Duration::from_secs(20)));
                let _ = send.send(result);
            });
        }
        // The early refusals establish that the retained target has reached
        // its read allowance while the other requests still await input.
        for _ in 0..4 {
            let reply = replies
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(reply.data["code"], "OVERLOADED", "{:?}", reply.data);
            assert_eq!(reply.data["details"]["dispatched"], false);
        }
        let action = request(
            "acme-ping",
            "program_act",
            json!({"targetId":target,"actions":[{"action":"type","text":"ping\n"}]}),
        );
        assert_eq!(settled(manager, &action)["targetId"], target);
        for _ in 0..4 {
            let reply = replies
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(reply.code, None, "{:?}", reply.data);
            assert_eq!(reply.data["outcome"], "settled");
        }
    });
}

#[test]
fn unexpected_manager_exit_releases_the_program_without_adoption() {
    let fixture = Fixture::new();
    fixture.select(Path::new(env!("CARGO_BIN_EXE_testrun")));
    let target = fixture.connect();
    let manager = Root::explicit(fixture.workspace.data_root()).unwrap();
    let owner = fixture.retained(&target);
    let ready = request(
        "acme-ready",
        "program_wait",
        json!({"targetId":target,"text":"hello from","timeoutMs":2500}),
    );
    assert_eq!(settled(&manager, &ready)["outcome"], "settled");
    let observation = fixture.cli(&["--target", &target, "observe"]);
    let child: i32 = observation["output"]["text"]
        .as_str()
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .strip_prefix("hello from ")
        .unwrap()
        .parse()
        .unwrap();
    let manager_pid = i32::try_from(fixture.identity(&manager).0).unwrap();
    // SAFETY: the fixture's private manager socket supplied this PID.
    assert_eq!(unsafe { libc::kill(manager_pid, libc::SIGKILL) }, 0);
    let deadline = Instant::now() + Duration::from_secs(20);
    // SAFETY: signal zero checks existence of the fixture child and has no effects.
    while owner.leased().unwrap() || unsafe { libc::kill(child, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "The retained program did not settle after manager loss"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let replacement = fixture.connect();
    assert_ne!(replacement, target);
    assert_eq!(
        fixture.cli(&["--target", &replacement, "disconnect"])["closed"],
        true
    );
}

#[test]
#[ignore = "requires two locally built Testrun releases; set TESTRUN_HANDOVER_PREDECESSOR"]
fn installed_new_release_adopts_the_same_program_and_starts_a_new_release_owner() {
    let fixture = Fixture::new();
    let successor = Path::new(env!("CARGO_BIN_EXE_testrun"));
    let old = std::env::var_os("TESTRUN_HANDOVER_PREDECESSOR").map_or_else(
        || successor.with_file_name("testrun-handover-verified-predecessor"),
        PathBuf::from,
    );
    assert!(
        old.is_file(),
        "select the local predecessor build at {}",
        old.display()
    );
    let old_build = fixture.select(&old);
    let target = fixture.connect();
    let manager = Root::explicit(fixture.workspace.data_root()).unwrap();
    let old_manager = fixture.identity(&manager);
    let retained = fixture.retained(&target);
    let old_owner = fixture.identity(&retained);
    let ready = request(
        "acme-ready",
        "program_wait",
        json!({"targetId":target,"text":"hello from","timeoutMs":2500}),
    );
    assert_eq!(settled(&manager, &ready)["outcome"], "settled");
    let action = request(
        "acme-predecessor-action",
        "program_act",
        json!({"targetId":target,"actions":[{"action":"type","text":"old coordinator\n"}]}),
    );
    assert_eq!(settled(&manager, &action)["targetId"], target);
    let before = fixture.cli(&["--target", &target, "observe"]);
    let new_build = fixture.select(successor);
    assert_ne!(old_build, new_build);
    let new_target = fixture.connect();
    let observed = fixture.cli(&["--target", &target, "observe"]);
    assert_eq!(observed["targetId"], target);
    let new_manager = fixture.identity(&manager);
    assert_ne!(
        old_manager.0,
        new_manager.0,
        "handover status {}\nowner log {}",
        fixture.cli(&["manager", "status"]),
        fs::read_to_string(fixture.workspace.data_root().join("owner.log")).unwrap_or_default()
    );
    assert_ne!(old_manager.1, new_manager.1);
    assert_eq!(new_manager.2, new_build);
    assert_eq!(fixture.identity(&retained), old_owner);
    assert_eq!(
        before["output"]["text"].as_str().unwrap().lines().next(),
        observed["output"]["text"].as_str().unwrap().lines().next()
    );
    let repeated = client::call(&manager, &action, &Options::default()).unwrap();
    assert_eq!(repeated.data["code"], "OUTCOME_UNKNOWN");

    assert_ne!(new_target, target);
    let new_owner = fixture.identity(&fixture.retained(&new_target));
    assert_eq!(new_owner.2, new_build);
    assert_ne!(new_owner.0, new_manager.0);
    assert_ne!(new_owner.0, old_owner.0);
    for target in [&target, &new_target] {
        assert_eq!(
            fixture.cli(&["--target", target, "disconnect"])["closed"],
            true
        );
    }
}
