use super::*;
use canonic_agent_kit::opencode::mcp::{Channel, Mode, http::Retry};
use std::{collections::VecDeque, time::Duration};

// Non-HTTP outcomes in the scripted transport.
const LOST: u16 = 0;
const LATE_REPLY: u16 = 1;
const BROKEN_JSON: u16 = 2;
const NOT_SENT: u16 = 3;

type Attempts = Rc<RefCell<Vec<(u16, Duration)>>>;

#[derive(Default, Clone)]
struct Log {
    frames: Rc<RefCell<Vec<Value>>>,
    attempts: Attempts,
}

struct Peer {
    statuses: VecDeque<u16>,
    delay: Option<Duration>,
    log: Log,
}

impl Host for Peer {
    type Body = Cursor<Vec<u8>>;

    fn post(&mut self, request: Request<'_>) -> Result<Reply, Failure> {
        let frame: Value = serde_json::from_slice(&request.body).expect("request frame");
        self.log.frames.borrow_mut().push(frame.clone());
        let status = self.statuses.pop_front().expect("unexpected replay");
        let mut id = frame["id"].clone();
        match status {
            NOT_SENT => return Err(Failure::NotSent),
            LOST => return Err(Failure::Unavailable),
            LATE_REPLY => id = json!(2),
            BROKEN_JSON => return Ok(response(200, "application/json", b"{".to_vec())),
            202 => return Ok(response(202, "", vec![])),
            200 => {}
            _ => return Ok(response(status, "text/plain", vec![])),
        }
        let payload = match frame["method"].as_str().expect("request method") {
            "server/discover" => {
                json!({"supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}})
            }
            "initialize" => json!({"protocolVersion":"2025-11-25","capabilities":{"resources":{}}}),
            "tools/list" => json!({"tools":[]}),
            "resources/read" => {
                let ask = rpc::request(json!("ask"), "elicitation/create", json!({}));
                let end = rpc::success(id, json!({"contents":[]}));
                return Ok(response(
                    200,
                    "text/event-stream",
                    format!("data: {ask}\n\ndata: {end}\n\n").into_bytes(),
                ));
            }
            _ => panic!("unexpected success"),
        };
        Ok(message(200, &rpc::success(id, payload)))
    }

    fn retry(&mut self, retry: Retry<'_>) -> Option<Duration> {
        let mut attempts = self.log.attempts.borrow_mut();
        assert!(matches!(
            retry.method,
            "tools/list" | "server/discover" | "resources/read" | "initialize"
        ));
        assert!(!retry.remaining.is_zero());
        if retry.method == "tools/list" {
            assert_eq!(retry.directory, Some("workspace"));
            assert_eq!(retry.server, Some("docs"));
        }
        let status = match retry.reason {
            Failure::Http(status) => status,
            Failure::NotSent => NOT_SENT,
            _ => panic!("ineligible failure"),
        };
        attempts.push((status, retry.suggested));
        if retry.method == "server/discover" {
            let should_retry = retry.mode == Mode::Discover && status == 503;
            assert_eq!(retry.opencode_delay().is_some(), should_retry);
        } else {
            assert_eq!(retry.opencode_delay(), Some(retry.suggested));
        }
        self.delay
    }
}

fn peer(log: &Log, statuses: &[u16], delay: Option<Duration>) -> Http<Peer> {
    Http::new(
        &plan(URL, &json!({})),
        Peer {
            statuses: statuses.iter().copied().collect(),
            delay,
            log: log.clone(),
        },
    )
    .expect("scripted HTTP peer")
}

fn delivery() -> Delivery<'static> {
    Delivery {
        directory: Some("workspace"),
        server: Some("docs"),
        timeout: Duration::from_secs(5),
    }
}

fn send(http: &mut Http<Peer>, method: &str, id: u64, params: Value) -> Result<Value, Failure> {
    http.exchange(delivery(), rpc::request(json!(id), method, params))?
        .ok_or(Failure::Unavailable)
}

#[test]
fn confirmed_unsent_legacy_startup_is_retryable_twice_with_host_consent() {
    let log = Log::default();
    let mut http = peer(&log, &[NOT_SENT, NOT_SENT, NOT_SENT], Some(Duration::ZERO));
    assert!(matches!(
        send(&mut http, "initialize", 1, json!({})),
        Err(Failure::NotSent)
    ));
    assert_eq!(log.frames.borrow().len(), 3);
    assert_eq!(
        *log.attempts.borrow(),
        [
            (NOT_SENT, Duration::from_millis(250)),
            (NOT_SENT, Duration::from_millis(1000))
        ]
    );
    let mut stopped = peer(&log, &[NOT_SENT], None);
    assert!(matches!(
        send(&mut stopped, "initialize", 1, json!({})),
        Err(Failure::NotSent)
    ));
    assert_eq!(log.frames.borrow().len(), 4);
}

#[test]
fn pinned_discovery_keeps_only_transient_server_errors_retryable() {
    for status in [408, 429, 503] {
        let log = Log::default();
        let mut target = plan(URL, &json!({}));
        target.mode = Mode::Discover;
        let result = pool().acquire(
            &target,
            &scope(),
            |_| true,
            |_| {
                Http::new(
                    &target,
                    Peer {
                        statuses: VecDeque::from([status]),
                        delay: None,
                        log: log.clone(),
                    },
                )
            },
        );
        assert!(matches!(result, Err(Error::Negotiation)));
        assert_eq!(log.frames.borrow().len(), 1);
        assert_eq!(log.attempts.borrow().len(), 1);
    }
}

#[test]
fn discovery_and_catalog_retries_use_new_ids_on_the_same_authorized_lease() {
    let log = Log::default();
    let lease = pool()
        .acquire(
            &plan(URL, &json!({})),
            &scope(),
            |_| true,
            |_| {
                Ok(peer(
                    &log,
                    &[408, 200, 429, 503, 200, 200],
                    Some(Duration::ZERO),
                ))
            },
        )
        .unwrap();
    lease
        .with_client(|client| {
            client.refresh(Catalog::Tools).unwrap();
            client.refresh(Catalog::Tools).unwrap();
        })
        .unwrap();
    assert_eq!(
        *log.attempts.borrow(),
        [
            (408, Duration::from_millis(250)),
            (429, Duration::from_millis(250)),
            (503, Duration::from_secs(1)),
        ]
    );
    let frames = log.frames.borrow();
    assert_eq!(frames.len(), 6);
    for (i, frame) in frames.iter().enumerate() {
        assert!(frames[..i].iter().all(|prior| prior["id"] != frame["id"]));
    }
    assert_eq!(frames[2]["params"], frames[4]["params"]);
}

#[test]
fn refusals_deadlines_stale_ids_and_attempt_limits_retire_the_channel() {
    for (statuses, delay, attempts) in [
        (vec![200, 503], None, 1),
        (vec![200, NOT_SENT], None, 1),
        (vec![200, 503], Some(Duration::from_secs(5)), 1),
        (vec![200, 500, 502, 599], Some(Duration::ZERO), 2),
        (vec![200, 503, LATE_REPLY], Some(Duration::ZERO), 1),
    ] {
        let log = Log::default();
        let mut http = peer(&log, &statuses, delay);
        assert!(send(&mut http, "initialize", 1, json!({})).is_ok());
        assert!(send(&mut http, "tools/list", 2, json!({})).is_err());
        assert!(send(&mut http, "tools/list", 3, json!({})).is_err());
        assert_eq!(log.attempts.borrow().len(), attempts);
        assert_eq!(log.frames.borrow().len(), statuses.len());
    }
}

#[test]
fn transient_policy_excludes_calls_prompts_continuations_and_ambiguous_delivery() {
    for (method, params, status) in [
        ("tools/call", json!({"name":"deploy","arguments":{}}), 503),
        (
            "tools/call",
            json!({"name":"deploy","arguments":{}}),
            NOT_SENT,
        ),
        ("prompts/get", json!({"name":"review"}), 408),
        (
            "skills/get",
            json!({"uri":"skill://acme/check/SKILL.md"}),
            429,
        ),
        (
            "resources/read",
            json!({"uri":"file:///report", "inputResponses":{}}),
            500,
        ),
        (
            "resources/read",
            json!({"uri":"file:///report", "requestState":"opaque"}),
            500,
        ),
        ("tools/list", json!({}), 501),
        ("tools/list", json!({}), 403),
        ("tools/list", json!({}), LOST),
        ("tools/list", json!({}), BROKEN_JSON),
    ] {
        let log = Log::default();
        let mut http = peer(&log, &[200, status], Some(Duration::ZERO));
        assert!(send(&mut http, "initialize", 1, json!({})).is_ok());
        assert!(send(&mut http, method, 2, params).is_err());
        assert_eq!(log.frames.borrow().len(), 2);
        assert!(log.attempts.borrow().is_empty());
    }
}

#[test]
fn legacy_read_tracks_the_reissued_id_past_a_server_question() {
    let log = Log::default();
    let mut http = peer(&log, &[200, 503, 200, 202], Some(Duration::ZERO));
    assert!(send(&mut http, "initialize", 1, json!({})).is_ok());
    let Ok(ask) = send(
        &mut http,
        "resources/read",
        2,
        json!({"uri":"file:///report"}),
    ) else {
        panic!("server question")
    };
    assert_eq!(ask["id"], "ask");
    let Ok(Some(end)) = http.exchange(
        delivery(),
        rpc::success(json!("ask"), json!({"action":"decline"})),
    ) else {
        panic!("read reply")
    };
    assert_eq!(end["id"], 2);
    assert_eq!(end["result"]["contents"], json!([]));
}
