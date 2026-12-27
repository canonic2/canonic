//! The same selection applies to native paging, discovery helpers and calls.
use canonic_mcp_kit::{
    CachePolicy, CacheScope, Catalog, Inbound, ModernOptions, ServerInfo, Session, SessionOptions,
    Tool, ToolUi, UiVisibility, http::Grant, modern, rpc,
};
use serde_json::{Value, json};
use std::sync::{Arc, RwLock};

fn tool(name: &str) -> Tool {
    Tool::new(
        name,
        "Inspect the service.",
        json!({
            "type":"object","properties":{"region":{"type":"string"}}
        }),
    )
}

fn request(method: &str, mut params: Value) -> Value {
    params["_meta"] =
        json!({modern::VERSION_KEY:modern::PROTOCOL_VERSION,modern::CAPABILITIES_KEY:{}});
    rpc::request(json!(1), method, params)
}

fn reply(inbound: Inbound) -> Value {
    let Inbound::Reply(reply) = inbound else {
        panic!("expected immediate reply")
    };
    reply
}

#[test]
fn selection_follows_each_grant_and_invalidates_stale_cursors() {
    let catalog =
        Catalog::new((0..68).map(|i| tool(&format!("status_{i}"))).collect()).expect("catalog");
    let staff = Arc::new(RwLock::new(catalog.select("team", |_| true)));
    let public = catalog.select("public", |t| t.name == "status_0");
    let snapshot = Arc::clone(&staff);
    let catalog = Arc::new(catalog.with_visibility(move |grant| {
        if grant.is_some_and(|g| g.has_scope("staff")) {
            snapshot.read().expect("selection").clone()
        } else {
            public.clone()
        }
    }));
    let mut options = ModernOptions::new(ServerInfo::new("acme", "1"));
    options.tools_cache = CachePolicy::new(1000, CacheScope::Public).expect("cache policy");
    let mut session = Session::try_new(
        Arc::clone(&catalog),
        SessionOptions {
            modern: Some(options),
            ..SessionOptions::default()
        },
    )
    .expect("valid session");
    let grant = |user: &str| {
        Grant::new(vec!["https://acme.test/mcp".into()])
            .with_subject(user)
            .with_scopes(["staff"])
    };
    let alice = grant("alice");
    let bob = grant("bob");
    let first = reply(session.receive_with_grant(request("tools/list", json!({})), Some(&alice)));
    assert_eq!(first["result"]["cacheScope"], "private");
    assert_eq!(first["result"]["ttlMs"], 0);
    let next = request(
        "tools/list",
        json!({"cursor":first["result"]["nextCursor"]}),
    );
    let second = reply(session.receive_with_grant(next.clone(), Some(&alice)));
    assert_eq!(second["result"]["tools"][0]["name"], "status_64");
    assert_eq!(
        reply(session.receive_with_grant(next.clone(), Some(&bob)))["error"]["code"],
        rpc::INVALID_PARAMS
    );

    let anonymous = catalog
        .view(modern::PROTOCOL_VERSION, false, None)
        .expect("view");
    assert_eq!(anonymous.search("REGION").expect("matches"), ["status_0"]);
    assert!(anonymous.get("status_1").is_none());
    assert!(anonymous.search(" ").is_err());
    let call = request(
        "tools/call",
        json!({"name":"status_1","arguments":{"region":"west"}}),
    );
    assert_eq!(
        reply(session.receive_value(call.clone()))["error"]["message"],
        "Unknown tool"
    );
    assert!(matches!(
        session.receive_with_grant(call.clone(), Some(&alice)),
        Inbound::Tool { .. }
    ));
    assert!(session.finish(&json!(1)));

    staff
        .write()
        .expect("selection")
        .set_enabled(&catalog, "status_1", false)
        .expect("disable");
    assert_eq!(
        reply(session.receive_with_grant(next, Some(&alice)))["error"]["code"],
        rpc::INVALID_PARAMS
    );
    assert_eq!(
        reply(session.receive_with_grant(call.clone(), Some(&alice)))["error"]["message"],
        "Unknown tool"
    );
    let invalid = request(
        "tools/call",
        json!({"name":"status_1","arguments":{"region":1}}),
    );
    assert_eq!(
        reply(session.receive_with_grant(invalid.clone(), Some(&alice)))["error"]["message"],
        "Unknown tool"
    );
    assert_eq!(session.outstanding(), 0);
    staff
        .write()
        .expect("selection")
        .set_enabled(&catalog, "status_1", true)
        .expect("enable");
    assert!(matches!(
        session.receive_with_grant(invalid, Some(&alice)),
        Inbound::InvalidArguments { .. }
    ));
    assert!(session.finish(&json!(1)));
    assert!(matches!(
        session.receive_with_grant(call, Some(&alice)),
        Inbound::Tool { .. }
    ));
}

#[test]
fn visibility_intersects_apps_and_legacy_compatibility_and_rejects_foreign_snapshots() {
    let mut ui = ToolUi::new("ui://acme/summary");
    ui.visibility = Some(vec![UiVisibility::App]);
    let catalog = Catalog::new(vec![
        tool("app").with_ui(ui.clone()),
        tool("disabled").with_ui(ui),
        tool("modern").with_output_schema(json!({"type":"array"})),
    ])
    .expect("catalog");
    let allowed = catalog.select("team", |t| t.name != "disabled");
    let other = allowed.clone();
    let catalog = catalog.with_visibility(move |_| allowed.clone());
    for (version, apps, names) in [
        (modern::PROTOCOL_VERSION, true, vec!["app", "modern"]),
        (modern::PROTOCOL_VERSION, false, vec!["modern"]),
        (canonic_mcp_kit::LATEST_PROTOCOL_VERSION, true, vec!["app"]),
        ("2025-06-18", true, vec![]),
    ] {
        let view = catalog.view(version, apps, None).expect("view");
        assert_eq!(view.search("service").expect("matches"), names);
        let page = view.list_page(&json!({})).expect("page");
        assert_eq!(page["tools"].as_array().expect("tools").len(), names.len());
        for item in catalog.tools() {
            assert_eq!(
                view.get(&item.name).is_some(),
                names.contains(&item.name.as_str())
            );
        }
    }
    let foreign = Catalog::new(vec![tool("different")])
        .expect("catalog")
        .with_visibility(move |_| other.clone());
    assert!(foreign.view(modern::PROTOCOL_VERSION, true, None).is_err());
}
