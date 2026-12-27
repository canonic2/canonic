//! Subscription streams share the dispatcher without occupying tool workers.
use crate::fixture::{self, Events, Host, Latch, Script, WAIT};
use canonic_mcp_kit::{
    Catalog, Change, Client, ModernOptions, Resource, ResourceCatalog, RpcError, ServerInfo,
    SubscriptionOptions, ToolResult, modern, rpc,
    stdio::{ChangeSender, Context, Handler, Options, Outcome, Request, SendChangeError},
    subscription::SUBSCRIPTION_KEY,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

struct Producer {
    sender: mpsc::Sender<ChangeSender>,
    script: Script,
}

impl Handler for Producer {
    fn connected(&self, changes: ChangeSender) {
        self.sender.send(changes).expect("producer receiver");
    }
    fn initialize(&self, client: &Client) -> Result<ServerInfo, RpcError> {
        self.script.initialize(client)
    }
    fn call(&self, request: Request, context: &Context) -> Outcome {
        self.script.call(request, context)
    }
}

fn options() -> Options {
    let mut options = Options::default();
    options.session.modern = Some(ModernOptions::new(ServerInfo::new("acme", "1")));
    options.session.subscriptions = Some(SubscriptionOptions {
        resource_uris: vec!["acme://report".into()],
        ..SubscriptionOptions::default()
    });
    options.session.resources = Some(Arc::new(
        ResourceCatalog::new(vec![Resource::new("acme://report", "report")], vec![])
            .expect("valid resources"),
    ));
    options
}

fn start(script: Script, options: Options) -> (Host, ChangeSender) {
    let (sender, receiver) = mpsc::channel();
    let host = Host::start_with(
        Arc::new(Producer { sender, script }),
        fixture::catalog(),
        options,
    );
    (
        host,
        receiver.recv_timeout(WAIT).expect("connection producer"),
    )
}

fn request(id: Value, method: &str, mut params: Value) -> Value {
    params["_meta"][modern::VERSION_KEY] = json!(modern::PROTOCOL_VERSION);
    params["_meta"][modern::CAPABILITIES_KEY] = json!({});
    rpc::request(id, method, params)
}

fn listen(host: &Host, id: Value, filters: Value) -> Value {
    let expected = id.clone();
    let mut params = json!({});
    params["notifications"] = filters;
    host.send(&request(id, "subscriptions/listen", params));
    let ack = host.recv();
    assert_eq!(ack["method"], "notifications/subscriptions/acknowledged");
    assert_eq!(ack["params"]["_meta"][SUBSCRIPTION_KEY], expected);
    ack
}

fn assert_cancelled(frame: &Value, id: &Value) {
    assert_eq!(frame["method"], "notifications/cancelled");
    assert!(frame.get("id").is_none());
    assert_eq!(&frame["params"]["requestId"], id);
    assert_eq!(&frame["params"]["_meta"][SUBSCRIPTION_KEY], id);
}

fn assert_closed(frames: &[Value], id: &Value) {
    assert_eq!(frames.len(), 2);
    assert_cancelled(&frames[0], id);
    assert_eq!(&frames[1]["id"], id);
    assert_eq!(frames[1]["result"]["resultType"], "complete");
    assert_eq!(&frames[1]["result"]["_meta"][SUBSCRIPTION_KEY], id);
}

#[test]
fn bus_isolates_server_groups_and_keeps_per_stream_filters() {
    use canonic_mcp_kit::subscription::{Bus, BusError, MemoryBus};
    let bus = MemoryBus::new(3).expect("capacity");
    let connect = || start(Script::new(|_, _| panic!("no handlers")), options());
    let (a, one) = connect();
    let (b, two) = connect();
    let (c, other) = connect();
    let _first = bus.subscribe("acme", one).expect("first");
    let second = bus.subscribe("acme", two).expect("second");
    let _third = bus.subscribe("other", other.clone()).expect("third");
    assert!(matches!(
        bus.subscribe("acme", other),
        Err(BusError::Capacity)
    ));
    listen(
        &a,
        json!(1),
        json!({"resourceSubscriptions":["acme://report"]}),
    );
    listen(&b, json!(2), json!({"toolsListChanged":true}));
    listen(
        &c,
        json!(3),
        json!({"toolsListChanged":true,"resourceSubscriptions":["acme://report"]}),
    );
    let report = Change::ResourceUpdated("acme://report".into());
    assert_eq!(bus.publish("acme", &report).expect("publish").queued, 2);
    let tools = Change::Tools(Arc::new(Catalog::new(vec![]).expect("empty")));
    assert_eq!(bus.publish("acme", &tools).expect("replace").queued, 2);
    assert_eq!(a.recv()["method"], "notifications/resources/updated");
    assert_eq!(b.recv()["method"], "notifications/tools/list_changed");
    a.assert_quiet();
    b.assert_quiet();
    c.assert_quiet();
    drop(second);
    assert_eq!(bus.publish("acme", &report).expect("publish").queued, 1);
    assert_eq!(a.recv()["params"]["uri"], "acme://report");
    for host in [a, b, c] {
        host.finish().0.expect("disconnect");
    }
}

#[test]
fn subscriptions_apps_only_replacement_preserves_ui_and_notifies_the_host() {
    let mut options = options();
    options.session.resources = None;
    options
        .session
        .subscriptions
        .as_mut()
        .unwrap()
        .resource_uris
        .clear();
    options.session.apps = Some(Arc::new(
        canonic_mcp_kit::AppsCatalog::new(vec![canonic_mcp_kit::UiResource::new(
            "ui://acme/status",
            "Status",
            "<p>Healthy</p>",
        )])
        .unwrap(),
    ));
    let (host, changes) = start(
        Script::new(|_, _| panic!("UI reads bypass the handler")),
        options,
    );
    let ack = listen(&host, json!("stream"), json!({"resourcesListChanged":true}));
    assert_eq!(ack["params"]["notifications"]["resourcesListChanged"], true);
    changes
        .send(Change::Resources(Arc::new(
            ResourceCatalog::new(vec![Resource::new("acme://report", "Report")], vec![]).unwrap(),
        )))
        .unwrap();
    assert_eq!(
        host.recv()["method"],
        "notifications/resources/list_changed"
    );
    host.send(&request(json!(1), "resources/list", json!({})));
    let list = host.recv();
    let uris: Vec<_> = list["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["uri"].as_str().unwrap())
        .collect();
    assert_eq!(uris, vec!["acme://report", "ui://acme/status"]);
    host.send(&request(
        json!(2),
        "resources/read",
        json!({"uri":"ui://acme/status"}),
    ));
    assert_eq!(
        host.recv()["result"]["contents"][0]["text"],
        "<p>Healthy</p>"
    );
    host.finish().0.unwrap();
}

#[test]
fn subscriptions_driver_delivers_while_busy_and_keeps_progress_on_its_rpc() {
    use canonic_mcp_kit::stdio::{FrameKind, ObservationKind as Kind, Settlement};
    let (observation, observed) = canonic_mcp_kit::stdio::observation_channel(4096).unwrap();
    let mut options = options();
    options.observations = Some(observation.clone().with_rpc_ids(true));
    let events = Events::new();
    let worker_events = events.clone();
    let latch = Latch::default();
    let worker_latch = latch.clone();
    let (host, changes) = start(
        Script::new(move |_, context| {
            worker_events.record("started");
            worker_latch.wait(context);
            assert!(context.progress(1.0, Some(1.0), Some("ready")));
            Outcome::Tool(ToolResult::success(vec![]))
        }),
        options,
    );
    listen(
        &host,
        json!("stream"),
        json!({"toolsListChanged":true,"resourceSubscriptions":["acme://report"]}),
    );
    let mut call = request(json!(1), "tools/call", json!({"name":"acme_probe"}));
    call["params"]["_meta"]["progressToken"] = json!("tool-progress");
    host.send(&call);
    assert_eq!(events.next(), "started");
    changes
        .send(Change::ResourceUpdated("acme://unknown".into()))
        .unwrap();
    changes
        .send(Change::ResourceUpdated("acme://report".into()))
        .unwrap();
    let update = host.recv();
    assert_eq!(update["method"], "notifications/resources/updated");
    assert_eq!(update["params"]["uri"], "acme://report");
    assert_eq!(update["params"]["_meta"][SUBSCRIPTION_KEY], "stream");
    latch.release();
    let progress = host.recv();
    assert_eq!(progress["method"], "notifications/progress");
    assert_eq!(progress["params"]["progressToken"], "tool-progress");
    assert!(progress["params"]["_meta"].get(SUBSCRIPTION_KEY).is_none());
    assert_eq!(host.recv()["id"], 1);
    let (result, remaining) = host.finish();
    result.unwrap();
    assert_closed(&remaining, &json!("stream"));
    assert!(matches!(
        changes.send(Change::ResourceUpdated("acme://report".into())),
        Err(SendChangeError::Closed(_))
    ));
    let records: Vec<_> = observed.try_iter().collect();
    assert_eq!(observation.dropped(), 0);
    let stream: Vec<_> = records
        .iter()
        .filter(|record| record.rpc_id.as_deref() == Some(&json!("stream")))
        .collect();
    assert_eq!(
        stream
            .iter()
            .filter(|record| record.kind == Kind::StreamOpened)
            .count(),
        1
    );
    assert_eq!(
        stream
            .iter()
            .filter(|record| record.kind == Kind::StreamClosed)
            .count(),
        1
    );
    assert_eq!(
        stream
            .iter()
            .filter(|record| record.kind == Kind::Settled(Settlement::Reply))
            .count(),
        1
    );
    assert_eq!(
        stream
            .iter()
            .filter(|record| record.kind == Kind::Released)
            .count(),
        1
    );
    assert_eq!(
        stream
            .iter()
            .filter(|record| matches!(
                record.kind,
                Kind::Frame {
                    kind: FrameKind::Subscription,
                    ..
                }
            ))
            .count(),
        4
    );
}

#[test]
fn subscriptions_driver_replaces_catalog_and_cancel_releases_id() {
    use canonic_mcp_kit::stdio::{ObservationKind as Kind, Settlement};

    let (observation, observed) = canonic_mcp_kit::stdio::observation_channel(4096).unwrap();
    let mut options = options();
    options.session.legacy_protocols = false;
    options.observations = Some(observation.clone().with_rpc_ids(true));
    let (host, changes) = start(Script::new(|_, _| panic!("no worker dispatch")), options);
    listen(&host, json!(8), json!({"toolsListChanged":true}));
    changes
        .send(Change::Tools(Arc::new(Catalog::new(vec![]).unwrap())))
        .unwrap();
    let notification = host.recv();
    assert_eq!(notification["method"], "notifications/tools/list_changed");
    assert_eq!(notification["params"]["_meta"][SUBSCRIPTION_KEY], 8);
    host.cancel(8);
    host.send(&request(json!(8), "tools/list", json!({})));
    let listed = host.recv();
    assert_eq!(listed["id"], 8);
    assert_eq!(listed["result"]["tools"], json!([]));
    listen(&host, json!("8"), json!({}));
    let (result, remaining) = host.finish();
    result.unwrap();
    assert_closed(&remaining, &json!("8"));
    let records: Vec<_> = observed.try_iter().collect();
    assert_eq!(observation.dropped(), 0);
    let stream = records
        .iter()
        .find(|record| {
            record.kind == Kind::StreamOpened && record.rpc_id.as_deref() == Some(&json!(8))
        })
        .unwrap()
        .request;
    let stream_records: Vec<_> = records
        .iter()
        .filter(|record| record.request == stream)
        .collect();
    for kind in [
        Kind::StreamClosed,
        Kind::Settled(Settlement::Cancelled),
        Kind::Released,
    ] {
        assert_eq!(
            stream_records
                .iter()
                .filter(|record| record.kind == kind)
                .count(),
            1
        );
    }
    assert_eq!(
        stream_records
            .iter()
            .filter(|record| matches!(record.kind, Kind::Settled(_)))
            .count(),
        1
    );
    let related: Vec<_> = records
        .iter()
        .filter(|record| record.kind == Kind::Related(stream))
        .collect();
    assert_eq!(related.len(), 1);
    assert_ne!(related[0].request, stream);
    assert!(
        records
            .iter()
            .any(|record| record.request == related[0].request
                && record.kind == Kind::Settled(Settlement::NoReply))
    );
}

#[test]
fn subscriptions_driver_expires_without_worker_timeout_or_new_input() {
    let mut options = options();
    options.session.subscriptions.as_mut().unwrap().timeout = Duration::from_millis(30);
    let (host, _) = start(Script::new(|_, _| panic!("no workers")), options);
    listen(&host, json!("expiry"), json!({}));
    assert_closed(&[host.recv(), host.recv()], &json!("expiry"));
    let (result, remaining) = host.finish();
    result.unwrap();
    assert_eq!(remaining, Vec::<Value>::new());
}

#[test]
fn subscriptions_driver_refuses_oversized_ack_and_releases_id() {
    let uri = format!("acme://{}", "x".repeat(1500));
    let mut options = options();
    options.max_output_bytes = 1024;
    options
        .session
        .subscriptions
        .as_mut()
        .unwrap()
        .resource_uris = vec![uri.clone()];
    let (host, _) = start(Script::new(|_, _| panic!("no workers")), options);
    host.send(&request(
        json!(1),
        "subscriptions/listen",
        json!({"notifications":{"resourceSubscriptions":[uri]}}),
    ));
    let refused = host.recv();
    assert_eq!(refused["error"]["code"], rpc::INTERNAL_ERROR);
    let escaped = json!("\0".repeat(rpc::MAX_ID_BYTES));
    host.send(&request(
        escaped.clone(),
        "subscriptions/listen",
        json!({"notifications":{}}),
    ));
    let refused = host.recv();
    assert_eq!(refused["id"], escaped);
    assert_eq!(refused["error"]["code"], rpc::INTERNAL_ERROR);
    listen(&host, json!(1), json!({}));
    let (result, remaining) = host.finish();
    result.unwrap();
    assert_closed(&remaining, &json!(1));
}

#[test]
fn subscriptions_independent_runtime_owns_ack_timer_and_graceful_completion() {
    let mut session =
        canonic_mcp_kit::Session::try_new(fixture::catalog(), options().session).unwrap();
    let canonic_mcp_kit::Inbound::Subscription { id, acknowledged } =
        session.receive_value(request(
            json!("direct"),
            "subscriptions/listen",
            json!({"notifications":{"toolsListChanged":true}}),
        ))
    else {
        panic!("listen")
    };
    assert_eq!(acknowledged["params"]["_meta"][SUBSCRIPTION_KEY], id);
    let frames = session
        .publish(Change::Tools(Arc::new(Catalog::new(vec![]).unwrap())))
        .unwrap();
    assert_eq!(frames[0]["method"], "notifications/tools/list_changed");
    assert!(session.subscription_wait().is_some());
    let expired =
        session.expire_subscriptions(std::time::Instant::now() + Duration::from_secs(301));
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0]["id"], id);
    assert_eq!(expired[0]["result"]["_meta"][SUBSCRIPTION_KEY], id);
    assert!(session.end_subscription(&id).is_none());
    assert_eq!(session.outstanding(), 0);
    assert!(session.request_context(&id).is_none());
}

#[test]
fn subscriptions_worker_rejects_disabled_catalog_without_losing_reply() {
    let publisher = Arc::new(Mutex::new(None::<ChangeSender>));
    let worker = publisher.clone();
    let (host, changes) = start(
        Script::new(move |_, _| {
            let sender = worker.lock().unwrap().clone().expect("connection sender");
            let prompts = Arc::new(canonic_mcp_kit::PromptCatalog::new(vec![]).unwrap());
            assert!(matches!(
                sender.send(Change::Prompts(prompts)),
                Err(SendChangeError::Invalid(_))
            ));
            Outcome::Tool(ToolResult::success(vec![]))
        }),
        options(),
    );
    *publisher.lock().unwrap() = Some(changes);
    listen(&host, json!("stream"), json!({"toolsListChanged":true}));
    host.send(&request(
        json!(1),
        "tools/call",
        json!({"name":"acme_echo"}),
    ));
    let reply = host.recv();
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["isError"], false);
    host.send(&request(json!(2), "prompts/list", json!({})));
    assert_eq!(host.recv()["error"]["code"], rpc::METHOD_NOT_FOUND);
    let (result, remaining) = host.finish();
    result.unwrap();
    assert_closed(&remaining, &json!("stream"));
}

#[test]
fn subscriptions_driver_refuses_oversized_final_result_on_expiry_and_eof() {
    for expiry in [true, false] {
        let mut options = options();
        options.max_output_bytes = 1024;
        options.session.modern.as_mut().unwrap().server.title = Some("x".repeat(2048));
        if expiry {
            options.session.subscriptions.as_mut().unwrap().timeout = Duration::from_millis(30);
        }
        let (mut host, _) = start(Script::new(|_, _| panic!("no worker dispatch")), options);
        listen(&host, json!("oversized-final"), json!({}));
        if !expiry {
            host.close();
        }
        assert_cancelled(&host.recv(), &json!("oversized-final"));
        let refused = host.recv();
        assert_eq!(refused["id"], "oversized-final");
        assert_eq!(refused["error"]["code"], rpc::INTERNAL_ERROR);
        assert!(refused.get("result").is_none());
        let (result, remaining) = host.finish();
        result.unwrap();
        assert_eq!(remaining, Vec::<Value>::new());
    }
}

#[test]
fn subscriptions_driver_reports_resource_composition_failure() {
    struct Conflict(Change);
    impl Handler for Conflict {
        fn connected(&self, sender: ChangeSender) {
            sender
                .send(self.0.clone())
                .expect("resource change queued before input");
        }
        fn initialize(&self, _: &Client) -> Result<ServerInfo, RpcError> {
            panic!("no initialization")
        }
        fn call(&self, _: Request, _: &Context) -> Outcome {
            panic!("no worker dispatch")
        }
    }
    let mut options = options();
    options.session.skills = Some(Arc::new(
        canonic_mcp_kit::SkillCatalog::new(vec![canonic_mcp_kit::SkillDefinition::new(
            "skill://acme/status",
            vec![canonic_mcp_kit::SkillFile::text(
                "SKILL.md",
                "---\nname: status\ndescription: Inspect Acme status.\n---\nRead status.\n",
            )],
        )])
        .unwrap(),
    ));
    let change = Change::Resources(Arc::new(
        ResourceCatalog::new(
            vec![Resource::new("skill://acme/status/SKILL.md", "collision")],
            vec![],
        )
        .unwrap(),
    ));
    let result = canonic_mcp_kit::stdio::serve(
        Arc::new(Conflict(change)),
        fixture::catalog(),
        std::io::Cursor::new(Vec::<u8>::new()),
        Vec::<u8>::new(),
        &options,
    );
    let Err(canonic_mcp_kit::stdio::ServeError::Configuration(error)) = result else {
        panic!("resource composition must fail");
    };
    assert!(error.0.contains("skill://acme/status/SKILL.md"));
}
