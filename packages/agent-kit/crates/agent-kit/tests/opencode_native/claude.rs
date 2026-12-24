//! Run the installed Claude Agent provider with private in-memory services.
use super::oauth;
use canonic_agent_kit::opencode::{
    claude::{Change, Probe, Registration, Scope, Source},
    models::Binding,
};
use serde_json::{Value, json};

fn ready(model: &str, wire: &str, account: &Value, chat: bool, stamp: &str) -> Value {
    json!({"type":"ready","fromChat":chat,"stamp":stamp,
    "probe":{"version":"2.1.257","account":account,"models":[
        {"value":"default","displayName":"Default","description":""},
        {"value":model,"displayName":"Opus 4.8","description":"","resolvedModel":wire,
        "supportedEffortLevels":["low","high"]}
    ]}})
}

fn compare(binding: &Value, events: &[Value], endpoint: bool) -> Value {
    let saved = json!({"stamp":"a","models":[
        {"id":"opus","name":"Opus","efforts":[],"resolvedModel":"claude-opus-4-7","contextWindow":200_000},
        {"id":"past","name":"Past","efforts":[]},
    ]});
    let catalog = json!({"amazon-bedrock":{
        "claude-opus-4-8":{"family":"first","cost":[{"input":7}],"experimental":{"defaultVariant":"high"}}
    },"anthropic":{
        "claude-opus-4-8@default":{"family":"second","cost":[{"input":2}],"experimental":{"defaultVariant":"medium"}}
    }});
    let scope = Scope {
        profile: "synthetic",
        binding: Binding::parse(binding).expect("binding"),
    };
    let mut state = Registration::new(scope, Some(&saved)).expect("saved");
    let mut actions = [0, 0, usize::from(state.needs_refresh(Some("b")))];
    for event in events {
        let change = apply(&mut state, scope, event, endpoint);
        actions[0] += usize::from(change.persist);
        actions[1] += usize::from(change.reload);
        actions[2] += usize::from(change.refresh);
    }
    let inventory = state.inventory(|source, id| catalog[source].get(id).cloned());
    json!({"binding":binding,"events":events,"endpoint":endpoint,"saved":saved,"catalog":catalog,
        "stamp":"b","actions":actions,"snapshot":state.snapshot(),"inventory":inventory})
}

fn apply(state: &mut Registration<'_>, scope: Scope<'_>, event: &Value, endpoint: bool) -> Change {
    let context = event.get("context").map(|data| {
        (
            data["id"].as_str().expect("id"),
            data["window"].as_u64().expect("window"),
        )
    });
    if event["type"] == "context" {
        let (id, tokens) = context.expect("context");
        return state.context(scope, id, tokens).expect("apply limit");
    }
    let mut init = event["probe"].clone();
    init["claude_code_version"] = init["version"].clone();
    let Ok(probe) = Probe::read(&init, endpoint) else {
        return Change::default();
    };
    let source = if event["fromChat"] == true {
        Source::Chat
    } else {
        Source::Discovery(event["stamp"].as_str())
    };
    state
        .ready(scope, source, probe, context)
        .expect("apply discovery")
}

#[test]
#[ignore = "requires the installed OpenCode Claude Agent provider"]
fn isolated_claude_provider_tracks_catalog_updates_and_aliases() {
    let versions = [
        "2.1.247",
        "2.1.248",
        "2.1.256",
        "2.1.257-dev",
        "2.1.257+abc",
        "3.0.0",
    ]
    .map(|version| {
        let item =
            json!({"claude_code_version":version,"account":{"tokenSource":"oauth"},"models":[]});
        let probe = Probe::read(&item, false);
        json!([
            version,
            probe.is_ok(),
            probe.is_ok_and(|probe| probe.supports_context())
        ])
    });
    let plan = json!({"apiProvider":"firstParty","tokenSource":"oauth"});
    let keys = json!({"apiProvider":"bedrock","tokenSource":"none","apiKeySource":"user"});
    let binding = json!({"type":"credential","id":"synthetic"});
    let update = ready("opus", "anthropic.claude-opus-4-8[1m]", &keys, true, "chat");
    let mut replacement = ready("new", "anthropic.claude-opus-4-8[1m]", &keys, false, "b");
    replacement["context"] = json!({"id":"new","window":999_999});
    let context = json!({"type":"context","context":{"id":"opus","window":700_000}});
    let mut bumped = replacement.clone();
    bumped["stamp"] = json!("c");
    let disabled = ready("wrong", "other", &json!({"tokenSource":"none"}), false, "d");
    let events = [
        update.clone(),
        update,
        replacement,
        bumped,
        disabled,
        context,
    ];
    let mut cases = Vec::new();
    for count in 0..=events.len() {
        cases.push(compare(&binding, &events[..count], false));
    }
    cases.push(compare(&binding, &events, true));
    cases.push(compare(&Value::Null, &[], false));
    cases.push(compare(
        &json!({"type":"env","name":"PROFILE"}),
        &[ready("opus", "claude-opus-4-8", &plan, false, "b")],
        false,
    ));
    oauth::exercise_input(
        "AGENT_KIT_LIVE_CLAUDE",
        serde_json::to_vec(&json!({"versions":versions,"cases":cases})).unwrap(),
    );
}
