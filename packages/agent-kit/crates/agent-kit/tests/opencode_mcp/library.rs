use canonic_agent_kit::{
    mcp::{self, Client, Connection, Protocol, Wire},
    opencode::{
        api::mcp::{Server, Status},
        definitions::Resource,
        tools::{
            Error,
            mcp::{Catalog, Origin},
        },
    },
    relay,
};
use serde_json::{Value, json};

#[derive(Default)]
struct Frames(Vec<Value>);

const URI: &str = "acme://docs/intro";
const TEMPLATE: &str = "acme://docs/{id}";

impl Wire for Frames {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        let result = match frame["method"].as_str().expect("MCP method") {
            "initialize" => json!({
                "protocolVersion":"2025-11-25","serverInfo":{"name":"docs","version":"1"},
                "capabilities":{}, "instructions":"untrusted"
            }),
            "notifications/initialized" => return Ok(None),
            "server/discover" => json!({
                "supportedVersions":["2026-07-28"],"capabilities":{},"instructions":"untrusted"
            }),
            "tools/list" => json!({"tools":[{"name":"find.docs","inputSchema":{"type":"object"}}]}),
            "tools/call" => json!({"content":[]}),
            "prompts/list" => json!({"prompts":[
                {"name":"find.docs","arguments":[{"name":"project","required":true},{"name":"component","required":true}]},
                {"name":"hidden"}
            ]}),
            "prompts/get" => {
                json!({"messages":[{"role":"user","content":{"type":"text","text":"raw"}}]})
            }
            "resources/list" => json!({"resources":[{"name":"Intro","uri":URI}]}),
            "resources/templates/list" => {
                json!({"resourceTemplates":[{"name":"Article","uriTemplate":TEMPLATE}]})
            }
            "resources/read" => json!({"contents":[{"uri":frame["params"]["uri"],"text":"raw"}]}),
            _ => panic!("unexpected operation"),
        };
        let reply = json!({"jsonrpc":"2.0","id":frame["id"],"result":result});
        self.0.push(frame);
        Ok(Some(reply))
    }
}

fn client(protocol: Protocol) -> Client<Connection<Frames>> {
    Client::new(
        Connection::open(
            Frames::default(),
            protocol,
            &json!({"name":"acme","version":"1"}),
            &json!({}),
        )
        .expect("reference handshake"),
    )
}

fn server() -> Server {
    Server {
        name: "context 7".into(),
        status: Status::Connected,
        integration: None,
    }
}

#[test]
fn application_metadata_cannot_replace_the_negotiated_client() {
    use mcp::Transport;
    let mut connection = client(Protocol::Discover).into_inner();
    let params = json!({"name":"read","arguments":{},"_meta":{
        "io.modelcontextprotocol/clientInfo":{"name":"other","version":"2"}
    }});
    assert!(connection.request("tools/call", params).is_err());
    assert_eq!(connection.into_inner().0.len(), 1);
}

#[test]
fn explicit_correlation_is_private_and_preserves_the_protocol_metadata() {
    for protocol in [Protocol::Discover, Protocol::Initialize] {
        for session in [None, Some("ses_private")] {
            let mut source = client(protocol);
            source.refresh(mcp::Catalog::Tools).unwrap();
            let mut catalog = Catalog::new([]);
            catalog
                .bind_session(&server(), &mut source, true, session, |item| {
                    Some(item.grouped())
                })
                .unwrap();
            let context = catalog.instructions("context 7", true).unwrap();
            assert_eq!(context.text, Some("untrusted"));
            assert_eq!(context.paths, ["tools.context_7.find_docs"]);
            let direct = catalog.instructions("context 7", false).unwrap();
            assert_eq!(direct.text, context.text);
            assert_eq!(direct.paths, [] as [&str; 0]);
            let tool = catalog.definitions().next().unwrap();
            assert_eq!(tool.input_schema, json!({"type":"object"}));
            for origin in [Origin::Nested, Origin::Direct { execute: false }] {
                let request = catalog
                    .prepare(origin, "context_7_find_docs", &json!({}), |_, choice| {
                        choice
                            .arguments
                            .as_object()
                            .is_some_and(serde_json::Map::is_empty)
                    })
                    .unwrap();
                catalog.invoke(request).unwrap();
            }
            catalog.disconnect("context 7");
            assert!(catalog.instructions("context 7", true).is_none());
            drop(catalog);
            let frames = source.into_inner().into_inner().0;
            assert_eq!(frames.len(), 4);
            for (index, frame) in frames.iter().enumerate() {
                let meta = &frame["params"]["_meta"];
                assert_eq!(
                    meta["ai.opencode/sessionID"].as_str(),
                    session.filter(|_| index >= 2)
                );
                if matches!(protocol, Protocol::Discover) {
                    assert_eq!(meta["io.modelcontextprotocol/clientInfo"]["name"], "acme");
                    assert_eq!(
                        meta["io.modelcontextprotocol/protocolVersion"],
                        "2026-07-28"
                    );
                }
                if index >= 2 {
                    assert_eq!(frame["params"]["arguments"], json!({}));
                }
            }
        }
    }
}

#[test]
fn prompt_commands_bind_in_declaration_order() {
    for protocol in [Protocol::Initialize, Protocol::Discover] {
        let mut source = client(protocol);
        source.refresh(mcp::Catalog::Prompts).unwrap();
        let mut catalog = Catalog::new([]);
        catalog.bind_library(&server(), &mut source).unwrap();
        let name = "context_7:find_docs";
        let server = "context 7";
        assert_eq!(
            catalog.select_prompts(server, [name], |_, _| true),
            Err(Error::Conflict)
        );
        assert_eq!(catalog.commands().keys().next(), None);
        catalog
            .select_prompts(server, [], |id, _| id == name)
            .unwrap();
        assert_eq!(catalog.commands().len(), 1);
        for args in ["react", "a b c", "react 'unfinished"] {
            assert!(
                catalog
                    .prompt(name, args, |_| panic!("bad arguments"))
                    .is_err()
            );
        }
        let text = r#"react "server components""#;
        assert_eq!(catalog.prompt(name, text, |_| false), Err(Error::Target));
        let response = catalog
            .prompt(name, text, |request| {
                request.command.name == "find.docs"
                    && request.arguments["component"] == "server components"
            })
            .unwrap();
        assert_eq!(response["messages"][0]["content"]["text"], "raw");
        catalog.notify(server, "notifications/prompts/list_changed");
        assert!(catalog.prompt(name, text, |_| panic!()).is_err());
        drop(catalog);
        let frames = source.into_inner().into_inner().0;
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[2]["params"]["name"], "find.docs");
        assert_eq!(
            frames[2]["params"]["arguments"],
            json!({"project":"react","component":"server components"})
        );
    }
}

#[test]
fn resources_check_the_resolved_target_and_invalidate_both_catalogs() {
    for protocol in [Protocol::Initialize, Protocol::Discover] {
        let mut source = client(protocol);
        source.refresh(mcp::Catalog::Resources).unwrap();
        source.refresh(mcp::Catalog::Templates).unwrap();
        let mut catalog = Catalog::new([]);
        catalog.bind_library(&server(), &mut source).unwrap();
        let server = "context 7";
        assert!(catalog.resources(server, |_| false).is_err());
        let list = catalog
            .resources(server, |check| {
                check.action == "opencode_list_mcp_resources"
                    && matches!(check.resource, Resource::Literal("context 7"))
            })
            .unwrap();
        assert_eq!(list.files.unwrap()[URI]["name"], "Intro");
        assert_eq!(list.templates.unwrap()[TEMPLATE]["name"], "Article");
        assert!(catalog.read(server, URI, |_| false).is_err());
        assert!(catalog.read(server, "acme://other", |_| panic!()).is_err());
        let reply = catalog
            .read(server, URI, |check| {
                check.action == "opencode_read_mcp_resource"
                    && matches!(
                        check.resource,
                        Resource::Literal("context 7:acme://docs/intro")
                    )
            })
            .unwrap();
        assert_eq!(reply["contents"][0]["text"], "raw");
        let resolve = |_: &Value| Ok("acme://docs/notes".into());
        assert_eq!(
            catalog.read_template(server, TEMPLATE, resolve, |_| false),
            Err(Error::Target)
        );
        catalog
            .read_template(server, TEMPLATE, resolve, |check| {
                matches!(
                    check.resource,
                    Resource::Literal("context 7:acme://docs/notes")
                )
            })
            .unwrap();
        catalog.notify(server, "notifications/resources/list_changed");
        assert!(catalog.resources(server, |_| panic!()).is_err());
        assert!(
            catalog
                .read_template(server, TEMPLATE, resolve, |_| panic!())
                .is_err()
        );
        drop(catalog);
        let frames = source.into_inner().into_inner().0;
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[4]["params"]["uri"], "acme://docs/notes");
    }
}
