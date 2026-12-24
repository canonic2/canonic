//! MCP events over an authenticated channel and an independent callback.
#![cfg(feature = "mcp-webhooks")]
use canonic_agent_kit::{
    mcp::{
        Catalog, Client, Connection, Protocol, Wire,
        events::{
            EXTENSION, Replay, Request,
            webhook::{
                Clock, Envelope, Failure, Headers, Lifetime, Outcome, Post, Report, Secret,
                Settings, Subscribe, Subscriptions,
            },
        },
    },
    relay,
};
use canonic_mcp_kit::{modern, rpc};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

const URL: &str = "https://hooks.example.com/agent/events";
const USER: &str = "owner";

fn clock(start: Instant, ms: u64) -> Clock {
    Clock {
        now: start + Duration::from_millis(ms),
        unix_ms: 1_700_000_000_000 + ms,
    }
}

fn definition() -> Value {
    json!({"name":"approval","delivery":["webhook"],"inputSchema":{"type":"object"},
        "payloadSchema":{"type":"object","required":["number"],"properties":{"number":{"type":"integer"}}}})
}

fn inputs() -> Value {
    json!({"project":"one","thread":"two"})
}

fn source() -> Replay {
    Replay::new(&definition(), &inputs(), 2, 1024).expect("webhook buffer")
}

fn params(secret: &Secret) -> Value {
    json!({"name":"approval","arguments":inputs(),"delivery":{"mode":"webhook","url":URL,"secret":secret.expose()}})
}

fn append(log: &mut Replay, at: Clock, number: u32) {
    assert!(
        log.append(
            &number.to_string(),
            "2023-11-14T22:13:20Z",
            at.now,
            json!({"number":number})
        )
        .expect("append")
    );
}

fn accepted(url: &str) -> bool {
    url == URL
}

fn verify(key: &Secret, id: &str, post: &Post<'_>, at: Clock) -> Value {
    assert_eq!(post.url, URL);
    key.verify(id, post.headers, post.body, at.unix_ms / 1000, 300)
        .expect("authenticated")
}

#[test]
fn verify_exact_bytes_against_the_standard_webhooks_signing_vector() {
    // Public interoperability vector from standard-webhooks/libraries/rust, test_sign.
    let key = Secret::read("whsec_C2FVsBQIhrscChlQIMV+b5sSYspob7oD").unwrap();
    let headers = Headers {
        subscription: "test",
        message: "msg_27UH4WbU6Z5A5EzD8u03UvzRbpk",
        timestamp: "1649367553",
        signature: "v1,tZ1I4/hDygAJgO5TYxiSd6Sd0kDW6hPenDe+bTa3Kkw=",
    };
    let bytes = br#"{"email":"test@example.com","username":"test_user"}"#;
    let now = 1_649_367_553;
    let body = key.verify("test", headers, bytes, now + 300, 300).unwrap();
    assert_eq!(body["username"], "test_user");
    let mut changed = bytes.to_vec();
    changed.push(b' ');
    assert!(key.verify("test", headers, &changed, now, 300).is_err());
    assert!(key.verify("test", headers, bytes, now + 301, 300).is_err());
    assert!(key.verify("test", headers, bytes, now - 301, 300).is_err());
    assert!(key.verify("other", headers, bytes, now, 300).is_err());
    assert!(
        Secret::generate()
            .unwrap()
            .verify("test", headers, bytes, now, 300)
            .is_err()
    );
    assert!(Secret::read("whsec_dGVzdA==").is_err());
}

struct Host<'a> {
    source: &'a RefCell<Replay>,
    listeners: &'a RefCell<Subscriptions>,
    at: Clock,
}

fn capabilities() -> Value {
    json!({"extensions":{EXTENSION:{}}})
}

impl Wire for Host<'_> {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        let data = &frame["params"];
        let reply = match frame["method"].as_str() {
            Some("server/discover") => {
                json!({"supportedVersions":[modern::PROTOCOL_VERSION],"capabilities":capabilities()})
            }
            Some("events/list") => json!({"events":[definition()]}),
            Some("events/subscribe") => {
                assert!(data["ttlMs"].is_null());
                self.listeners.borrow_mut().subscribe(
                    &self.source.borrow(),
                    USER,
                    data,
                    self.at,
                    accepted,
                )?
            }
            Some("events/unsubscribe") => {
                assert_eq!(data["delivery"], json!({"url":URL}));
                self.listeners
                    .borrow_mut()
                    .unsubscribe(&self.source.borrow(), USER, data)?
            }
            _ => panic!("unexpected request"),
        };
        Ok(Some(rpc::success(frame["id"].clone(), reply)))
    }
}

#[test]
fn negotiated_lease_clamps_expiry_reviews_each_request_and_stops_without_the_key() {
    let at = clock(Instant::now(), 0);
    let log = RefCell::new(source());
    let listeners =
        RefCell::new(Subscriptions::new(USER, &log.borrow(), Settings::t3(1, 2)).unwrap());
    let host = Host {
        source: &log,
        listeners: &listeners,
        at,
    };
    let mut client = Client::new(
        Connection::open(
            host,
            Protocol::Discover,
            &json!({"name":"app","version":"1"}),
            &capabilities(),
        )
        .unwrap(),
    );
    client.refresh(Catalog::Events).unwrap();
    let arguments = inputs();
    let event = Request::new("approval", &arguments);
    let key = Secret::generate().unwrap();
    let ask = || Subscribe {
        event,
        url: URL,
        secret: &key,
        lifetime: Lifetime::NoExpiry,
    };
    assert!(client.event_subscribe(ask(), |_, _, _, _| false).is_err());
    let receipt = client
        .event_subscribe(ask(), |entry, request, url, ttl| {
            entry == &definition()
                && request.arguments == &arguments
                && url == URL
                && ttl == Lifetime::NoExpiry
        })
        .unwrap();
    assert_eq!(
        receipt.refresh_before.as_deref(),
        Some("2023-11-14T23:13:20Z")
    );
    assert!(!receipt.truncated);
    assert!(receipt.cursor.is_some());
    append(&mut log.borrow_mut(), at, 1);
    let report=listeners.borrow_mut().pump(&log.borrow(),receipt.id(),at,true,|post|{
        let message=receipt.receive(&key,post.headers,post.body,at.unix_ms/1000,300).unwrap();
        assert!(matches!(message,Envelope::Event(record) if record.data()["number"]==1 && record.arguments()==&arguments));
        Outcome::Http(204)
    }).unwrap();
    assert_eq!(report, Report::Accepted);
    assert!(
        client
            .event_unsubscribe(event, URL, |_, _, _| false)
            .is_err()
    );
    client
        .event_unsubscribe(event, URL, |_, _, url| url == URL)
        .unwrap();
    assert_eq!(
        listeners
            .borrow_mut()
            .pump(&log.borrow(), receipt.id(), at, true, |_| panic!(
                "unsubscribed"
            ))
            .unwrap(),
        Report::Inactive
    );
}

#[test]
fn refreshing_and_rotating_preserves_pending_messages_and_safe_positions() {
    let start = Instant::now();
    let first = clock(start, 0);
    let mut log = source();
    let mut listeners = Subscriptions::new(USER, &log, Settings::t3(1, 2)).unwrap();
    let key = Secret::generate().unwrap();
    let opened = listeners
        .subscribe(&log, USER, &params(&key), first, accepted)
        .unwrap();
    let id = opened["id"].as_str().unwrap();
    append(&mut log, first, 1);
    append(&mut log, first, 2);
    let mut message = String::new();
    let mut signature = String::new();
    let retry = clock(start, 1000);
    assert_eq!(
        listeners
            .pump(&log, id, first, true, |post| {
                assert_eq!(verify(&key, id, &post, first)["data"]["number"], 1);
                post.headers.message.clone_into(&mut message);
                post.headers.signature.clone_into(&mut signature);
                Outcome::Timeout
            })
            .unwrap(),
        Report::RetryAt(retry.now)
    );
    let rotated = Secret::generate().unwrap();
    let mut refresh = params(&rotated);
    refresh["arguments"] = json!({"thread":"two","project":"one"});
    let resumed = listeners
        .subscribe(&log, USER, &refresh, first, accepted)
        .unwrap();
    assert_eq!(resumed["id"], id);
    assert_eq!(resumed["deliveryStatus"]["lastError"], "timeout");
    assert_eq!(
        listeners
            .pump(&log, id, first, true, |post| {
                let next = verify(&rotated, id, &post, first);
                assert_eq!(next["data"]["number"], 2);
                assert_eq!(next["cursor"], opened["cursor"]);
                assert_ne!(post.headers.message, message);
                Outcome::Http(202)
            })
            .unwrap(),
        Report::Accepted
    );
    let waiting = listeners
        .subscribe(&log, USER, &refresh, first, accepted)
        .unwrap();
    assert_eq!(waiting["cursor"], opened["cursor"]);
    assert_eq!(
        listeners
            .pump(&log, id, first, true, |_| panic!("early retry"))
            .unwrap(),
        Report::Idle(Some(retry.now))
    );
    assert_eq!(
        listeners
            .pump(&log, id, retry, true, |post| {
                assert_eq!(post.headers.message, message);
                assert_ne!(post.headers.signature, signature);
                assert_eq!(verify(&rotated, id, &post, retry)["data"]["number"], 1);
                assert_eq!(verify(&key, id, &post, retry)["data"]["number"], 1);
                Outcome::Http(204)
            })
            .unwrap(),
        Report::Accepted
    );
    let drained = listeners
        .subscribe(&log, USER, &refresh, retry, accepted)
        .unwrap();
    assert_ne!(drained["cursor"], opened["cursor"]);
}

#[test]
fn the_previous_secret_stops_signing_at_the_exact_rotation_deadline() {
    let start = Instant::now();
    let first = clock(start, 0);
    let mut log = source();
    let mut listeners = Subscriptions::new(USER, &log, Settings::t3(1, 2)).unwrap();
    let key = Secret::generate().unwrap();
    let rotated = Secret::generate().unwrap();
    listeners
        .subscribe(&log, USER, &params(&key), first, accepted)
        .unwrap();
    let receipt = listeners
        .subscribe(&log, USER, &params(&rotated), first, accepted)
        .unwrap();
    let id = receipt["id"].as_str().unwrap();
    let after = clock(start, 60_000);
    append(&mut log, after, 3);
    assert_eq!(
        listeners
            .pump(&log, id, after, true, |post| {
                assert!(
                    key.verify(id, post.headers, post.body, after.unix_ms / 1000, 300)
                        .is_err()
                );
                assert_eq!(
                    verify(&rotated, id, &post, after)["cursor"],
                    receipt["cursor"]
                );
                Outcome::Http(204)
            })
            .unwrap(),
        Report::Accepted
    );
}

#[test]
fn expired_or_revoked_leases_never_send_a_queued_event() {
    let start = Instant::now();
    let at = clock(start, 0);
    let mut log = source();
    let mut listeners = Subscriptions::new(USER, &log, Settings::t3(2, 1)).unwrap();
    let key = Secret::generate().unwrap();
    let mut input = params(&key);
    input["ttlMs"] = json!(3_600_001);
    let reply = listeners
        .subscribe(&log, USER, &input, at, accepted)
        .unwrap();
    let id = reply["id"].as_str().unwrap();
    for n in 1..=3 {
        append(&mut log, at, n);
    }
    assert_eq!(
        listeners
            .pump(&log, id, at, true, |post| {
                let gap = verify(&key, id, &post, at);
                assert_eq!(gap["type"], "gap");
                assert_ne!(gap["cursor"], reply["cursor"]);
                assert!(post.headers.message.starts_with("msg_gap_"));
                Outcome::Http(202)
            })
            .unwrap(),
        Report::Accepted
    );
    assert_eq!(
        listeners
            .pump(&log, id, at, true, |post| {
                assert_eq!(verify(&key, id, &post, at)["eventId"], "2");
                Outcome::Http(500)
            })
            .unwrap(),
        Report::RetryAt(clock(start, 1000).now)
    );
    assert_eq!(
        listeners
            .pump(&log, id, at, false, |post| {
                let terminated = verify(&key, id, &post, at);
                assert_eq!(terminated["type"], "terminated");
                assert_eq!(terminated["error"]["code"], -32024);
                assert!(terminated.get("data").is_none());
                Outcome::Timeout
            })
            .unwrap(),
        Report::Terminated
    );
    assert_eq!(
        listeners
            .pump(&log, id, at, true, |_| panic!("revoked"))
            .unwrap(),
        Report::Inactive
    );
    let next = listeners
        .subscribe(&log, USER, &input, at, accepted)
        .unwrap();
    assert_eq!(next["id"], id);
    append(&mut log, at, 4);
    assert_eq!(
        listeners
            .pump(&log, id, clock(start, 3_600_000), true, |_| panic!(
                "expired"
            ))
            .unwrap(),
        Report::Inactive
    );
}

#[test]
fn subscriptions_are_exactly_scoped_and_callback_consent_precedes_activation() {
    let at = clock(Instant::now(), 0);
    let log = source();
    let key = Secret::generate().unwrap();
    let mut listeners = Subscriptions::new(USER, &log, Settings::t3(1, 1)).unwrap();
    let input = params(&key);
    assert!(
        listeners
            .subscribe(&log, "other", &input, at, accepted)
            .is_err()
    );
    assert!(
        listeners
            .subscribe(&source(), USER, &input, at, accepted)
            .is_err()
    );
    assert!(
        listeners
            .subscribe(&log, USER, &input, at, |_| false)
            .is_err()
    );
    for url in [
        "http://example.com",
        "https://user@example.com",
        "https:///example.com",
        "https://example.com/#alias",
        "https://example.com\n",
    ] {
        let mut invalid = input.clone();
        invalid["delivery"]["url"] = json!(url);
        assert!(
            listeners
                .subscribe(&log, USER, &invalid, at, |_| panic!("invalid"))
                .is_err()
        );
    }
    let opened = listeners
        .subscribe(&log, USER, &input, at, accepted)
        .unwrap();
    let mut other = Subscriptions::new("other", &log, Settings::t3(1, 1)).unwrap();
    assert_ne!(
        other
            .subscribe(&log, "other", &input, at, accepted)
            .unwrap()["id"],
        opened["id"]
    );
    let mut changed = input.clone();
    changed["delivery"]["url"] = json!("https://other.example.com");
    assert!(
        listeners
            .subscribe(&log, USER, &changed, at, |_| true)
            .is_err()
    );
    let removal = json!({"name":"approval","arguments":inputs(),"delivery":{"url":URL}});
    assert!(listeners.unsubscribe(&log, "other", &removal).is_err());
    assert!(
        listeners
            .unsubscribe(&log, USER, &json!({"id":opened["id"]}))
            .is_err()
    );
    let mut bad = input.clone();
    bad["ttlMs"] = json!(0);
    assert!(listeners.subscribe(&log, USER, &bad, at, accepted).is_err());
    listeners.unsubscribe(&log, USER, &removal).unwrap();
    listeners
        .subscribe(&log, USER, &changed, at, |_| true)
        .unwrap();
}

#[test]
fn permanent_failures_and_exhausted_retries_do_not_pin_the_watermark() {
    let start = Instant::now();
    let at = clock(start, 0);
    let mut log = source();
    let mut settings = Settings::t3(1, 1);
    settings.attempts = 2;
    let mut listeners = Subscriptions::new(USER, &log, settings).unwrap();
    let key = Secret::generate().unwrap();
    let input = params(&key);
    let opened = listeners
        .subscribe(&log, USER, &input, at, accepted)
        .unwrap();
    let id = opened["id"].as_str().unwrap();
    for code in [410, 413] {
        append(&mut log, at, code);
        let status = u16::try_from(code).unwrap();
        assert_eq!(
            listeners
                .pump(&log, id, at, true, |_| Outcome::Http(status))
                .unwrap(),
            Report::Abandoned
        );
    }
    let rejected = listeners
        .subscribe(&log, USER, &input, at, accepted)
        .unwrap();
    let failure: Failure =
        serde_json::from_value(rejected["deliveryStatus"]["lastError"].clone()).unwrap();
    assert_eq!(failure, Failure::Http4xx);
    append(&mut log, at, 3);
    let due = clock(start, 1000);
    assert_eq!(
        listeners
            .pump(&log, id, at, true, |_| Outcome::Tls)
            .unwrap(),
        Report::RetryAt(due.now)
    );
    assert_eq!(
        listeners
            .pump(&log, id, due, true, |_| Outcome::ConnectionRefused)
            .unwrap(),
        Report::Abandoned
    );
    let after = listeners
        .subscribe(&log, USER, &input, due, accepted)
        .unwrap();
    assert_ne!(opened["cursor"], after["cursor"]);
    let failure: Failure =
        serde_json::from_value(after["deliveryStatus"]["lastError"].clone()).unwrap();
    assert_eq!(failure, Failure::ConnectionRefused);
    assert_eq!(
        listeners
            .pump(&log, id, due, true, |_| panic!("exhausted"))
            .unwrap(),
        Report::Idle(None)
    );
}

#[test]
fn a_gap_waiting_for_a_retry_holds_later_events_even_with_a_spare_slot() {
    let start = Instant::now();
    let at = clock(start, 0);
    let mut log = source();
    let mut listeners = Subscriptions::new(USER, &log, Settings::t3(1, 2)).unwrap();
    let key = Secret::generate().unwrap();
    let opened = listeners
        .subscribe(&log, USER, &params(&key), at, accepted)
        .unwrap();
    let id = opened["id"].as_str().unwrap();
    for n in 1..=3 {
        append(&mut log, at, n);
    }
    let due = clock(start, 1000);
    assert_eq!(
        listeners
            .pump(&log, id, at, true, |_| Outcome::Http(503))
            .unwrap(),
        Report::RetryAt(due.now)
    );
    assert_eq!(
        listeners
            .pump(&log, id, at, true, |_| panic!("gap not accepted"))
            .unwrap(),
        Report::Idle(Some(due.now))
    );
    for field in ["type", "eventId"] {
        assert_eq!(
            listeners
                .pump(&log, id, due, true, |post| {
                    assert!(verify(&key, id, &post, due).get(field).is_some());
                    Outcome::Http(200)
                })
                .unwrap(),
            Report::Accepted
        );
    }
}
