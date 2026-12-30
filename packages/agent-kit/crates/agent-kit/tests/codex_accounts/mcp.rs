use super::{Client, Event, Reply, Value, json, reply, response};
use canonic_agent_kit::codex::mcp::{
    Delivery, Login, Query, Registration, Resource, Response, Start, Target,
};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    time::Duration,
};

fn target() -> Target {
    Target {
        server: "calendar".into(),
        thread: Some("thread".into()),
        environment: Some("dev".into()),
    }
}

fn done(id: Option<&str>, success: bool) -> Value {
    json!({"method":"mcpServer/oauthLogin/completed","params":{
        "threadId":"thread","name":"calendar","loginId":id,"success":success,"error":"private"
    }})
}

fn challenge(id: Option<&str>, redirect: &str) -> Value {
    let mut url = url::Url::parse("https://example.com/login").expect("fixture URL");
    url.query_pairs_mut()
        .append_pair("redirect_uri", redirect)
        .append_pair("state", "s+1");
    json!({"authorizationUrl":url.as_str(),"loginId":id})
}

fn begin(client: &mut Client, id: Option<&str>, redirect: &str) {
    let start = client
        .mcp_login_direct(target(), Login::default())
        .expect("start native login");
    assert!(matches!(
        reply(client, &start, challenge(id, redirect)),
        Reply::Mcp(Response::Challenge)
    ));
}

#[test]
fn only_complete_unambiguous_listings_can_select_a_registration() {
    let mut client = Client::attached().unwrap();
    let query = Query {
        thread: Some("thread".into()),
        limit: Some(1),
        ..Query::default()
    };
    let first = client.list_mcp(query).unwrap();
    assert_eq!(first["method"], "mcpServerStatus/list");
    assert!(client.mcp_catalog().is_none());
    assert!(matches!(
        reply(
            &mut client,
            &first,
            json!({"nextCursor":"two","data":[{
                "name":"calendar","environmentId":"dev","runtimeStatus":"connected",
                "tools":{"read":{}},"resources":[],"resourceTemplates":[],"extension":1
            }]})
        ),
        Reply::Mcp(Response::Page { more: true })
    ));
    assert!(client.mcp_catalog().is_none());
    let next = client.more_mcp().unwrap();
    assert_eq!(
        next["params"],
        json!({"threadId":"thread","limit":1,"cursor":"two","detail":"full"})
    );
    assert!(client.more_mcp().is_err());
    assert!(client.mcp_catalog().is_none());
    reply(
        &mut client,
        &next,
        json!({"data":[{
            "name":"calendar","environmentId":"prod","authStatus":"oAuth","runtimeStatus":"failed"
        }]}),
    );
    let catalog = client.mcp_catalog().unwrap();
    assert_eq!(catalog.servers().len(), 2);
    assert_eq!(catalog.find(&target()).unwrap().raw()["extension"], 1);
    let mut other = target();
    other.environment = None;
    assert!(client.mcp_login(other.clone(), Login::default()).is_err());
    assert!(matches!(
        client.mcp_login(target(), Login::default()),
        Ok(Start::Connected)
    ));
    other.environment = Some("prod".into());
    let Start::Request(login) = client
        .mcp_login(
            other,
            Login {
                registration: Some(Registration::Dcr),
                scopes: Some(vec!["read".into()]),
                timeout_secs: Some(25),
            },
        )
        .unwrap()
    else {
        panic!("disconnected")
    };
    assert_eq!(
        login["params"],
        json!({"name":"calendar","environmentId":"prod","threadId":"thread",
        "clientRegistration":"dcr","scopes":["read"],"timeoutSecs":25})
    );
    assert!(client.mcp_catalog().is_none());
}

#[test]
fn cyclic_duplicate_misrouted_and_invalidated_pages_never_publish() {
    let row = json!({"name":"calendar","environmentId":"dev"});
    for data in [
        json!({"data":[],"nextCursor":"repeat"}),
        json!({"data":[row]}),
        json!({"data":[{"name":"other","environmentId":"dev"}]}),
        json!({"data":[{"name":"calendar","environmentId":"prod"}]}),
    ] {
        let mut client = Client::attached().unwrap();
        let first = client.list_mcp(Query::status(&target())).unwrap();
        reply(
            &mut client,
            &first,
            json!({"data":[row],"nextCursor":"repeat"}),
        );
        let next = client.more_mcp().unwrap();
        assert!(client.receive(response(&next, data)).is_err());
        assert!(client.mcp_catalog().is_none());
    }
    let mut client = Client::attached().unwrap();
    let first = client.list_mcp(Query::default()).unwrap();
    client
        .receive(json!({"method":"account/updated","params":{"authMode":null}}))
        .unwrap();
    assert!(matches!(
        reply(&mut client, &first, json!({"data":[row]})),
        Reply::Stale
    ));
    assert!(client.mcp_catalog().is_none());
}

#[test]
fn completion_requires_the_same_server_thread_attempt_and_account() {
    let mut client = Client::attached().unwrap();
    let start = client.mcp_login_direct(target(), Login::default()).unwrap();
    for key in ["threadId", "name", "environmentId"] {
        let mut event = done(Some("one"), false);
        event["params"][key] = json!("other");
        assert!(matches!(client.receive(event), Ok(Event::Other(_))));
    }
    assert!(matches!(
        client.receive(done(Some("one"), true)),
        Ok(Event::Deferred)
    ));
    let redirect = "http://127.0.0.1:50001/cb";
    assert!(matches!(
        reply(&mut client, &start, challenge(Some("one"), redirect)),
        Reply::Mcp(Response::Completed { success: true })
    ));
    assert!(client.mcp_challenge().is_none());
    begin(&mut client, Some("two"), redirect);
    assert!(client.logout().is_err());
    assert!(client.abandon_mcp_login());
    begin(&mut client, Some("three"), redirect);
    for old in [None, Some("two"), Some("one")] {
        assert!(matches!(
            client.receive(done(old, true)),
            Ok(Event::Other(_))
        ));
    }
    assert_eq!(client.mcp_challenge().unwrap().login_id(), Some("three"));
    client
        .receive(json!({"method":"account/updated","params":{"authMode":"apikey"}}))
        .unwrap();
    assert!(client.mcp_challenge().is_none());
    assert!(matches!(
        client.receive(done(Some("three"), true)),
        Ok(Event::Other(_))
    ));
    let start = client.mcp_login_direct(target(), Login::default()).unwrap();
    assert!(
        client
            .receive(response(&start, challenge(Some("two"), redirect)))
            .is_err()
    );
}

#[test]
fn legacy_completion_cannot_be_replayed_on_a_later_attempt() {
    let mut client = Client::attached().unwrap();
    let redirect = "http://localhost:50001/cb";
    begin(&mut client, None, redirect);
    assert!(matches!(
        client.receive(done(None, false)),
        Ok(Event::McpLogin { success: false })
    ));
    let start = client.mcp_login_direct(target(), Login::default()).unwrap();
    assert!(
        client
            .receive(response(&start, challenge(None, redirect)))
            .is_err()
    );
}

#[test]
fn native_tools_resources_and_reload_preserve_routing_and_private_results() {
    let mut client = Client::attached().unwrap();
    let page = client.list_mcp(Query::default()).unwrap();
    reply(&mut client, &page, json!({"data":[]}));
    let read = client
        .mcp_resource(
            &target(),
            "docs://guide",
            Resource {
                connector: Some("doc".into()),
                origin_call: Some("source".into()),
                metadata: Some(json!({"vendor":true})),
                target: None,
            },
        )
        .unwrap();
    assert_eq!(read["method"], "mcpServer/resource/read");
    assert_eq!(
        read["params"],
        json!({"server":"calendar","threadId":"thread","environmentId":"dev",
        "uri":"docs://guide","connectorId":"doc","originCallId":"source","_meta":{"vendor":true}})
    );
    let tool = client
        .mcp_tool(&target(), "read", Some(json!({"day":1})), None)
        .unwrap();
    assert_eq!(tool["method"], "mcpServer/tool/call");
    assert_eq!(tool["params"]["arguments"]["day"], 1);
    assert!(client.reload_mcp().is_err());
    assert!(
        matches!(reply(&mut client, &tool,json!({"content":[],"isError":true})),
        Reply::Mcp(Response::Tool(raw)) if raw["isError"]==true)
    );
    assert!(
        matches!(reply(&mut client, &read,json!({"contents":[{"text":"guide"}]})),
        Reply::Mcp(Response::Resource(raw)) if raw["contents"][0]["text"]=="guide")
    );
    let reload = client.reload_mcp().unwrap();
    assert_eq!(reload["method"], "config/mcpServer/reload");
    assert!(client.mcp_catalog().is_none());
    assert!(client.list_mcp(Query::default()).is_err());
    assert!(matches!(
        client.receive(json!({"id":reload["id"],"error":{"code":-1,"message":"private"}})),
        Ok(Event::Reply {
            result: Reply::Failed { code: Some(-1) },
            ..
        })
    ));
}

#[test]
fn remote_callback_pins_the_original_listener_and_waits_for_native_confirmation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let redirect = format!("http://{addr}/cb?client=app");
    let mut client = Client::attached().unwrap();
    begin(&mut client, Some("current"), &redirect);
    let challenge = client.mcp_challenge().unwrap();
    assert!(
        challenge
            .authorization_url()
            .starts_with("https://example.com/login?")
    );
    let timeout = Duration::from_secs(3);
    let pasted = format!("{addr}/cb?client=app&code=private&state=s%2B1");
    for invalid in [
        pasted.replace("127.0.0.1", "localhost"),
        pasted.replace("127.0.0.1", "127.1"),
        pasted.replace("127.0.0.1", "user@127.0.0.1"),
        pasted.replace("/cb", "/dir/../cb"),
        pasted.replace("app", "other"),
        pasted.replace("s%2B1", "s+1"),
        format!("{pasted}&%73tate=s"),
        format!("{pasted}&error=denied"),
        format!("{pasted}#fragment"),
        format!("{pasted}\r\nX: header"),
        format!("{pasted}&extra=%x"),
        format!("{pasted};code=second"),
    ] {
        let error = challenge.deliver_callback(&invalid, timeout).unwrap_err();
        assert!(!error.to_string().contains("private"));
    }
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(timeout)).unwrap();
        let mut lines = BufReader::new(&socket).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            "GET /cb?client=app&code=private&state=s%2B1 HTTP/1.1"
        );
        assert_eq!(lines.next().unwrap().unwrap(), format!("Host: {addr}"));
        socket
            .write_all(b"HTTP/1.1 302 Found\r\nLocation: https://example.com/\r\n\r\n")
            .unwrap();
    });
    assert_eq!(
        challenge.deliver_callback(&pasted, timeout).unwrap(),
        Delivery::Responded(302)
    );
    worker.join().unwrap();
    assert!(challenge.deliver_callback(&pasted, timeout).is_err());
    assert!(matches!(
        client.receive(done(Some("current"), false)),
        Ok(Event::McpLogin { success: false })
    ));
}

#[test]
fn a_nonlocal_registration_cannot_request_callback_delivery() {
    let mut client = Client::attached().unwrap();
    let redirect = "http://example.com:4040/callback";
    begin(&mut client, Some("current"), redirect);
    assert!(
        client
            .mcp_challenge()
            .unwrap()
            .deliver_callback(
                &format!("{redirect}?code=secret&state=s%2B1"),
                Duration::from_secs(1)
            )
            .is_err()
    );
}
