use canonic_agent_kit::{
    mcp::{self, Client, Connection, Protocol, Wire},
    opencode::{
        api::mcp::{Server, Status},
        definitions::Resource,
        tools::{
            Error,
            mcp::{Catalog, Exposure, Listing, Origin, app_view, idempotent_hint, project_tool},
        },
    },
    relay,
};
use canonic_mcp_kit::{Inbound, ServerInfo, Session, SessionOptions, Tool, rpc};
use serde_json::{Value, json};
use std::sync::Arc;

struct Endpoint {
    session: Session,
    sent: Vec<String>,
}

impl Wire for Endpoint {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        Ok(match self.session.receive_value(frame) {
            Inbound::Initialize { id, .. } => Some(
                self.session
                    .accept_initialize(id, &ServerInfo::new("acme", "1")),
            ),
            Inbound::Ignored => None,
            Inbound::Reply(reply) => Some(reply),
            Inbound::Tool { id, call } => {
                assert!(self.session.finish(&id));
                self.sent.push(call.name);
                let response = match call.arguments["key"]
                    .as_str()
                    .expect("validated string key")
                {
                    "error" => {
                        json!({"isError":true,"content":[{"type":"text","text":"not found"}]})
                    }
                    "invalid" => json!({"content":null}),
                    key => {
                        json!({"content":[],"structuredContent":{"result":key},"_meta":{"private":true}})
                    }
                };
                Some(rpc::success(id, response))
            }
            _ => panic!("unexpected operation"),
        })
    }
}

fn client(names: &[&str]) -> Client<Connection<Endpoint>> {
    let tools = names
        .iter()
        .map(|&name| {
            Tool::new(
                name,
                "Lookup",
                json!({"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}),
            )
        })
        .collect();
    let catalog = canonic_mcp_kit::Catalog::new(tools).expect("valid MCP test declarations");
    let channel = Connection::open(
        Endpoint {
            session: Session::new(Arc::new(catalog), SessionOptions::default()),
            sent: Vec::new(),
        },
        Protocol::Initialize,
        &json!({"name":"app","version":"1"}),
        &json!({}),
    )
    .expect("MCP Kit initialization");
    let mut client = Client::new(channel);
    client
        .refresh(mcp::Catalog::Tools)
        .expect("MCP Kit tools/list");
    client
}

fn server(name: &str) -> Server {
    Server {
        name: name.into(),
        status: Status::Connected,
        integration: None,
    }
}

const DIRECT: Origin = Origin::Direct { execute: true };
const ACTION: &str = "docs-api_lookup_key";

#[test]
fn visibility_links_and_retry_hints_are_independent_of_call_approval() {
    let mut definition = json!({"name":"one","inputSchema":{},"_meta":{"ui/resourceUri":"ui://old"},
        "annotations":{"idempotentHint":"true"}});
    let legacy = app_view(&definition);
    assert!(legacy.model && legacy.app);
    assert_eq!(legacy.resource, Some("ui://old"));
    assert!(!idempotent_hint(&definition));
    definition["_meta"]["ui"] = json!({"visibility":["app"],"resourceUri":"https://invalid.test"});
    let limited = app_view(&definition);
    assert!(limited.app && !limited.model && limited.resource.is_none());
    definition["_meta"]["ui"] = json!({"visibility":["model"],"resourceUri":"ui://current"});
    let visible = app_view(&definition);
    assert!(visible.model && !visible.app);
    assert_eq!(visible.resource, Some("ui://current"));
    assert!(
        app_view(&project_tool(&definition, false).unwrap())
            .resource
            .is_none()
    );
    for name in ["idempotentHint", "readOnlyHint"] {
        definition["annotations"] = json!({(name):true});
        assert!(idempotent_hint(&definition));
    }
}

#[test]
fn reconnect_keeps_the_warm_listing_and_retires_old_approvals() {
    let source = server("docs-api");
    let input = json!({"key":"item"});
    let mut installed = Listing::default();
    let stale = {
        let mut first = client(&["other", "lookup.key"]);
        let mut catalog = Catalog::new([]);
        catalog
            .bind(&source, &mut first, true, |_| Some(Exposure::Direct))
            .unwrap();
        assert_eq!(
            installed.reconcile(&catalog, |next| {
                assert_eq!(next.offers().count(), 2);
                Ok::<_, ()>(())
            }),
            Ok(true)
        );
        catalog
            .prepare(DIRECT, ACTION, &input, |_, _| true)
            .unwrap()
    };
    let mut peer = client(&["lookup.key", "other"]);
    let mut replacement = Catalog::new([]);
    replacement
        .bind(&source, &mut peer, true, |_| Some(Exposure::Direct))
        .unwrap();
    assert_eq!(
        installed.reconcile(&replacement, |_| Err("unexpected reload")),
        Ok(false)
    );
    assert!(replacement.invoke(stale).is_err());
    let fresh = replacement
        .prepare(DIRECT, ACTION, &input, |_, _| true)
        .unwrap();
    assert_eq!(
        replacement.invoke(fresh).unwrap()["structuredContent"]["result"],
        "item"
    );
    let mut nested = client(&["lookup.key", "other"]);
    let mut changed = Catalog::new([]);
    changed
        .bind(&source, &mut nested, true, |candidate| {
            Some(Exposure::Nested(format!("docs.{}", candidate.name)))
        })
        .unwrap();
    assert_eq!(
        installed.reconcile(&changed, |_| Err("install failed")),
        Err("install failed")
    );
    assert!(installed == replacement.listing());
    assert_eq!(installed.reconcile(&changed, |_| Ok::<_, ()>(())), Ok(true));
    changed.disconnect("docs-api");
    assert_eq!(
        installed.reconcile(&changed, |empty| {
            assert_eq!(empty.offers().count(), 0);
            Ok::<_, ()>(())
        }),
        Ok(true)
    );
}

#[test]
fn projection_orders_schema_members_and_preserves_literal_arrays_and_app_audiences() {
    let literal = json!({"required":["z","a"]});
    let raw = json!({"name":"lookup","title":1,"inputSchema":{
        "required":["z","a"],"properties":{
            "z":{"type":"string","enum":["z","a"]},
            "a":{"type":"object","required":["z","a"],"examples":[literal],"default":literal}
        },"anyOf":[{"title":"z"},{"title":"a"}]
    }, "_meta":{"ui/resourceUri":"ui://old","ui":{"resourceUri":"ui://view","visibility":["app"]}}});
    let without = project_tool(&raw, false).unwrap();
    assert!(without.get("title").is_none());
    assert_eq!(without["_meta"], json!({"ui":{"visibility":["app"]}}));
    assert_eq!(project_tool(&raw, true).unwrap()["_meta"], raw["_meta"]);
    let schema = &without["inputSchema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["a", "z"]));
    let nested = &schema["properties"]["a"];
    assert_eq!(nested["required"], json!(["a", "z"]));
    assert_eq!(nested["examples"][0], literal);
    assert_eq!(nested["default"], literal);
    assert_eq!(schema["properties"]["z"]["enum"], json!(["z", "a"]));
    assert_eq!(schema["anyOf"][0]["title"], "z");
    let ordered = json!({"name":"test","inputSchema":{
        "required":["2","10"],"10":true,"2":true,"properties":{"𐀀":{},"\u{e000}":{}}
    }});
    assert_eq!(
        project_tool(&ordered, true).unwrap()["inputSchema"].to_string(),
        "{\"2\":true,\"10\":true,\"type\":\"object\",\"properties\":{\"𐀀\":{},\"\u{e000}\":{}},\"required\":[\"10\",\"2\"]}"
    );
    let malformed =
        json!({"name":"one","inputSchema":{"required":[1],"properties":[],"minProperties":1}});
    assert_eq!(
        project_tool(&malformed, true).unwrap()["inputSchema"],
        json!({"type":"object","minProperties":1})
    );
    assert!(
        project_tool(
            &json!({"name":"one","inputSchema":{"type":"string"}}),
            false
        )
        .is_none()
    );
}

struct Unordered;

impl mcp::Transport for Unordered {
    fn request(&mut self, method: &str, _: Value) -> relay::Result<Value> {
        assert_eq!(method, "tools/list");
        Ok(json!({"tools":[
            {"name":"lookup.key","inputSchema":{"required":["z","a"],
                "properties":{"z":{"type":"string"},"a":{"type":"number"}},"type":"object"},
                "_meta":{"ui":{"resourceUri":"ui://panel"}}},
            {"name":"skip","inputSchema":{"type":"array"}}
        ]}))
    }
}

#[test]
fn projected_bindings_keep_native_approval_and_stale_invocation_checks() {
    let mut client = Client::new(Unordered);
    client.refresh(mcp::Catalog::Tools).unwrap();
    let mut catalog = Catalog::new([]);
    catalog
        .bind_opencode(
            &server("docs-api"),
            &mut client,
            false,
            None,
            false,
            |original, view| {
                assert_eq!(original.action, ACTION);
                assert_eq!(
                    original.definition["_meta"]["ui"]["resourceUri"],
                    "ui://panel"
                );
                assert_eq!(view["_meta"]["ui"], json!({}));
                Some(Exposure::Direct)
            },
        )
        .unwrap();
    let bytes = catalog
        .definitions()
        .next()
        .unwrap()
        .input_schema
        .to_string();
    assert_eq!(
        bytes,
        r#"{"type":"object","properties":{"a":{"type":"number"},"z":{"type":"string"}},"required":["a","z"]}"#
    );
    assert!(
        catalog
            .prepare(DIRECT, ACTION, &json!({"a":0}), |_, _| panic!())
            .is_err()
    );
    let approved = catalog
        .prepare(DIRECT, ACTION, &json!({"a":0,"z":"ok"}), |_, selection| {
            assert_eq!(
                selection.definition["inputSchema"]["required"],
                json!(["z", "a"])
            );
            true
        })
        .unwrap();
    catalog.notify("docs-api", "notifications/tools/list_changed");
    assert!(catalog.invoke(approved).is_err());
}

#[test]
fn unready_servers_and_conflicts_cannot_publish_partial_results() {
    let mut paused = client(&["lookup"]);
    let mut repeated = client(&["first", "lookup.key", "lookup_key"]);
    let mut reserved = client(&["first", "lookup.key"]);
    let mut disallowed = client(&["first"]);
    let mut known = client(&["key"]);
    let mut shadow = client(&["first", "lookup.key"]);
    let mut catalog = Catalog::new([ACTION]);
    let mut location = server("docs-api");
    location.status = Status::NeedsAuth;
    assert_eq!(
        catalog.bind(&location, &mut paused, true, |_| panic!("not ready")),
        Err(Error::Target)
    );
    location.status = Status::Connected;
    assert_eq!(
        catalog.bind(&server("a"), &mut repeated, true, |_| Some(
            Exposure::Direct
        )),
        Err(Error::Conflict)
    );
    assert_eq!(
        catalog.bind(&location, &mut reserved, true, |_| Some(Exposure::Direct)),
        Err(Error::Conflict)
    );
    assert_eq!(
        catalog.bind(&location, &mut disallowed, false, |_| Some(
            Exposure::Nested("docs.get".into())
        )),
        Err(Error::Input)
    );
    assert_eq!(catalog.definitions().count(), 0);
    catalog
        .bind(&server("a_lookup"), &mut known, true, |_| {
            Some(Exposure::Direct)
        })
        .unwrap();
    assert_eq!(
        catalog.bind(&server("a"), &mut shadow, true, |_| Some(Exposure::Direct)),
        Err(Error::Conflict)
    );
    assert_eq!(
        catalog
            .definitions()
            .map(|item| item.action.as_str())
            .collect::<Vec<_>>(),
        ["a_lookup_key"]
    );
}

#[test]
fn direct_review_binds_raw_names_arguments_and_one_connection() {
    let mut first = client(&["lookup.key", "hidden"]);
    let mut second = client(&["lookup.key"]);
    let mut catalog = Catalog::new([]);
    catalog
        .bind(&server("docs-api"), &mut first, false, |candidate| {
            if candidate.name == "hidden" {
                return None;
            }
            assert_eq!(candidate.action, ACTION);
            assert_eq!(candidate.definition["description"], "Lookup");
            Some(Exposure::Direct)
        })
        .unwrap();
    assert_eq!(catalog.definitions().count(), 1);
    assert!(
        catalog
            .prepare(Origin::Nested, ACTION, &json!({"key":"a"}), |_, _| panic!())
            .is_err()
    );
    assert!(
        catalog
            .prepare(DIRECT, ACTION, &json!({"key":false}), |_, _| panic!())
            .is_err()
    );
    let input = json!({"key":"item"});
    assert!(
        catalog
            .prepare(DIRECT, ACTION, &input, |_, _| false)
            .is_err()
    );
    let check = |check: canonic_agent_kit::opencode::approval::Check<'_>,
                 item: mcp::Selection<'_>| {
        assert_eq!(check.action, ACTION);
        assert!(matches!(check.resource, Resource::Literal("*")));
        assert_eq!((item.server, item.name), ("docs-api", "lookup.key"));
        assert_eq!(item.arguments, &input);
        true
    };
    let current = catalog.prepare(DIRECT, ACTION, &input, check).unwrap();
    let revoked = catalog.prepare(DIRECT, ACTION, &input, check).unwrap();
    let stale = catalog.prepare(DIRECT, ACTION, &input, check).unwrap();
    assert_eq!(catalog.invoke(current).unwrap()["_meta"]["private"], true);
    catalog.notify("docs-api", "notifications/tools/list_changed");
    assert_eq!(catalog.definitions().count(), 0);
    assert!(catalog.invoke(revoked).is_err());
    drop(catalog);
    assert_eq!(first.into_inner().into_inner().sent, ["lookup.key"]);
    let mut catalog = Catalog::new([]);
    catalog
        .bind(&server("docs-api"), &mut second, true, |_| {
            Some(Exposure::Direct)
        })
        .unwrap();
    assert!(catalog.invoke(stale).is_err());
    let rejected = catalog
        .prepare(DIRECT, ACTION, &json!({"key":"error"}), |_, _| true)
        .unwrap();
    assert_eq!(catalog.invoke(rejected).unwrap()["isError"], true);
    let invalid = catalog
        .prepare(DIRECT, ACTION, &json!({"key":"invalid"}), |_, _| true)
        .unwrap();
    assert!(catalog.invoke(invalid).is_err());
    assert_eq!(catalog.definitions().count(), 0);
    drop(catalog);
    assert_eq!(
        second.into_inner().into_inner().sent,
        ["lookup.key", "lookup.key"]
    );
}

#[cfg(feature = "sessions")]
#[test]
fn direct_fallback_reviews_the_whole_generation_before_the_first_call() {
    use canonic_agent_kit::sessions::inference::{Format, Request};
    let mut left = client(&["lookup.key"]);
    let mut right = client(&["read"]);
    let mut catalog = Catalog::new([]);
    catalog
        .bind(&server("docs-api"), &mut left, true, |_| {
            Some(Exposure::Nested("docs.get".into()))
        })
        .unwrap();
    catalog
        .bind(&server("other"), &mut right, false, |_| {
            Some(Exposure::Direct)
        })
        .unwrap();
    assert_eq!(catalog.declarations(true).len(), 1);
    let generate = || {
        Request::new(
            Format::Messages,
            "acme",
            None,
            "hello",
            16,
            &catalog.declarations(false),
        )
        .unwrap()
        .receive(
            json!({
                "role":"assistant","stop_reason":"tool_use","content":[
                    {"type":"tool_use","id":"a","name":"other_read","input":{"key":"a"}},
                    {"type":"tool_use","id":"b","name":ACTION,"input":{"key":"b"}}
                ]
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap()
    };
    let hidden = generate();
    let denied = generate();
    let accepted = generate();
    assert!(
        catalog
            .dispatch(hidden, true, |_, _| true, |_, _| panic!())
            .is_err()
    );
    assert!(
        catalog
            .dispatch(
                denied,
                false,
                |check, _| check.action != ACTION,
                |_, _| panic!()
            )
            .is_err()
    );
    let next = catalog
        .dispatch(
            accepted,
            false,
            |_, _| true,
            |_, result| {
                Ok(result["structuredContent"]["result"]
                    .as_str()
                    .unwrap()
                    .into())
            },
        )
        .unwrap();
    assert_eq!(next.body()["messages"][2]["content"][1]["content"], "b");
    assert!(!next.body().to_string().contains("private"));
    catalog.disconnect("docs-api");
    assert_eq!(catalog.declarations(false)[0].name, "other_read");
    assert_eq!(catalog.declarations(false).len(), 1);
    drop(catalog);
    assert_eq!(left.into_inner().into_inner().sent, ["lookup.key"]);
    assert_eq!(right.into_inner().into_inner().sent, ["read"]);
}

#[cfg(feature = "opencode-execute")]
#[test]
fn javascript_calls_the_original_tool_only_after_nested_review() {
    use canonic_agent_kit::opencode::tools::execute::{
        self, Call, Cancel, Host, Limits, Reply, Review,
    };
    use std::time::{Duration, Instant};

    struct App<'a> {
        catalog: Catalog<'a, Connection<Endpoint>>,
        pending: Vec<mcp::Invocation>,
    }

    impl Host for App<'_> {
        fn approve(&mut self, review: Review<'_>) -> bool {
            match review {
                Review::Execute { check, .. } => check.action == "execute",
                Review::Nested(Call::Tool { definition, input }) => {
                    let Ok(approved) = self.catalog.prepare(
                        Origin::Nested,
                        &definition.direct,
                        input,
                        |check, call| check.action == ACTION && call.arguments["key"] == "public",
                    ) else {
                        return false;
                    };
                    self.pending.push(approved);
                    true
                }
                Review::Nested(Call::Fetch { .. }) => false,
            }
        }

        fn dispatch(
            &mut self,
            calls: &[Call<'_>],
            _: Instant,
            _: &Cancel,
        ) -> Result<Vec<Reply>, Error> {
            assert_eq!(self.pending.len(), calls.len());
            self.pending
                .drain(..)
                .map(|approved| {
                    let result = self.catalog.invoke(approved)?;
                    Ok(Reply::Value(result["structuredContent"]["result"].clone()))
                })
                .collect()
        }
    }

    let mut endpoint = client(&["lookup.key"]);
    let mut catalog = Catalog::new([]);
    catalog
        .bind(&server("docs-api"), &mut endpoint, true, |candidate| {
            Some(candidate.grouped())
        })
        .unwrap();
    let definitions = catalog
        .definitions()
        .map(canonic_agent_kit::opencode::tools::mcp::Tool::definition)
        .collect();
    let engine = execute::Catalog::new(definitions, false).unwrap();
    let mut app = App {
        catalog,
        pending: vec![],
    };
    let limits = Limits {
        memory_bytes: 16 * 1024 * 1024,
        wire_bytes: 65_536,
        calls: 5,
        parallel: 2,
        timeout: Duration::from_secs(10),
    };
    let program = "const get = tools['docs-api'].lookup_key; const denied = await get({key:'secret'}).catch(() => 'denied'); return [denied,await get({key:'public'})]";
    let result = engine
        .run(program, &limits, &Cancel::default(), &mut app)
        .unwrap();
    assert_eq!(result, json!(["denied", "public"]));
    drop(app);
    assert_eq!(endpoint.into_inner().into_inner().sent, ["lookup.key"]);
}
