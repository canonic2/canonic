//! Exercise public catalog, validation and model routing across two connections.
#![cfg(feature = "relay")]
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
}

impl Transport for Server {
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

#[derive(Default)]
struct Frames {
    sent: Vec<Value>,
    replies: VecDeque<Option<Value>>,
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
