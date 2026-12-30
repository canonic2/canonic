#![cfg(all(feature = "opencode", feature = "sessions", feature = "relay"))]
use canonic_agent_kit::{
    mcp::{Catalog, Protocol, Questions},
    opencode::{
        api::mcp::{Server, Status},
        mcp::{
            Delivery, Endpoint, Error, Failure, Lease, Plan, Pool, Scope,
            stdio::{Host, Packet, Stdio, Transfer},
        },
        tools::mcp::{self, Exposure, Origin},
    },
    sessions::Limits,
};
use serde_json::{Value, json};
use std::{cell::RefCell, path::Path, process::Command, rc::Rc};
use tokio::runtime::Runtime;

#[derive(Default, Clone)]
struct Events(Rc<RefCell<Vec<String>>>);

struct Driver {
    runtime: Runtime,
    events: Events,
}

impl Host for Driver {
    fn drive(&mut self, operation: Transfer<'_>) -> Result<Packet, Failure> {
        self.runtime.block_on(operation)
    }
    fn notification(&mut self, delivery: &Delivery<'_>, event: &Value) {
        assert_eq!(delivery.directory, Some("project"));
        assert_eq!(delivery.server, Some("docs"));
        self.events
            .0
            .borrow_mut()
            .push(event["method"].as_str().expect("name").to_owned());
    }
    fn input_limit(&self) -> u8 {
        1
    }
    fn answer(
        &mut self,
        delivery: Delivery<'_>,
        questions: Questions<'_>,
    ) -> Result<Value, Failure> {
        assert_eq!(delivery.directory, Some("project"));
        assert!(matches!(
            questions,
            Questions::Legacy {
                method: "tools/call",
                ..
            }
        ));
        Ok(json!({"action":"decline"}))
    }
}

fn launch(mode: &str, directory: &Path, events: &Events) -> Lease<Stdio<Driver>> {
    let node = std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join(format!("node{}", std::env::consts::EXE_SUFFIX)))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("Node fixture");
    let delayed = matches!(mode, "slow" | "dual" | "exit");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join(if delayed {
        "tests/fixtures/opencode-startup.mjs"
    } else {
        "tests/fixtures/opencode-mcp.mjs"
    });
    // Keep home and scratch files private without dropping system runtime paths.
    let mut environment = json!({
        "HOME":directory, "USERPROFILE":directory, "TMPDIR":directory,
        "TEMP":directory, "TMP":directory
    });
    for key in ["SystemRoot", "SystemDrive"] {
        if let Ok(value) = std::env::var(key) {
            environment[key] = value.into();
        }
    }
    let plan = Plan::parse(
        &json!({"servers":{"docs":{
            "type":"local","command":[node,script,mode],"pool":true,"timeout":{"execution":10000},
            "environment":environment
        }}}),
        "docs",
        |_| Some(directory.to_owned()),
    )
    .expect("local");
    let mut capabilities = json!({"elicitation":{"form":{}}});
    if mode == "events" {
        capabilities["extensions"] = json!({canonic_agent_kit::mcp::events::EXTENSION:{}});
    }
    let mut pool = Pool::new(json!({"name":"kit","version":"1"}), capabilities).expect("client");
    if delayed {
        let probe_ms = if mode == "exit" { 5000 } else { 50 };
        pool = pool
            .with_stdio_recovery(std::time::Duration::from_millis(probe_ms))
            .expect("positive probe timeout");
    }
    let scope = Scope {
        principal: "app",
        account: None,
        revision: "1",
        directory: "project",
        workspace: false,
    };
    let mut launches = 0;
    let lease = pool
        .acquire(
            &plan,
            &scope,
            |_| true,
            |attempt| {
                launches += 1;
                let Endpoint::Local {
                    command,
                    cwd,
                    environment,
                } = attempt.plan.endpoint()
                else {
                    panic!("expected local")
                };
                let mut child = Command::new(&command[0]);
                child
                    .args(&command[1..])
                    .current_dir(cwd)
                    .env_clear()
                    .envs(environment);
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("worker");
                Ok(Stdio::new(
                    child,
                    Limits::default(),
                    Driver {
                        runtime,
                        events: events.clone(),
                    },
                ))
            },
        )
        .expect("handshake");
    assert_eq!(
        launches,
        match mode {
            "slow" => 3,
            "legacy" | "dual" | "exit" => 2,
            _ => 1,
        }
    );
    assert_eq!(
        matches!(lease.protocol(), Protocol::Initialize),
        matches!(mode, "legacy" | "dual" | "exit")
    );
    lease
}

#[test]
fn delayed_discovery_recovers_modern_only_and_dual_servers_on_private_children() {
    for mode in ["slow", "dual", "exit"] {
        let root = tempfile::tempdir().unwrap();
        let lease = launch(mode, root.path(), &Events::default());
        assert!(!lease.is_closed());
        let record = std::fs::read_to_string(root.path().join(format!("{mode}.log"))).unwrap();
        let rows: Vec<Value> = record
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let methods: Vec<_> = rows
            .iter()
            .map(|row| row["method"].as_str().unwrap())
            .collect();
        if mode == "slow" {
            assert!(methods.ends_with(&["initialize", "server/discover"]));
            assert_ne!(rows[rows.len() - 2]["id"], rows[rows.len() - 1]["id"]);
        } else if mode == "exit" {
            assert_eq!(methods, ["server/discover", "initialize"]);
        } else {
            assert_eq!(methods.last(), Some(&"initialize"));
        }
    }
}

fn exercise(lease: &Lease<Stdio<Driver>>, read: bool) {
    lease
        .with_client(|client| {
            for catalog in [Catalog::Tools, Catalog::Prompts, Catalog::Resources] {
                client.refresh(catalog).expect("list");
            }
            let process = client.server()["serverInfo"]["version"].clone();
            let server = Server {
                name: "docs".into(),
                status: Status::Connected,
                integration: None,
            };
            let mut tools = mcp::Catalog::new([]);
            tools
                .bind_session(&server, client, false, Some("ses_lookup"), |_| {
                    Some(Exposure::Direct)
                })
                .expect("bind tools");
            tools
                .select_prompts("docs", [], |_, _| true)
                .expect("bind prompts");
            assert_eq!(tools.commands().len(), 1);
            let prepare = || {
                tools
                    .prepare(
                        Origin::Direct { execute: false },
                        "docs_lookup",
                        &json!({"key":"alpha"}),
                        |_, _| true,
                    )
                    .expect("review")
            };
            let queued = prepare();
            if read {
                let result = tools.read("docs", "docs://intro", |_| true).expect("read");
                assert_eq!(result["contents"][0]["text"], "intro");
            } else {
                let call = prepare();
                let result = tools.invoke(call).expect("correlated reply");
                assert_eq!(
                    result["structuredContent"],
                    json!({"pid":process,"key":"alpha","session":"ses_lookup"})
                );
            }
            assert!(tools.invoke(queued).is_err());
            assert_eq!(tools.definitions().count(), 0);
            assert_eq!(tools.commands().len(), 0);
            assert_eq!(tools.resources("docs", |_| true).is_ok(), read);
            drop(tools);
            client
                .refresh(Catalog::Tools)
                .expect("same peer still available");
        })
        .expect("connected");
}

#[test]
fn interleaved_pings_and_changes_preserve_only_the_current_call() {
    for mode in ["auto", "legacy"] {
        let dir = tempfile::tempdir().unwrap();
        let events = Events::default();
        let lease = launch(mode, dir.path(), &events);
        exercise(&lease, false);
        assert_eq!(
            events.0.take(),
            [
                "notifications/tools/list_changed",
                "notifications/prompts/list_changed",
                "notifications/resources/list_changed"
            ]
        );
    }
}

#[test]
fn changes_during_a_read_also_revoke_earlier_approvals() {
    let dir = tempfile::tempdir().unwrap();
    exercise(&launch("auto", dir.path(), &Events::default()), true);
}

#[test]
fn a_change_between_pages_discards_the_whole_list() {
    let dir = tempfile::tempdir().unwrap();
    let lease = launch("drift", dir.path(), &Events::default());
    lease
        .with_client(|client| {
            assert!(client.refresh(Catalog::Tools).is_err());
            assert!(client.catalog(Catalog::Tools).is_none());
            client
                .refresh(Catalog::Resources)
                .expect("connection still healthy");
        })
        .unwrap();
}

#[test]
fn malformed_child_output_closes_the_lease() {
    let dir = tempfile::tempdir().unwrap();
    let lease = launch("broken", dir.path(), &Events::default());
    assert_eq!(
        lease.with_client(|c| c.refresh(Catalog::Tools).is_ok()),
        Err(Error::Delivery)
    );
    assert_eq!(lease.with_client(|_| ()), Err(Error::Closed));
}

#[test]
fn named_streams_keep_their_replies_and_cancellation_off_the_ordinary_channel() {
    use canonic_agent_kit::mcp::events::{self, Notice, Request, Timing};
    let dir = tempfile::tempdir().expect("dir");
    let lease = launch("events", dir.path(), &Events::default());
    let timeout = std::time::Duration::from_secs(10);
    let list = |catalog| {
        lease
            .with_client(|client| {
                client.refresh(catalog).expect("listing");
            })
            .expect("lease");
    };
    list(Catalog::Events);
    let open = |key: &str| {
        lease
            .watch_event(
                Request::new("updated", &json!({"key":key})),
                Timing::opencode(),
                timeout,
                |_, _| true,
            )
            .expect("opened")
    };
    let mut docs = open("docs");
    let other = open("waiting");
    let rejected = open("denied");
    assert!(matches!(docs.receive(timeout), Ok(Notice::Active { .. })));
    list(Catalog::Tools);
    assert_eq!(
        rejected.queued().err(),
        Some(Error::Event(events::Error::Rejected(-32023)))
    );
    assert!(matches!(other.queued(), Ok(Some(Notice::Active { .. }))));
    assert!(matches!(docs.queued(),Ok(Some(Notice::Event(record))) if record.event_id()=="local"));
    assert!(matches!(docs.queued(), Ok(Some(Notice::Complete))));
    assert_eq!(docs.queued().err(), Some(Error::Closed));
    other.cancel(timeout).expect("cancel");
    list(Catalog::Prompts);
}

#[test]
fn two_native_subscriptions_multiplex_updates_and_close_while_reading_a_resource() {
    use canonic_agent_kit::mcp::subscription::{Event, Filter};
    let dir = tempfile::tempdir().unwrap();
    let events = Events::default();
    let lease = launch("streams", dir.path(), &events);
    let timeout = std::time::Duration::from_secs(10);
    let tools = Filter {
        tools_list_changed: true,
        ..Filter::default()
    };
    let files = Filter {
        resource_subscriptions: ["docs://intro".into()].into(),
        ..Filter::default()
    };
    let first = lease.listen(tools.clone(), timeout).unwrap();
    let mut second = lease.listen(files.clone(), timeout).unwrap();
    assert_eq!(second.receive(timeout).unwrap(), Event::Acknowledged(files));
    assert_eq!(first.queued().unwrap(), Some(Event::Acknowledged(tools)));
    assert_eq!(
        second.receive(timeout).unwrap(),
        Event::ResourceUpdated("docs://intro".into())
    );
    let change = || Event::ListChanged("notifications/tools/list_changed");
    assert_eq!(first.queued().unwrap(), Some(change()));
    second.cancel(timeout).unwrap();
    lease
        .with_client(|client| {
            client.refresh(Catalog::Tools).unwrap();
            client.refresh(Catalog::Resources).unwrap();
            assert!(client.catalog(Catalog::Tools).is_some());
            assert_eq!(
                client.read("docs://intro").unwrap()["contents"][0]["text"],
                "stream"
            );
            assert!(client.catalog(Catalog::Tools).is_none());
        })
        .unwrap();
    assert_eq!(first.queued().unwrap(), Some(change()));
    assert_eq!(first.queued().unwrap(), Some(Event::Closed));
    assert_eq!(first.queued(), Err(Error::Closed));
    assert!(events.0.borrow().is_empty());
}
