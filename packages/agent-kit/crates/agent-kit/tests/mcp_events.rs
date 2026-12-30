#![cfg(feature = "relay")]
use canonic_agent_kit::{
    mcp::{
        Catalog, Client, Connection, Protocol, Wire,
        events::{EXTENSION, Error, Feed, Notice, Request, Timing},
        subscription::{Event, Filter},
    },
    relay,
};
use canonic_mcp_kit::{modern, rpc, subscription::SUBSCRIPTION_KEY};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn input(key: &str) -> Value {
    json!({"key":key})
}

fn definition() -> Value {
    json!({"name":"updated","delivery":["push"],"inputSchema":{
        "type":"object","properties":{"key":{"type":"string","x-mcp-header":"Key"}},"required":["key"]
    },"payloadSchema":{"type":"object","properties":{"delta":{"type":"integer"}},"required":["delta"]}})
}

fn capabilities() -> Value {
    json!({"extensions":{EXTENSION:{"listChanged":true}}})
}

struct Peer;
impl Wire for Peer {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        let result = match frame["method"].as_str() {
            Some("server/discover") => {
                json!({"capabilities":capabilities(),"supportedVersions":[modern::PROTOCOL_VERSION]})
            }
            Some("events/list") if frame["params"].get("cursor").is_none() => {
                let mut bad = definition();
                bad["inputSchema"]["properties"]["key"]["x-mcp-header"] = json!("not a header");
                json!({"events":[bad,{"name":"missing schemas"},false],"nextCursor":"opaque"})
            }
            Some("events/list") => {
                assert_eq!(frame["params"]["cursor"], "opaque");
                let mut pull = definition();
                pull["name"] = json!("poll");
                pull["delivery"] = json!(["pull"]);
                json!({"events":[definition(),pull]})
            }
            _ => panic!("unexpected request"),
        };
        Ok(Some(rpc::success(frame["id"].clone(), result)))
    }
}

fn peer(enabled: bool) -> Client<Connection<Peer>> {
    let capabilities = if enabled { capabilities() } else { json!({}) };
    Client::new(
        Connection::open(
            Peer,
            Protocol::Discover,
            &json!({"name":"app","version":"1"}),
            &capabilities,
        )
        .expect("discover"),
    )
}

fn notification(id: &Value, kind: &str, mut params: Value) -> Value {
    params["_meta"] = json!({SUBSCRIPTION_KEY:id});
    rpc::notification(&format!("notifications/events/{kind}"), params)
}

fn active(id: &Value) -> Value {
    notification(
        id,
        "active",
        json!({"heartbeatMs":100,"truncated":true,"cursor":"fresh"}),
    )
}

fn update(id: &Value, delta: &Value) -> Value {
    notification(
        id,
        "event",
        json!({"name":"updated","eventId":"m1","timestamp":"2026-12-23T01:23:00Z","data":{"delta":delta},"cursor":"next"}),
    )
}

fn open(peer: &mut Client<Connection<Peer>>, now: Instant) -> (Feed, Value) {
    peer.refresh(Catalog::Events).expect("list");
    peer.event_stream(
        Request::new("updated", &input("docs")).resume("saved"),
        Timing::opencode(),
        now,
        |entry, request| entry == &definition() && request.cursor == Some("saved"),
    )
    .expect("open")
}

#[test]
fn only_mutually_enabled_listed_push_types_can_be_reviewed() {
    let now = Instant::now();
    let mut disabled = peer(false);
    assert!(disabled.refresh(Catalog::Events).is_err());
    let mut client = peer(true);
    let list = client.refresh(Catalog::Events).expect("valid types");
    assert_eq!(list.len(), 2);
    assert_eq!(list["updated"], definition());
    for (name, args) in [
        ("poll", input("one")),
        ("other", input("one")),
        ("updated", json!({})),
    ] {
        assert!(
            client
                .event_stream(
                    Request::new(name, &args),
                    Timing::opencode(),
                    now,
                    |_, _| panic!("unavailable")
                )
                .is_err()
        );
    }
    assert!(
        client
            .event_stream(
                Request::new("updated", &input("docs")),
                Timing::opencode(),
                now,
                |_, _| false
            )
            .is_err()
    );
    let (mut changes, frame) = client
        .subscribe(Filter {
            events_list_changed: true,
            ..Filter::default()
        })
        .expect("changes");
    assert_eq!(
        frame["params"]["notifications"],
        json!({"eventsListChanged":true})
    );
    let id = &frame["id"];
    changes
        .receive(rpc::notification(
            "notifications/subscriptions/acknowledged",
            json!({"_meta":{SUBSCRIPTION_KEY:id},"notifications":{"eventsListChanged":true}}),
        ))
        .expect("ack");
    let outcome = client.event_stream(
        Request::new("updated", &input("docs")),
        Timing::opencode(),
        now,
        |_, _| {
            let change = changes
                .receive(notification(id, "list_changed", json!({})))
                .expect("notice");
            assert_eq!(
                change,
                Event::ListChanged("notifications/events/list_changed")
            );
            true
        },
    );
    assert!(outcome.is_err());
    assert!(client.catalog(Catalog::Events).is_none());
}

#[test]
fn a_stream_uses_its_own_id_and_validates_payloads_before_delivery() {
    let now = Instant::now();
    let mut client = peer(true);
    let (mut feed, frame) = open(&mut client, now);
    let id = &frame["id"];
    assert_eq!(feed.id(), id);
    assert_eq!(frame["method"], "events/stream");
    assert_eq!(frame["params"]["cursor"], "saved");
    assert_eq!(frame["params"]["maxAgeMs"], 3_600_000);
    assert_eq!(frame["params"]["arguments"], input("docs"));
    assert_eq!(
        frame["params"]["_meta"][modern::VERSION_KEY],
        modern::PROTOCOL_VERSION
    );
    assert!(
        matches!(feed.receive(active(id),now),Ok(Notice::Active{cursor:Some(c),truncated:true,..}) if c=="fresh")
    );
    assert_eq!(feed.remaining(now), Duration::from_millis(300));
    for (field, value) in [
        ("timestamp", json!("yesterday")),
        ("name", json!("other")),
        ("data", json!({"delta":false})),
    ] {
        let mut bad = update(id, &json!(1));
        bad["params"][field] = value;
        assert!(matches!(feed.receive(bad, now), Ok(Notice::Dropped)));
    }
    let Ok(Notice::Event(record)) = feed.receive(update(id, &json!(2)), now) else {
        panic!("event")
    };
    assert_eq!(record.event_id(), "m1");
    assert_eq!(record.cursor(), Some("next"));
    assert_eq!(record.name(), "updated");
    assert_eq!(record.arguments(), &input("docs"));
    assert_eq!(record.data(), &json!({"delta":2}));
    let fault = json!({"error":{"code":1,"message":"offline","data":{"reason":"gap"}}});
    assert!(
        matches!(feed.receive(notification(id,"error",fault.clone()),now),Ok(Notice::Warning(e)) if e.code==1)
    );
    assert!(
        matches!(feed.receive(notification(id,"terminated",fault),now),Ok(Notice::Terminated(e)) if e.message=="offline")
    );
    assert!(feed.closed());
    assert_eq!(feed.receive(active(id), now).err(), Some(Error::Closed));
}

#[test]
fn silence_correlation_and_terminal_errors_retire_only_the_affected_feed() {
    let now = Instant::now();
    let mut client = peer(true);
    let (mut feed, frame) = open(&mut client, now);
    let (mut second, other) = open(&mut client, now);
    let id = &frame["id"];
    assert_ne!(id, &other["id"]);
    assert_eq!(second.receive(active(id), now).err(), Some(Error::Protocol));
    let _ = feed.receive(active(id), now).expect("active");
    let beat = |delay| {
        (
            notification(id, "heartbeat", json!({})),
            now + Duration::from_millis(delay),
        )
    };
    let (frame, at) = beat(250);
    assert!(matches!(
        feed.receive(frame, at),
        Ok(Notice::Heartbeat { cursor: None })
    ));
    let (frame, at) = beat(550);
    assert_eq!(feed.receive(frame, at).err(), Some(Error::Silence));
    assert!(feed.cancel().is_none());

    let (mut opened, request) = open(&mut client, now);
    let _ = opened.receive(active(&request["id"]), now).expect("active");
    let interim = rpc::success(
        request["id"].clone(),
        json!({"resultType":"input_required"}),
    );
    assert_eq!(opened.receive(interim, now).err(), Some(Error::Protocol));

    for (code, error) in [
        (rpc::HEADER_MISMATCH, Error::Headers),
        (-32023, Error::Rejected(-32023)),
        (-32090, Error::Remote(-32090)),
    ] {
        let (mut feed, frame) = open(&mut client, now);
        let failed =
            json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":code,"message":"private"}});
        assert_eq!(feed.receive(failed, now).err(), Some(error));
        assert_eq!(
            client.catalog(Catalog::Events).is_none(),
            error == Error::Headers
        );
    }
    let (next, frame) = open(&mut client, now);
    assert_eq!(
        next.cancel().expect("cancel")["params"]["requestId"],
        frame["id"]
    );
}

#[cfg(feature = "opencode")]
#[path = "fixtures/service.rs"]
mod service;

#[cfg(feature = "opencode")]
#[test]
fn event_receipts_bind_source_selection_and_identity_across_replay() {
    use canonic_agent_kit::{
        dispatch::workflow::Store,
        opencode::api::{
            Api,
            automation::host::{Delivery, Plan, Schedule},
        },
    };
    let now = Instant::now();
    let (mut feed, frame) = open(&mut peer(true), now);
    let id = &frame["id"];
    let _ = feed.receive(active(id), now).expect("active");
    let Ok(Notice::Event(record)) = feed.receive(update(id, &json!(2)), now) else {
        panic!("event")
    };
    let mut doc = service::schema(&[]);
    doc["components"]["schemas"]["Automation.CreatePayload"] = json!({"type":"object"});
    let api = Api::discover(&doc).expect("api");
    let temp = tempfile::tempdir().expect("directory");
    let store = Store::new(temp.path().canonicalize().expect("root")).expect("store");
    let deliver = |server: &str, key: &str, state: u64| {
        let plan = Plan::new(
            &api,
            "updates",
            "1",
            json!({"sessionID":"ses_a","name":"updates",
                "trigger":{"type":"event","server":"desk","event":"updated","args":input(key)},
                "action":{"type":"code","code":"return input.state"}
            }),
            Schedule::Event,
            None,
            |_, _, _| true,
        )
        .expect("plan");
        plan.deliver(
            &store,
            Delivery::Subscription {
                server,
                record: &record,
            },
            json!(state),
            5,
            None,
            |_, _| panic!(),
        )
    };
    assert!(deliver("desk", "other", 1).is_err());
    assert!(deliver("other", "docs", 1).is_err());
    let run = deliver("desk", "docs", 1).expect("receipt");
    assert_eq!(run.input(), &json!({"state":1,"event":{"delta":2}}));
    assert!(deliver("desk", "docs", 1).is_ok());
    assert!(deliver("desk", "docs", 2).is_err());
}
