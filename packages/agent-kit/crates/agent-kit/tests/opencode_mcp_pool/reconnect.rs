use super::{
    Catalog, Channel, Delivery, Error, Failure, Instant, Pool, Value, json, plan, remote, scope,
};
use canonic_agent_kit::opencode::{
    api::mcp::Status,
    mcp::{Managed, Trigger},
};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Server {
    lists: usize,
    generation: usize,
    reject: Option<u16>,
    routes: Vec<String>,
}

struct Connection(Arc<Mutex<Server>>);

impl Channel for Connection {
    fn exchange(&mut self, route: Delivery<'_>, frame: Value) -> Result<Option<Value>, Failure> {
        let mut server = self.0.lock().expect("server");
        let id = &frame["id"];
        let n = server.generation;
        let result = match frame["method"].as_str().expect("request") {
            "server/discover" => json!({
                "supportedVersions":[canonic_mcp_kit::modern::PROTOCOL_VERSION],
                "capabilities":{"tools":{},"resources":{},"prompts":{},"skills":{}}
            }),
            "tools/list" => {
                server.routes.push(route.directory.expect("owner").into());
                server.lists += 1;
                match server.reject {
                    Some(0) => {
                        return Ok(Some(json!({"jsonrpc":"2.0","id":id,
                        "error":{"code":-32603,"message":"temporary list failure"}})));
                    }
                    Some(status) => return Err(Failure::Http(status)),
                    None => {}
                }
                json!({"tools":[{"name":format!("read{n}"),"inputSchema":{"type":"object"}}]})
            }
            "prompts/list" => json!({"prompts":[{"name":format!("intro{n}")}]}),
            "resources/list" => json!({"resources":[{"uri":format!("doc:{n}")}]}),
            "resources/templates/list" => json!({"resourceTemplates":[{"uriTemplate":"doc:{id}"}]}),
            "skills/list" => json!({"skills":[{"uri":format!("skill:{n}")}]}),
            _ => panic!("unexpected method"),
        };
        Ok(Some(json!({"jsonrpc":"2.0","id":id,"result":result})))
    }
}

fn reconnect(app: &mut Managed<'_, Connection>, hosts: &mut Pool<Connection>) {
    let attempt = app
        .start(Trigger::Connect, Instant::now())
        .expect("reconnect");
    let ready = attempt.connect(hosts, |choice| choice.reuse, |_| panic!("reuse only"));
    app.publish(ready).expect("reconnect result");
}

fn start(
    app: &mut Managed<'_, Connection>,
    hosts: &mut Pool<Connection>,
    state: &Arc<Mutex<Server>>,
) {
    let ready = app
        .start(Trigger::Startup, Instant::now())
        .expect("initial setup")
        .connect(hosts, |_| true, |_| Ok(Connection(state.clone())));
    app.publish(ready).expect("initial connection");
}

fn hosts() -> Pool<Connection> {
    Pool::new(json!({"name":"app","version":"1"}), json!({})).expect("client")
}

#[test]
fn a_shared_reconnect_refreshes_both_holders_and_expires_resource_cache() {
    let settings = plan("docs", &remote());
    let mut one = Managed::new(&settings, scope("first"));
    let mut two = Managed::new(&settings, scope("second"));
    let mut pool = hosts();
    let server = Arc::new(Mutex::new(Server::default()));
    start(&mut one, &mut pool, &server);
    start(&mut two, &mut pool, &server);
    let peer = two.lease().unwrap();
    peer.with_client(|client| {
        for kind in [
            Catalog::Prompts,
            Catalog::Resources,
            Catalog::Templates,
            Catalog::Skills,
        ] {
            client.refresh(kind).unwrap();
        }
    })
    .unwrap();
    assert_eq!(peer.refreshes(), 0);
    server.lock().unwrap().generation = 1;
    reconnect(&mut one, &mut pool);
    assert!(one.lease().unwrap().shared_with(peer));
    assert_eq!(server.lock().unwrap().lists, 2);
    for lease in [one.lease().unwrap(), peer] {
        assert_eq!(lease.refreshes(), 1);
        lease
            .with_client(|client| {
                let tools = client.catalog(Catalog::Tools).unwrap();
                assert!(!tools.contains_key("read0"));
                assert!(tools.contains_key("read1"));
                assert!(
                    client
                        .catalog(Catalog::Prompts)
                        .unwrap()
                        .contains_key("intro1")
                );
                assert!(
                    client
                        .catalog(Catalog::Skills)
                        .unwrap()
                        .contains_key("skill:1")
                );
                assert!(client.catalog(Catalog::Resources).is_none());
                assert!(client.catalog(Catalog::Templates).is_none());
            })
            .unwrap();
    }
    server.lock().unwrap().reject = Some(0);
    reconnect(&mut one, &mut pool);
    assert_eq!(peer.refreshes(), 2);
    peer.with_client(|client| {
        assert!(
            client
                .catalog(Catalog::Tools)
                .unwrap()
                .contains_key("read1")
        );
        assert!(
            client
                .refresh(Catalog::Resources)
                .unwrap()
                .contains_key("doc:1")
        );
    })
    .unwrap();
    server.lock().unwrap().reject = Some(401);
    reconnect(&mut one, &mut pool);
    assert_eq!(one.server().status, Status::NeedsAuth);
    assert_eq!(two.server().status, Status::NeedsAuth);
    assert!(one.lease().is_none() && two.lease().is_none());
    assert!(matches!(
        two.start(Trigger::Retry, Instant::now()),
        Err(Error::Denied)
    ));
}

#[test]
fn a_busy_holder_can_finish_before_the_reconnect_lists_once() {
    let settings = plan("docs", &remote());
    let mut one = Managed::new(&settings, scope("first"));
    let mut two = Managed::new(&settings, scope("second"));
    let mut pool = hosts();
    let server = Arc::new(Mutex::new(Server::default()));
    start(&mut one, &mut pool, &server);
    start(&mut two, &mut pool, &server);
    let peer = one.lease().unwrap();
    let (started, active) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    std::thread::scope(|threads| {
        let other = threads.spawn(move || {
            peer.with_client(|client| {
                started.send(()).unwrap();
                released
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                assert!(
                    client
                        .catalog(Catalog::Tools)
                        .unwrap()
                        .contains_key("read0")
                );
            })
            .unwrap();
        });
        active.recv().unwrap();
        server.lock().unwrap().generation = 2;
        let mut in_flight = Some(other);
        let setup = two.start(Trigger::Connect, Instant::now()).unwrap();
        let refreshed = setup.connect_when(
            &mut pool,
            |attempt| attempt.reuse,
            |_| panic!(),
            || {
                release.send(()).unwrap();
                in_flight.take().unwrap().join().unwrap();
                true
            },
        );
        two.publish(refreshed).unwrap();
        assert!(in_flight.is_none());
    });
    assert!(peer.shared_with(two.lease().unwrap()));
    peer.with_client(|client| {
        assert!(
            client
                .catalog(Catalog::Tools)
                .unwrap()
                .contains_key("read2")
        );
    })
    .unwrap();
    assert_eq!(server.lock().unwrap().routes, ["first", "second"]);
}
