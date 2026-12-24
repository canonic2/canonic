use super::*;
use canonic_agent_kit::mcp::events::{self, EXTENSION, Notice, Timing};
use canonic_mcp_kit::{modern, subscription::SUBSCRIPTION_KEY};
use std::time::{Duration, Instant};

struct Server {
    generation: usize,
    sent: Rc<RefCell<Vec<String>>>,
}

impl Host for Server {
    type Body = Cursor<Vec<u8>>;
    fn post(&mut self, request: Request<'_>) -> Result<Reply, Failure> {
        let frame: Value = serde_json::from_slice(&request.body).expect("frame");
        let id = &frame["id"];
        let method = frame["method"].as_str().expect("request");
        self.sent.borrow_mut().push(method.into());
        assert_eq!(request.headers["mcp-method"], method);
        let result = match method {
            "server/discover" => json!({"supportedVersions":[modern::PROTOCOL_VERSION],
                "capabilities":{"extensions":{EXTENSION:{}}}}),
            "events/list" => {
                self.generation += 1;
                let header = if self.generation == 1 {
                    "Before"
                } else {
                    "After"
                };
                json!({"events":[{"name":"updated","delivery":["push"],"inputSchema":{
                    "type":"object","properties":{"key":{"type":"string","x-mcp-header":header}}},
                    "payloadSchema":{"type":"object","required":["delta"]}
                }]})
            }
            "events/stream" => {
                assert_eq!(frame["params"]["arguments"]["key"], "docs");
                assert!(!request.headers.contains_key("mcp-name"));
                if self.generation == 1 {
                    assert_eq!(request.headers["mcp-param-before"], "docs");
                    return Ok(message(
                        400,
                        &json!({"jsonrpc":"2.0","id":id,"error":{
                            "code":rpc::HEADER_MISMATCH,"message":"mismatch"
                        }}),
                    ));
                }
                assert_eq!(request.headers["mcp-param-after"], "docs");
                assert!(!request.headers.contains_key("mcp-param-before"));
                let meta = json!({SUBSCRIPTION_KEY:id});
                let frames = [
                    rpc::notification(
                        "notifications/events/active",
                        json!({"_meta":meta,"heartbeatMs":2000}),
                    ),
                    rpc::notification(
                        "notifications/events/event",
                        json!({"_meta":meta,"eventId":"entry","name":"updated","timestamp":"2026-12-15T10:12-05:00","data":{"delta":"ok"}}),
                    ),
                    rpc::success(id.clone(), json!({"resultType":"complete"})),
                ];
                let mut sse = String::new();
                for frame in frames {
                    write!(sse, "data: {frame}\n\n").expect("SSE");
                }
                return Ok(response(200, "text/event-stream", sse.into_bytes()));
            }
            _ => panic!("unexpected operation"),
        };
        Ok(message(200, &rpc::success(id.clone(), result)))
    }
    fn event_deadline(_body: &mut Self::Body, deadline: Instant) -> Result<(), Failure> {
        assert!(deadline > Instant::now());
        Ok(())
    }
}

#[test]
fn a_refused_stream_retires_the_catalog_and_never_reopens_without_approval() {
    let sent = Rc::new(RefCell::new(Vec::new()));
    let mut pool = Pool::new(
        json!({"name":"app","version":"1"}),
        json!({"extensions":{EXTENSION:{}}}),
    )
    .expect("pool");
    let plan = plan(URL, &json!({}));
    let lease = pool
        .acquire(
            &plan,
            &scope(),
            |_| true,
            |attempt| {
                Http::new(
                    attempt.plan,
                    Server {
                        generation: 0,
                        sent: sent.clone(),
                    },
                )
            },
        )
        .expect("lease");
    let list = || {
        lease
            .with_client(|client| {
                client.refresh(Catalog::Events).expect("list");
            })
            .expect("ready");
    };
    list();
    let args = json!({"key":"docs"});
    let request = events::Request::new("updated", &args);
    let start = |allow| {
        lease.watch_event(
            request,
            Timing::opencode(),
            Duration::from_secs(30),
            |_, _| allow,
        )
    };
    assert_eq!(start(false).err(), Some(events::Error::Denied));
    assert_eq!(start(true).err(), Some(events::Error::Headers));
    assert_eq!(start(true).err(), Some(events::Error::Protocol));
    assert_eq!(
        *sent.borrow(),
        ["server/discover", "events/list", "events/stream"]
    );
    list();
    let mut watch = start(true).expect("approved");
    assert!(matches!(
        watch.receive(),
        Ok(Notice::Active {
            truncated: false,
            ..
        })
    ));
    list();
    let Ok(Notice::Event(record)) = watch.receive() else {
        panic!("delivery")
    };
    assert_eq!(record.data(), &json!({"delta":"ok"}));
    assert!(matches!(watch.receive(), Ok(Notice::Complete)));
    assert_eq!(watch.receive().err(), Some(events::Error::Closed));
    let mut replacement = start(true).expect("new watch");
    lease.revoke();
    assert_eq!(replacement.receive().err(), Some(events::Error::Closed));
}

struct Pages {
    generation: usize,
    switch: bool,
    replies: usize,
}

impl Host for Pages {
    type Body = Cursor<Vec<u8>>;

    fn post(&mut self, request: Request<'_>) -> Result<Reply, Failure> {
        let frame: Value = serde_json::from_slice(&request.body).expect("event request");
        let id = &frame["id"];
        let params = &frame["params"];
        let result = match frame["method"].as_str().expect("method") {
            "server/discover" => json!({"supportedVersions":[modern::PROTOCOL_VERSION],
                "capabilities":{"extensions":{EXTENSION:{}}}}),
            "events/list" => {
                self.generation += 1;
                let rotated = self.generation > 1;
                let header = if rotated { "After" } else { "Before" };
                let mode = if rotated && self.switch {
                    "push"
                } else {
                    "poll"
                };
                let entry = json!({"name":"updated","title":"A change","delivery":[mode],
                    "inputSchema":{"type":"object","properties":{"key":{"type":"string","x-mcp-header":header}}},
                    "payloadSchema":{"type":"object","required":["delta"]}});
                let mut invalid = entry.clone();
                invalid["title"] = json!(7);
                json!({"events":[invalid,entry]})
            }
            "events/poll" => {
                assert_eq!(request.headers["mcp-method"], "events/poll");
                assert!(!request.headers.contains_key("mcp-name"));
                assert!(params.get("maxEvents").is_none());
                if self.generation == 1 {
                    assert_eq!(request.headers["mcp-param-before"], "docs");
                    return Ok(message(
                        400,
                        &json!({"jsonrpc":"2.0","id":id,"error":{
                            "code":rpc::HEADER_MISMATCH,"message":"changed"
                        }}),
                    ));
                }
                assert!(!self.switch);
                assert_eq!(request.headers["mcp-param-after"], "docs");
                assert!(!request.headers.contains_key("mcp-param-before"));
                self.replies += 1;
                if self.replies == 1 {
                    assert_eq!(params["maxAgeMs"], 3_600_000);
                    assert_eq!(params["cursor"], "saved");
                    let row = |n: u8| {
                        json!({"name":"updated","eventId":n.to_string(),
                        "timestamp":"2026-12-15T11:05:00Z","data":{"delta":n}})
                    };
                    json!({"events":[row(1),row(2)],"cursor":"new","truncated":false,
                        "hasMore":true,"nextPollMs":10000})
                } else {
                    assert!(params.get("maxAgeMs").is_none());
                    assert_eq!(params["cursor"], "new");
                    json!({"events":[],"cursor":"new","truncated":true,
                        "hasMore":true,"nextPollMs":1})
                }
            }
            _ => panic!("unexpected method"),
        };
        Ok(message(200, &rpc::success(id.clone(), result)))
    }
}

#[test]
fn polling_reviews_a_rotation_once_and_hands_off_push_only_changes() {
    use events::{Delivery as Preference, Polling};
    assert_eq!(
        Preference::opencode(&json!({"delivery":["poll","push"]})),
        Some(Preference::Push)
    );
    for switch in [true, false] {
        let mut pool = Pool::new(
            json!({"name":"app","version":"1"}),
            json!({"extensions":{EXTENSION:{}}}),
        )
        .unwrap();
        let lease = pool
            .acquire(
                &plan(URL, &json!({})),
                &scope(),
                |_| true,
                |attempt| {
                    Http::new(
                        attempt.plan,
                        Pages {
                            generation: 0,
                            switch,
                            replies: 0,
                        },
                    )
                },
            )
            .unwrap();
        let args = json!({"key":"docs"});
        let start =
            Polling::opencode(events::Request::new("updated", &args).resume("saved"), 2).unwrap();
        lease
            .with_client(|client| {
                let list = client.refresh(Catalog::Events).unwrap();
                assert_eq!(
                    Preference::opencode(&list["updated"]),
                    Some(Preference::Poll)
                );
                let mut reviewed = Vec::new();
                let first = client
                    .poll_with_refresh(&start, |entry, request| {
                        assert_eq!(entry["title"], "A change");
                        assert_eq!(request.arguments, &args);
                        reviewed.push(
                            entry["inputSchema"]["properties"]["key"]["x-mcp-header"].clone(),
                        );
                        true
                    })
                    .unwrap();
                if switch {
                    assert!(first.is_none());
                    assert_eq!(reviewed, ["Before"]);
                    return;
                }
                assert_eq!(reviewed, ["Before", "After"]);
                let first = first.unwrap();
                let active = first.activation().unwrap();
                assert_eq!(active.cursor, Some("saved"));
                assert!(!active.truncated);
                assert_eq!(
                    first
                        .events()
                        .map(|(e, c)| (e.event_id(), c))
                        .collect::<Vec<_>>(),
                    [("1", Some("saved")), ("2", Some("new"))]
                );
                assert_eq!(first.heartbeat(), Some("new"));
                assert_eq!(first.delay(), Duration::ZERO);
                let next = first.accept().read(client, |_, _| true).unwrap();
                assert!(next.activation().unwrap().truncated);
                assert_eq!(next.delay(), Duration::from_secs(3));
            })
            .unwrap();
    }
}
