use super::{Client, Content, Login, connected, correlated, json, relay};
use canonic_agent_kit::acp::{
    SteerEnd,
    opencode::{Delivery, child_updates},
};

fn negotiated() -> Client {
    let mut client = Client::default();
    let caps = child_updates(Login::LegacyTerminal.capabilities(false, true))
        .expect("extend terminal capabilities");
    let request = client
        .initialize(
            &relay::Client {
                name: "review",
                version: "1",
            },
            caps,
        )
        .expect("initialize child updates");
    let meta = &request["params"]["clientCapabilities"]["_meta"];
    assert_eq!(meta["terminal-auth"], true);
    assert_eq!(meta["opencode/child-session-updates"], true);
    let result = json!({"protocolVersion":1,"agentCapabilities":{"_meta":{"opencode/child-session-updates":true}},
        "_meta":{"steering":{"supported":true},"extra":12}});
    correlated(&mut client, &request, result.clone());
    assert_eq!(client.agent_metadata(), result.get("_meta"));
    assert!(client.supports_opencode_children());
    assert!(client.supports_opencode_steering());
    client
}

#[test]
fn metadata_and_primary_opt_in_are_both_required() {
    assert!(child_updates(json!({"_meta":false})).is_err());
    assert!(child_updates(json!({"_meta":{"opencode/child-session-updates":false}})).is_err());
    let mut missing = connected();
    assert!(!missing.supports_opencode_children());
    assert!(
        missing
            .prompt_opencode("s", &[Content::Text("input")])
            .is_err()
    );
    let mut client = negotiated();
    let data = [Content::Text("sent")];
    let ordinary = client.prompt("s", &data).unwrap();
    assert!(
        client
            .steer_opencode("s", ordinary["id"].as_u64().unwrap(), &data)
            .is_err()
    );
    correlated(&mut client, &ordinary, json!({"stopReason":"end_turn"}));
    let primary = client.prompt_opencode("s", &data).unwrap()["id"]
        .as_u64()
        .unwrap();
    let watch = client.steer_watch("s", primary).unwrap();
    assert!(client.steer_opencode("other", primary, &data).is_err());
    assert!(client.steer_opencode("s", primary, &[]).is_err());
    client.set_prompt_limit(Some(5));
    assert!(client.steer_opencode("s", primary, &data).is_err());
    client.set_prompt_limit(None);
    client.cancel("s").unwrap();
    assert_eq!(watch.end(), Some(SteerEnd::Stopped));
    assert!(client.steer_opencode("s", primary, &data).is_err());
}

#[test]
fn delivery_is_independent_of_the_primary_reply_and_cannot_retry() {
    let mut client = negotiated();
    let input = [Content::Text("alpha"), Content::Text("beta")];
    let frame = client.prompt_opencode("s", &input).unwrap();
    let first = frame["id"].as_u64().unwrap();
    let watch = client.steer_watch("s", first).unwrap();
    let steer = client.steer_opencode("s", first, &input).unwrap();
    assert_eq!(steer["method"], "_session/steering");
    assert_eq!(steer["params"], frame["params"]);
    let id = steer["id"].as_u64().unwrap();
    assert!(client.steer_opencode("s", id, &input).is_err());
    let delivered = correlated(&mut client, &steer, json!({"outcome":"injected"}));
    assert_eq!(
        Delivery::read(&delivered, "s", id).unwrap(),
        Delivery::Injected
    );
    assert!(Delivery::read(&delivered, "other", id).is_err());
    assert!(Delivery::read(&delivered, "s", first).is_err());
    assert_eq!(watch.end(), None);
    let late = client.steer_opencode("s", first, &input).unwrap();
    let malformed = client.steer_opencode("s", first, &input).unwrap();
    correlated(&mut client, &frame, json!({"stopReason":"end_turn"}));
    assert_eq!(watch.end(), Some(SteerEnd::Finished));
    assert!(client.steer_opencode("s", first, &input).is_err());
    let result = correlated(
        &mut client,
        &late,
        json!({"outcome":"promptRequired","reason":"noRunningTurn"}),
    );
    assert_eq!(
        Delivery::read(&result, "s", late["id"].as_u64().unwrap()).unwrap(),
        Delivery::PromptRequired
    );
    let unknown = correlated(
        &mut client,
        &malformed,
        json!({"outcome":"promptRequired","reason":"other"}),
    );
    assert!(Delivery::read(&unknown, "s", malformed["id"].as_u64().unwrap()).is_err());
    assert_eq!(client.pending_prompts().count(), 0);
}
