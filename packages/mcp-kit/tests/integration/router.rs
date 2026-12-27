//! Public registration and dispatch through a real session.
use crate::fixture::WAIT;
use canonic_mcp_kit::{
    CatalogError, ModernOptions, ServerInfo, Tool, ToolResult, modern,
    router::{Argument, Route, ToolRouter, namespace},
    stdio::{Options, Outcome},
    testing::{Host, HostError},
};
use serde_json::{Value, json};
use std::{error::Error, sync::Arc};

fn host(tools: impl IntoIterator<Item = Route>) -> Result<Host, Box<dyn Error>> {
    let info = ServerInfo::new("acme", "1");
    let router = ToolRouter::new(info.clone(), tools)?;
    let mut options = Options::default();
    options.session.modern = Some(ModernOptions::new(info));
    let catalog = router.catalog();
    Ok(Host::start(Arc::new(router), catalog, options)?)
}

fn exchange(host: &Host, method: &str, mut params: Value) -> Result<Value, HostError> {
    params["_meta"] =
        json!({modern::VERSION_KEY:modern::PROTOCOL_VERSION,modern::CAPABILITIES_KEY:{}});
    host.request(json!(1), method, params)?;
    host.recv(WAIT)
}

fn call(host: &Host, name: &str, arguments: Value) -> Result<Value, HostError> {
    let mut params = json!({"name":name});
    params["arguments"] = arguments;
    exchange(host, "tools/call", params)
}

fn raw() -> Route {
    Route::new(
        Tool::new("echo", "Echo arguments.", json!({"type":"object"})),
        |call, _| Outcome::Tool(ToolResult::structured(call.arguments, false)),
    )
}

#[test]
fn groups_have_independent_dispatch_and_cannot_shadow_routes() -> Result<(), Box<dyn Error>> {
    let group = |label: &'static str| {
        namespace(
            label,
            [Route::new(
                Tool::new("status", "Read state.", json!({"type":"object"})),
                move |call, _| {
                    Outcome::Tool(ToolResult::structured(
                        json!({"name":call.name,"group":label}),
                        false,
                    ))
                },
            )],
        )
    };
    let routes = group("one")?.into_iter().chain(group("two")?);
    let server = host(routes)?;
    let page = exchange(&server, "tools/list", json!({}))?;
    for (index, label) in ["one", "two"].into_iter().enumerate() {
        let name = format!("{label}.status");
        assert_eq!(page["result"]["tools"][index]["name"], name);
        let result = call(&server, &name, json!({}))?;
        assert_eq!(
            result["result"]["structuredContent"],
            json!({"group":label,"name":name})
        );
    }
    server.finish(WAIT)?;
    let collision = group("one")?.into_iter().chain(group("one")?);
    assert!(
        matches!(ToolRouter::new(ServerInfo::new("acme","1"), collision),
        Err(CatalogError::Duplicate(name)) if name=="one.status")
    );
    assert!(namespace("", [raw()]).is_err());
    Ok(())
}

fn internal() -> Route {
    let tool = Tool::new(
        "query",
        "Read a report.",
        json!({
            "type":"object",
            "properties":{
                "tenant":{"type":"integer","minimum":1},
                "internal":{"type":"boolean"},
                "key":{"type":"string","minLength":2}
            },
            "examples":[{"tenant":42,"key":"ok"}],
            "required":["tenant","key"]
        }),
    );
    Route::new(tool, |call, _| {
        assert_eq!(call.arguments, json!({"tenant":42,"key":"ok"}));
        Outcome::Tool(ToolResult::structured(json!({"found":true}), false))
    })
}

#[test]
fn only_the_public_shape_can_reach_the_original_operation() -> Result<(), Box<dyn Error>> {
    let projected = internal().arguments([
        Argument::Bind("tenant", json!(42)),
        Argument::Hide("internal"),
        Argument::Rename("key", "report"),
    ])?;
    let server = host([projected])?;
    let page = exchange(&server, "tools/list", json!({}))?;
    let schema = &page["result"]["tools"][0]["inputSchema"];
    assert_eq!(
        *schema,
        json!({
            "type":"object","properties":{"report":{"type":"string","minLength":2}},
            "required":["report"],"additionalProperties":false
        })
    );
    for arguments in [
        json!({"report":"ok","tenant":42}),
        json!({"report":"ok","internal":false}),
        json!({"report":"ok","key":"ok"}),
        json!({"report":"x"}),
        json!({}),
    ] {
        assert_eq!(
            call(&server, "query", arguments)?["result"]["isError"],
            true
        );
    }
    let result = call(&server, "query", json!({"report":"ok"}))?;
    assert_eq!(result["result"]["structuredContent"]["found"], true);
    server.finish(WAIT)?;
    Ok(())
}

#[test]
fn invalid_bindings_and_ambiguous_edits_are_registration_errors() {
    for edit in [
        Argument::Bind("tenant", json!(0)),
        Argument::Hide("tenant"),
        Argument::Hide("missing"),
        Argument::Rename("tenant", "key"),
    ] {
        assert!(internal().arguments([edit]).is_err());
    }
    assert!(
        internal()
            .arguments([
                Argument::Hide("internal"),
                Argument::Rename("tenant", "internal")
            ])
            .is_err()
    );
    let composite = Tool::new(
        "composite",
        "Read.",
        json!({
            "type":"object","properties":{"a":{}},"allOf":[{"required":["a"]}]
        }),
    );
    assert!(
        Route::new(composite, |_, _| unreachable!())
            .arguments([Argument::Hide("a")])
            .is_err()
    );
}

#[test]
fn fingerprint_tracks_only_the_public_contract() -> Result<(), CatalogError> {
    let fingerprint = |tenant, alias| {
        let route = internal().arguments([
            Argument::Bind("tenant", json!(tenant)),
            Argument::Rename("key", alias),
        ])?;
        let router = ToolRouter::new(ServerInfo::new("acme", "1"), [route])?;
        Ok::<_, CatalogError>(router.catalog().fingerprint("query").expect("registered"))
    };
    let published = fingerprint(42, "report")?;
    assert_eq!(published.len(), 64);
    assert_eq!(published, fingerprint(9, "report")?);
    assert_ne!(published, fingerprint(42, "name")?);
    Ok(())
}

#[test]
fn adapters_validate_input_and_enforce_underlying_access_before_rendering()
-> Result<(), Box<dyn Error>> {
    use canonic_mcp_kit::{
        Content, GetPromptResult, Prompt, PromptArgument, PromptMessage, ReadResourceResult,
        Resource, ResourceContents, Role,
    };
    let mut prompt = Prompt::new("summary");
    prompt.arguments.push(PromptArgument::new("report", true));
    let render = Route::prompt(
        "summary_tool",
        prompt,
        |op, _| {
            assert_eq!(op.name, Some("summary"));
            assert_eq!(op.method, "prompts/get");
            op.params["arguments"]["report"] == "public"
        },
        |input, _| {
            assert_eq!(input.arguments["report"], "public");
            GetPromptResult::new(
                None,
                vec![PromptMessage {
                    role: Role::User,
                    content: Content::text("Summarize the report."),
                }],
            )
            .map_err(|error| error.to_string())
        },
    )?;
    let read = Route::resource(
        "report_tool",
        Resource::new("acme://report", "report"),
        |op, _| op.method == "resources/read" && op.name == Some("acme://report"),
        |uri, _| {
            let text = ResourceContents::text(uri, None, "Ready").map_err(|e| e.to_string())?;
            ReadResourceResult::new(vec![text]).map_err(|e| e.to_string())
        },
    )?;
    let denied = Route::resource(
        "private_tool",
        Resource::new("acme://private", "secret"),
        |_, _| false,
        |_, _| panic!("read denied"),
    )?;
    let server = host([render, read, denied])?;
    for args in [json!({}), json!({"report":1}), json!({"report":"private"})] {
        assert_eq!(
            call(&server, "summary_tool", args)?["result"]["isError"],
            true
        );
    }
    let prompt = call(&server, "summary_tool", json!({"report":"public"}))?;
    let message = &prompt["result"]["structuredContent"]["messages"][0];
    assert_eq!(message["role"], "user");
    assert_eq!(message["content"]["text"], "Summarize the report.");
    let resource = call(&server, "report_tool", json!({}))?;
    assert_eq!(
        resource["result"]["content"][0]["resource"]["text"],
        "Ready"
    );
    assert_eq!(
        call(&server, "report_tool", json!({"uri":"acme://other"}))?["result"]["isError"],
        true
    );
    assert_eq!(
        call(&server, "private_tool", json!({}))?["result"]["isError"],
        true
    );
    server.finish(WAIT)?;
    Ok(())
}

#[cfg(feature = "typed-tools")]
mod typed {
    use super::*;
    use canonic_mcp_kit::rpc;
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Input {
        #[serde(rename(deserialize = "lookupKey"))]
        key: String,
    }

    #[derive(Serialize, JsonSchema)]
    struct Output {
        #[serde(rename(serialize = "serviceName"))]
        name: String,
    }

    #[test]
    fn generated_contracts_follow_each_serde_direction_and_exclude_services()
    -> Result<(), Box<dyn Error>> {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&calls);
        let service = String::from("acme");
        let lookup = Route::typed("lookup", "Read a service.", move |input: Input, ctx| {
            observed.fetch_add(1, Ordering::Relaxed);
            assert!(ctx.request_context().is_some());
            assert_eq!(ctx.request_id(), Some(&json!(1)));
            if input.key.is_empty() {
                return Err("Supply a key.".to_owned());
            }
            Ok(Output {
                name: format!("{service}-{}", input.key),
            })
        });
        let server = host([lookup, raw()])?;
        let page = exchange(&server, "tools/list", json!({}))?;
        let tool = &page["result"]["tools"][0];
        assert_eq!(tool["inputSchema"]["required"], json!(["lookupKey"]));
        assert_eq!(tool["outputSchema"]["required"], json!(["serviceName"]));
        assert_eq!(
            tool["inputSchema"]["properties"]
                .as_object()
                .map(serde_json::Map::len),
            Some(1)
        );

        for invalid in [
            json!({"lookupKey":1}),
            json!({"lookupKey":"x","service":"override"}),
        ] {
            assert_eq!(call(&server, "lookup", invalid)?["result"]["isError"], true);
        }
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        let success = call(&server, "lookup", json!({"lookupKey":"mail"}))?;
        let output = json!({"serviceName":"acme-mail"});
        assert_eq!(success["result"]["structuredContent"], output);
        assert_eq!(success["result"]["content"][0]["text"], output.to_string());
        let refused = call(&server, "lookup", json!({"lookupKey":""}))?;
        assert_eq!(refused["result"]["isError"], true);
        assert_eq!(refused["result"]["content"][0]["text"], "Supply a key.");
        assert_eq!(
            call(&server, "echo", json!({"n":3}))?["result"]["structuredContent"]["n"],
            3
        );
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        server.finish(WAIT)?;
        Ok(())
    }

    #[test]
    fn services_resolve_only_at_registration_and_are_shared_outside_the_schema()
    -> Result<(), Box<dyn Error>> {
        use canonic_mcp_kit::router::{ServiceError, Services};

        struct Counter(AtomicUsize);
        let mut services = Services::default();
        let handler = |input: Input, _: &canonic_mcp_kit::stdio::Context, count: &Counter| {
            let n = count.0.fetch_add(1, Ordering::Relaxed);
            Ok(Output {
                name: format!("{}-{n}", input.key),
            })
        };
        assert!(matches!(
            services.typed("read", "Read an item.", handler),
            Err(ServiceError::Missing(_))
        ));
        services.register(Counter(AtomicUsize::new(1)))?;
        assert!(matches!(
            services.register(Counter(AtomicUsize::new(42))),
            Err(ServiceError::Duplicate(_))
        ));
        let routes = [
            services.typed("read", "Read an item.", handler)?,
            services.typed("peek", "Peek at an item.", handler)?,
        ];
        drop(services);
        let server = host(routes)?;
        let page = exchange(&server, "tools/list", json!({}))?;
        let schema = &page["result"]["tools"][0]["inputSchema"];
        assert_eq!(schema["required"], json!(["lookupKey"]));
        assert_eq!(
            schema["properties"].as_object().map(serde_json::Map::len),
            Some(1)
        );
        let spoof = call(&server, "read", json!({"lookupKey":"x", "count":99}))?;
        assert_eq!(spoof["result"]["isError"], true);
        for (name, expected) in [("read", "x-1"), ("peek", "x-2")] {
            let reply = call(&server, name, json!({"lookupKey":"x"}))?;
            assert_eq!(
                reply["result"]["structuredContent"]["serviceName"],
                expected
            );
        }
        server.finish(WAIT)?;
        Ok(())
    }

    #[test]
    fn catalog_and_driver_still_enforce_generated_contracts() -> Result<(), Box<dyn Error>> {
        #[derive(Serialize, JsonSchema)]
        struct Inconsistent {
            #[schemars(with = "String")]
            id: i32,
        }

        let bad_input = Route::typed("scalar", "Read a number.", |n: i32, _| Ok(n));
        assert!(matches!(
            ToolRouter::new(ServerInfo::new("acme", "1"), [bad_input]),
            Err(CatalogError::Schema {
                field: "inputSchema",
                ..
            })
        ));

        let server = host([Route::typed("wrong", "Return an ID.", |_: Input, _| {
            Ok(Inconsistent { id: 1 })
        })])?;
        let reply = call(&server, "wrong", json!({"lookupKey":"test"}))?;
        assert_eq!(reply["error"]["code"], rpc::INTERNAL_ERROR);
        assert!(reply.get("result").is_none());
        server.finish(WAIT)?;
        Ok(())
    }
}
