#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::api::{
    Api, Error, Location, Response,
    mcp::{App, Change, Server, Status},
};
use serde_json::{Value, json};
use std::time::Duration;

#[cfg(feature = "relay")]
#[path = "opencode_mcp/library.rs"]
mod library;
#[cfg(feature = "relay")]
#[path = "opencode_mcp/tools.rs"]
mod tools;

#[test]
fn sdk_mcp_changes_bind_the_reviewed_server_and_location() {
    let config = json!({"type":"local","command":["example","--stdio"],"disabled":true});
    let install = Change::Install(config.clone());
    let (op, input) = install
        .operation("/a", "example", |dir, name, change| {
            dir == "/a" && name == "example" && matches!(change, Change::Install(c) if *c == config)
        })
        .unwrap();
    assert_eq!(op, "experimental.mcp.add");
    assert_eq!(
        input,
        json!({"server":"example","location":{"directory":"/a"},"config":config})
    );
    assert!(
        Change::Install(json!({"type":"local","command":[]}))
            .operation("/a", "bad", |_, _, _| panic!())
            .is_err()
    );
    assert!(
        Change::Remove
            .operation("/a", "../bad", |_, _, _| panic!())
            .is_err()
    );
    assert!(
        Change::Connect
            .operation("/a", "example", |_, _, _| false)
            .is_err()
    );
    let row = json!({"name":"example","status":{"status":"disabled"}});
    let server = Server::from_entries(&json!([row])).unwrap();
    assert_eq!(server[0].status, Status::Disabled);
    assert!(Server::from_entries(&json!([row, row])).is_err());
}

fn schema() -> Value {
    let mut paths = json!({});
    for (id, verb, path) in [
        ("location.get", "get", "/api/location"),
        ("mcp.list", "get", "/api/mcp"),
        (
            "experimental.mcp.add",
            "put",
            "/api/experimental/mcp/{server}",
        ),
        (
            "experimental.mcp.remove",
            "delete",
            "/api/experimental/mcp/{server}",
        ),
        (
            "experimental.mcp.connect",
            "post",
            "/api/experimental/mcp/{server}/connect",
        ),
        (
            "experimental.mcp.disconnect",
            "post",
            "/api/experimental/mcp/{server}/disconnect",
        ),
        ("mcp.resource.catalog", "get", "/api/mcp/resource"),
        (
            "experimental.mcp.app.resource",
            "post",
            "/api/experimental/mcp/{server}/app/resource",
        ),
        (
            "experimental.mcp.app.call",
            "post",
            "/api/experimental/mcp/{server}/app/call",
        ),
        (
            "experimental.mcp.client.token",
            "post",
            "/api/experimental/client-mcp/token",
        ),
        (
            "experimental.mcp.client",
            "get",
            "/api/experimental/client-mcp",
        ),
    ] {
        paths[path][verb] =
            json!({"operationId":id,"parameters":[{"in":"query","name":"location"}]});
    }
    json!({"paths":paths})
}

fn location<'a>(api: &'a Api<'a>) -> Location<'a> {
    api.location(Some("/work"), |_| {
        Ok(Response {
            status: 200,
            body: Some(json!({
                "directory":"/work","project":{"id":"team","directory":"/work","canonical":"/work"}
            })),
        })
    })
    .expect("authorized project")
}

fn scoped(data: Value) -> Response {
    let mut value = json!({"location":{"directory":"/work"}});
    value["data"] = data;
    Response {
        status: 200,
        body: Some(value),
    }
}

#[test]
fn runtime_control_requires_explicit_review_and_fresh_readiness() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let root = location(&api);
    let install = || {
        Change::Install(
            json!({"type":"local","command":["example"],"codemode":false,"protocol":"auto"}),
        )
    };
    assert!(
        root.change_mcp("one", install(), |_, _, _| false, |_| panic!())
            .is_err()
    );
    for (action, verb, suffix) in [
        (install(), "PUT", ""),
        (Change::Disconnect, "POST", "/disconnect"),
        (Change::Connect, "POST", "/connect"),
        (Change::Remove, "DELETE", ""),
    ] {
        root.change_mcp(
            "one",
            action,
            |loc, name, _| name == "one" && loc.directory() == "/work",
            |req| {
                assert_eq!(req.path, format!("/api/experimental/mcp/one{suffix}"));
                assert_eq!(req.method, verb);
                if verb == "PUT" {
                    assert_eq!(req.body.unwrap()["config"]["protocol"], "auto");
                }
                Ok(Response {
                    status: 204,
                    body: None,
                })
            },
        )
        .unwrap();
    }
    let result = || {
        scoped(
            json!([{"name":"one","status":{"status":"needs_auth","error":"private"},"integrationID":"i"}]),
        )
    };
    let servers = root.mcp_servers(|_| Ok(result())).unwrap();
    assert_eq!(servers[0].integration.as_deref(), Some("i"));
    assert_eq!(servers[0].status, Status::NeedsAuth);
    assert!(root.mcp_servers(|_|Ok(scoped(json!([
        {"name":"one","status":{"status":"pending"}},{"name":"one","status":{"status":"connected"}}
    ])))).is_err());
}

#[test]
fn app_calls_stay_bound_to_the_view_and_preserve_tool_level_errors() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let root = location(&api);
    let catalog = root
        .mcp_resources(|_| {
            Ok(scoped(json!({
                "resources":[{"server":"one","name":"view","uri":"ui://demo"}],"templates":[]
            })))
        })
        .unwrap();
    let app = App {
        location: &root,
        session: "ses_one",
        server: "one",
    };
    assert_eq!(catalog["resources"][0]["server"], app.server);
    assert!(
        app.resource("ui://demo", |_| Ok(scoped(
            json!({"uri":"ui://demo","server":"two","contents":[]})
        )))
        .is_err()
    );
    let result = app
        .call("select", Some(json!({"item":3})), |req| {
            assert_eq!(req.path, "/api/experimental/mcp/one/app/call");
            assert_eq!(
                req.body.unwrap(),
                json!({"sessionID":"ses_one","name":"select","arguments":{"item":3}})
            );
            Ok(scoped(json!({"content":[],"isError":true})))
        })
        .unwrap();
    assert_eq!(result["isError"], true);
}

#[test]
fn ticket_is_bound_to_a_single_location_and_rejected_after_expiry_or_shutdown() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let root = location(&api);
    for name in ["", " ", "invalid.name", "bad/name", "名前"] {
        assert!(root.mcp_ticket(name, |_, _| panic!("no issuance")).is_err());
    }
    assert!(root.mcp_upgrade("web-1_docs").is_ok());
    let ticket = || {
        root.mcp_ticket("host", |request, header| {
            assert_eq!(header, ("x-opencode-ticket", "1"));
            assert_eq!(request.method, "POST");
            assert_eq!(request.path, "/api/experimental/client-mcp/token");
            Ok(scoped(json!({"ticket":"fixture","expires_in":10})))
        })
        .expect("fixture ticket")
    };
    assert!(ticket().upgrade(|_| Duration::ZERO).is_err());
    let request = ticket().upgrade(Duration::from_secs).unwrap();
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/api/experimental/client-mcp");
    assert_eq!(
        request.query,
        [
            ("name".to_owned(), "host".to_owned()),
            ("location[directory]".to_owned(), "/work".to_owned()),
            ("ticket".to_owned(), "fixture".to_owned())
        ]
    );
    let stale = ticket();
    root.invalidate();
    assert!(matches!(
        stale.upgrade(Duration::from_secs),
        Err(Error::Transport)
    ));
}

#[cfg(feature = "relay")]
#[test]
fn websocket_host_drives_mcp_kit_and_stops_dispatch_on_location_loss() {
    use canonic_agent_kit::opencode::api::mcp::Host;
    use canonic_mcp_kit::{Catalog, Inbound, ServerInfo, SessionOptions, Tool};
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let root = location(&api);
    let catalog = std::sync::Arc::new(
        Catalog::new(vec![Tool::new(
            "select",
            "Choose an item",
            json!({
                "type":"object","properties":{"item":{"type":"integer"}},"required":["item"]
            }),
        )])
        .unwrap(),
    );
    let mut host = Host::new(&root, catalog, SessionOptions::default()).unwrap();
    let initialize = json!({"id":1,"jsonrpc":"2.0","method":"initialize","params":{
        "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"demo","version":"1"}
    }});
    let Inbound::Initialize { id, .. } = host.receive(&initialize.to_string()).unwrap() else {
        panic!("initialization required")
    };
    let response = host
        .protocol()
        .unwrap()
        .accept_initialize(id, &ServerInfo::new("acme", "1"));
    assert_eq!(response["id"], 1);
    let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    assert!(matches!(
        host.receive(&ready.to_string()),
        Ok(Inbound::Ignored)
    ));
    assert!(host.protocol().unwrap().ready());
    let tools = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
    let Inbound::Reply(reply) = host.receive(&tools.to_string()).unwrap() else {
        panic!("tool catalog expected")
    };
    assert_eq!(reply["result"]["tools"][0]["name"], "select");
    let run = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"select","arguments":{"item":7}}});
    let Inbound::Tool { id, call } = host.receive(&run.to_string()).unwrap() else {
        panic!("validated tool call expected")
    };
    assert_eq!(call.arguments["item"], 7);
    assert!(host.protocol().unwrap().finish(&id));
    root.invalidate();
    assert!(host.receive(&tools.to_string()).is_err());
    assert!(host.protocol().is_err());
}
