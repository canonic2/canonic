#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    api::{
        Api, Response,
        session::{
            Action,
            transcript::{Disclosure, Invalid, Kind, Transcript},
        },
    },
    config::Settings,
    models::{Binding, Selection},
};
use serde_json::{Value, json};

fn sample() -> Value {
    json!({"info":{"id":"ses_a","title":"private title"},"messages":[
        {"id":"msg_a","type":"user","text":"hello\n```\n<img src='x'>","files":[{"data":"private file"}]},
        {"id":"msg_b","type":"assistant","credentialID":"private account","content":[
            {"type":"text","text":"first","native":{"key":"private state"}},
            {"type":"reasoning","text":"private thought"},
            {"type":"tool","name":"read","state":{"input":{"path":"private path"}}},
            {"type":"text","text":"last"}]},
        {"id":"msg_c","type":"custom","data":"extension"}
    ]})
}

#[test]
fn host_controls_every_disclosure_and_the_original_transfer_survives() {
    let transcript = Transcript::new(sample()).unwrap();
    let mut order = Vec::new();
    let text = transcript
        .markdown(1024, |part| {
            if let Some(index) = part.message {
                order.push(index);
            }
            match part.kind {
                Kind::Assistant | Kind::User => Disclosure::Include,
                Kind::Tool => Disclosure::Replace("read one file".into()),
                _ => Disclosure::Omit,
            }
        })
        .unwrap();
    assert!(text.contains("````text\nhello\n```\n<img src='x'>\n````"));
    assert!(text.find("first").unwrap() < text.find("read one file").unwrap());
    assert!(text.find("read one file").unwrap() < text.find("last").unwrap());
    assert!(order.is_sorted());
    assert!(!text.contains("private") && !text.contains("extension"));
    let full = transcript.markdown(4096, |_| Disclosure::Include).unwrap();
    for key in [
        "private thought",
        "private file",
        "private account",
        "private state",
        "private path",
        "extension",
    ] {
        assert!(full.contains(key));
    }
    assert_eq!(
        transcript.markdown(full.len() - 1, |_| Disclosure::Include),
        Err(Invalid::Limit)
    );
    assert_eq!(transcript.into_data(), sample());
}

#[test]
fn duplicate_messages_and_incomplete_content_fail_without_partial_markdown() {
    let mut transfer = sample();
    transfer["messages"][1]["id"] = json!("msg_a");
    assert!(matches!(
        Transcript::new(transfer),
        Err(Invalid::Transcript)
    ));
    let mut transfer = sample();
    transfer["messages"][1]["content"][0]["text"] = Value::Null;
    let transcript = Transcript::new(transfer).unwrap();
    assert_eq!(
        transcript.markdown(1024, |_| Disclosure::Include),
        Err(Invalid::Transcript)
    );
}

#[test]
fn projected_events_remain_in_order_including_interrupted_shell_and_compaction() {
    let kinds = [
        "agent-switched",
        "model-switched",
        "location-switched",
        "system",
        "synthetic",
        "skill",
        "shell",
        "compaction",
        "idle",
    ];
    let messages = kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            json!({
                "id":format!("msg_{i}"),"type":kind,"status":"interrupted"
            })
        })
        .collect::<Vec<_>>();
    let transcript = Transcript::new(json!({"info":{"id":"ses_1"},"messages":messages})).unwrap();
    let text = transcript.markdown(4096, |_| Disclosure::Include).unwrap();
    let mut offset = 0;
    for name in kinds {
        offset += text[offset..].find(name).unwrap() + name.len();
    }
}

#[test]
fn model_variants_follow_the_catalog_through_switch_and_export() {
    let mut snapshot = json!({
        "providers":[{"info":{"id":"acme","activation":"enabled"}}],
        "active":["acme"],
        "models":[{"id":"r","providerID":"acme","modelID":"native","enabled":true,
            "variants":[{"id":"fast"},{"id":"persistent","settings":{"mode":"long"}}]}]
    });
    let settings = Settings::resolve([]).unwrap();
    let choice = Selection {
        provider: "acme",
        model: "r",
        variant: Some("persistent"),
        binding: Binding::Anonymous,
    };
    let selected = choice.resolve(&snapshot, settings.policies()).unwrap();
    assert_eq!(selected.variant_ids().unwrap(), ["fast", "persistent"]);
    let model = selected.reference().unwrap();
    assert_eq!(model["variant"], "persistent");
    assert_eq!(model["id"], "r");
    assert!(model.get("settings").is_none());
    let schema = json!({"paths":{
        "/api/session/{sessionID}":{"get":{"operationId":"session.get"}},
        "/api/session/{sessionID}/model":{"post":{"operationId":"session.switchModel"}},
        "/api/experimental/session/{sessionID}/export":{"get":{"operationId":"experimental.session.export"}}
    }});
    let api = Api::discover(&schema).unwrap();
    let session = api
        .open_session("ses_a", |_| {
            Ok(Response {
                status: 200,
                body: Some(
                    json!({"data":{"id":"ses_a","projectID":"p","location":{"directory":"/work"}}}),
                ),
            })
        })
        .unwrap();
    session
        .apply(Action::SwitchModel(model), |request| {
            assert_eq!(request.body.unwrap()["model"]["variant"], "persistent");
            Ok(Response {
                status: 204,
                body: None,
            })
        })
        .unwrap();
    let transcript = session
        .transcript(true, |request| {
            assert_eq!(request.query, [("sanitize".to_owned(), "true".to_owned())]);
            Ok(Response {
                status: 200,
                body: Some(json!({"data":sample()})),
            })
        })
        .unwrap();
    assert_eq!(transcript.data(), &sample());
    snapshot["models"][0]["variants"] = json!([{"id":"fast"},{"id":"fast"}]);
    assert!(choice.resolve(&snapshot, settings.policies()).is_err());
    let base = Selection {
        variant: None,
        ..choice
    };
    assert!(
        base.resolve(&snapshot, settings.policies())
            .unwrap()
            .variant_ids()
            .is_err()
    );
}
