//! Tools configured to ask wait for the user before they run.
use super::*;
use canonic_mcp_kit::{Approval, Decision, Inbound};

fn asking(capabilities: &Value) -> Protocol {
    let protocol = Protocol::configured([("app_uninstall".to_owned(), Approval::Ask)].into())
        .expect("known tool");
    let mut initialize = json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{
        "protocolVersion":"2025-11-25","clientInfo":{"name":"Acme fixture","version":"1"}}});
    initialize["params"]["capabilities"] = capabilities.clone();
    let Inbound::Initialize { id, .. } = protocol.receive(&frame(&initialize)) else {
        panic!("Fixture initializes");
    };
    protocol
        .session
        .lock()
        .unwrap()
        .accept_initialize(id, &identity());
    protocol.receive(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    protocol
}

fn call(protocol: &Protocol, id: u64, name: &str, params: Value) -> Gate {
    let mut params = params;
    params["name"] = json!(name);
    params["arguments"] = if name == "app_uninstall" {
        json!({"targetId":"ios:acme","appId":"com.example.acme"})
    } else {
        json!({"targetId":"ios:acme"})
    };
    let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":params});
    let Inbound::Tool { id, call } = protocol.receive(&frame(&request)) else {
        panic!("{name} is admitted");
    };
    protocol.gate(id, call)
}

/// The client's answer to `question`, received as a real reply is.
fn answer(protocol: &Protocol, question: &Value, action: &str) -> Option<Gate> {
    let reply = json!({"jsonrpc":"2.0","id":question["id"],"result":{"action":action}});
    let Inbound::Confirmation { id, decision } = protocol.receive(&frame(&reply)) else {
        panic!("the session matches the reply to its question");
    };
    protocol.answered(&id, decision)
}

#[test]
fn legacy_calls_run_only_after_the_user_accepts() {
    let protocol = asking(&json!({"elicitation":{"form":{}}}));
    assert!(matches!(
        call(&protocol, 1, "app_list", json!({})),
        Gate::Run(_)
    ));
    let Gate::Question(question) = call(&protocol, 2, "app_uninstall", json!({})) else {
        panic!("app_uninstall asks");
    };
    assert_eq!(question["method"], "elicitation/create");
    assert!(
        question["params"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Run app_uninstall with these arguments?")
    );
    let Some(Gate::Reply(declined)) = answer(&protocol, &question, "decline") else {
        panic!("the answer settles the call");
    };
    assert_eq!(declined["id"], 2);
    assert_eq!(declined["result"]["isError"], true);

    let Gate::Question(question) = call(&protocol, 3, "app_uninstall", json!({})) else {
        panic!("app_uninstall asks again");
    };
    let Some(Gate::Run(request)) = answer(&protocol, &question, "accept") else {
        panic!("an accepted call runs");
    };
    assert_eq!(request["id"], 3);
    assert_eq!(request["params"]["name"], "app_uninstall");

    // A cancelled call withdraws its question; a late answer runs nothing.
    let Gate::Question(question) = call(&protocol, 4, "app_uninstall", json!({})) else {
        panic!("app_uninstall asks");
    };
    assert!(protocol.withdraw(&json!(4)).is_some());
    assert!(
        protocol
            .answered(&question["id"], Decision::Accepted)
            .is_none()
    );
}

#[test]
fn legacy_clients_without_forms_never_run_asking_tools() {
    let protocol = asking(&json!({}));
    let Gate::Reply(reply) = call(&protocol, 1, "app_uninstall", json!({})) else {
        panic!("the call is refused");
    };
    assert_eq!(reply["result"]["isError"], true);
}

#[test]
fn modern_calls_ask_with_an_input_required_round() {
    let protocol = asking(&json!({}));
    let meta = json!({"_meta":{
        canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
        canonic_mcp_kit::modern::CAPABILITIES_KEY:{"elicitation":{"form":{}}}}});
    let Gate::Interim(id, pending) = call(&protocol, 7, "app_uninstall", meta.clone()) else {
        panic!("a modern call asks");
    };
    let reply: Value = serde_json::from_slice(&protocol.interim(&id, &pending).unwrap()).unwrap();
    pending.mark_delivered();
    assert_eq!(reply["result"]["resultType"], "input_required");
    let mut retry = meta;
    retry["requestState"] = reply["result"]["requestState"].clone();
    retry["inputResponses"] = json!({"confirmation":{"action":"accept"}});
    assert!(matches!(
        call(&protocol, 8, "app_uninstall", retry),
        Gate::Run(_)
    ));
}

#[test]
fn configured_approvals_name_published_tools() {
    assert!(Protocol::configured([("acme_unknown".to_owned(), Approval::Ask)].into()).is_err());
}
