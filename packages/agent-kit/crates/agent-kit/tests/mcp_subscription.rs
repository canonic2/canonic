#![cfg(feature = "relay")]
use canonic_agent_kit::{
    mcp::{
        Catalog, Client, Connection, Protocol, Tools, Wire,
        subscription::{self, Event, Filter},
    },
    relay,
};
use canonic_mcp_kit::{modern, rpc, subscription::SUBSCRIPTION_KEY};
use serde_json::{Value, json};

struct Server;
impl Wire for Server {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        let result = match frame["method"].as_str() {
            Some("server/discover") => {
                json!({"supportedVersions":[modern::PROTOCOL_VERSION],"capabilities":{"tools":{"listChanged":true},"resources":{"subscribe":true}}})
            }
            Some("initialize") => {
                json!({"serverInfo":{"name":"demo","version":"1"},"protocolVersion":canonic_mcp_kit::LATEST_PROTOCOL_VERSION,"capabilities":{}})
            }
            Some("notifications/initialized") => return Ok(None),
            Some("tools/list") => {
                json!({"tools":[{"name":"read","inputSchema":{"type":"object"}}]})
            }
            Some("prompts/list") => json!({"prompts":[{"name":"review"}]}),
            _ => panic!("unexpected dispatch"),
        };
        Ok(Some(rpc::success(frame["id"].clone(), result)))
    }
}

fn client(protocol: Protocol) -> Client<Connection<Server>> {
    Client::new(
        Connection::open(
            Server,
            protocol,
            &json!({"name":"app","version":"1"}),
            &json!({}),
        )
        .expect("handshake"),
    )
}

fn tools() -> Filter {
    Filter {
        tools_list_changed: true,
        ..Filter::default()
    }
}

fn ack(id: &Value, filter: &Filter) -> Value {
    rpc::notification(
        "notifications/subscriptions/acknowledged",
        json!({"_meta":{SUBSCRIPTION_KEY:id},"notifications":filter}),
    )
}

fn changed(id: &Value) -> Value {
    rpc::notification(
        "notifications/tools/list_changed",
        json!({"_meta":{SUBSCRIPTION_KEY:id}}),
    )
}

#[test]
fn interleaving_and_denied_uris_do_not_grant_read_authority() {
    let mut peer = client(Protocol::Discover);
    let uri = "demo://item";
    let resources = Filter {
        resource_subscriptions: [uri.into()].into(),
        ..Filter::default()
    };
    let (mut files, request) = peer
        .subscribe(Filter {
            prompts_list_changed: true,
            ..resources.clone()
        })
        .unwrap();
    let (mut list, second) = peer.subscribe(tools()).unwrap();
    assert_eq!(request["method"], "subscriptions/listen");
    assert_eq!(
        request["params"]["_meta"][modern::VERSION_KEY],
        modern::PROTOCOL_VERSION
    );
    assert_eq!(
        request["params"]["notifications"]["resourceSubscriptions"],
        json!([uri])
    );
    assert_ne!(second["id"], request["id"]);
    assert_eq!(
        list.receive(ack(&second["id"], &tools())).unwrap(),
        Event::Acknowledged(tools())
    );
    peer.refresh(Catalog::Tools).unwrap();
    peer.refresh(Catalog::Prompts).unwrap();
    let message = ack(&request["id"], &resources);
    assert_eq!(subscription::id(&message), Some(files.id()));
    assert_eq!(
        files.receive(message).unwrap(),
        Event::Acknowledged(resources)
    );
    let update = |target: &str| {
        rpc::notification(
            "notifications/resources/updated",
            json!({"_meta":{SUBSCRIPTION_KEY:request["id"]},"uri":target}),
        )
    };
    assert_eq!(
        files.receive(update(uri)).unwrap(),
        Event::ResourceUpdated(uri.into())
    );
    assert!(files.receive(update("demo://other")).is_err());
    assert!(files.closed());
    assert!(peer.catalog(Catalog::Prompts).is_some());
    assert!(peer.catalog(Catalog::Tools).is_some());
    let cancel = list.cancel().expect("cancel");
    assert_eq!(cancel["method"], "notifications/cancelled");
    assert_eq!(cancel["params"]["requestId"], second["id"]);
    assert!(peer.catalog(Catalog::Tools).is_none());
}

#[test]
fn notification_during_review_retires_the_approval_only_on_its_original_client() {
    let mut peer = client(Protocol::Discover);
    let mut replacement = client(Protocol::Discover);
    let (mut listen, request) = peer.subscribe(tools()).unwrap();
    let id = &request["id"];
    listen.receive(ack(id, &tools())).unwrap();
    peer.refresh(Catalog::Tools).unwrap();
    replacement.refresh(Catalog::Tools).unwrap();
    let mut bindings = Tools::default();
    bindings
        .bind("peer", &mut peer, &[("lookup", "read")])
        .unwrap();
    let approved = bindings
        .prepare("lookup", &json!({}), |_| {
            listen.receive(changed(id))?;
            Ok(())
        })
        .unwrap();
    assert!(bindings.invoke(approved).is_err());
    assert!(!bindings.contains("lookup"));
    assert!(replacement.catalog(Catalog::Tools).is_some());
}

#[test]
fn a_delayed_publish_cannot_restore_a_snapshot_after_an_update() {
    use canonic_agent_kit::mcp::discovery::{Cache, Lifetime, Scope};
    use std::time::{Duration, Instant};
    let scope = Scope {
        environment: 1,
        project: 2,
        registration: 3,
        revision: 4,
    };
    let mut cache = Cache::new(
        scope,
        Lifetime {
            refresh: Duration::ZERO,
            expire: Duration::from_secs(1),
        },
    )
    .unwrap();
    let mut peer = client(Protocol::Discover);
    let (mut listen, request) = peer.subscribe(tools()).unwrap();
    let id = &request["id"];
    listen.receive(ack(id, &tools())).unwrap();
    let mut refresh = cache.begin(scope).unwrap();
    peer.refresh(Catalog::Tools).unwrap();
    assert!(cache.publish(&refresh, &peer, Instant::now()).unwrap());
    refresh = cache.begin(scope).unwrap();
    peer.refresh(Catalog::Tools).unwrap();
    listen.receive(changed(id)).unwrap();
    assert!(cache.publish(&refresh, &peer, Instant::now()).is_err());
    assert!(cache.offer(scope, Instant::now()).is_none());
    peer.refresh(Catalog::Tools).unwrap();
    assert!(peer.catalog(Catalog::Tools).is_some());
    drop(listen);
    assert!(peer.catalog(Catalog::Tools).is_none());
}

#[test]
fn malformed_and_out_of_order_frames_end_only_the_bound_subscription() {
    let mut peer = client(Protocol::Discover);
    for case in 0..7 {
        let (mut stream, request) = peer.subscribe(tools()).unwrap();
        let id = &request["id"];
        let ok = ack(id, &tools());
        if case >= 2 {
            stream.receive(ok.clone()).unwrap();
        }
        let bad = match case {
            0 => changed(id),
            1 => ack(
                id,
                &Filter {
                    prompts_list_changed: true,
                    ..tools()
                },
            ),
            2 => ok,
            3 => changed(&json!("foreign")),
            4 => rpc::success(
                id.clone(),
                json!({"resultType":"complete","_meta":{SUBSCRIPTION_KEY:"other"}}),
            ),
            5 => rpc::success(
                id.clone(),
                json!({"resultType":"input_required","_meta":{SUBSCRIPTION_KEY:id}}),
            ),
            _ => rpc::notification(
                "notifications/prompts/list_changed",
                json!({"_meta":{SUBSCRIPTION_KEY:id}}),
            ),
        };
        assert!(stream.receive(bad).is_err());
        assert!(stream.receive(changed(id)).is_err());
        assert!(stream.cancel().is_none());
    }
}

#[test]
fn filter_is_bounded_before_sending_and_never_downgrades() {
    assert!(client(Protocol::Initialize).subscribe(tools()).is_err());
    let mut peer = client(Protocol::Discover);
    for resource_subscriptions in [
        ["not a uri".into()].into(),
        (0..65).map(|i| format!("demo://{i}")).collect(),
    ] {
        assert!(
            peer.subscribe(Filter {
                resource_subscriptions,
                ..Filter::default()
            })
            .is_err()
        );
    }
    let (_, request) = peer.subscribe(tools()).unwrap();
    assert_eq!(request["id"], 2);
}
