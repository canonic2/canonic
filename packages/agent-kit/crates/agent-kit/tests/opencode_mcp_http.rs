#![cfg(all(feature = "opencode", feature = "relay", feature = "sessions"))]
use canonic_agent_kit::{
    mcp::{Catalog, Protocol, Questions},
    opencode::mcp::{
        Delivery, Error, Failure, Plan, Pool, Scope,
        http::{Headers, Host, Http, Request, Response},
    },
};
use canonic_mcp_kit::rpc;
use serde_json::{Value, json};
use std::{cell::RefCell, fmt::Write as _, io::Cursor, rc::Rc};

#[path = "opencode_mcp_http/events.rs"]
mod events;
#[path = "opencode_mcp_http/headers.rs"]
mod headers;
#[path = "opencode_mcp/live.rs"]
mod live;
#[path = "opencode_mcp_http/loopback.rs"]
mod loopback;
#[path = "opencode_mcp_http/retry.rs"]
mod retry;
#[path = "opencode_mcp_http/routing.rs"]
mod routing;

fn plan(url: &str, headers: &Value) -> Plan {
    Plan::parse(
        &json!({"servers":{"docs":{"type":"remote","url":url,"headers":headers}}}),
        "docs",
        |_| panic!(),
    )
    .expect("remote")
}

fn pool<H: Host>() -> Pool<Http<H>> {
    Pool::new(
        json!({"name":"app","version":"1"}),
        json!({"elicitation":{"form":{}}}),
    )
    .expect("client")
}

fn scope() -> Scope<'static> {
    Scope {
        principal: "reader",
        account: None,
        revision: "first",
        directory: "workspace",
        workspace: false,
    }
}

#[derive(Clone, Copy)]
enum Case {
    Input,
    Expired,
    LostSession,
    NotInitialized,
    UnknownMethod,
    UnrelatedReply,
    Lost,
    Duplicate,
    InvalidError,
    Unauthorized,
    Redirect,
    Replaced,
    ServerError,
    Extra,
}

#[derive(Default, Clone)]
struct Trace {
    posted: Rc<RefCell<Vec<Value>>>,
    retired: Rc<RefCell<Vec<Headers>>>,
}

struct Fixture {
    case: Case,
    trace: Trace,
}

const URL: &str = "https://example.com/mcp";

type Reply = Response<Cursor<Vec<u8>>>;

fn response(status: u16, kind: &str, body: Vec<u8>) -> Reply {
    Response {
        status,
        headers: vec![("Content-Type".into(), kind.to_owned())],
        body: Cursor::new(body),
    }
}

fn message(status: u16, frame: &Value) -> Reply {
    response(
        status,
        "application/json; charset=utf-8",
        serde_json::to_vec(frame).expect("body"),
    )
}

impl Fixture {
    fn probe(&self, id: &Value) -> Reply {
        let error =
            |code| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":"unavailable"}});
        match self.case {
            Case::Unauthorized => message(401, &error(-32601)),
            Case::Redirect => message(307, &error(-32601)),
            Case::InvalidError => message(400, &error(-32601)),
            Case::ServerError => response(502, "text/plain", Vec::new()),
            _ => message(404, &error(-32601)),
        }
    }

    fn legacy(&self, frame: &Value) -> Reply {
        let id = &frame["id"];
        match frame["method"].as_str() {
            Some("notifications/initialized") => response(202, "", Vec::new()),
            Some("tools/list") => {
                let mut result = message(
                    200,
                    &rpc::success(
                        id.clone(),
                        json!({"tools":[{
                            "name":"lookup","inputSchema":{"type":"object","properties":{}}
                        }]}),
                    ),
                );
                if matches!(self.case, Case::Replaced) {
                    result
                        .headers
                        .push(("mcp-session-id".into(), "other".into()));
                }
                result
            }
            Some("tools/call") => {
                if matches!(self.case, Case::Expired) {
                    return response(404, "", Vec::new());
                }
                if matches!(self.case, Case::LostSession | Case::NotInitialized) {
                    let reason = if matches!(self.case, Case::LostSession) {
                        "No valid session ID provided"
                    } else {
                        "Bad Request: Server not initialized"
                    };
                    return response(400, "text/plain", reason.as_bytes().to_vec());
                }
                if matches!(self.case, Case::UnknownMethod | Case::UnrelatedReply) {
                    let sequence = if matches!(self.case, Case::UnknownMethod) {
                        id.clone()
                    } else {
                        json!("foreign")
                    };
                    return message(
                        404,
                        &json!({"jsonrpc":"2.0","id":sequence,
                        "error":{"code":-32601,"message":"Method not found"}}),
                    );
                }
                let mut body = String::from("id: first\r\ndata:\r\n\r\n: heartbeat\n\n");
                let ping = rpc::request(json!("p"), "ping", json!({}));
                let ask = rpc::request(
                    json!("q"),
                    "elicitation/create",
                    json!({"mode":"form","message":"Ready?",
                    "requestedSchema":{"type":"object","properties":{}}}),
                );
                let reply = rpc::success(id.clone(), json!({"content":[]}));
                for message in [&ping, &ask, &reply] {
                    write!(body, "data: {message}\r\n\r\n").expect("SSE");
                }
                if matches!(self.case, Case::Lost) {
                    body.pop();
                    body.pop();
                }
                if matches!(self.case, Case::Extra) {
                    write!(body, "data: {reply}\n\n").expect("SSE");
                }
                response(200, "text/event-stream", body.into_bytes())
            }
            None => {
                if id == "q" {
                    assert_eq!(frame["result"]["action"], "decline");
                } else {
                    assert_eq!(id, "p");
                    assert_eq!(frame["result"], json!({}));
                }
                response(202, "", Vec::new())
            }
            _ => panic!("unexpected frame"),
        }
    }
}

impl Host for Fixture {
    type Body = Cursor<Vec<u8>>;

    fn post(&mut self, request: Request<'_>) -> Result<Reply, Failure> {
        assert_eq!(request.url, URL);
        let frame: Value = serde_json::from_slice(&request.body).expect("body");
        self.trace.posted.borrow_mut().push(frame.clone());
        assert_eq!(request.headers["x-application"], "one");
        assert!(!request.timeout.is_zero());
        Ok(match frame["method"].as_str() {
            Some("server/discover") => {
                assert_eq!(request.headers["mcp-method"], "server/discover");
                assert_eq!(request.headers["mcp-protocol-version"], "2026-07-28");
                self.probe(&frame["id"])
            }
            Some("initialize") => {
                assert!(!request.headers.contains_key("mcp-session-id"));
                assert!(!request.headers.contains_key("mcp-protocol-version"));
                let mut response = message(
                    200,
                    &rpc::success(
                        frame["id"].clone(),
                        json!({
                            "protocolVersion":"2025-11-25","serverInfo":{"name":"docs","version":"1"},"capabilities":{"tools":{}}
                        }),
                    ),
                );
                response
                    .headers
                    .push(("Mcp-Session-Id".into(), "opaque".into()));
                if matches!(self.case, Case::Duplicate) {
                    response
                        .headers
                        .push(("MCP-Session-ID".into(), "ambiguous".into()));
                }
                response
            }
            _ => {
                assert_eq!(request.headers["mcp-session-id"], "opaque");
                assert_eq!(request.headers["mcp-protocol-version"], "2025-11-25");
                assert!(!request.headers.contains_key("mcp-method"));
                self.legacy(&frame)
            }
        })
    }

    fn release(&mut self, url: &str, headers: Headers) {
        assert_eq!(url, URL);
        self.trace.retired.borrow_mut().push(headers);
    }
    fn input_limit(&self) -> u8 {
        1
    }
    fn answer(
        &mut self,
        delivery: Delivery<'_>,
        questions: Questions<'_>,
    ) -> Result<Value, Failure> {
        assert_eq!(delivery.directory, Some("workspace"));
        assert!(matches!(questions, Questions::Legacy { .. }));
        Ok(json!({"action":"decline"}))
    }
}

fn connect(
    case: Case,
    trace: &Trace,
) -> Result<canonic_agent_kit::opencode::mcp::Lease<Http<Fixture>>, Error> {
    let plan = plan(URL, &json!({"X-Application":"one"}));
    pool().acquire(
        &plan,
        &scope(),
        |_| true,
        |_| {
            Http::new(
                &plan,
                Fixture {
                    case,
                    trace: trace.clone(),
                },
            )
        },
    )
}

#[test]
fn retired_http_channels_do_not_post_or_release_a_legacy_session() {
    use canonic_agent_kit::opencode::mcp::Channel;
    let (mut config, plan) = live::remote();
    let trace = Trace::default();
    let fixture = || Fixture {
        case: Case::Input,
        trace: trace.clone(),
    };
    let mut transport = Http::new(&plan, fixture()).unwrap();
    let delivery = || Delivery {
        directory: Some("workspace"),
        server: Some("docs"),
        timeout: std::time::Duration::from_secs(1),
    };
    let Ok(Some(first)) =
        transport.exchange(delivery(), rpc::request(json!(1), "initialize", json!({})))
    else {
        panic!("legacy initialization failed")
    };
    assert_eq!(first["id"], 1);
    let _ = config.begin();
    assert!(
        transport
            .exchange(delivery(), rpc::request(json!(2), "tools/list", json!({})))
            .is_err()
    );
    drop(transport);
    assert!(matches!(Http::new(&plan, fixture()), Err(Error::Closed)));
    assert_eq!(trace.posted.borrow().len(), 1);
    assert!(trace.retired.borrow().is_empty());
}

#[test]
fn questions_continue_the_original_stream_on_the_same_legacy_session() {
    for case in [Case::Input, Case::ServerError] {
        let trace = Trace::default();
        let lease = connect(case, &trace).unwrap();
        assert!(matches!(lease.protocol(), Protocol::Initialize));
        lease
            .with_client(|client| {
                client.refresh(Catalog::Tools).unwrap();
                let output = client.call("lookup", json!({})).unwrap();
                assert_eq!(output["content"], json!([]));
            })
            .unwrap();
        assert_eq!(trace.posted.borrow().len(), 7);
        assert_eq!(trace.retired.borrow().len(), 0);
        drop(lease);
        let released = trace.retired.take();
        assert_eq!(released.len(), 1);
        assert_eq!(released[0]["mcp-session-id"], "opaque");
    }
}

#[test]
fn expired_changed_truncated_or_ambiguous_replies_never_repeat_a_call() {
    for case in [
        Case::Expired,
        Case::LostSession,
        Case::NotInitialized,
        Case::UnrelatedReply,
        Case::Lost,
        Case::Replaced,
        Case::Extra,
    ] {
        let trace = Trace::default();
        let lease = connect(case, &trace).unwrap();
        let attempt = lease.with_client(|client| {
            if client.refresh(Catalog::Tools).is_ok() {
                assert!(client.call("lookup", json!({})).is_err());
            }
        });
        assert_eq!(attempt, Err(Error::Delivery));
        assert_eq!(lease.with_client(|_| ()), Err(Error::Closed));
        let sent = trace
            .posted
            .borrow()
            .iter()
            .filter(|frame| frame["method"] == "tools/call")
            .count();
        assert_eq!(sent, usize::from(!matches!(case, Case::Replaced)));
        assert_eq!(
            trace.retired.borrow().len(),
            usize::from(matches!(case, Case::Lost | Case::Replaced | Case::Extra))
        );
    }
}

#[test]
fn unknown_method_keeps_the_legacy_session_for_an_independent_listing() {
    let trace = Trace::default();
    let lease = connect(Case::UnknownMethod, &trace).expect("connected");
    lease
        .with_client(|client| {
            client.refresh(Catalog::Tools).expect("list");
            assert!(client.call("lookup", json!({})).is_err());
        })
        .expect("remote error");
    assert!(!lease.is_closed());
    lease
        .with_client(|client| {
            client.refresh(Catalog::Tools).expect("refresh");
        })
        .expect("still connected");
    assert_eq!(
        trace
            .posted
            .borrow()
            .iter()
            .filter(|f| f["method"] == "tools/call")
            .count(),
        1
    );
    drop(lease);
    assert_eq!(trace.retired.borrow().len(), 1);
}

#[test]
fn refusal_and_mismatched_status_do_not_downgrade_or_follow_redirects() {
    for case in [
        Case::Unauthorized,
        Case::Redirect,
        Case::InvalidError,
        Case::Duplicate,
    ] {
        let trace = Trace::default();
        assert!(matches!(connect(case, &trace), Err(Error::Negotiation)));
        assert_eq!(
            trace.posted.borrow().len(),
            if matches!(case, Case::Duplicate) {
                2
            } else {
                1
            }
        );
        assert_eq!(trace.retired.borrow().len(), 0);
    }
}

#[test]
fn configured_headers_cannot_replace_protocol_or_framing_fields() {
    for name in [
        "MCP-Session-ID",
        "mCp-NaMe",
        "Content-Length",
        "Host",
        "Transfer-Encoding",
        "Mcp-param-location",
        "Accept",
    ] {
        let target = plan(URL, &json!({(name):"value"}));
        assert!(matches!(
            Http::new(
                &target,
                Fixture {
                    case: Case::Input,
                    trace: Trace::default()
                }
            ),
            Err(Error::Settings)
        ));
    }
}
