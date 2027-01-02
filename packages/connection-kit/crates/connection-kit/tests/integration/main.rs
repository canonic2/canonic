//! Exercise the public facade with in-memory credentials and
//! loopback-only destinations.
#![allow(clippy::unwrap_used)]
use canonic_connection_kit::store::{Failures, Memory, Secret, StoreError};
use canonic_connection_kit::{
    Access, Account, Authentication, Connections, Error, Grant, Method, Operation, Response,
};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::Arc,
    time::Duration,
};

#[cfg(feature = "providers")]
#[test]
fn credential_grants_accept_component_providers_through_the_facade() {
    use canonic_connection_kit::credentials::{Broker, Credential, Error, Use};
    use std::time::Instant;

    struct NoKeychain;
    impl canonic_connection_kit::providers::Host for NoKeychain {}

    let source: canonic_connection_kit_providers::Provider =
        serde_json::from_value(json!({"kind":"keychain","entry":"fixture"})).unwrap();
    let mut broker = Broker::new(Arc::new(NoKeychain));
    let target = Use::Inject {
        recipient: "worker".into(),
        input: "TOKEN".into(),
    };
    broker
        .bind("api", Credential::Value { source }, target.clone())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let grant: canonic_connection_kit_credentials::Grant =
        broker.delegate("api", "qa", deadline).unwrap();
    assert!(matches!(
        grant.dispatch("qa", &target, deadline, |_| ()),
        Err(Error::Provider("secret_sign_in_required"))
    ));
}

fn secret(value: &str) -> Secret {
    Secret {
        access_token: value.into(),
        refresh_token: Some("acme-renewal".into()),
        client_secret: None,
    }
}

#[tokio::test]
async fn binding_is_exact_and_checked_before_opening_the_store() {
    let store = Arc::new(Memory::default());
    let account = Account::new(
        "tasks",
        "work",
        "https://example.com/mcp",
        Authentication::Bearer,
    )
    .unwrap();
    account
        .connect(store.as_ref(), &secret("acme-access"))
        .unwrap();
    let mut connections = Connections::new(store.clone());
    connections
        .bind(
            "tasks",
            account.clone(),
            Access::Mcp(["list".into()].into()),
        )
        .unwrap();
    assert!(matches!(
        connections.bind("tasks", account.clone(), Access::Http([Method::Get].into())),
        Err(Error::Duplicate)
    ));
    store.set_failures(Failures {
        locked: true,
        ..Default::default()
    });
    for op in [
        Operation::Mcp("list_all"),
        Operation::Http(Method::Get),
        Operation::Mcp("List"),
    ] {
        assert!(matches!(
            connections.authorize("tasks", op),
            Err(Error::Denied)
        ));
    }
    let op = Operation::Mcp("list");
    assert!(matches!(
        connections.authorize("other", op),
        Err(Error::Denied)
    ));
    assert!(matches!(
        connections.authorize("tasks", op),
        Err(Error::Store(StoreError::Locked))
    ));
    store.set_failures(Failures::default());
    let grant: Grant<'_> = connections.authorize("tasks", op).unwrap();
    grant
        .mcp(async |url, name, header| {
            assert_eq!(url, "https://example.com/mcp");
            assert_eq!(name, "list");
            assert_eq!(header, Some(("authorization", "Bearer acme-access")));
            Ok(json!({}))
        })
        .await
        .unwrap();
    account
        .connect(store.as_ref(), &secret("acme-rotated"))
        .unwrap();
    connections
        .authorize("tasks", op)
        .unwrap()
        .mcp(async |_, _, header| {
            assert_eq!(header, Some(("authorization", "Bearer acme-rotated")));
            Ok(json!({}))
        })
        .await
        .unwrap();
    for echoed in [
        json!({"items":[{"message":"reflected Bearer acme-rotated"}]}),
        json!({"acme-rotated":0}),
    ] {
        let outcome = connections
            .authorize("tasks", op)
            .unwrap()
            .mcp(async move |_, _, _| Ok(echoed))
            .await;
        assert!(matches!(outcome, Err(Error::Response)));
    }
    account.disconnect(store.as_ref()).unwrap();
    assert!(store.is_empty());
    assert!(matches!(
        connections.authorize("tasks", op),
        Err(Error::Disconnected)
    ));
}

#[tokio::test]
async fn credential_echoes_are_rejected_even_when_json_decodes_them_as_scalars() {
    let store = Arc::new(Memory::default());
    let account = Account::new(
        "tasks",
        "sample",
        "https://example.com/mcp",
        Authentication::ApiKey,
    )
    .unwrap();
    let mut connections = Connections::new(store.clone());
    connections
        .bind(
            "tasks",
            account.clone(),
            Access::Mcp(["list".into()].into()),
        )
        .unwrap();

    for (token, echoed) in [
        ("456789", json!(456_789)),
        ("true", json!(true)),
        ("false", json!(false)),
        ("null", json!(null)),
    ] {
        account.connect(store.as_ref(), &secret(token)).unwrap();
        let op = Operation::Mcp("list");
        let normal = connections
            .authorize("tasks", op)
            .unwrap()
            .mcp(async |_, _, _| Ok(json!({"counts":[10, 20]})))
            .await
            .unwrap();
        assert_eq!(normal["counts"], json!([10, 20]));
        let outcome = connections
            .authorize("tasks", op)
            .unwrap()
            .mcp(async move |_, _, _| Ok(json!({"items":[echoed]})))
            .await;
        assert!(matches!(outcome, Err(Error::Response)));
    }
}

#[test]
fn identity_is_separate_for_each_provider_account_resource_and_auth_scheme() {
    use Authentication::{ApiKey, Bearer};
    let url = "https://example.com/work";
    let ids = [
        ("ab", "c", url, Bearer),
        ("a", "bc", url, Bearer),
        ("ab", "d", url, Bearer),
        ("ab", "c", "https://example.com/admin", Bearer),
        ("ab", "c", url, ApiKey),
    ]
    .map(|(p, a, u, k)| Account::new(p, a, u, k).unwrap().id().to_owned());
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        ids.len()
    );
    for invalid in [
        "http://example.com",
        "https://user@example.com",
        "https://example.com?key=value",
        "https://example.com#test",
        "file:///tmp/account",
        "http://localhost.example.com",
    ] {
        assert!(matches!(
            Account::new("a", "b", invalid, Bearer),
            Err(Error::Endpoint)
        ));
    }
    let account = Account::new("ab", "c", url, Bearer).unwrap();
    let store = Memory::default();
    for token in ["", "acme\nheader: x", "acme key"] {
        assert!(matches!(
            account.connect(&store, &secret(token)),
            Err(Error::Credential)
        ));
    }
    assert!(!format!("{:?}", secret("example")).contains("example"));
}

#[tokio::test]
async fn http_uses_only_the_permitted_method_and_never_follows_redirects() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/charges", listener.local_addr().unwrap());
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    target.set_nonblocking(true).unwrap();
    let destination = target.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut stream);
        let headers: Vec<_> = reader
            .by_ref()
            .lines()
            .map(|l| l.unwrap().to_ascii_lowercase())
            .take_while(|l| !l.is_empty())
            .collect();
        assert_eq!(headers[0], "post /charges http/1.1");
        assert!(headers.contains(&"x-api-key: acme-api".to_owned()));
        assert!(!headers.iter().any(|h| h.contains("acme-renewal")));
        let mut body = [0; 7];
        reader.read_exact(&mut body).unwrap();
        assert_eq!(&body, br#"{"n":3}"#);
        write!(stream,"HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{destination}/outside\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
    });
    let store = Arc::new(Memory::default());
    let account = Account::new("billing", "test", &endpoint, Authentication::ApiKey).unwrap();
    account
        .connect(store.as_ref(), &secret("acme-api"))
        .unwrap();
    let mut connections = Connections::new(store);
    connections
        .bind("billing", account, Access::Http([Method::Post].into()))
        .unwrap();
    let op = Operation::Http(Method::Post);
    assert!(matches!(
        connections
            .authorize("billing", op)
            .unwrap()
            .mcp(async |_, _, _| panic!("no transport"))
            .await,
        Err(Error::Denied)
    ));
    let response: Response = connections
        .authorize("billing", op)
        .unwrap()
        .http(Some(&json!({"n":3})), Duration::from_secs(5))
        .unwrap();
    assert_eq!(response.status, 307);
    server.join().unwrap();
    assert_eq!(
        target.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn approved_operation_cannot_move_a_credential_or_widen_access() {
    use canonic_connection_kit::Api;
    let doc = json!({
        "openapi":"3.1.0","servers":[{"url":"https://ignored.invalid"}],
        "paths":{"/pulls/{id}":{"get":{"operationId":"review","parameters":[
            {"in":"path","name":"id","required":true},{"in":"query","name":"page"}]}}}
    });
    let recipe = Api::from_openapi(&doc, "review").unwrap();
    assert!(Api::from_openapi(&doc, "other").is_err());
    let store = Arc::new(Memory::default());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/repo", listener.local_addr().unwrap());
    let account = Account::new("code", "test", &endpoint, Authentication::Bearer).unwrap();
    let mut connections = Connections::new(store.clone());
    connections
        .bind(
            "code",
            account.clone(),
            Access::Api([("review".into(), recipe)].into()),
        )
        .unwrap();
    assert!(!connections.allows("code", Operation::Http(Method::Get)));
    assert!(!connections.allows_api("code", "graphql", "review"));
    for args in [
        json!({}),
        json!({"id":".."}),
        json!({"id":"a/b"}),
        json!({"id":"%2e%2e"}),
        json!({"id":"1","host":"x"}),
    ] {
        assert!(matches!(
            connections.api("code", "openapi", "review", args),
            Err(Error::Body | Error::Endpoint | Error::Denied)
        ));
    }
    account
        .connect(store.as_ref(), &secret("test-token"))
        .unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let headers: Vec<_> = BufReader::new(&stream)
            .lines()
            .map(|l| l.unwrap().to_ascii_lowercase())
            .take_while(|s| !s.is_empty())
            .collect();
        assert_eq!(headers[0], "get /repo/pulls/2?page=a%26b http/1.1");
        assert!(headers.contains(&"authorization: bearer test-token".to_owned()));
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .unwrap();
    });
    let reply = connections
        .api("code", "openapi", "review", json!({"id":2,"page":"a&b"}))
        .unwrap()
        .send(Duration::from_secs(5))
        .unwrap();
    assert_eq!(reply.status, 200);
    server.join().unwrap();
}
