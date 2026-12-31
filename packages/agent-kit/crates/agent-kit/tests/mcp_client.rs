//! Exercise public catalog, validation and model routing across two connections.
#![cfg(feature = "relay")]
#[path = "mcp_client/project.rs"]
mod project;

use canonic_agent_kit::{
    mcp::{Catalog, Client, Transport},
    relay,
};
use serde_json::{Value, json};
use std::collections::VecDeque;

#[derive(Default)]
struct Server {
    requests: Vec<(String, Value)>,
    replies: VecDeque<Value>,
    changes: canonic_agent_kit::mcp::Changes,
}

impl Transport for Server {
    fn take_changes(&mut self) -> canonic_agent_kit::mcp::Changes {
        std::mem::take(&mut self.changes)
    }

    fn request(&mut self, method: &str, params: Value) -> relay::Result<Value> {
        self.requests.push((method.into(), params));
        Ok(self.replies.pop_front().expect("unexpected operation"))
    }
}

fn server(replies: impl IntoIterator<Item = Value>) -> Client<Server> {
    Client::new(Server {
        replies: replies.into_iter().collect(),
        ..Server::default()
    })
}

fn tools() -> Value {
    json!({"tools":[{"name":"read","description":"lookup",
        "inputSchema":{"type":"object","properties":{"key":{"type":"string"}},"required":["key"],"additionalProperties":false},
        "outputSchema":{"type":"object","properties":{"result":{"type":"string"}},"required":["result"]}}]})
}

fn success(result: &str) -> Value {
    json!({"content":[],"structuredContent":{"result":result}})
}

mod discovery {
    use super::{Catalog, Client, Server, json, server, tools};
    use canonic_agent_kit::mcp::discovery::{Cache, Lifetime, Scope};
    use std::time::{Duration, Instant};

    const SCOPE: Scope = Scope {
        environment: 1,
        project: 2,
        registration: 3,
        revision: 4,
    };

    fn blank() -> Cache {
        Cache::new(
            SCOPE,
            Lifetime {
                refresh: Duration::from_secs(5),
                expire: Duration::from_secs(15),
            },
        )
        .expect("scope")
    }

    fn listed() -> Client<Server> {
        let mut client = server([tools()]);
        client.refresh(Catalog::Tools).expect("catalog");
        client
    }

    fn ready(now: Instant) -> Cache {
        let mut cache = blank();
        let receipt = cache.begin(SCOPE).expect("reserve");
        assert!(cache.publish(&receipt, &listed(), now).expect("advertise"));
        cache
    }

    #[test]
    fn a_foreign_project_revision_or_expired_offer_cannot_start_a_server() {
        let now = Instant::now();
        let mut cache = ready(now);
        let offer = cache.offer(SCOPE, now).expect("offer");
        assert!(!offer.refresh_due);
        assert!(offer.tools().contains_key("read"));
        let later = now + Duration::from_secs(5);
        assert!(cache.offer(SCOPE, later).expect("refreshable").refresh_due);
        let expired = now + Duration::from_secs(15);
        for (scope, at) in [
            (
                Scope {
                    project: 7,
                    ..SCOPE
                },
                now,
            ),
            (
                Scope {
                    revision: 5,
                    ..SCOPE
                },
                now,
            ),
            (
                Scope {
                    environment: 7,
                    ..SCOPE
                },
                now,
            ),
            (SCOPE, expired),
        ] {
            assert!(cache.offer(scope, at).is_none());
            assert!(
                cache
                    .activate::<Server>(scope, &offer, at, || panic!("unexpected launch"))
                    .is_err()
            );
        }
        let mut unrelated = ready(now);
        assert!(
            unrelated
                .activate::<Server>(SCOPE, &offer, now, || panic!("unrelated"))
                .is_err()
        );
    }

    #[test]
    fn a_preview_is_never_used_to_send_a_call_without_live_validation() {
        let now = Instant::now();
        let mut cache = ready(now);
        let offer = cache.offer(SCOPE, now).expect("offer");
        let client = cache
            .activate(SCOPE, &offer, now, || Ok(server([tools()])))
            .expect("activate");
        assert_eq!(
            client.into_inner().requests,
            [("tools/list".into(), json!({}))]
        );
        let mut changed = tools();
        changed["tools"][0]["description"] = json!("new purpose");
        assert!(
            cache
                .activate(SCOPE, &offer, now, || Ok(server([changed])))
                .is_err()
        );
        assert!(cache.offer(SCOPE, now).is_none());
    }

    #[test]
    fn a_delayed_refresh_cannot_restore_a_revoked_or_newer_generation() {
        let now = Instant::now();
        let mut cache = ready(now);
        let old = cache.begin(SCOPE).expect("first");
        let new = cache.begin(SCOPE).expect("later");
        let mut client = listed();
        assert!(cache.publish(&old, &client, now).is_err());
        assert!(cache.publish(&new, &client, now).expect("fresh"));
        assert!(cache.publish(&new, &client, now).is_err());
        let late = cache.begin(SCOPE).expect("background");
        cache.invalidate();
        assert!(cache.publish(&late, &client, now).is_err());
        let fresh = cache.begin(SCOPE).expect("new listing");
        client.notify("notifications/tools/list_changed");
        assert!(cache.publish(&fresh, &client, now).is_err());
        assert!(cache.offer(SCOPE, now).is_none());
    }

    #[test]
    fn even_a_complete_multi_page_result_stays_local_to_its_transport() {
        let now = Instant::now();
        let mut cache = ready(now);
        for pages in [
            vec![json!({"tools":[]})],
            vec![json!({"tools":[],"nextCursor":"last"}), tools()],
        ] {
            let mut client = server(pages);
            client.refresh(Catalog::Tools).expect("full list");
            assert!(client.catalog(Catalog::Tools).is_some());
            let ticket = cache.begin(SCOPE).expect("ticket");
            assert!(!cache.publish(&ticket, &client, now).expect("local only"));
            assert!(cache.offer(SCOPE, now).is_none());
        }
    }
}

#[derive(Default)]
struct Frames {
    sent: Vec<Value>,
    replies: VecDeque<Option<Value>>,
}

fn negotiated(
    protocol: canonic_agent_kit::mcp::Protocol,
    extra: Option<canonic_mcp_kit::Tool>,
) -> Client<impl Transport> {
    use canonic_agent_kit::mcp::{Connection, Wire};
    use canonic_mcp_kit::{Inbound, ModernOptions, ServerInfo, Session, SessionOptions, Tool, rpc};

    struct Endpoint(Session);
    impl Wire for Endpoint {
        fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
            Ok(match self.0.receive_value(frame) {
                Inbound::Initialize { id, .. } => {
                    Some(self.0.accept_initialize(id, &ServerInfo::new("acme", "1")))
                }
                Inbound::Ignored => None,
                Inbound::Reply(reply) => Some(reply),
                Inbound::Tool { id, call } => {
                    assert_eq!(call.name, "echo");
                    assert!(self.0.finish(&id));
                    Some(rpc::success(
                        id,
                        json!({"content":[{"type":"text","text":call.arguments["text"]}]}),
                    ))
                }
                _ => panic!("unexpected server state"),
            })
        }
    }
    let mut available = vec![Tool::new(
        "echo",
        "Echo text",
        json!({
            "type":"object","properties":{"text":{"type":"string"}},"required":["text"]
        }),
    )];
    available.extend(extra);
    let catalog = canonic_mcp_kit::Catalog::new(available).expect("catalog");
    let options = SessionOptions {
        modern: Some(ModernOptions::new(ServerInfo::new("acme", "1"))),
        ..SessionOptions::default()
    };
    let endpoint = Endpoint(Session::new(std::sync::Arc::new(catalog), options));
    let channel = Connection::open(
        endpoint,
        protocol,
        &json!({"name":"app","version":"1"}),
        &json!({}),
    )
    .expect("MCP connection");
    Client::new(channel)
}

#[test]
fn both_connection_profiles_interoperate_with_the_mcp_kit_server() {
    use canonic_agent_kit::mcp::Protocol;
    for protocol in [Protocol::Initialize, Protocol::Discover] {
        let mut client = negotiated(protocol, None);
        client.refresh(Catalog::Tools).unwrap();
        let response = client.call("echo", json!({"text":"hello"})).unwrap();
        assert_eq!(response["content"][0]["text"], "hello");
    }
}

impl canonic_agent_kit::mcp::Wire for Frames {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        self.sent.push(frame);
        Ok(self.replies.pop_front().expect("unexpected frame"))
    }
}

#[test]
fn initialize_waits_for_identity_and_mismatched_replies_retire_the_channel() {
    use canonic_agent_kit::mcp::{Connection, Protocol};
    let info = json!({"name":"acme","version":"1"});
    let frames = Frames {
        sent: vec![],
        replies: VecDeque::from([
            Some(
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","serverInfo":info,"capabilities":{"tools":{}},"instructions":"private"}}),
            ),
            None,
            Some(json!({"jsonrpc":"2.0","id":42,"result":tools()})),
        ]),
    };
    let session = Connection::open(frames, Protocol::Initialize, &info, &json!({})).unwrap();
    assert_eq!(session.server()["instructions"], "private");
    let mut mcp = Client::new(session);
    assert!(mcp.refresh(Catalog::Tools).is_err());
    assert!(mcp.refresh(Catalog::Tools).is_err());
    let sent = mcp.into_inner().into_inner().sent;
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[1]["method"], "notifications/initialized");
    assert!(sent[1].get("id").is_none());
    assert_eq!(sent[2]["params"], json!({}));
}

#[test]
fn header_recovery_requires_a_correlated_modern_protocol_refusal() {
    use canonic_agent_kit::mcp::{Connection, Protocol, ToolAttempt};
    let info = json!({"name":"app","version":"1"});
    for (protocol, id, code) in [
        (Protocol::Initialize, 3, -32020),
        (Protocol::Discover, 42, -32020),
        (Protocol::Discover, 3, -32602),
    ] {
        let mut replies = VecDeque::new();
        match protocol {
            Protocol::Initialize => {
                replies.push_back(Some(json!({"jsonrpc":"2.0","id":1,"result":{
                    "protocolVersion":"2025-11-25","serverInfo":info,"capabilities":{"tools":{}}
                }})));
                replies.push_back(None);
            }
            Protocol::Discover => replies.push_back(Some(json!({"jsonrpc":"2.0","id":1,
                "result":{"supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}}}))),
        }
        replies.push_back(Some(json!({"jsonrpc":"2.0","id":2,"result":tools()})));
        replies.push_back(Some(
            json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":"private"}}),
        ));
        let wire = Frames {
            sent: vec![],
            replies,
        };
        let mut client =
            Client::new(Connection::open(wire, protocol, &info, &json!({})).expect("protocol"));
        client.refresh(Catalog::Tools).expect("list");
        let error = client
            .call_with_refresh("read", &json!({"key":"item"}), |attempt, _, _| {
                assert_eq!(attempt, ToolAttempt::Initial);
                true
            })
            .expect_err("refusal");
        assert_eq!(
            error.code,
            if id == 42 {
                "mcp_protocol"
            } else {
                "mcp_remote"
            }
        );
        assert!(!error.to_string().contains("private"));
        let sent = client.into_inner().into_inner().sent;
        assert_eq!(
            sent.iter()
                .filter(|frame| frame["method"] == "tools/call")
                .count(),
            1
        );
    }
}

#[test]
fn discovery_sends_per_request_capabilities_and_rejects_changed_skill_manifests() {
    use canonic_agent_kit::mcp::{Connection, Protocol};
    let info = json!({"name":"acme","version":"1"});
    let uri = "skill://acme/guide/SKILL.md";
    let skill = json!({"uri":uri,"frontmatter":{"name":"guide"},"resources":"dynamic"});
    let frames = Frames {
        sent: vec![],
        replies: VecDeque::from([
            Some(
                json!({"jsonrpc":"2.0","id":1,"result":{"supportedVersions":["2026-07-28"],"capabilities":{"extensions":{"io.modelcontextprotocol/skills":{}}}}}),
            ),
            Some(json!({"jsonrpc":"2.0","id":2,"result":{"skills":[skill]}})),
            Some(json!({"jsonrpc":"2.0","id":3,"result":{"skill":skill}})),
            Some(json!({"jsonrpc":"2.0","id":4,"result":{"skill":{"uri":uri,"resources":[]}}})),
        ]),
    };
    let session = Connection::open(frames, Protocol::Discover, &info, &json!({})).unwrap();
    let mut mcp = Client::new(session);
    mcp.refresh(Catalog::Skills).unwrap();
    assert_eq!(mcp.skill(uri).unwrap(), &skill);
    assert!(mcp.skill(uri).is_err());
    assert!(mcp.catalog(Catalog::Skills).is_none());
    let sent = mcp.into_inner().into_inner().sent;
    assert_eq!(sent[0]["method"], "server/discover");
    for request in sent {
        assert_eq!(
            request["params"]["_meta"]["io.modelcontextprotocol/clientInfo"],
            info
        );
    }
}

#[test]
fn template_resolution_and_completions_use_the_current_server_catalog() {
    use canonic_agent_kit::mcp::{CompletionArgument, CompletionReference};
    let template = "acme://docs/{id}";
    let mut mcp = server([
        json!({"resourceTemplates":[{"name":"docs","uriTemplate":template}]}),
        json!({"completion":{"values":["one"],"total":0}}),
        json!({"completion":{"values":["one"],"total":2,"hasMore":true}}),
        json!({"contents":[{"uri":"acme://docs/one","text":"first"}]}),
    ]);
    mcp.refresh(Catalog::Templates).unwrap();
    let target = CompletionReference::Resource {
        uri: template.into(),
    };
    let arg = CompletionArgument {
        name: "id".into(),
        value: "o".into(),
    };
    let context = std::collections::BTreeMap::new();
    assert!(mcp.complete(&target, &arg, &context).is_err());
    assert_eq!(
        mcp.complete(&target, &arg, &context).unwrap()["values"],
        json!(["one"])
    );
    let page = mcp
        .read_template(template, |definition| {
            assert_eq!(definition["name"], "docs");
            Ok("acme://docs/one".into())
        })
        .unwrap();
    assert_eq!(page["contents"][0]["text"], "first");
    mcp.notify("notifications/resources/list_changed");
    assert!(mcp.read_template(template, |_| panic!("stale")).is_err());
    let requests = mcp.into_inner().requests;
    assert_eq!(requests[1].0, "completion/complete");
    assert_eq!(requests[1].1["ref"]["uri"], template);
    assert_eq!(requests[3].1, json!({"uri":"acme://docs/one"}));
}

#[cfg(feature = "sessions")]
#[test]
fn gateway_separates_client_functions_from_approved_server_tools() {
    use canonic_agent_kit::{
        mcp::Tools,
        sessions::{
            inference::Format,
            proxy::{Output, Route},
        },
    };
    let mut mcp = server([tools(), success("reviewed")]);
    mcp.refresh(Catalog::Tools).unwrap();
    let mut hosted = Tools::default();
    hosted
        .bind("docs", &mut mcp, &[("lookup", "read")])
        .unwrap();
    let route = Route {
        format: Format::Responses,
        model: "private",
        alias: "app",
        max_output: 32,
    };
    let mut body = json!({"model":"app","max_tokens":12,"stream":true,"messages":[{"role":"user","content":"hello"}]});
    let turn = body.to_string();
    let definitions = hosted.declarations().unwrap();
    let generation = json!({"status":"completed","output":[{"type":"function_call","name":"lookup",
        "call_id":"private-id","arguments":json!({"key":"item"}).to_string()}]})
    .to_string();
    body["tools"] = json!([{"name":"lookup","input_schema":{"type":"object"}}]);
    let collision = body.to_string();
    assert!(route.decode(collision.as_bytes(), &definitions).is_err());
    let client = route
        .prepare(collision.as_bytes())
        .unwrap()
        .receive(generation.as_bytes())
        .unwrap();
    let delivery = route.decode(turn.as_bytes(), &definitions).unwrap();
    assert!(delivery.streaming);
    let private = delivery.request.receive(generation.as_bytes()).unwrap();
    assert!(Output::json(private, "app").is_err());
    let step = route
        .decode(turn.as_bytes(), &definitions)
        .unwrap()
        .request
        .receive(generation.as_bytes())
        .unwrap();
    assert!(
        hosted
            .dispatch(
                client,
                |_| panic!("client tool redirected"),
                |_, _| panic!("no execution")
            )
            .is_err()
    );
    let next = hosted
        .dispatch(
            step,
            |selection| {
                assert_eq!(selection.server, "docs");
                assert_eq!(selection.arguments["key"], "item");
                Ok(())
            },
            |_, result| {
                Ok(result["structuredContent"]["result"]
                    .as_str()
                    .unwrap()
                    .into())
            },
        )
        .unwrap();
    assert_eq!(next.body()["input"][2]["output"], "reviewed");
    let final_step = next
        .receive(
            json!({"status":"completed","output":[{"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"done"}]}]})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    let reply = Output::json(final_step, "app").unwrap();
    let visible = String::from_utf8(reply.bytes).unwrap();
    assert!(
        visible.contains("done") && !visible.contains("private") && !visible.contains("reviewed")
    );
    drop(hosted);
    assert_eq!(mcp.into_inner().requests.len(), 2);
}

#[test]
fn first_list_changes_are_consumed_once_per_catalog_even_after_rediscovery() {
    let mut transport = Server::default();
    transport.replies.extend([tools(), tools()]);
    for method in [
        "notifications/tools/list_changed",
        "notifications/resources/list_changed",
        "notifications/prompts/list_changed",
        "notifications/tools/list_changed",
    ] {
        transport.changes.record(method);
    }
    let mut client = Client::new(transport);
    assert!(client.refresh(Catalog::Tools).is_err());
    assert!(client.catalog(Catalog::Tools).is_none());
    client.refresh(Catalog::Tools).unwrap();
    for catalog in [
        Catalog::Prompts,
        Catalog::Tools,
        Catalog::Resources,
        Catalog::Skills,
        Catalog::Templates,
    ] {
        assert!(client.take_change(catalog));
        assert!(!client.take_change(catalog));
    }
    assert!(!client.take_change(Catalog::Events));
    assert!(client.catalog(Catalog::Tools).is_some());
    client.notify("notifications/tools/list_changed");
    assert!(client.take_change(Catalog::Tools));
    assert!(client.catalog(Catalog::Tools).is_none());
    assert_eq!(client.into_inner().requests.len(), 2);
}

#[test]
fn failed_refresh_and_list_notifications_invalidate_the_snapshot() {
    let looping = json!({"tools":[],"nextCursor":"loop"});
    let mut mcp = server([tools(), looping.clone(), looping, tools()]);
    mcp.refresh(Catalog::Tools).unwrap();
    assert!(mcp.refresh(Catalog::Tools).is_err());
    assert!(mcp.call("read", json!({"key":"item"})).is_err());
    mcp.refresh(Catalog::Tools).unwrap();
    mcp.notify("notifications/tools/list_changed");
    assert!(mcp.call("read", json!({"key":"item"})).is_err());
    assert_eq!(mcp.into_inner().requests.len(), 4);
}

#[test]
fn skill_file_reads_require_a_listed_file_and_the_current_manifest() {
    let uri = "skill://acme/guide/SKILL.md";
    let snapshot = json!({"uri":uri,"resources":[{"uri":uri},{"uri":"bad uri"}]});
    let mut mcp = server([
        json!({"skills":[snapshot]}),
        json!({"skill":snapshot}),
        json!({"contents":[{"uri":uri,"text":"guide"}]}),
        json!({"skill":{"uri":uri,"resources":[]}}),
    ]);
    mcp.refresh(Catalog::Skills).unwrap();
    let stale = json!({"uri":uri,"resources":[{"uri":uri}]});
    for (manifest, file) in [
        (&snapshot, "skill://acme/other/SKILL.md"),
        (&snapshot, "bad uri"),
        (&stale, uri),
    ] {
        assert!(
            mcp.read_skill_file(manifest, file, || panic!("unavailable file"))
                .is_err()
        );
    }
    let loaded = mcp.read_skill_file(&snapshot, uri, || true).unwrap();
    assert_eq!(loaded["contents"][0]["text"], "guide");
    assert!(mcp.read_skill_file(&snapshot, uri, || true).is_err());
    assert!(mcp.catalog(Catalog::Skills).is_none());
    let requests = mcp.into_inner().requests;
    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests
            .iter()
            .filter(|(op, _)| op == "resources/read")
            .count(),
        1
    );
}

#[test]
fn prompts_and_resources_remain_separate_from_model_instructions() {
    let mut mcp = server([
        json!({"prompts":[{"name":"summary","arguments":[{"name":"file","required":true}]}]}),
        json!({"messages":[{"role":"user","content":{"type":"text","text":"Read"}}]}),
        json!({"resources":[{"uri":"acme://one","name":"one"}]}),
        json!({"contents":[{"uri":"acme://one","text":"file"}]}),
    ]);
    mcp.refresh(Catalog::Prompts).unwrap();
    assert!(
        mcp.prompt("summary", &std::collections::BTreeMap::new())
            .is_err()
    );
    let prompt = mcp
        .prompt("summary", &[("file".into(), "one".into())].into())
        .unwrap();
    assert_eq!(prompt["messages"][0]["content"]["text"], "Read");
    mcp.refresh(Catalog::Resources).unwrap();
    assert!(mcp.read("acme://other").is_err());
    assert_eq!(
        mcp.read("acme://one").unwrap()["contents"][0]["text"],
        "file"
    );
    assert_eq!(mcp.into_inner().requests.len(), 4);
}

#[test]
fn schema_errors_are_private_and_unadvertised_tools_never_run() {
    let mut mcp = server([
        tools(),
        json!({"content":[],"structuredContent":{"result":123}}),
        success("ok"),
    ]);
    mcp.refresh(Catalog::Tools).unwrap();
    assert!(mcp.call("other", json!({})).is_err());
    let err = mcp.call("read", json!({"private":"customer"})).unwrap_err();
    assert!(!err.to_string().contains("customer"));
    assert!(mcp.call("read", json!({"key":"key"})).is_err());
    assert_eq!(
        mcp.call("read", json!({"key":"key"})).unwrap(),
        success("ok")
    );
    assert_eq!(mcp.into_inner().requests.len(), 3);
}

#[cfg(feature = "sessions")]
#[test]
fn model_batch_validates_all_arguments_and_routes_aliases_to_specific_servers() {
    use canonic_agent_kit::{
        mcp::Tools,
        sessions::inference::{Format, Request},
    };
    let mut a = server([tools(), success("left")]);
    let mut b = server([tools(), success("right")]);
    a.refresh(Catalog::Tools).unwrap();
    b.refresh(Catalog::Tools).unwrap();
    let mut selected = Tools::default();
    selected.bind("one", &mut a, &[("alpha", "read")]).unwrap();
    selected.bind("two", &mut b, &[("beta", "read")]).unwrap();
    let generate = |arguments: Value| {
        let input = selected.declarations().expect("resolved aliases");
        Request::new(Format::Messages, "acme", None, "hello", 12, &input)
            .unwrap()
            .receive(
                json!({
                    "role":"assistant","stop_reason":"tool_use","content":[
                        {"type":"tool_use","id":"b","name":"beta","input":{"key":"b"}},
                        {"type":"tool_use","id":"a","name":"alpha","input":arguments}
                    ]
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap()
    };
    let invalid = generate(json!({"key":false}));
    let denied = generate(json!({"key":"a"}));
    let accepted = generate(json!({"key":"a"}));
    assert!(
        selected
            .dispatch(invalid, |_| Ok(()), |_, _| panic!("invalid batch executed"))
            .is_err()
    );
    assert!(
        selected
            .dispatch(
                denied,
                |item| {
                    if item.server == "one" {
                        return Err(std::io::Error::other("refused").into());
                    }
                    Ok(())
                },
                |_, _| panic!("denied batch executed")
            )
            .is_err()
    );
    let next = selected
        .dispatch(
            accepted,
            |item| {
                assert_eq!(item.name, "read");
                assert_eq!(
                    item.server,
                    if item.alias == "alpha" { "one" } else { "two" }
                );
                Ok(())
            },
            |_, result| {
                Ok(result["structuredContent"]["result"]
                    .as_str()
                    .unwrap()
                    .into())
            },
        )
        .unwrap();
    assert_eq!(next.body()["messages"][2]["content"][0]["content"], "right");
    assert_eq!(next.body()["messages"][2]["content"][1]["content"], "left");
    selected.notify("one", "notifications/tools/list_changed");
    assert_eq!(selected.declarations().unwrap().len(), 1);
    drop(selected);
    assert_eq!(
        a.into_inner().requests[1].1,
        json!({"name":"read","arguments":{"key":"a"}})
    );
    assert_eq!(
        b.into_inner().requests[1].1,
        json!({"name":"read","arguments":{"key":"b"}})
    );
}
