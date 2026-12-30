//! MCP discovery over the ordinary server's admission and reply paths.
#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::t3::tools::exposure::{self, Audience, CALL, Exposure, SEARCH};
use canonic_mcp_kit::{
    Catalog, Inbound, LATEST_PROTOCOL_VERSION, ServerInfo, Session, SessionOptions, Tool,
    http::Grant, rpc,
};
use serde_json::{Value, json};
use std::sync::Arc;

const DYNAMIC: &str = "deferred";
const PROXY: &str = "deferred-proxy";

struct Host {
    server: Session,
    exposure: Exposure,
    grant: Option<Grant>,
    changes: usize,
}

fn call(name: &str, input: &Value) -> Value {
    rpc::request(
        json!(2),
        "tools/call",
        json!({"name":name,"arguments":input,"_meta":{"progressToken":32}}),
    )
}

fn tool(name: &str, description: &str) -> Tool {
    Tool::new(
        name,
        description,
        json!({"type":"object","properties":{},"additionalProperties":false}),
    )
}

fn provider(mode: &str) -> Audience<'static> {
    Audience::provider("one", mode, "")
}

impl Host {
    fn open(mut extra: Vec<Tool>) -> Self {
        extra.extend(exposure::tools());
        let catalog = Catalog::new(extra).expect("catalog");
        let all = catalog.select("enabled", |_| true);
        let limited = catalog.select("limited", |t| t.name != "private");
        let catalog = catalog.with_visibility(move |grant| {
            if grant.and_then(Grant::subject) == Some("owner") {
                all.clone()
            } else {
                limited.clone()
            }
        });
        let mut server = Session::new(Arc::new(catalog), SessionOptions::default());
        let init = rpc::request(
            json!(1),
            "initialize",
            json!({"protocolVersion":LATEST_PROTOCOL_VERSION,
            "clientInfo":{"name":"acme","version":"1"},"capabilities":{}}),
        );
        let Inbound::Initialize { id, .. } = server.receive_value(init) else {
            panic!("handshake")
        };
        let accepted =
            provider(DYNAMIC).accept_initialize(&mut server, id, &ServerInfo::new("host", "1"));
        assert_eq!(
            accepted["result"]["capabilities"]["tools"]["listChanged"],
            true
        );
        assert!(matches!(
            server.receive_value(rpc::notification("notifications/initialized", json!({}))),
            Inbound::Ignored
        ));
        Self {
            server,
            exposure: Exposure::default(),
            grant: None,
            changes: 0,
        }
    }

    fn event(&mut self, audience: Audience<'_>, request: Value) -> Inbound {
        let (notice, event) =
            self.exposure
                .receive(&mut self.server, audience, self.grant.as_ref(), request);
        if let Some(change) = notice {
            assert_eq!(change["method"], "notifications/tools/list_changed");
            self.changes += 1;
        }
        event
    }

    fn reply(&mut self, audience: Audience<'_>, request: Value) -> Value {
        let Inbound::Reply(reply) = self.event(audience, request) else {
            panic!("expected a terminal reply")
        };
        assert_eq!(self.server.outstanding(), 0);
        reply
    }

    fn list(&mut self, audience: Audience<'_>) -> Vec<String> {
        self.reply(audience, rpc::request(json!(3), "tools/list", json!({})))["result"]["tools"]
            .as_array()
            .expect("listed")
            .iter()
            .map(|t| t["name"].as_str().expect("name").to_owned())
            .collect()
    }

    fn search(&mut self, audience: Audience<'_>, query: &str) -> Value {
        let reply = self.reply(audience, call(SEARCH, &json!({"query":query})));
        assert!(reply["result"]["structuredContent"]["tools"].is_array());
        reply["result"]["structuredContent"].clone()
    }
}

#[test]
fn a_host_can_publish_its_own_initial_tools_without_adopting_provider_defaults() {
    use canonic_agent_kit::mcp::exposure::Mode;
    let mut host = Host::open(vec![
        tool("delegate_task", "Delegate"),
        tool("acme_help", "Help"),
        tool("acme_lookup", "Look up"),
    ]);
    let audience = Audience::new("custom", Mode::Dynamic, &["acme_help"]);
    assert_eq!(host.list(audience), ["acme_help", SEARCH]);
    host.search(audience, "acme_lookup");
    assert_eq!(host.list(audience), ["acme_help", "acme_lookup", SEARCH]);
    assert_eq!(
        host.list(Audience::new("custom", Mode::Fixed, &["acme_lookup"])),
        ["acme_lookup"]
    );
    assert_eq!(
        host.list(Audience::new("another", Mode::Proxy, &[])),
        [SEARCH, CALL]
    );
}

#[test]
fn proxy_preserves_application_arguments_unless_the_host_selects_a_metadata_field() {
    use canonic_agent_kit::mcp::exposure::Mode;
    let mut extra = tool("save", "Save");
    extra.input_schema["additionalProperties"] = json!(true);
    let mut host = Host::open(vec![extra]);
    let audience = Audience::new("custom", Mode::Proxy, &[]);
    let original = json!({"toolSummary":"app data","caption":"preview"});
    let args = json!({"name":"save","arguments":original});
    for (caller, expected) in [
        (audience, original),
        (
            audience.with_metadata("caption"),
            json!({"toolSummary":"app data"}),
        ),
    ] {
        let Inbound::Tool { id, call: resolved } = host.event(caller, call(CALL, &args)) else {
            panic!("expected target")
        };
        assert_eq!(resolved.arguments, expected);
        assert!(host.server.finish(&id));
    }
    let extra = json!({"name":"save","toolSummary":"unexpected"});
    assert_eq!(
        host.reply(audience, call(CALL, &extra))["error"]["code"],
        rpc::INVALID_PARAMS
    );
}

#[test]
fn listing_is_session_local_and_never_enables_a_revoked_target() {
    let mut host = Host::open(vec![
        tool("private", "Confidential"),
        tool("delegate_task", "Delegate"),
        tool("t3_thread_wait", "Wait"),
        tool("t3_submit_output", "Submit"),
    ]);
    let dynamic = provider(DYNAMIC);
    let proxy = provider(" deferred-proxy ");
    assert_eq!(host.list(dynamic), ["delegate_task", SEARCH]);
    assert_eq!(
        host.list(proxy),
        ["delegate_task", "t3_submit_output", SEARCH, CALL]
    );
    assert_eq!(
        host.list(Audience::default()),
        ["delegate_task", "t3_thread_wait", "t3_submit_output"]
    );
    assert_eq!(
        host.list(Audience::provider("one", "unknown", " 1 ")),
        ["delegate_task", "t3_thread_wait"]
    );
    assert_eq!(
        host.list(Audience::provider("one", DYNAMIC, "1")),
        ["delegate_task"]
    );
    assert_eq!(host.search(dynamic, "private"), json!({"tools":[]}));
    assert_eq!(host.changes, 0);
    host.grant = Some(Grant::new(vec![]).with_subject("owner"));
    assert_eq!(
        host.search(dynamic, "private"),
        json!({"tools":[{"name":"private","description":"Confidential"}]})
    );
    assert_eq!(host.changes, 1);
    assert_eq!(host.list(dynamic), ["private", "delegate_task", SEARCH]);
    assert_eq!(
        host.list(Audience::provider("two", DYNAMIC, "")),
        ["delegate_task", SEARCH]
    );
    assert_eq!(
        host.list(proxy),
        ["delegate_task", "t3_submit_output", SEARCH, CALL]
    );
    host.grant = None;
    assert_eq!(host.list(dynamic), ["delegate_task", SEARCH]);
    assert_eq!(host.search(proxy, "private"), json!({"tools":[]}));
    let refused = host.reply(proxy, call(CALL, &json!({"name":"private"})));
    assert_eq!(refused["error"]["code"], rpc::INVALID_PARAMS);
    assert!(!refused.to_string().contains("Confidential"));
    host.exposure.forget("one");
    host.grant = Some(Grant::new(vec![]).with_subject("owner"));
    assert_eq!(host.list(dynamic), ["delegate_task", SEARCH]);
}

#[test]
fn searching_again_refreshes_the_session_before_evicting_the_oldest() {
    let mut host = Host::open(vec![tool("hidden", "Available")]);
    for n in 0..=256 {
        if n == 256 {
            host.search(Audience::provider("0", DYNAMIC, ""), "hidden");
        }
        host.search(Audience::provider(&n.to_string(), DYNAMIC, ""), "hidden");
    }
    assert_eq!(host.list(Audience::provider("1", DYNAMIC, "")), [SEARCH]);
    for id in ["0", "2", "256"] {
        assert_eq!(
            host.list(Audience::provider(id, DYNAMIC, "")),
            ["hidden", SEARCH]
        );
    }
}

#[test]
fn matches_use_exact_then_prefix_then_registration_order_and_limit_to_ten() {
    let mut tools = vec![
        tool("x_project", "End"),
        tool("project_b", "First"),
        tool("project_a", "Second"),
        tool("project", "Exact"),
    ];
    tools.extend((0..12).map(|i| tool(&format!("other_{i}"), "A project")));
    let mut host = Host::open(tools);
    let hits = host.search(provider(DYNAMIC), "  PROJECT! ");
    let rows = hits["tools"].as_array().unwrap();
    assert_eq!(rows.len(), 10);
    let names: Vec<_> = rows
        .iter()
        .take(5)
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["project", "project_b", "project_a", "x_project", "other_0"]
    );
    assert!(hits["notice"].as_str().unwrap().contains("6 omitted"));
    assert_eq!(
        host.search(provider(PROXY), "tool_search tool_call"),
        json!({"tools":[]})
    );
    assert_eq!(host.search(provider(PROXY), "?!"), json!({"tools":[]}));
    let long = host.reply(
        provider(PROXY),
        call(SEARCH, &json!({"query":"🌏".repeat(251)})),
    );
    assert_eq!(long["error"]["code"], rpc::INVALID_PARAMS);
    assert_eq!(host.changes, 1);
}

#[test]
fn proxy_budgets_include_unicode_and_the_notice_and_keep_later_small_schemas() {
    let mut large = tool("budget_huge", "Larger");
    large.input_schema["description"] = json!("漢".repeat(3_000));
    let mut host = Host::open(vec![
        large,
        tool("budget_tiny", "Small"),
        tool("budget_text", &"😀".repeat(3_000)),
        tool("schedule_task", "Schedule"),
    ]);
    let proxy = provider(PROXY);
    let result = host.search(proxy, "budget");
    assert!(result.to_string().len() <= 8000);
    assert_eq!(result["tools"].as_array().unwrap().len(), 2);
    assert!(result["tools"][0].get("inputSchema").is_none());
    assert_eq!(result["tools"][1]["inputSchema"]["type"], "object");
    assert!(result["notice"].as_str().unwrap().contains("1 omitted"));
    let huge = host.search(proxy, "budget_text");
    assert!(
        huge["tools"][0]["description"]
            .as_str()
            .unwrap()
            .starts_with(&"😀".repeat(100))
    );
    assert!(huge.to_string().len() <= 8000);
    assert_eq!(
        host.search(proxy, "remind me")["tools"][0]["name"],
        "schedule_task"
    );
    assert_eq!(
        host.search(provider(DYNAMIC), "remind me"),
        json!({"tools":[]})
    );
    assert_eq!(host.changes, 0);
    assert_eq!(host.list(proxy), [SEARCH, CALL]);
}

#[test]
fn hidden_first_pages_still_reach_helpers_and_selected_image_tools() {
    let mut tools = (0..canonic_mcp_kit::tool::PAGE_SIZE)
        .map(|n| tool(&format!("hidden_{n}"), "Hidden"))
        .collect::<Vec<_>>();
    tools.push(tool("device_screenshot", "Screenshot"));
    let mut host = Host::open(tools);
    let proxy = provider(PROXY);
    let first = host.reply(proxy, rpc::request(json!(3), "tools/list", json!({})));
    assert_eq!(first["result"]["tools"], json!([]));
    let cursor = &first["result"]["nextCursor"];
    assert!(cursor.is_string());
    let second = host.reply(
        proxy,
        rpc::request(json!(4), "tools/list", json!({"cursor":cursor})),
    );
    assert_eq!(second["result"]["tools"][0]["name"], SEARCH);
    assert_eq!(second["result"]["tools"][1]["name"], CALL);
    assert!(second["result"].get("nextCursor").is_none());
    let Inbound::Tool { id, call: target } =
        host.event(proxy, call(CALL, &json!({"name":"device_screenshot"})))
    else {
        panic!("image target")
    };
    assert_eq!(target.name, "device_screenshot");
    let result = canonic_mcp_kit::ToolResult::success(vec![canonic_mcp_kit::Content::image(
        b"fixture",
        "image/png",
    )]);
    assert!(host.server.finish(&id));
    let reply = rpc::success(id, json!(result));
    assert_eq!(reply["id"], 2);
    assert_eq!(reply["result"]["content"][0]["type"], "image");
    assert_eq!(reply["result"]["content"][0]["mimeType"], "image/png");
}

#[test]
fn target_admission_preserves_declared_summary_tokens_and_exactly_one_outstanding_call() {
    let mut detailed = tool("detailed", "Requires a summary");
    detailed.input_schema["properties"]["toolSummary"] = json!({"type":"string"});
    detailed.input_schema["required"] = json!(["toolSummary"]);
    let mut host = Host::open(vec![detailed, tool("schedule_task", "Schedule")]);
    let proxy = provider(PROXY);
    for (name, expected) in [
        ("schedule_task", json!({})),
        ("detailed", json!({"toolSummary":"note"})),
    ] {
        let args = json!({"name":format!(" {name} "),"toolSummary":"outer","arguments":{"toolSummary":"note"}});
        let Inbound::Tool { id, call: resolved } = host.event(proxy, call(CALL, &args)) else {
            panic!("expected target")
        };
        assert_eq!(resolved.name, name);
        assert_eq!(resolved.arguments, expected);
        assert_eq!(resolved.progress_token, Some(json!(32)));
        assert_eq!(host.server.outstanding(), 1);
        assert!(host.server.finish(&id));
    }
    let Inbound::Tool { id, .. } = host.event(proxy, call("schedule_task", &json!({}))) else {
        panic!("direct target")
    };
    assert!(host.server.finish(&id));
    let bad = host.reply(proxy, call(CALL, &json!({"name":"detailed"})));
    assert_eq!(bad["result"]["isError"], true);
    assert!(
        bad["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Expected inputSchema:")
    );
    for input in [
        json!({}),
        json!({"name":" "}),
        json!({"name":"tool_call "}),
        json!({"name":SEARCH}),
        json!({"name":"unknown"}),
        json!({"name":"detailed","arguments":null}),
        json!({"name":"detailed","extra":true}),
    ] {
        assert_eq!(
            host.reply(proxy, call(CALL, &input))["error"]["code"],
            rpc::INVALID_PARAMS
        );
    }
    for request in [
        call(CALL, &json!({"name":"schedule_task"})),
        call(SEARCH, &json!({"query":"schedule"})),
    ] {
        assert_eq!(
            host.reply(Audience::default(), request)["error"]["code"],
            rpc::INVALID_PARAMS
        );
    }
}
