//! Configured tool approvals asked by the driver before a handler runs.

use crate::fixture::{Events, Host, Script, catalog, result_text, text};
use canonic_mcp_kit::{
    Approval, Catalog, ModernOptions, ServerInfo, modern,
    stdio::{Options, Request},
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

/// A handler that records each call it runs.
fn recording(events: &Events) -> Arc<Script> {
    let events = events.clone();
    Arc::new(Script::new(move |request, _| {
        let Request::Tool(call) = request else {
            panic!("tool call")
        };
        events.record(call.name.clone());
        text("done")
    }))
}

/// The fixture catalog, configured to ask before `acme_change`.
fn asking() -> Arc<Catalog> {
    Arc::new(
        Arc::unwrap_or_clone(catalog())
            .with_approvals([("acme_change", Approval::Ask)])
            .expect("known tool"),
    )
}

fn legacy(events: &Events, capabilities: Value) -> Host {
    let mut host = Host::start_with(recording(events), asking(), Options::default());
    host.initialize(capabilities);
    host
}

fn answer(host: &Host, request: &Value, action: &str) {
    host.send(&json!({"jsonrpc":"2.0","id":request["id"],"result":{"action":action}}));
}

#[test]
fn legacy_calls_run_only_after_the_user_accepts() {
    let events = Events::new();
    let host = legacy(&events, json!({"elicitation":{"form":{}}}));
    host.call(1, "acme_change", json!({"message":"ship"}));
    let question = host.recv();
    assert_eq!(question["method"], "elicitation/create");
    let message = question["params"]["message"].as_str().unwrap();
    assert!(message.starts_with("Run acme_change with these arguments?"));
    assert!(message.contains("\"message\": \"ship\""));
    assert!(events.none_within(Duration::from_millis(50)).is_none());
    answer(&host, &question, "decline");
    let declined = host.recv();
    assert_eq!(declined["result"]["isError"], true);
    assert!(result_text(&declined).contains("declined acme_change"));

    host.call(2, "acme_change", json!({}));
    let question = host.recv();
    assert_eq!(question["params"]["message"], "Run acme_change?");
    answer(&host, &question, "accept");
    assert_eq!(result_text(&host.recv()), "done");
    assert_eq!(events.next(), "acme_change");

    // Tools without an asking approval run directly.
    host.call(3, "acme_echo", json!({}));
    assert_eq!(result_text(&host.recv()), "done");
    assert_eq!(events.next(), "acme_echo");
}

#[test]
fn legacy_clients_without_forms_never_run_asking_tools() {
    let events = Events::new();
    let host = legacy(&events, json!({}));
    host.call(1, "acme_change", json!({}));
    let reply = host.recv();
    assert_eq!(reply["result"]["isError"], true);
    assert!(result_text(&reply).contains("cannot show approval forms"));
    assert!(events.none_within(Duration::from_millis(50)).is_none());
}

fn modern_call(host: &Host, id: u64, arguments: &Value, retry: Option<(&str, &str)>) -> Value {
    let mut params = json!({"name":"acme_change","arguments":arguments,"_meta":{
        modern::VERSION_KEY:modern::PROTOCOL_VERSION,
        modern::CAPABILITIES_KEY:{"elicitation":{"form":{}}},
    }});
    if let Some((state, action)) = retry {
        params["requestState"] = json!(state);
        params["inputResponses"] = json!({"confirmation":{"action":action}});
    }
    host.send(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params}));
    host.recv()
}

fn modern_host(events: &Events) -> Host {
    let mut options = Options::default();
    options.session.modern = Some(ModernOptions::new(ServerInfo::new("acme", "1")));
    Host::start_with(recording(events), asking(), options)
}

fn state(reply: &Value) -> String {
    assert_eq!(reply["result"]["resultType"], "input_required");
    let state = reply["result"]["requestState"].as_str().unwrap().to_owned();
    assert!(state.starts_with("approval-"));
    state
}

#[test]
fn approved_state_only_retries_preserve_the_first_call_on_collision() {
    let mut options = Options::default();
    options.session.modern = Some(ModernOptions::new(ServerInfo::new("acme", "1")));
    let handler = Script::new(|_, context| {
        let ctx = context.request_context().unwrap();
        if ctx.request_state.as_deref() == Some("next") {
            return text("resumed");
        }
        canonic_mcp_kit::stdio::Outcome::InputRequired(ctx.state_only("next").unwrap())
    });
    let host = Host::start_with(Arc::new(handler), asking(), options);
    let args = json!({"message":"first"});
    let first = state(&modern_call(&host, 1, &args, None));
    let interim = modern_call(&host, 2, &args, Some((&first, "accept")));
    assert_eq!(interim["result"]["requestState"], "next");
    assert!(interim["result"].get("inputRequests").is_none());

    let other = json!({"message":"second"});
    let second = state(&modern_call(&host, 3, &other, None));
    let refused = modern_call(&host, 4, &other, Some((&second, "accept")));
    assert_eq!(
        refused["error"]["code"],
        canonic_mcp_kit::rpc::INTERNAL_ERROR
    );
    assert!(refused.get("result").is_none());

    host.send(
        &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
            "name":"acme_change","arguments":args,"requestState":"next","_meta":{
                modern::VERSION_KEY:modern::PROTOCOL_VERSION,
                modern::CAPABILITIES_KEY:{"elicitation":{"form":{}}}
            }
        }}),
    );
    assert_eq!(result_text(&host.recv()), "resumed");
    host.finish().0.unwrap();
}

#[test]
fn modern_calls_ask_with_single_use_state_bound_to_the_call() {
    let events = Events::new();
    let host = modern_host(&events);
    let arguments = json!({"message":"ship"});
    let first = state(&modern_call(&host, 1, &arguments, None));
    assert!(events.none_within(Duration::from_millis(50)).is_none());

    let changed = modern_call(
        &host,
        2,
        &json!({"message":"other"}),
        Some((&first, "accept")),
    );
    assert_eq!(changed["error"]["code"], -32602);
    let accepted = modern_call(&host, 3, &arguments, Some((&first, "accept")));
    assert_eq!(result_text(&accepted), "done");
    assert_eq!(events.next(), "acme_change");
    let replayed = modern_call(&host, 4, &arguments, Some((&first, "accept")));
    assert!(
        replayed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("may already have run")
    );

    let second = state(&modern_call(&host, 5, &arguments, None));
    let declined = modern_call(&host, 6, &arguments, Some((&second, "decline")));
    assert_eq!(declined["result"]["isError"], true);
    assert!(events.none_within(Duration::from_millis(50)).is_none());

    let forged = modern_call(&host, 7, &arguments, Some(("handler-state", "accept")));
    assert_eq!(forged["error"]["code"], -32602);
    assert!(events.none_within(Duration::from_millis(50)).is_none());
}
