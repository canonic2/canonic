//! Drive both sides of the event protocol under a controlled clock.
#![cfg(feature = "relay")]
use canonic_agent_kit::{
    dispatch::t3::remote::access::{Access, Grant},
    mcp::{
        Catalog, Client, Connection, Protocol, Wire,
        events::{EXTENSION, Notice, Replay, Request, Timing},
    },
    relay,
};
use canonic_mcp_kit::{modern, rpc};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

const DATE: &str = "2026-12-29T08:00:00Z";

fn definition() -> Value {
    json!({"name":"turn","delivery":["poll","push"],
        "inputSchema":{"type":"object","properties":{"thread":{"type":"string"}},"required":["thread"]},
        "payloadSchema":{"type":"object","properties":{"delta":{"type":"integer"}},"required":["delta"]}})
}

fn args() -> Value {
    json!({"thread":"docs"})
}

fn params() -> Value {
    json!({"name":"turn","arguments":args()})
}

fn log(capacity: usize) -> Replay {
    Replay::new(&definition(), &args(), capacity, 32_768).expect("bounded log")
}

fn emit(source: &mut Replay, now: Instant, n: u32) {
    assert!(
        source
            .append(&n.to_string(), DATE, now, json!({"delta":n}))
            .expect("save event")
    );
}

#[derive(Clone, Copy, Default)]
enum Fault {
    #[default]
    None,
    Payload,
    Cursor,
    Headers,
}

struct Channel<'a> {
    log: &'a RefCell<Replay>,
    fault: &'a Cell<Fault>,
    now: Instant,
}

fn capabilities() -> Value {
    json!({"extensions":{EXTENSION:{}}})
}

impl Wire for Channel<'_> {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        let reply = match frame["method"].as_str() {
            Some("server/discover") => {
                json!({"capabilities":capabilities(),"supportedVersions":[modern::PROTOCOL_VERSION]})
            }
            Some("events/list") => json!({"events":[definition()]}),
            Some("events/poll") => {
                let mut result = self.log.borrow().poll(&frame["params"], self.now, 5, 150)?;
                match self.fault.take() {
                    Fault::None => {}
                    Fault::Payload => result["events"][1]["data"]["delta"] = json!("wrong"),
                    Fault::Cursor => result["cursor"].clone_from(&frame["params"]["cursor"]),
                    Fault::Headers => {
                        return Ok(Some(
                            json!({"jsonrpc":"2.0","id":frame["id"],"error":{"code":rpc::HEADER_MISMATCH,"message":"private"}}),
                        ));
                    }
                }
                result
            }
            _ => panic!("unexpected request"),
        };
        Ok(Some(rpc::success(frame["id"].clone(), reply)))
    }
}

fn connect<'a>(
    log: &'a RefCell<Replay>,
    fault: &'a Cell<Fault>,
    now: Instant,
) -> Client<Connection<Channel<'a>>> {
    let mut client = Client::new(
        Connection::open(
            Channel { log, fault, now },
            Protocol::Discover,
            &json!({"name":"reader","version":"1"}),
            &capabilities(),
        )
        .expect("discover"),
    );
    client.refresh(Catalog::Events).expect("list");
    client
}

#[test]
fn the_reader_owns_approval_and_commits_a_position_only_after_a_valid_page() {
    let now = Instant::now();
    let source = RefCell::new(log(4));
    let fault = Cell::default();
    emit(&mut source.borrow_mut(), now, 1);
    let mut client = connect(&source, &fault, now);
    let arguments = args();
    let request = Request::new("turn", &arguments);
    let first = client
        .event_poll(request, 2, |entry, asked| {
            entry == &definition() && asked.arguments == &arguments
        })
        .unwrap();
    assert!(first.records.is_empty() && !first.truncated && !first.has_more);
    let saved = first.cursor.unwrap();
    for n in 2..=3 {
        emit(&mut source.borrow_mut(), now, n);
    }
    let resume = request.resume(&saved);
    assert!(client.event_poll(resume, 1, |_, _| false).is_err());
    for broken in [Fault::Payload, Fault::Cursor] {
        fault.set(broken);
        assert!(client.event_poll(resume, 2, |_, _| true).is_err());
    }
    let page = client.event_poll(resume, 1, |_, _| true).unwrap();
    assert_eq!(page.records.len(), 1);
    let record = &page.records[0];
    assert_eq!(record.arguments(), &arguments);
    assert_eq!(record.event_id(), "2");
    assert_eq!(record.cursor(), None);
    assert!(page.has_more && !page.truncated);
    let resume = request.resume(page.cursor.as_deref().unwrap());
    let last = client.event_poll(resume, 1, |_, _| true).unwrap();
    assert_eq!(last.records[0].data(), &json!({"delta":3}));
    assert!(!last.has_more);
    assert_eq!(last.next_poll, Duration::from_millis(150));
    fault.set(Fault::Headers);
    let Err(error) = client.event_poll(resume, 1, |_, _| true) else {
        panic!("unexpected retry")
    };
    assert!(!error.to_string().contains("private"));
    assert!(client.catalog(Catalog::Events).is_none());
    assert!(
        client
            .event_poll(resume, 1, |_, _| panic!("stale"))
            .is_err()
    );
}

#[test]
fn a_fresh_stream_stays_at_the_last_accepted_page_after_a_bad_delivery() {
    use canonic_agent_kit::mcp::events::Polling;
    let now = Instant::now();
    let source = RefCell::new(log(4));
    let fault = Cell::default();
    let mut client = connect(&source, &fault, now);
    let arguments = args();
    let start = Polling::opencode(Request::new("turn", &arguments), 2)
        .unwrap()
        .with_floor(Duration::from_millis(45));
    let page = start
        .read(&mut client, |_, asked| {
            asked.cursor.is_none() && asked.max_age_ms.is_none()
        })
        .unwrap();
    assert_eq!(page.events().len(), 0);
    assert!(page.heartbeat().is_some());
    assert_eq!(page.activation().unwrap().cursor, page.heartbeat());
    assert_eq!(page.delay(), Duration::from_millis(150));
    let saved = page.heartbeat().unwrap().to_owned();
    let next = page.accept();
    for n in 1..=2 {
        emit(&mut source.borrow_mut(), now, n);
    }
    fault.set(Fault::Payload);
    assert!(next.read(&mut client, |_, _| true).is_err());
    assert!(
        client
            .poll_with_refresh(&next, |_, _| {
                // Keep refusing after the refreshed review.
                fault.set(Fault::Headers);
                true
            })
            .is_err()
    );
    assert!(client.catalog(Catalog::Events).is_none());
    client.refresh(Catalog::Events).unwrap();
    let page = next
        .read(&mut client, |_, asked| {
            asked.cursor == Some(saved.as_str()) && asked.max_age_ms.is_none()
        })
        .unwrap();
    assert!(page.activation().is_none());
    assert_eq!(page.events().len(), 2);
    assert_eq!(page.events().next().unwrap().1, Some(saved.as_str()));
    assert_ne!(page.heartbeat(), Some(saved.as_str()));
}

#[test]
fn a_heartbeat_and_a_second_activation_preserve_the_stream_until_revocation() {
    let start = Instant::now();
    let source = RefCell::new(log(2));
    let fault = Cell::default();
    let mut client = connect(&source, &fault, start);
    let mut grant = Grant::new(Access::ReadOnly, None, start + Duration::from_secs(1));
    let (mut feed, frame) = client
        .event_stream(
            Request::new("turn", &args()),
            Timing::opencode(),
            start,
            |_, _| true,
        )
        .unwrap();
    let (mut stream, active) = source
        .borrow()
        .stream(&frame["id"], &frame["params"], start, 100)
        .unwrap();
    assert!(matches!(
        feed.receive(active, start),
        Ok(Notice::Active {
            truncated: false,
            ..
        })
    ));
    assert!(stream.advance(&log(2), start, true).is_err());
    let now = start + Duration::from_millis(100);
    assert!(
        stream
            .advance(&source.borrow(), start + Duration::from_millis(99), true)
            .unwrap()
            .is_none()
    );
    let pulse = stream
        .advance(&source.borrow(), now, true)
        .unwrap()
        .unwrap();
    assert!(matches!(
        feed.receive(pulse, now),
        Ok(Notice::Heartbeat { .. })
    ));
    for n in 1..=3 {
        emit(&mut source.borrow_mut(), now, n);
    }
    let mut deliver = |approved: &Grant| {
        let allowed = approved.scope(now, None, None).is_ok();
        stream
            .advance(&source.borrow(), now, allowed)
            .expect("advance")
            .expect("notice")
    };
    assert!(matches!(
        feed.receive(deliver(&grant), now),
        Ok(Notice::Active {
            truncated: true,
            ..
        })
    ));
    assert!(
        matches!(feed.receive(deliver(&grant),now), Ok(Notice::Event(event)) if event.event_id()=="2")
    );
    grant.revoke();
    let ended = deliver(&grant);
    assert!(ended["params"].get("data").is_none());
    assert!(matches!(feed.receive(ended,now),Ok(Notice::Terminated(error)) if error.code==-32024));
    assert!(feed.closed());
    assert!(stream.advance(&source.borrow(), now, true).is_err());
}

#[test]
fn age_limits_and_restart_each_require_reconciliation_before_replay() {
    let start = Instant::now();
    let mut source = log(8);
    let mut ask = params();
    ask["cursor"] = source.poll(&ask, start, 2, 50).unwrap()["cursor"].take();
    emit(&mut source, start, 1);
    let now = start + Duration::from_millis(1);
    emit(&mut source, now, 2);
    ask["maxAgeMs"] = json!(0);
    let mut gap = source.poll(&ask, now, 2, 50).unwrap();
    assert_eq!(gap["events"], json!([]));
    assert_eq!(gap["truncated"], true);
    assert_eq!(gap["hasMore"], true);
    ask["cursor"] = gap["cursor"].take();
    let live = source.poll(&ask, now, 2, 50).unwrap();
    assert_eq!(live["events"][0]["eventId"], "2");
    assert_eq!(live["truncated"], false);
    let fresh = log(8).poll(&ask, now, 2, 50).unwrap();
    assert_eq!(fresh["truncated"], true);
    assert_ne!(fresh["cursor"], ask["cursor"]);
    assert_eq!(fresh["hasMore"], false);
}

#[test]
fn restoring_preserves_cursors_and_adds_downtime_to_the_replay_window() {
    let start = Instant::now();
    let later = start + Duration::from_secs(10);
    let mut source = log(2);
    let mut ask = params();
    ask["cursor"] = source.poll(&ask, start, 2, 0).unwrap()["cursor"].take();
    let (mut old, _) = source.stream(&json!(1), &ask, start, 50).unwrap();
    emit(&mut source, start, 1);
    emit(&mut source, later, 2);
    let first = source.poll(&ask, later, 1, 0).unwrap();
    let bytes = source
        .checkpoint("account", later, Duration::from_secs(15))
        .unwrap();
    drop(source);
    let fresh = log(2);
    let (mut premature, _) = fresh.stream(&json!(1), &params(), start, 50).unwrap();
    let mut source = fresh
        .restore("account", start, Duration::from_secs(20), &bytes)
        .unwrap();
    assert!(premature.advance(&source, start, true).is_err());
    assert!(
        source
            .checkpoint("other", start, Duration::from_secs(20))
            .is_err()
    );
    assert!(
        source
            .checkpoint("account", start, Duration::from_secs(19))
            .is_err()
    );
    assert!(old.advance(&source, later, true).is_err());
    assert_eq!(source.poll(&ask, start, 1, 0).unwrap(), first);
    assert!(!source.append("2", DATE, start, json!({"delta":2})).unwrap());
    ask["maxAgeMs"] = json!(5000);
    let gap = source.poll(&ask, start, 2, 0).unwrap();
    assert_eq!(gap["truncated"], true);
    assert_eq!(gap["cursor"], first["cursor"]);
    ask["cursor"].clone_from(&gap["cursor"]);
    let resumed = source.poll(&ask, start, 2, 0).unwrap();
    assert_eq!(resumed["events"][0]["eventId"], "2");
    let (mut live, _) = source.stream(&json!(2), &ask, start, 50).unwrap();
    let update = live.advance(&source, start, true).unwrap().unwrap();
    assert_eq!(update["params"]["cursor"], resumed["cursor"]);
    emit(&mut source, start, 3);
    emit(&mut source, start, 4);
    let aged = source.poll(&ask, start, 2, 0).unwrap();
    assert_eq!(aged["truncated"], true);
    assert_eq!(aged["cursor"], resumed["cursor"]);
}

#[test]
fn checkpoints_are_scoped_and_revalidated_before_any_cursor_is_accepted() {
    let now = Instant::now();
    let wall = Duration::from_secs(5);
    let mut source = log(4);
    emit(&mut source, now, 1);
    emit(&mut source, now, 2);
    assert!(source.checkpoint("", now, wall).is_err());
    let bytes = source.checkpoint("account", now, wall).unwrap();
    assert!(source.checkpoint("other", now, wall).is_err());
    assert!(source.restore("account", now, wall, &bytes).is_err());
    assert!(log(2).restore("other", now, wall, &bytes).is_err());
    assert!(log(1).restore("account", now, wall, &bytes).is_err());
    assert!(
        log(2)
            .restore("account", now, Duration::ZERO, &bytes)
            .is_err()
    );
    let mut changed = definition();
    changed["delivery"] = json!(["poll"]);
    for target in [
        Replay::new(&changed, &args(), 4, 32768),
        Replay::new(&definition(), &json!({"thread":"elsewhere"}), 4, 32768),
        Replay::new(&definition(), &args(), 4, 10),
    ] {
        assert!(
            target
                .unwrap()
                .restore("account", now, wall, &bytes)
                .is_err()
        );
    }
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    for (field, bad) in [
        ("cursor", saved["floor"].clone()),
        ("cursor", saved["entries"][0]["cursor"].clone()),
        ("id", json!("1")),
        ("timestamp", json!("invalid")),
        ("data", json!({"delta":false})),
        ("age", json!(wall)),
    ] {
        let mut checkpoint = saved.clone();
        checkpoint["entries"][1][field] = bad;
        let input = serde_json::to_vec(&checkpoint).unwrap();
        assert!(log(2).restore("account", now, wall, &input).is_err());
    }
}

#[test]
fn retention_preserves_the_latest_thousand_and_caps_each_response() {
    let now = Instant::now();
    let mut source = Replay::t3(&definition(), &args(), 256_000).unwrap();
    let mut ask = params();
    ask["cursor"] = source.poll(&ask, now, 1, 0).unwrap()["cursor"].take();
    for n in 1..=1001 {
        emit(&mut source, now, n);
    }
    let gap = source.poll(&ask, now, 10, 0).unwrap();
    assert_eq!(gap["truncated"], true);
    ask["cursor"].clone_from(&gap["cursor"]);
    ask["maxEvents"] = json!(9999);
    let page = source.poll(&ask, now, 999, 0).unwrap();
    assert_eq!(page["events"].as_array().unwrap().len(), 999);
    assert_eq!(page["events"][0]["eventId"], "2");
    assert_eq!(page["hasMore"], true);
    ask["cursor"].clone_from(&page["cursor"]);
    let end = source.poll(&ask, now, 4, 0).unwrap();
    assert_eq!(end["events"][0]["eventId"], "1001");
    assert_eq!(end["hasMore"], false);
}

#[test]
fn byte_eviction_and_refused_writes_keep_the_remaining_history_intact() {
    let before = Instant::now();
    let now = before + Duration::from_millis(1);
    let mut source = Replay::new(&definition(), &args(), 32, 128).unwrap();
    let mut ask = params();
    ask["cursor"] = source.poll(&ask, now, 3, 0).unwrap()["cursor"].take();
    emit(&mut source, now, 1);
    emit(&mut source, now, 2);
    let gap = source.poll(&ask, now, 3, 0).unwrap();
    assert_eq!(gap["truncated"], true);
    ask["cursor"].clone_from(&gap["cursor"]);
    assert!(!source.append("2", DATE, now, json!({"delta":2})).unwrap());
    for (id, stamp, instant, payload) in [
        ("2", DATE, now, json!({"delta":3})),
        ("3", DATE, before, json!({"delta":3})),
        ("3", DATE, now, json!({"delta":"secret"})),
        ("3", "yesterday", now, json!({"delta":3})),
        ("3", DATE, now, json!({"delta":3,"extra":"x".repeat(128)})),
    ] {
        assert!(source.append(id, stamp, instant, payload).is_err());
    }
    assert_eq!(
        source.poll(&ask, now, 3, 0).unwrap()["events"][0]["eventId"],
        "2"
    );
    for (key, bad) in [
        ("name", json!("other")),
        ("arguments", json!({"thread":"other"})),
        ("maxEvents", json!(0)),
        ("maxAgeMs", json!(-1)),
        ("cursor", json!({})),
    ] {
        let mut changed = ask.clone();
        changed[key] = bad;
        assert!(source.poll(&changed, now, 3, 0).is_err());
    }
}
