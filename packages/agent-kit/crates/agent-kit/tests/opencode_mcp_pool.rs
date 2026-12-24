#![cfg(all(feature = "opencode", feature = "relay"))]
#[path = "opencode_mcp_pool/live.rs"]
mod live;
#[path = "opencode_mcp_pool/managed.rs"]
mod managed;
#[path = "opencode_mcp_pool/reconnect.rs"]
mod reconnect;
use canonic_agent_kit::{
    mcp::{Catalog, Protocol},
    opencode::mcp::{Channel, Delivery, Error, Failure, Lease, Mode, Plan, Pool, Scope},
};
use canonic_mcp_kit::{Inbound, ModernOptions, ServerInfo, Session, SessionOptions, Tool, rpc};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Trace {
    frames: Vec<Value>,
    opened: usize,
    closed: usize,
}

#[derive(Clone, Copy, Default)]
enum Probe {
    #[default]
    Supported,
    Unsupported,
    WrongId,
    ModernOnly,
    Mixed,
    Failure(Failure),
}

#[derive(Default)]
struct Fixture {
    trace: Rc<RefCell<Trace>>,
    probe: Probe,
}

struct Remote {
    session: Session,
    trace: Rc<RefCell<Trace>>,
    probe: Probe,
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.trace.borrow_mut().closed += 1;
    }
}

impl Channel for Remote {
    fn exchange(&mut self, delivery: Delivery<'_>, frame: Value) -> Result<Option<Value>, Failure> {
        self.trace.borrow_mut().frames.push(json!({
            "name":delivery.server,"directory":delivery.directory,
            "timeout":delivery.timeout.as_millis(),"frame":frame,
        }));
        if frame["method"] == "initialize" && matches!(self.probe, Probe::ModernOnly | Probe::Mixed)
        {
            let mut supported = json!(["2026-07-28"]);
            if matches!(self.probe, Probe::Mixed) {
                supported = json!([7, "2026-07-28"]);
            }
            return Ok(Some(json!({"id":frame["id"],"jsonrpc":"2.0","error":{
                "code":-32022,"message":"unsupported","data":{"supported":supported}
            }})));
        }
        if frame["method"] == "server/discover" {
            match self.probe {
                Probe::Supported | Probe::ModernOnly | Probe::Mixed => (),
                Probe::Failure(failure) => return Err(failure),
                Probe::WrongId => return Ok(Some(json!({"id":77,"jsonrpc":"2.0","result":{}}))),
                Probe::Unsupported => {
                    return Ok(Some(json!({"id":frame["id"],"jsonrpc":"2.0",
                    "error":{"code":-32601,"message":"method unavailable"}})));
                }
            }
        }
        Ok(match self.session.receive_value(frame) {
            Inbound::Initialize { id, .. } => Some(
                self.session
                    .accept_initialize(id, &ServerInfo::new("docs", "1")),
            ),
            Inbound::Ignored => None,
            Inbound::Reply(reply) => Some(reply),
            Inbound::Tool { id, call } => {
                assert!(self.session.finish(&id));
                if call.arguments["lost"] == true {
                    return Err(Failure::Unavailable);
                }
                Some(rpc::success(
                    id,
                    json!({"content":[],"structuredContent":{"ok":true}}),
                ))
            }
            _ => panic!("unexpected session state"),
        })
    }
}

impl Fixture {
    fn open(&self) -> Remote {
        self.trace.borrow_mut().opened += 1;
        let catalog = canonic_mcp_kit::Catalog::new(vec![Tool::new(
            "lookup",
            "Read",
            json!({"type":"object","properties":{"lost":{"type":"boolean"}}}),
        )])
        .expect("example catalog");
        let options = SessionOptions {
            modern: Some(ModernOptions::new(ServerInfo::new("docs", "1"))),
            ..SessionOptions::default()
        };
        Remote {
            session: Session::new(Arc::new(catalog), options),
            trace: self.trace.clone(),
            probe: self.probe,
        }
    }

    fn connect(
        &self,
        pool: &mut Pool<Remote>,
        plan: &Plan,
        scope: &Scope<'_>,
    ) -> Result<Lease<Remote>, Error> {
        pool.acquire(plan, scope, |_| true, |_| Ok(self.open()))
    }
}

fn pool() -> Pool<Remote> {
    Pool::new(
        json!({"name":"app","version":"1"}),
        json!({"roots":{"listChanged":true}}),
    )
    .expect("client identity")
}

fn scope(directory: &str) -> Scope<'_> {
    Scope {
        principal: "account",
        account: None,
        revision: "environment-1",
        directory,
        workspace: false,
    }
}

fn plan(name: &str, settings: &Value) -> Plan {
    Plan::parse(
        &json!({"timeout":{"startup":5000,"catalog":9000},"servers":{(name):settings}}),
        name,
        |cwd| {
            Some(std::env::temp_dir().join(cwd.unwrap_or_else(|| std::path::Path::new("shared"))))
        },
    )
    .expect("valid server plan")
}

fn remote() -> Value {
    json!({"type":"remote","url":"https://example.com/mcp","headers":{"X-Project":"private"},
        "timeout":{"execution":11000}})
}

#[test]
fn shared_modern_discovery_omits_roots_and_routes_calls_to_the_current_directory() {
    let fixture = Fixture::default();
    let mut hosts = pool();
    let plan_a = plan("docs", &remote());
    let first = fixture.connect(&mut hosts, &plan_a, &scope("one")).unwrap();
    assert!(matches!(first.protocol(), Protocol::Discover));
    first
        .with_client(|client| {
            client.refresh(Catalog::Tools).unwrap();
        })
        .unwrap();
    let plan_b = plan("docs-alias", &remote());
    assert!(matches!(
        hosts.acquire(
            &plan_b,
            &scope("two"),
            |attempt| !attempt.reuse,
            |_| panic!()
        ),
        Err(Error::Denied)
    ));
    let second = fixture.connect(&mut hosts, &plan_b, &scope("two")).unwrap();
    assert!(first.shared_with(&second));
    drop(first);
    assert_eq!(fixture.trace.borrow().closed, 0);
    let reply = second
        .with_client(|client| client.call("lookup", json!({})))
        .unwrap()
        .unwrap();
    assert_eq!(reply["structuredContent"]["ok"], true);
    drop(second);
    let history = fixture.trace.borrow();
    assert_eq!((history.opened, history.closed), (1, 1));
    let frames = &history.frames;
    assert_eq!(frames.len(), 3);
    assert!(frames[0]["directory"].is_null());
    assert_eq!(
        frames[0]["frame"]["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"],
        json!({})
    );
    assert_eq!(frames[1]["directory"], "one");
    assert_eq!(frames[1]["timeout"], 9000);
    assert_eq!(frames[2]["directory"], "two");
    assert_eq!(frames[2]["name"], "docs-alias");
    assert_eq!(frames[2]["timeout"], 11000);
}

#[test]
fn missed_local_probe_allows_only_reviewed_private_recovery() {
    let local = plan(
        "docs",
        &json!({"type":"local","command":["example"],"pool":true}),
    );
    assert!(pool().with_stdio_recovery(Duration::ZERO).is_err());
    for (response, accept, expected) in [
        (Probe::ModernOnly, true, 3),
        (Probe::Supported, true, 2),
        (Probe::Mixed, true, 2),
        (Probe::ModernOnly, false, 2),
    ] {
        let mut hosts = pool().with_stdio_recovery(Duration::from_secs(1)).unwrap();
        let trace = Rc::new(RefCell::new(Trace::default()));
        let mut reviews = 0;
        let lease = hosts.acquire(
            &local,
            &scope("one"),
            |attempt| {
                reviews += 1;
                assert_eq!(attempt.pooled, reviews == 1);
                assert_eq!(trace.borrow().closed, reviews - 1);
                assert_eq!(
                    matches!(attempt.protocol, Protocol::Initialize),
                    reviews == 2
                );
                reviews < 3 || accept
            },
            |_| {
                let probe = match trace.borrow().opened {
                    0 => Probe::Failure(Failure::Timeout),
                    1 => response,
                    _ => Probe::Supported,
                };
                Ok(Fixture {
                    trace: trace.clone(),
                    probe,
                }
                .open())
            },
        );
        assert_eq!(trace.borrow().opened, expected);
        if !accept {
            assert!(matches!(lease, Err(Error::Denied)));
        } else if matches!(response, Probe::Mixed) {
            assert!(matches!(lease, Err(Error::Negotiation)));
        } else {
            let lease = lease.expect("successful fallback");
            assert_eq!(
                matches!(lease.protocol(), Protocol::Discover),
                expected == 3
            );
            let log = trace.borrow();
            assert!(log.frames[0]["timeout"].as_u64().unwrap() <= 1000);
            assert!(log.frames[1]["timeout"].as_u64().unwrap() > 1000);
            if expected == 3 {
                assert!(log.frames[2]["timeout"].as_u64().unwrap() > 1000);
            }
        }
    }
}

#[test]
fn pinned_stdio_recovery_stays_pinned_and_never_loops() {
    let local = plan(
        "docs",
        &json!({"type":"local","command":["example"],"protocol":"2026-07-28"}),
    );
    let network = plan("docs", &remote());
    for (target, probe, expected) in [
        (&local, Probe::Failure(Failure::Timeout), 2),
        (&local, Probe::WrongId, 1),
        (&local, Probe::Unsupported, 1),
        (&local, Probe::Failure(Failure::Unavailable), 1),
        (&local, Probe::Failure(Failure::EndOfStream), 1),
        (&network, Probe::Failure(Failure::Timeout), 1),
    ] {
        let fixture = Fixture {
            probe,
            ..Fixture::default()
        };
        let mut hosts = pool().with_stdio_recovery(Duration::from_secs(1)).unwrap();
        assert!(matches!(
            fixture.connect(&mut hosts, target, &scope("one")),
            Err(Error::Negotiation)
        ));
        let log = fixture.trace.borrow();
        assert_eq!(log.opened, expected);
        assert_eq!(log.closed, expected);
        assert!(
            log.frames
                .iter()
                .all(|frame| frame["frame"]["method"] == "server/discover")
        );
    }
}

#[test]
fn only_recognized_discovery_failures_can_fall_back_and_each_attempt_is_reviewed() {
    let remote_plan = plan("a", &remote());
    let local = plan("a", &json!({"type":"local","command":["example"]}));
    for (candidate, probe) in [
        (&remote_plan, Probe::Unsupported),
        (&remote_plan, Probe::Failure(Failure::Http(408))),
        (&remote_plan, Probe::Failure(Failure::Http(429))),
        (&remote_plan, Probe::Failure(Failure::Http(503))),
        (&local, Probe::Failure(Failure::Timeout)),
    ] {
        let fixture = Fixture {
            probe,
            ..Fixture::default()
        };
        let mut hosts = pool();
        let mut reviewed = Vec::new();
        let lease = hosts
            .acquire(
                candidate,
                &scope("one"),
                |attempt| {
                    reviewed.push(matches!(attempt.protocol, Protocol::Discover));
                    true
                },
                |attempt| {
                    if matches!(attempt.protocol, Protocol::Initialize) {
                        assert!(!attempt.pooled);
                        assert_eq!(fixture.trace.borrow().closed, 1);
                    }
                    Ok(fixture.open())
                },
            )
            .unwrap();
        assert_eq!(reviewed, [true, false]);
        assert!(matches!(lease.protocol(), Protocol::Initialize));
        let other = fixture
            .connect(&mut hosts, candidate, &scope("two"))
            .unwrap();
        assert!(!lease.shared_with(&other));
        assert_eq!(fixture.trace.borrow().opened, 4);
    }
    let mut required = remote_plan.clone();
    required.mode = Mode::Discover;
    for (candidate, probe) in [
        (&remote_plan, Probe::Failure(Failure::Http(401))),
        (&remote_plan, Probe::WrongId),
        (&remote_plan, Probe::Failure(Failure::Unavailable)),
        (&required, Probe::Unsupported),
        (&required, Probe::Failure(Failure::Http(408))),
        (&required, Probe::Failure(Failure::Http(429))),
    ] {
        let fixture = Fixture {
            probe,
            ..Fixture::default()
        };
        assert!(matches!(
            fixture.connect(&mut pool(), candidate, &scope("one")),
            Err(Error::Negotiation)
        ));
        assert_eq!(fixture.trace.borrow().opened, 1);
    }
}

#[test]
fn only_identical_modern_settings_and_principals_can_share() {
    let fixture = Fixture::default();
    let mut hosts = pool();
    let one = scope("one");
    let mut value = remote();
    let plan_a = plan("a", &value);
    let shared = fixture.connect(&mut hosts, &plan_a, &one).unwrap();
    for (key, setting) in [
        ("headers", json!({"X-Project":"different"})),
        ("codemode", json!(false)),
        ("url", json!("https://example.com/other")),
        ("oauth", json!({"scope":"read"})),
        ("pool", json!(false)),
        ("protocol", json!("legacy")),
        ("protocol", json!("2026-07-28")),
        ("timeout", json!({"startup":5001,"execution":11000})),
    ] {
        let mut alternative = remote();
        alternative[key] = setting;
        let changed = fixture
            .connect(&mut hosts, &plan("b", &alternative), &one)
            .unwrap();
        assert!(!shared.shared_with(&changed), "{key}");
    }
    for alternate in [
        Scope {
            principal: "other",
            ..scope("two")
        },
        Scope {
            revision: "next",
            ..scope("two")
        },
        Scope {
            account: Some("oauth"),
            ..scope("two")
        },
    ] {
        let changed = fixture.connect(&mut hosts, &plan_a, &alternate).unwrap();
        assert!(!shared.shared_with(&changed));
    }
    value["oauth"] = json!({"scope":"read"});
    let signed = Scope {
        account: Some("alice"),
        ..scope("two")
    };
    let account = fixture
        .connect(&mut hosts, &plan("a", &value), &signed)
        .unwrap();
    let other = fixture
        .connect(&mut hosts, &plan("b", &value), &signed)
        .unwrap();
    assert!(!account.shared_with(&other));
    let alias = fixture
        .connect(&mut hosts, &plan("a", &value), &signed)
        .unwrap();
    assert!(account.shared_with(&alias));
}

#[test]
fn local_sharing_needs_matching_resolved_launch_settings_and_host_directories() {
    let fixture = Fixture::default();
    let mut hosts = pool();
    let mut local = json!({"type":"local","command":["server","--stdio"]});
    let private = plan("a", &local);
    assert!(!private.pool);
    local["pool"] = json!(true);
    let shared = plan("a", &local);
    let a = fixture.connect(&mut hosts, &shared, &scope("one")).unwrap();
    let b = fixture.connect(&mut hosts, &shared, &scope("two")).unwrap();
    assert!(a.shared_with(&b));
    let workspace = Scope {
        workspace: true,
        ..scope("two")
    };
    let isolated = fixture.connect(&mut hosts, &shared, &workspace).unwrap();
    assert!(!a.shared_with(&isolated));
    for (key, setting) in [
        ("environment", json!({"LANG":"en"})),
        ("cwd", json!("other")),
        ("command", json!(["different"])),
    ] {
        let mut variant = local.clone();
        variant[key] = setting;
        let isolated = fixture
            .connect(&mut hosts, &plan("a", &variant), &scope("two"))
            .unwrap();
        assert!(!a.shared_with(&isolated));
    }
}

#[test]
fn lost_call_retires_every_lease_without_replaying_and_reconnects_cleanly() {
    let fixture = Fixture::default();
    let mut hosts = pool();
    let settings = plan("a", &remote());
    let first = fixture
        .connect(&mut hosts, &settings, &scope("one"))
        .unwrap();
    let other = fixture
        .connect(&mut hosts, &settings, &scope("two"))
        .unwrap();
    assert_eq!(
        first.with_client(|client| {
            assert_eq!(
                other.with_client::<()>(|_| panic!("overlap")),
                Err(Error::Busy)
            );
            client.refresh(Catalog::Tools).unwrap();
            assert!(client.call("lookup", json!({"lost":true})).is_err());
        }),
        Err(Error::Delivery)
    );
    assert_eq!(
        other.with_client::<()>(|_| panic!("stale")),
        Err(Error::Closed)
    );
    assert_eq!(fixture.trace.borrow().closed, 1);
    let next = fixture
        .connect(&mut hosts, &settings, &scope("two"))
        .unwrap();
    next.with_client(|client| assert!(client.catalog(Catalog::Tools).is_none()))
        .unwrap();
    assert_eq!(fixture.trace.borrow().frames.len(), 4);
    hosts.revoke_all();
    assert_eq!(
        next.with_client::<()>(|_| panic!("revoked")),
        Err(Error::Closed)
    );
    assert_eq!(fixture.trace.borrow().closed, 2);
}

#[test]
fn readiness_wait_is_per_setup_and_independent_of_operation_timeouts() {
    let mut p = plan("a", &remote());
    let start = Instant::now();
    assert_eq!(p.timeouts.startup, Duration::from_secs(5));
    assert_eq!(p.timeouts.catalog, Duration::from_secs(9));
    assert_eq!(p.timeouts.execution, Duration::from_secs(11));
    assert_eq!(p.wait(start, start, false, false), Duration::from_secs(2));
    assert_eq!(
        p.wait(start, start + Duration::from_millis(900), false, false),
        Duration::from_millis(1100)
    );
    assert_eq!(
        p.wait(start, start + Duration::from_secs(3), false, false),
        Duration::ZERO
    );
    assert_eq!(p.wait(start, start, true, false), Duration::ZERO);
    assert_eq!(p.wait(start, start, false, true), Duration::ZERO);
    p.disabled = true;
    assert_eq!(p.wait(start, start, false, false), Duration::ZERO);
    assert!(matches!(
        pool().acquire(&p, &scope("one"), |_| panic!(), |_| panic!()),
        Err(Error::Denied)
    ));
    for field in [
        json!({"timeout":{"startup":0}}),
        json!({"headers":{"X-Key":"private","x-key":"duplicate"}}),
        json!({"protocol":"unknown"}),
        json!({"headers":{"bad":"line\nbreak"}}),
    ] {
        let mut raw = remote();
        raw.as_object_mut()
            .unwrap()
            .extend(field.as_object().unwrap().clone());
        assert!(matches!(
            Plan::parse(&json!({"servers":{"a":raw}}), "a", |_| panic!()),
            Err(Error::Settings)
        ));
    }
}
