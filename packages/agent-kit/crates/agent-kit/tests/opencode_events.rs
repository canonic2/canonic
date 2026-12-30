#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::api::{
    Api,
    events::{Delivery, Filter, Subscribers},
};
use serde_json::{Value, json};
use std::ops::ControlFlow;

fn connected() -> Value {
    json!({"id":"evt_one","type":"server.connected","data":{"stream":"stream-1"}})
}

fn change(directory: &str) -> Value {
    json!({"id":"evt_two","created":4, "type":"rpc.catalog.changed",
        "location":{"directory":directory},"data":{"name":"item"}})
}

#[test]
fn one_source_delivers_matching_events_in_order_and_only_replays_the_marker() {
    let schema = json!({"paths":{"/api/event":{"get":{"operationId":"event.subscribe"}}}});
    let request = Api::discover(&schema).unwrap().event_stream().unwrap();
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/api/event");
    assert_eq!(request.query, [] as [(String, String); 0]);

    let mut native = Vec::new();
    let mut late = Vec::new();
    let mut directories = Vec::new();
    let mut subscribers = Subscribers::default();
    let (first, start) = subscribers.subscribe(Filter::native(&["config.updated"]), |item| {
        let Delivery::Event(event) = item else {
            panic!()
        };
        assert_eq!(event.stream(), Some("stream-1"));
        native.push(event.kind().to_owned());
        ControlFlow::Continue(())
    });
    let source = start.unwrap();
    assert!(source.deliver(&mut subscribers, connected()).unwrap());
    assert!(
        source
            .deliver(&mut subscribers, change("/ignored"))
            .unwrap()
    );
    let (second, start) = subscribers.subscribe(Filter::default(), |item| {
        let Delivery::Event(event) = item else {
            panic!()
        };
        late.push(event.raw().clone());
        ControlFlow::Continue(())
    });
    assert!(start.is_none());
    let (_, start) = subscribers.subscribe(Filter::rpc("catalog", "changed").at("/one"), |item| {
        let Delivery::Event(event) = item else {
            panic!()
        };
        directories.push(event.directory().unwrap().to_owned());
        ControlFlow::Break(())
    });
    assert!(start.is_none());
    assert!(source.deliver(&mut subscribers, change("/two")).unwrap());
    assert!(!subscribers.cancel(&first));
    assert!(source.deliver(&mut subscribers, change("/one")).unwrap());
    assert!(subscribers.cancel(&second));
    drop(subscribers);
    assert_eq!(native, ["server.connected"]);
    assert_eq!(late, [connected(), change("/two"), change("/one")]);
    assert_eq!(directories, ["/one"]);
}

#[test]
fn stale_disconnect_cannot_end_a_new_epoch_and_bad_envelopes_fail_the_source() {
    for invalid in [
        connected(),
        json!({"type":"rpc.catalog.changed","id":"evt_three","created":1,"data":{}}),
        json!({"type":"config.updated","id":"wrong","created":1,"data":{}}),
        json!(false),
    ] {
        let mut deliveries = Vec::new();
        let mut subscribers = Subscribers::default();
        let (token, old) = subscribers.subscribe(Filter::default(), |_| panic!());
        let old = old.unwrap();
        assert!(subscribers.cancel(&token));
        let (_, current) = subscribers.subscribe(Filter::default(), |item| {
            deliveries.push(matches!(item, Delivery::Event(_)));
            ControlFlow::Continue(())
        });
        let current = current.unwrap();
        assert!(old.deliver(&mut subscribers, connected()).is_err());
        old.disconnect(&mut subscribers);
        assert!(!subscribers.cancel(&token));
        assert!(current.deliver(&mut subscribers, connected()).unwrap());
        assert!(current.deliver(&mut subscribers, invalid).is_err());
        assert!(current.deliver(&mut subscribers, change("/one")).is_err());
        drop(subscribers);
        assert_eq!(deliveries, [true, false]);
    }
}

#[test]
fn failure_before_handshake_and_interruption_release_every_subscriber() {
    let mut ends = 0;
    let mut clients = Subscribers::default();
    let (_, start) = clients.subscribe(Filter::default(), |item| {
        assert!(matches!(item, Delivery::Disconnected));
        ends += 1;
        ControlFlow::Continue(())
    });
    assert!(
        start
            .unwrap()
            .deliver(&mut clients, change("/one"))
            .is_err()
    );
    let mut lost = false;
    let mut other = Subscribers::default();
    let (_, start) = other.subscribe(Filter::rpc("catalog", "changed"), |item| {
        assert!(matches!(item, Delivery::Disconnected));
        lost = true;
        ControlFlow::Continue(())
    });
    let source = start.unwrap();
    assert!(source.deliver(&mut other, connected()).unwrap());
    source.disconnect(&mut other);
    drop((clients, other));
    assert_eq!(ends, 1);
    assert!(lost);
}

#[cfg(feature = "sessions")]
#[test]
fn fragmented_sse_fails_closed_at_duplicate_keys_and_skips_bytes_after_last_cancel() {
    let mut seen = Vec::new();
    let mut clients = Subscribers::default();
    let (_, start) = clients.subscribe(Filter::default(), |item| {
        seen.push(matches!(item, Delivery::Event(_)));
        ControlFlow::Continue(())
    });
    let mut source = start.unwrap();
    let frames = format!(
        ": ping\n\ndata: {}\r\n\r\ndata: {}\n\n",
        connected(),
        change("/one")
    );
    for byte in frames.as_bytes().chunks(1) {
        assert!(source.feed(&mut clients, byte).unwrap());
    }
    assert!(source.feed(&mut clients, b"data: {\"id\":\"evt_a\",\"id\":\"evt_b\",\"data\":{},\"type\":\"config.updated\",\"created\":2}\n\n").is_err());
    let (_, start) = clients.subscribe(Filter::default(), |_| ControlFlow::Break(()));
    let mut second = start.unwrap();
    assert!(
        !second
            .feed(&mut clients, format!("{frames}data: ?\n\n").as_bytes())
            .unwrap()
    );
    drop(clients);
    assert_eq!(seen, [true, true, false]);
}
