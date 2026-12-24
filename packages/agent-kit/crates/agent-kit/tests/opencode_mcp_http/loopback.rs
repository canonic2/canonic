//! A small loopback peer with known-length HTTP bodies. Admit the actual
//! headers and bytes with MCP Kit before invoking its session.
use super::*;
use canonic_agent_kit::mcp::subscription::{Event, Filter};
use canonic_mcp_kit::{
    Catalog as ServerTools, Inbound, ModernOptions, ServerInfo, Session, SessionOptions, Tool, http,
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    time::Duration,
};

struct Peer {
    listener: TcpListener,
    endpoint: http::Endpoint,
    tools: Arc<ServerTools>,
    session: Session,
    events: Rc<RefCell<Vec<String>>>,
}

impl Peer {
    fn new(events: Rc<RefCell<Vec<String>>>) -> Self {
        let tools = Arc::new(
            ServerTools::new(vec![Tool::new(
                "lookup",
                "Lookup",
                json!({
                    "type":"object","properties":{
                        "context":{"type":"object","properties":{
                            "topic":{"type":"string","x-mcp-header":"Topic"},
                            "index":{"type":"integer","x-mcp-header":"Index"}
                        }},
                        "short":{"type":"boolean","x-mcp-header":"Short"},
                        "omit":{"type":"string","x-mcp-header":"Missing"}
                    }
                }),
            )])
            .expect("server schema"),
        );
        let session = Session::new(
            tools.clone(),
            SessionOptions {
                modern: Some(ModernOptions::new(ServerInfo::new("docs", "1"))),
                subscriptions: Some(canonic_mcp_kit::SubscriptionOptions::default()),
                ..SessionOptions::default()
            },
        );
        Self {
            tools,
            session,
            events,
            listener: TcpListener::bind("127.0.0.1:0").expect("loopback"),
            endpoint: http::Endpoint::new(http::EndpointOptions::default()).expect("endpoint"),
        }
    }

    fn respond(&mut self, peer: &mut TcpStream) -> std::io::Result<()> {
        let mut input = BufReader::new(&*peer);
        let (start, headers, body) = read_message(&mut input)?;
        assert_eq!(start, "POST /mcp HTTP/1.1");
        let fields: Vec<_> = headers
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_bytes()))
            .collect();
        let head = http::RequestHead {
            method: "POST",
            target: "/mcp",
            headers: &fields,
        };
        let http::Exchange::Request(req) = self.endpoint.receive(&head, &body) else {
            panic!("invalid request")
        };
        req.check_parameters(&self.tools)
            .expect("parameter headers match the body");
        let response = match self.session.receive_value(req.message) {
            Inbound::Reply(mut value) => {
                if req.method == "tools/list" {
                    value["result"]["tools"].as_array_mut().expect("tools").push(json!({
                        "name":"invalid","inputSchema":{"type":"object","properties":{"bad":{"type":"number","x-mcp-header":"Invalid"}}}
                    }));
                }
                http::Response::reply_value(&value, 65536).expect("reply")
            }
            Inbound::Subscription { id, acknowledged } => {
                let mut response = http::Response::stream();
                let mut send = |frame: &Value| {
                    response.body.extend(http::sse_event(
                        &serde_json::to_vec(frame).expect("stream frame"),
                    ));
                };
                send(&acknowledged);
                let catalog = canonic_mcp_kit::Change::Tools(self.tools.clone());
                for _ in 0..140 {
                    let updates = self.session.publish(catalog.clone()).expect("publish");
                    assert_eq!(updates.len(), 1);
                    send(&updates[0]);
                }
                send(&self.session.end_subscription(&id).expect("close"));
                assert!(response.body.len() < 65536);
                response
            }
            Inbound::Tool { id, call } => {
                assert_eq!(headers["mcp-param-short"], "false");
                assert_eq!(headers["mcp-param-index"], "-7");
                assert!(!headers.contains_key("mcp-param-missing"));
                assert!(headers["mcp-param-topic"].starts_with("=?base64?"));
                assert!(self.session.finish(&id));
                let mut response = http::Response::stream();
                for event in [
                    rpc::notification("notifications/tools/list_changed", json!({})),
                    rpc::success(id, json!({"content":[],"structuredContent":call.arguments})),
                ] {
                    response
                        .body
                        .extend(http::sse_event(&serde_json::to_vec(&event).expect("frame")));
                }
                response
            }
            _ => panic!("unexpected message"),
        };
        write!(peer, "HTTP/1.1 {} OK\r\n", response.status)?;
        for (name, value) in response.headers {
            write!(peer, "{name}: {value}\r\n")?;
        }
        write!(peer, "Content-Length: {}\r\n\r\n", response.body.len())?;
        peer.write_all(&response.body)
    }

    fn round_trip(&mut self, request: Request<'_>) -> std::io::Result<Response<Cursor<Vec<u8>>>> {
        let address = self.listener.local_addr()?;
        assert_eq!(request.url, format!("http://{address}/mcp"));
        let timeout = request.timeout.min(Duration::from_secs(5));
        let mut socket = TcpStream::connect_timeout(&address, timeout)?;
        let (mut peer, who) = self.listener.accept()?;
        assert_eq!(who, socket.local_addr()?);
        for end in [&socket, &peer] {
            end.set_read_timeout(Some(timeout))?;
            end.set_write_timeout(Some(timeout))?;
        }
        write!(socket, "POST /mcp HTTP/1.1\r\nHost: {address}\r\n")?;
        for (key, value) in request.headers {
            write!(socket, "{key}: {value}\r\n")?;
        }
        write!(socket, "Content-Length: {}\r\n\r\n", request.body.len())?;
        socket.write_all(&request.body)?;
        self.respond(&mut peer)?;
        let (start, headers, body) = read_message(&mut BufReader::new(socket))?;
        assert_eq!(start, "HTTP/1.1 200 OK");
        Ok(Response {
            status: 200,
            headers: headers.into_iter().collect(),
            body: Cursor::new(body),
        })
    }
}

fn read_message(reader: &mut impl BufRead) -> std::io::Result<(String, Headers, Vec<u8>)> {
    let mut lines = Read::by_ref(reader).lines();
    let first = lines.next().expect("start")?;
    let mut headers = Headers::new();
    for line in &mut lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        let (key, value) = line.split_once(": ").expect("header");
        assert!(
            headers
                .insert(key.to_ascii_lowercase(), value.to_owned())
                .is_none()
        );
    }
    let len: usize = headers["content-length"].parse().expect("byte count");
    assert!(len < 65536);
    let mut body = vec![0; len];
    Read::read_exact(reader, &mut body)?;
    Ok((first, headers, body))
}

impl Host for Peer {
    type Body = Cursor<Vec<u8>>;

    fn post(&mut self, request: Request<'_>) -> Result<Response<Self::Body>, Failure> {
        self.round_trip(request).map_err(|_| Failure::Unavailable)
    }

    fn notification(&mut self, delivery: &Delivery<'_>, event: &Value) {
        assert_eq!(delivery.directory, Some("workspace"));
        self.events
            .borrow_mut()
            .push(event["method"].as_str().expect("notice").to_owned());
    }
}

#[test]
fn real_http_headers_and_nested_arguments_round_trip_through_mcp_kit() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let peer = Peer::new(events.clone());
    let url = format!("http://{}/mcp", peer.listener.local_addr().unwrap());
    let target = plan(&url, &json!({}));
    let mut peer = Some(peer);
    let lease = pool()
        .acquire(
            &target,
            &scope(),
            |_| true,
            |_| Http::new(&target, peer.take().unwrap()),
        )
        .unwrap();
    lease
        .with_client(|client| {
            for topic in ["Hello, 世界", "=?base64?literal?=", " padded ", "one\ntwo"] {
                let list = client.refresh(Catalog::Tools).unwrap();
                assert_eq!(list.len(), 1);
                assert!(list.contains_key("lookup"));
                let args = json!({"context":{"topic":topic,"index":-7},"short":false});
                assert_eq!(
                    client.call("lookup", args.clone()).unwrap()["structuredContent"],
                    args
                );
                assert!(client.catalog(Catalog::Tools).is_none());
            }
        })
        .unwrap();
    assert_eq!(events.borrow().len(), 4);
}

#[test]
fn independent_stream_uses_real_acknowledgment_catalog_changes_and_terminal_reply() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let peer = Peer::new(events.clone());
    let url = format!("http://{}/mcp", peer.listener.local_addr().unwrap());
    let target = plan(&url, &json!({}));
    let mut peer = Some(peer);
    let lease = pool()
        .acquire(
            &target,
            &scope(),
            |_| true,
            |_| Http::new(&target, peer.take().unwrap()),
        )
        .unwrap();
    let filter = Filter {
        tools_list_changed: true,
        prompts_list_changed: true,
        ..Filter::default()
    };
    let mut stream = lease
        .listen(filter.clone(), Duration::from_secs(10))
        .unwrap();
    let tools = Filter {
        tools_list_changed: true,
        ..Filter::default()
    };
    assert_eq!(stream.receive().unwrap(), Event::Acknowledged(tools));
    lease
        .with_client(|client| {
            client.refresh(Catalog::Tools).unwrap();
            assert!(client.catalog(Catalog::Tools).is_some());
            assert_eq!(
                lease.listen(filter.clone(), Duration::from_secs(1)).err(),
                Some(Error::Busy)
            );
            for _ in 0..140 {
                assert_eq!(
                    stream.receive().unwrap(),
                    Event::ListChanged("notifications/tools/list_changed")
                );
            }
            assert!(client.catalog(Catalog::Tools).is_none());
            client.refresh(Catalog::Tools).unwrap();
        })
        .unwrap();
    assert_eq!(stream.receive().unwrap(), Event::Closed);
    assert_eq!(stream.receive(), Err(Error::Closed));
    lease
        .with_client(|client| assert!(client.catalog(Catalog::Tools).is_none()))
        .unwrap();
    assert!(events.borrow().is_empty());
    let mut stream = lease.listen(filter, Duration::from_secs(10)).unwrap();
    lease.revoke();
    assert_eq!(stream.receive(), Err(Error::Closed));
}
