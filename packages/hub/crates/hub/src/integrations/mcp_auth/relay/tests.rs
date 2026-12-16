use super::*;
use std::net::{TcpListener, TcpStream};

/// What the relay writes to the agent.
#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Output {
    fn messages(&self) -> Vec<Value> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The first message `wanted` accepts, waiting for it.
    fn wait_for(&self, wanted: impl Fn(&Value) -> bool) -> Value {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(found) = self.messages().into_iter().find(|message| wanted(message)) {
                return found;
            }
            assert!(Instant::now() < until, "not written: {:?}", self.messages());
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// One request a scripted server received, with the connection to answer on.
struct Exchange {
    head: String,
    body: Vec<u8>,
    stream: TcpStream,
}

/// A loopback server handing each connection, in order, to the next handler.
fn server(handlers: Vec<Box<dyn FnOnce(Exchange) + Send>>) -> url::Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = url::Url::parse(&format!(
        "http://127.0.0.1:{}/u/https/mcp.example.com/mcp",
        listener.local_addr().unwrap().port()
    ))
    .unwrap();
    thread::spawn(move || {
        for handler in handlers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            let end = loop {
                if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                    break end + 4;
                }
                let read = stream.read(&mut buffer).unwrap();
                request.extend_from_slice(&buffer[..read]);
            };
            let head = String::from_utf8(request[..end].to_vec()).unwrap();
            let length = head
                .lines()
                .find_map(|line| line.strip_prefix("Content-Length: "))
                .map_or(0, |length| length.trim().parse().unwrap());
            let mut body = request[end..].to_vec();
            while body.len() < length {
                let read = stream.read(&mut buffer).unwrap();
                body.extend_from_slice(&buffer[..read]);
            }
            thread::spawn(move || handler(Exchange { head, body, stream }));
        }
    });
    url
}

fn relay(url: url::Url) -> (Arc<Relay>, Output) {
    let out = Output::default();
    let relay = Relay::new(
        url,
        "https://mcp.example.com/mcp".into(),
        Box::new(out.clone()),
        Box::new(|| Ok(())),
    )
    .unwrap();
    (relay, out)
}

fn reply(mut exchange: Exchange, response: &str) {
    exchange.stream.write_all(response.as_bytes()).unwrap();
}

fn json_reply(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

const SSE: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";

#[test]
fn messages_are_routed_so_the_input_reader_never_waits() {
    let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
    assert_eq!(route(&initialize), Route::Initialize);
    for request in [
        json!({"jsonrpc":"2.0","id":"a","method":"tools/call"}),
        json!([{"jsonrpc":"2.0","id":2,"method":"ping"}, {"jsonrpc":"2.0","method":"notifications/cancelled"}]),
    ] {
        assert_eq!(route(&request), Route::Request, "{request}");
    }
    for notification in [
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!([{"jsonrpc":"2.0","method":"notifications/cancelled"}]),
    ] {
        assert_eq!(route(&notification), Route::InOrder, "{notification}");
    }
    assert_eq!(
        route(&json!({"jsonrpc":"2.0","id":7,"result":{}})),
        Route::Answer
    );
    assert_eq!(
        request_ids(
            &json!([{"id":1,"method":"a"},{"method":"b"},{"id":2,"result":{}},{"id":"c","method":"d"}])
        ),
        [json!(1), json!("c")]
    );
}

#[test]
fn events_join_data_lines_and_drop_a_cut_off_event() {
    let stream: &[u8] = b": comment\r\nevent: message\r\ndata: {\"a\":\r\ndata: 1}\r\n\r\nid: 4\ndata\n\ndata: {\"b\":2}\n\ndata: {\"cut\":";
    let mut seen = Vec::new();
    events(stream, |data| seen.push(data.to_vec())).unwrap();
    assert_eq!(
        seen,
        [b"{\"a\":\n1}".to_vec(), Vec::new(), b"{\"b\":2}".to_vec()]
    );
}

#[test]
fn a_line_or_event_over_the_limit_ends_the_stream() {
    let long_line = format!(": {}", "x".repeat(64));
    let error = events_within(long_line.as_bytes(), 32, |_| {}).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    // Short lines, but 43 bytes of data in one event.
    let long_event = "data: 0123456789\ndata: 0123456789\ndata: 0123456789\ndata: 0123456789\n\n";
    let error = events_within(long_event.as_bytes(), 32, |_| {}).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn delivered_messages_are_one_line_each_and_record_the_protocol_version() {
    let (relay, out) =
        relay(url::Url::parse("http://127.0.0.1:1/u/https/mcp.example.com/mcp").unwrap());
    let mut pending = vec![json!(1)];
    relay.deliver(
        b"{\n  \"jsonrpc\": \"2.0\", \"id\": 1,\n  \"result\": {\"protocolVersion\": \"2025-06-18\", \"text\": \"a\\nb\"}\n}",
        true,
        &mut pending,
    );
    relay.deliver(b"not json", false, &mut pending);
    relay.deliver(
        br#"{"jsonrpc":"2.0","method":"notifications/message"}"#,
        false,
        &mut pending,
    );
    let lines = out.messages();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["result"]["text"], "a\nb");
    assert_eq!(pending, Vec::<Value>::new());
    assert_eq!(relay.current().protocol.as_deref(), Some("2025-06-18"));
}

#[test]
fn every_request_left_unanswered_gets_an_error() {
    let url = server(vec![
        // An event stream that ends before answering request 1.
        Box::new(|exchange| {
            reply(
                exchange,
                &format!(
                    "{SSE}data: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}}\n\n"
                ),
            );
        }),
        // A failed batch: both of its requests are owed an answer.
        Box::new(|exchange| {
            reply(
                exchange,
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\n\r\nboom",
            );
        }),
        // A JSON reply to only one request of a batch.
        Box::new(|exchange| {
            reply(
                exchange,
                &json_reply(r#"[{"jsonrpc":"2.0","id":4,"result":{}}]"#),
            );
        }),
    ]);
    let (relay, out) = relay(url);
    relay.post(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call"}));
    relay.post(&json!([{"jsonrpc":"2.0","id":2,"method":"a"},{"jsonrpc":"2.0","id":"b","method":"b"},{"jsonrpc":"2.0","method":"notifications/x"}]));
    relay.post(
        &json!([{"jsonrpc":"2.0","id":4,"method":"a"},{"jsonrpc":"2.0","id":5,"method":"b"}]),
    );
    let errors: Vec<(Value, String)> = out
        .messages()
        .into_iter()
        .filter(|message| message.get("error").is_some())
        .map(|message| {
            (
                message["id"].clone(),
                message["error"]["message"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let ids: Vec<&Value> = errors.iter().map(|(id, _)| id).collect();
    assert_eq!(
        ids,
        [&json!(1), &json!(2), &json!("b"), &json!(5)],
        "{errors:?}"
    );
    assert!(
        errors[0].1.contains("ended without answering"),
        "{errors:?}"
    );
    assert!(errors[1].1.contains("HTTP 500: boom"), "{errors:?}");
}

#[test]
fn initialize_starts_a_new_session_without_the_previous_ones_headers() {
    let (heads, received) = mpsc::channel();
    let url = server(vec![Box::new(move |exchange: Exchange| {
        heads.send(exchange.head.clone()).unwrap();
        reply(
            exchange,
            &json_reply(r#"{"jsonrpc":"2.0","id":9,"result":{"protocolVersion":"2025-11-25"}}"#),
        );
    })]);
    let (relay, out) = relay(url);
    *relay.lock_session() = Session {
        id: Some("expired".into()),
        protocol: Some("2025-06-18".into()),
    };
    relay.post(&json!({"jsonrpc":"2.0","id":9,"method":"initialize","params":{}}));
    let head = received
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .to_ascii_lowercase();
    assert!(!head.contains("mcp-session-id"), "{head}");
    assert!(!head.contains("mcp-protocol-version"), "{head}");
    let session = relay.current();
    assert_eq!(session.id, None);
    assert_eq!(session.protocol.as_deref(), Some("2025-11-25"));
    assert_eq!(out.messages()[0]["id"], 9);
}

#[test]
fn a_server_request_during_initialize_is_answered_and_later_messages_wait_for_its_result() {
    let (answered, answer) = mpsc::channel::<Vec<u8>>();
    let (order_seen, order) = mpsc::channel::<String>();
    let url = server(vec![
        Box::new(move |mut exchange: Exchange| {
            exchange
                .stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: s1\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":\"p\",\"method\":\"ping\"}\n\n")
                .unwrap();
            // The result follows only once the agent's answer reached the server.
            let body = answer.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["id"], "p");
            exchange
                .stream
                .write_all(b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\"}}\n\n")
                .unwrap();
            // The stream stays open after the result: later messages must not wait for its end.
            thread::sleep(Duration::from_secs(30));
        }),
        Box::new(move |exchange: Exchange| {
            answered.send(exchange.body.clone()).unwrap();
            reply(
                exchange,
                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
            );
        }),
        Box::new(move |exchange: Exchange| {
            order_seen.send(exchange.head.clone()).unwrap();
            reply(
                exchange,
                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
            );
        }),
        // The GET stream: no server messages.
        Box::new(|exchange| {
            reply(
                exchange,
                "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n",
            );
        }),
        // DELETE at the end.
        Box::new(|exchange| reply(exchange, "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")),
    ]);
    let (relay, out) = relay(url);
    let (input, mut agent) = io::pipe().unwrap();
    let serving = {
        let relay = Arc::clone(&relay);
        thread::spawn(move || relay.serve(BufReader::new(input)))
    };
    writeln!(
        agent,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
    )
    .unwrap();
    // Sent now, so it must wait for the result to carry the session.
    writeln!(
        agent,
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    out.wait_for(|message| message["method"] == "ping");
    writeln!(agent, "{}", json!({"jsonrpc":"2.0","id":"p","result":{}})).unwrap();
    out.wait_for(|message| message["id"] == 1);
    let head = order.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(head.contains("Mcp-Session-Id: s1"), "{head}");
    assert!(head.contains("MCP-Protocol-Version: 2025-06-18"), "{head}");
    drop(agent);
    // The initialize stream is still open; closing input ends the relay anyway.
    let until = Instant::now() + Duration::from_secs(10);
    while !serving.is_finished() {
        assert!(Instant::now() < until, "the relay did not exit");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_request_followed_at_once_by_the_end_of_input_still_gets_its_reply() {
    let url = server(vec![Box::new(|exchange: Exchange| {
        thread::sleep(Duration::from_millis(300));
        reply(
            exchange,
            &json_reply(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#),
        );
    })]);
    let (relay, out) = relay(url);
    let input = format!(
        "{}\n",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
    );
    relay.serve(input.as_bytes());
    assert_eq!(
        out.messages(),
        [json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}})]
    );
}

#[test]
fn closing_input_ends_the_relay_when_the_server_never_answers_delete() {
    let url = server(vec![Box::new(|_exchange: Exchange| {
        thread::sleep(Duration::from_secs(60));
    })]);
    let (relay, _) = relay(url);
    relay.lock_session().id = Some("s1".into());
    let started = Instant::now();
    relay.serve(io::empty());
    assert!(
        started.elapsed() < DELETE_WAIT + Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}
