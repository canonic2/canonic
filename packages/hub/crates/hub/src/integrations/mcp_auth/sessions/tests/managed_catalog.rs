use super::*;
use crate::integrations::{
    agent_config::{
        catalog,
        layout::{Root, Scope},
        publication::{self, Environment, projection::Selection},
        resolve,
        sources::Snapshot,
    },
    mcp_auth::{
        http,
        passthrough::{Address, Passthrough},
    },
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read},
};

fn project(temp: &assert_fs::TempDir, source: &str) -> (Root, resolve::Effective, Environment) {
    let root = Root::new(temp.path().canonicalize().unwrap(), Scope::Project);
    fs::create_dir_all(root.path.join(".hub/mcp")).unwrap();
    fs::write(root.path.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    fs::write(root.path.join(".hub/mcp/acme.yml"), source).unwrap();
    let mut snapshot = Snapshot::capture(&root).unwrap();
    snapshot.agents = vec!["codex".into()];
    let effective = resolve::resolve(snapshot).unwrap();
    let environment = Environment {
        lock_dir: root.path.join("locks"),
        agent_homes: BTreeMap::new(),
        auth_settings: None,
        installed_hub: None,
    };
    (root, effective, environment)
}

fn published_url(root: &Root) -> String {
    let native: toml_edit::DocumentMut = fs::read_to_string(root.path.join(".codex/config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    native["mcp_servers"]["acme"]["url"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the same fixture exercises every managed route generation in order"
)]
fn managed_catalog_revocation_stops_the_upstream_call_and_survives_restart() {
    let fixture = Fixture::new();
    let temp = assert_fs::TempDir::new().unwrap();
    let (root, effective, mut environment) = project(
        &temp,
        &format!(
            "schema_version: 1\nconnection:\n  transport: http\n  url: {}\n  auth: {{owner: hub, method: oauth, client_id: acme-client}}\npermissions:\n  tools: {{echo: allow}}\n",
            fixture.mcp.url(),
        ),
    );
    let home =
        crate::integrations::mcp_auth::Home::locate(&crate::integrations::mcp_auth::Overrides {
            user_dir: Some(root.path.join("hub-home")),
            ..Default::default()
        })
        .unwrap();
    environment.auth_settings = Some(home.settings());
    let record = |description: Option<&str>| {
        let mut tool = json!({"name":"echo","inputSchema":{"type":"object"}});
        if let Some(description) = description {
            tool["description"] = json!(description);
        }
        catalog::save(
            &root,
            &effective.servers["acme"],
            json!([{"tools":[tool]}]).to_string().as_bytes(),
        )
        .unwrap();
    };
    // A changed catalog alone needs no new review; resuming a paused route
    // from a fresh capture does.
    let publish = |confirms: bool| {
        let plan =
            publication::plan(&effective, &Selection::default(), false, &environment).unwrap();
        assert_eq!(plan.requires_confirmation(), confirms);
        plan.apply(&environment).unwrap();
        Address::from_url(&published_url(&root)).unwrap()
    };
    let unguarded = publish(true);
    let mut legacy = unguarded.clone();
    legacy.managed = None;
    let admission = Admission::new();
    let sessions = fixture.sessions_with(Settings::default(), admission.clone());
    let key = fixture.login(&sessions, &unguarded.key());
    let grant = sessions.issue(&key, "hub-local").unwrap();
    let bearer = format!("Bearer {}", grant.access_token.as_str());
    let client = Arc::new(http::Client::new().unwrap());
    let start = || {
        Passthrough::start_access(
            0,
            crate::integrations::mcp_auth::access::Access::local(
                sessions.clone(),
                admission.clone(),
            ),
            client.clone(),
            admission.clone(),
            Some(home.clone()),
        )
        .unwrap()
    };
    let connections = http::Connections::new();
    let send = |bridge: &Passthrough, address: &Address, message: Option<Value>| {
        client
            .send(
                &connections,
                if message.is_some() { "POST" } else { "GET" },
                &url::Url::parse(&address.url(bridge.port())).unwrap(),
                &[
                    ("Authorization", &bearer),
                    ("Mcp-Session-Id", "acme-session"),
                    ("Content-Type", "application/json"),
                ],
                message
                    .as_ref()
                    .map(Value::to_string)
                    .as_deref()
                    .map(str::as_bytes),
            )
            .unwrap()
    };
    let body = |response: http::Response| {
        let mut text = String::new();
        response.into_parts().2.read_to_string(&mut text).unwrap();
        text
    };
    let call = |bridge: &Passthrough, route: &Address, name: &str| {
        send(
            bridge,
            route,
            Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name}})),
        )
    };
    let forwards = || {
        fixture
            .mcp
            .seen()
            .iter()
            .filter(|request| request.method.as_deref() == Some("tools/call"))
            .count()
    };
    let bridge = start();
    let list = || json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
    assert!(body(call(&bridge, &legacy, "echo")).contains("result"));
    assert!(body(call(&bridge, &unguarded, "echo")).contains("result"));
    assert_eq!(forwards(), 2);
    record(None);
    let address = publish(false);
    assert_eq!(address.key(), unguarded.key());
    assert_eq!(call(&bridge, &legacy, "echo").status, 503);
    assert_eq!(call(&bridge, &unguarded, "echo").status, 503);
    assert_eq!(forwards(), 2);
    assert!(body(send(&bridge, &address, Some(list()))).contains("echo"));
    assert!(body(call(&bridge, &address, "echo")).contains("result"));
    assert_eq!(forwards(), 3);

    // A different catalog accepted by setup still has to match what the
    // active server advertises. Its tools/list response uses streaming SSE.
    record(Some("Echo an input"));
    let mismatched = publish(false);
    assert_eq!(call(&bridge, &address, "echo").status, 503);
    assert!(body(send(&bridge, &mismatched, Some(list()))).contains("echo"));
    assert!(body(call(&bridge, &mismatched, "echo")).contains("catalog_review_required"));
    assert_eq!(
        forwards(),
        3,
        "the refused request never reached the server"
    );
    assert!(body(call(&bridge, &mismatched, "prompted")).contains("result"));
    assert_eq!(forwards(), 4);
    bridge.stop();

    let restarted = start();
    assert_eq!(call(&restarted, &legacy, "echo").status, 503);
    assert_eq!(call(&restarted, &unguarded, "echo").status, 503);
    assert!(body(call(&restarted, &mismatched, "echo")).contains("catalog_review_required"));
    assert_eq!(forwards(), 4);
    record(None);
    let refreshed = publish(true);
    assert!(body(call(&restarted, &refreshed, "echo")).contains("result"));
    assert_eq!(forwards(), 5);

    // The notification is recorded before it is relayed to the agent.
    let response = send(&restarted, &refreshed, None);
    assert_eq!(response.status, 200);
    let mut events = BufReader::new(response.into_parts().2);
    wait_for("the upstream event stream", || {
        fixture.mcp.open_streams() > 0
    });
    fixture
        .mcp
        .emit(&json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"}));
    loop {
        let mut event = String::new();
        assert_ne!(events.read_line(&mut event).unwrap(), 0);
        if event.contains("notifications/tools/list_changed") {
            assert_ne!(events.read_line(&mut event).unwrap(), 0);
            break;
        }
    }
    assert!(body(call(&restarted, &refreshed, "echo")).contains("catalog_review_required"));
    assert_eq!(forwards(), 5);
    drop(events);

    // Removal is only apparent after the final page. A call after the first
    // page still reaches the provider.
    record(None);
    let paged = publish(true);
    fixture.mcp.catalog_pages(vec![
        json!({"tools":[{"name":"prompted","inputSchema":{}}],"nextCursor":"next"}),
        json!({"tools":[]}),
    ]);
    assert!(body(send(&restarted, &paged, Some(list()))).contains("next"));
    assert!(body(call(&restarted, &paged, "echo")).contains("result"));
    let page = json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"cursor":"next"}});
    assert!(body(send(&restarted, &paged, Some(page))).contains("tools"));
    assert!(body(call(&restarted, &paged, "echo")).contains("catalog_review_required"));
    assert_eq!(forwards(), 6);

    record(None);
    let resumed = publish(true);
    for (event, changed) in [("list-stable", false), ("list-changed", true)] {
        let mut tool = json!({"name":"echo","inputSchema":{"type":"object"}});
        if changed {
            tool["description"] = json!("Changed while disconnected");
        }
        fixture.mcp.resume_catalog(event, json!({"tools":[tool]}));
        assert!(body(send(&restarted, &resumed, Some(list()))).contains(event));
        let response = client
            .send(
                &connections,
                "GET",
                &url::Url::parse(&resumed.url(restarted.port())).unwrap(),
                &[
                    ("Authorization", &bearer),
                    ("Mcp-Session-Id", "acme-session"),
                    ("Last-Event-ID", event),
                ],
                None,
            )
            .unwrap();
        assert_eq!(response.status, 200);
        assert!(body(response).contains("echo"));
        let call = body(call(&restarted, &resumed, "echo"));
        assert_eq!(call.contains("catalog_review_required"), changed, "{call}");
    }
    assert_eq!(forwards(), 7);
    restarted.stop();
    sessions.stop();
}

#[cfg(target_os = "macos")]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "A single relay fixture tracks both generations, restart and sibling checkout scope"
)]
fn managed_catalog_revocation_also_guards_workspace_http() {
    use crate::integrations::workspace_mcp;

    let fixture = Fixture::new();
    fixture.mcp.allow_anonymous();
    let temp = assert_fs::TempDir::new().unwrap();
    let (root, effective, environment) = project(
        &temp,
        &format!(
            "schema_version: 1\nconnection:\n  transport: http\n  url: {{owner: hub, route: web, path: /mcp, fallback_url: {}}}\npermissions:\n  default: allow\n",
            fixture.mcp.url(),
        ),
    );
    let publish = || {
        publication::plan(&effective, &Selection::default(), false, &environment)
            .unwrap()
            .apply(&environment)
            .unwrap();
        url::Url::parse(&published_url(&root)).unwrap()
    };
    let mut unguarded = publish();

    let admission = Admission::new();
    let sessions = fixture.sessions_with(Settings::default(), admission.clone());
    let client = Arc::new(http::Client::new().unwrap());
    let start =
        || Passthrough::start(0, sessions.clone(), client.clone(), admission.clone()).unwrap();
    let bridge = start();
    unguarded.set_port(Some(bridge.port())).unwrap();
    let mut legacy = unguarded.clone();
    let (_, route) = unguarded
        .path()
        .split_once(workspace_mcp::PROXY_PATH)
        .unwrap();
    legacy.set_path(&format!("{}{route}", workspace_mcp::PROXY_PATH));
    let binding = workspace_mcp::pack(&json!({"checkout":root.path,"workspace":null})).unwrap();
    let other =
        workspace_mcp::pack(&json!({"checkout":std::env::temp_dir(),"workspace":null})).unwrap();
    let connections = http::Connections::new();
    let post = |url: &url::Url, binding: &str, message: Value| {
        client
            .send(
                &connections,
                "POST",
                url,
                &[
                    (workspace_mcp::BINDING_HEADER, binding),
                    ("Mcp-Session-Id", "acme-session"),
                ],
                Some(message.to_string().as_bytes()),
            )
            .unwrap()
    };
    let call = || json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"echo"}});
    assert_eq!(post(&unguarded, &other, call()).status, 503);
    assert!(fixture.mcp.seen().is_empty());
    assert_eq!(post(&legacy, &binding, call()).status, 200);
    assert_eq!(post(&unguarded, &binding, call()).status, 200);
    catalog::save(
        &root,
        &effective.servers["acme"],
        br#"[{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}]"#,
    )
    .unwrap();
    let mut guarded = publish();
    guarded.set_port(Some(bridge.port())).unwrap();
    assert_eq!(post(&legacy, &binding, call()).status, 503);
    assert_eq!(post(&unguarded, &binding, call()).status, 503);
    assert_eq!(fixture.mcp.seen().len(), 2);
    assert_eq!(post(&guarded, &binding, call()).status, 200);
    fixture.mcp.catalog_pages(vec![json!({"tools":[
        {"name":"echo","inputSchema":{"type":"object"}}, {"name":"write","inputSchema":{"type":"object"}}
    ]})]);
    assert_eq!(
        post(
            &guarded,
            &binding,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})
        )
        .status,
        200
    );
    let mut reply = String::new();
    post(&guarded, &binding, call())
        .into_parts()
        .2
        .read_to_string(&mut reply)
        .unwrap();
    assert!(reply.contains("catalog_review_required"));
    bridge.stop();
    let restarted = start();
    for url in [&mut legacy, &mut unguarded] {
        url.set_port(Some(restarted.port())).unwrap();
        assert_eq!(post(url, &binding, call()).status, 503);
    }
    assert_eq!(
        fixture.mcp.seen().len(),
        4,
        "only calls on the current generations and the list reached the server"
    );
    let sibling = assert_fs::TempDir::new().unwrap();
    let sibling_root = sibling.path().canonicalize().unwrap();
    fs::create_dir(sibling_root.join(".hub")).unwrap();
    fs::write(sibling_root.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
    let sibling_binding =
        workspace_mcp::pack(&json!({"checkout": sibling_root, "workspace": null})).unwrap();
    assert_eq!(post(&legacy, &sibling_binding, call()).status, 200);
    assert_eq!(fixture.mcp.seen().len(), 5);
    restarted.stop();
    sessions.stop();
}
