use super::*;
use canonic_agent_kit::opencode::acp::mcp::Registrations;
use canonic_agent_kit::opencode::api::mcp::{Change, Server, Status};
use serde_json::Value;

async fn change(client: &mut Host, directory: &str, action: Change) {
    let (method, input) = action
        .operation(directory, "fixture", |dir, name, _| {
            dir == directory && name == "fixture"
        })
        .unwrap();
    assert!(matches!(
        offline_call(client, method, &input).await,
        Output::Undefined
    ));
}

async fn reconcile(client: &mut Host, registrations: &mut Registrations, method: &str) {
    let operation = registrations
        .begin("fixture", |_, name, _| name == "fixture")
        .unwrap();
    assert_eq!(operation.method, method);
    assert!(matches!(
        offline_call(client, operation.method, &operation.input).await,
        Output::Undefined
    ));
    registrations.settle(&operation, true).unwrap();
    assert!(registrations.changes().unwrap().is_empty());
}

async fn read(client: &mut Host, method: &str, input: &Value) -> Value {
    let Output::Json(mut response) = offline_call(client, method, input).await else {
        panic!("missing {method} response")
    };
    assert_eq!(response["location"], input["location"]);
    response["data"].take()
}

pub(super) async fn wait_status(client: &mut Host, input: &Value, expected: Option<Status>) {
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let data = read(client, "mcp.list", input).await;
            let servers = Server::from_entries(&data).unwrap();
            let current = servers
                .iter()
                .find(|s| s.name == "fixture")
                .map(|s| s.status);
            if current == expected {
                return;
            }
            assert!(
                !matches!(current, Some(Status::NeedsAuth | Status::Failed)),
                "MCP startup"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("MCP transition");
}

async fn attachment(client: &mut Host, location: &Value) {
    let Output::Json(identity) = offline_request(client, "server.info", Input::Omitted).await
    else {
        panic!("server identity")
    };
    assert!(
        identity["pid"].as_u64().is_some_and(|n| n > 0)
            && identity["version"].is_string()
            && identity["urls"] == json!([])
    );
    let name = "private_client";
    let args = json!({"location":location,"name":name,"x-opencode-ticket":"1"});
    let token = read(client, "experimental.mcp.client.token", &args).await;
    assert!(
        token["ticket"].as_str().is_some_and(|v| !v.is_empty())
            && token["expires_in"].as_u64().is_some_and(|n| n > 0)
    );
    // Requesting a ticket must not install the server or share a connection.
    let entries = read(client, "mcp.list", &json!({"location":location})).await;
    assert!(
        Server::from_entries(&entries)
            .unwrap()
            .iter()
            .all(|item| item.name != name)
    );
}

pub(super) async fn compare(client: &mut Host, project: &Path, program: &Path) {
    let directory = project.to_str().unwrap();
    let module = project.join("fixture.mjs");
    std::fs::write(&module, include_bytes!("../fixtures/opencode-mcp-app.mjs")).unwrap();
    let install = json!({
        "type":"local","command":[program,module],"cwd":project,
        "protocol":"legacy","pool":false,"disabled":true
    });
    let location = json!({"directory":project});
    attachment(client, &location).await;
    let scope = json!({"location":location});
    let session = json!({"location":location,"permissions":[
        {"action":"fixture_lookup","resource":"*","effect":"allow"}
    ]});
    let Output::Json(info) = offline_call(client, "session.create", &session).await else {
        panic!("session")
    };
    let id = info["id"].as_str().unwrap();
    let Output::Json(second) = offline_call(client, "session.create", &session).await else {
        panic!("second session")
    };
    let other = second["id"].as_str().unwrap();
    assert_ne!(id, other);
    let mut registrations = Registrations::new(project).unwrap();
    let first = registrations.attach(id).unwrap();
    let last = registrations.attach(other).unwrap();
    let approve = |dir: &str, owner: &str, name: &str, config: &Value| {
        dir == directory
            && (owner == id || owner == other)
            && name == "fixture"
            && config == &install
    };
    registrations
        .bind(&first, "fixture", install.clone(), approve)
        .unwrap();
    reconcile(client, &mut registrations, "experimental.mcp.add").await;
    registrations
        .bind(&last, "fixture", install.clone(), approve)
        .unwrap();
    assert!(registrations.changes().unwrap().is_empty());
    wait_status(client, &scope, Some(Status::Disabled)).await;
    let mut prior = None;
    for fail in [false, true] {
        change(client, directory, Change::Connect).await;
        wait_status(client, &scope, Some(Status::Connected)).await;
        let catalog = read(client, "mcp.resource.catalog", &scope).await;
        assert_eq!(catalog["resources"][0]["uri"], "ui://fixture/view");
        assert_eq!(
            catalog["templates"][0]["uriTemplate"],
            "docs://fixture/{key}"
        );
        let resource = json!({"location":location,"server":"fixture","sessionID":id,"uri":"ui://fixture/view"});
        let page = read(client, "experimental.mcp.app.resource", &resource).await;
        assert_eq!(page["contents"][0]["text"], "<p>Example</p>");
        let call = json!({"location":location,"server":"fixture","sessionID":id,"name":"lookup","arguments":{"fail":fail}});
        let result = read(client, "experimental.mcp.app.call", &call).await;
        assert_eq!(result["isError"], fail);
        let data = &result["structuredContent"];
        assert_eq!(data["session"], id);
        let epoch = data["epoch"].as_str().unwrap().to_owned();
        assert_ne!(prior.as_ref(), Some(&epoch));
        prior = Some(epoch);
        let mut hidden = call;
        hidden["name"] = "internal".into();
        let denied = client
            .start(
                Target::Operation("experimental.mcp.app.call"),
                Input::Json(&hidden),
                &Headers::new(),
            )
            .await
            .unwrap();
        assert!(matches!(super::result(client, &denied).await, Poll::Failed));
        change(client, directory, Change::Disconnect).await;
        wait_status(client, &scope, Some(Status::Disabled)).await;
        let catalog = read(client, "mcp.resource.catalog", &scope).await;
        assert_eq!(catalog["resources"], json!([]));
    }
    registrations.close(&first).unwrap();
    assert!(registrations.changes().unwrap().is_empty());
    wait_status(client, &scope, Some(Status::Disabled)).await;
    registrations.close(&last).unwrap();
    reconcile(client, &mut registrations, "experimental.mcp.remove").await;
    wait_status(client, &scope, None).await;
    shared(client, project, program).await;
}

async fn shared(client: &mut Host, project: &Path, program: &Path) {
    let module = project.join("pool.mjs");
    let log = project.join("pool.log");
    std::fs::write(&module, include_bytes!("../fixtures/opencode-mcp-pool.mjs")).unwrap();
    let other = project.join("sibling");
    std::fs::create_dir(&other).unwrap();
    let config = json!({
        "type":"local","command":[program,module,log],"cwd":project,
        "protocol":"2026-07-28","pool":true
    });
    let first = json!({"location":{"directory":project}});
    let second = json!({"location":{"directory":other}});
    for scope in [&first, &second] {
        let add = json!({"server":"fixture","location":scope["location"],"config":config});
        assert!(matches!(
            offline_call(client, "experimental.mcp.add", &add).await,
            Output::Undefined
        ));
        wait_status(client, scope, Some(Status::Connected)).await;
    }
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "discover\nentry_1\n"
    );
    let directory = other.to_str().unwrap();
    change(client, directory, Change::Disconnect).await;
    wait_status(client, &second, Some(Status::Disabled)).await;
    wait_status(client, &first, Some(Status::Connected)).await;
    change(client, directory, Change::Connect).await;
    wait_status(client, &second, Some(Status::Connected)).await;
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "discover\nentry_1\nentry_2\n"
    );
    for scope in [second, first] {
        let remove = json!({"server":"fixture","location":scope["location"]});
        assert!(matches!(
            offline_call(client, "experimental.mcp.remove", &remove).await,
            Output::Undefined
        ));
        wait_status(client, &scope, None).await;
    }
}
