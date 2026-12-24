use super::{inventory::read, *};
use canonic_agent_kit::opencode::api::generate::{Handshake, VoiceOffer};
use serde_json::Value;

const BASE: &str = "https://model.invalid/v1";

pub(super) fn configure(config: &mut Value) {
    for (name, auth) in [("local", "none"), ("hosted", "ephemeral")] {
        config["providers"]["offline"]["models"][name] = json!({
            "type":"realtime","name":name,"settings":{"baseURL":BASE},
            "modelID":format!("voice-{name}"),
            "realtime":{"protocol":"openai-realtime","auth":auth,"transports":["webrtc","websocket"]}
        });
    }
}

async fn models(host: &mut Host) -> Value {
    let Output::Json(data) =
        offline_request(host, "experimental.voice.models", Input::Omitted).await
    else {
        panic!("voice catalog")
    };
    data
}

async fn negotiate(host: &mut Host, offer: VoiceOffer) -> Handshake {
    let reply = read(host, "experimental.voice.session", offer.input()).await;
    offer.confirm(&reply).unwrap()
}

pub(super) async fn compare(host: &mut Host) {
    let catalog = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let data = models(host).await;
            let items = data["models"].as_array().unwrap();
            if ["offline/local", "offline/hosted"].iter().all(|id| {
                items.iter().any(|m| {
                    m["model"] == *id
                        && m["engine"] == "openai-realtime"
                        && m["provider"] == "offline"
                        && m["available"] == true
                })
            }) {
                break data;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("custom voice models");
    let now = || std::time::UNIX_EPOCH.elapsed().unwrap().as_secs_f64();
    let local = VoiceOffer::keyless(&catalog, "offline/local", None).unwrap();
    let socket = negotiate(host, local).await;
    let (_, token) = socket
        .socket(now(), |url| {
            url == "wss://model.invalid/v1/realtime?model=voice-local"
        })
        .unwrap();
    assert!(token.is_none());

    let offer = VoiceOffer::prepare(
        &catalog,
        "offline/hosted",
        &json!({"type":"websocket"}),
        Some(&json!({"instructions":"fixture"})),
    )
    .unwrap();
    let socket = negotiate(host, offer).await;
    let (_, token) = socket
        .socket(now(), |url| {
            url == "wss://model.invalid/v1/realtime?model=voice-hosted"
        })
        .unwrap();
    assert!(matches!(token.as_deref(), Some("ephemeral")));

    let offer = VoiceOffer::prepare(
        &catalog,
        "offline/hosted",
        &json!({"type":"webrtc","dcid":4,"sdp":"fixture-offer"}),
        None,
    )
    .unwrap();
    let Handshake::WebRtc { sdp } = negotiate(host, offer).await else {
        panic!("expected SDP")
    };
    assert!(matches!(sdp.as_str(), "fixture-answer"));
}
