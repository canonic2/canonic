//! Pi service tier discovery, explicit policy and request hook behavior.
#![cfg(feature = "relay")]
use canonic_agent_kit::pi::{
    Client, Progress,
    models::{Controls, Model},
    tiers::{Preset, STANDARD},
};
use serde_json::{Value, json};

fn model(api: &str, id: &str, tiers: &Value) -> Model {
    let mut client = Client::default();
    let (mut controls, mut request) = Controls::open(&mut client, None).expect("open menu");
    let entry = json!({"provider":"acme","id":id,"api":api,"name":"Example",
        "input":["text"],"contextWindow":128_000,"maxTokens":2048,"reasoning":true,
        "serviceTiers":tiers,"headers":{"private":"sensitive"}});
    let status = json!({"sessionId":"acme","isCompacting":false,"isStreaming":false,
        "pendingMessageCount":0,"model":entry,"thinkingLevel":"low"});
    for data in [
        status.clone(),
        json!({"models":[entry]}),
        json!({"levels":["low"]}),
        status,
    ] {
        let response = json!({"type":"response","id":request["id"],"command":request["type"],"success":true,"data":data});
        match controls.receive(response).expect("discovery response") {
            Progress::Send(next) => request = next,
            Progress::Ready => break,
            Progress::Other(_) => panic!("unexpected event"),
        }
    }
    controls.menu().expect("verified model").models[0].clone()
}

#[test]
fn advertised_choices_take_precedence_and_standard_has_no_payload_override() {
    let model = model(
        "responses",
        "alpha",
        &json!([
            {"id":"default"},{"id":""},{"id":"flex","name":"Economy","description":"Deferred"},
            {"id":"flex","name":"Second"},{"id":"priority"},null
        ]),
    );
    let choices = model.tiers(Preset::Advertised);
    assert_eq!(choices.len(), 3);
    assert_eq!(choices[0].id, STANDARD);
    assert_eq!(choices[1].label, "Economy");
    assert_eq!(choices[1].description.as_deref(), Some("Deferred"));
    assert_eq!(choices[2].label, "priority");
    assert!(model.tier(Preset::Advertised, STANDARD).unwrap().is_none());
    assert!(model.tier(Preset::Advertised, "fast").is_err());
    let choice = model.tier(Preset::Advertised, "flex").unwrap().unwrap();
    assert_eq!(choice.patch(), json!({"service_tier":"flex"}));
}

#[test]
fn compatibility_options_require_explicit_selection_and_the_messages_api() {
    for id in ["claude-fable-5-2", "claude-mythos-5-2", "claude-opus-5-5"] {
        let supported = model("anthropic-messages", id, &Value::Null);
        assert!(supported.tier(Preset::Advertised, "fast").is_err());
        assert_eq!(
            supported
                .tier(Preset::AnthropicFast, "fast")
                .unwrap()
                .unwrap()
                .patch(),
            json!({"speed":"fast"})
        );
        let other = model("responses", id, &Value::Null);
        assert!(other.tier(Preset::AnthropicFast, "fast").is_err());
        let empty = model("anthropic-messages", id, &json!([]));
        assert!(empty.tier(Preset::AnthropicFast, "fast").is_err());
    }
    let custom = model("anthropic-messages", "other", &json!([{"id":"custom"}]));
    assert_eq!(
        custom
            .tier(Preset::Advertised, "custom")
            .unwrap()
            .unwrap()
            .patch(),
        json!({"service_tier":"custom"})
    );
}

#[cfg(all(unix, feature = "sessions"))]
mod process {
    use super::{Preset, Value, json, model};
    use canonic_agent_kit::{
        pi::{Client, line, tiers::Extension},
        sessions::{Exchange, InputMode, Limits},
    };
    use std::{
        env, fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration,
    };

    async fn render(
        exchange: &mut Exchange,
        provider: &str,
        api: &str,
        id: &str,
        body: &Value,
    ) -> Value {
        let record = json!({"type":"request","model":{"provider":provider,"api":api,"id":id},"payload":body});
        exchange
            .send(&line(&record).expect("encode"))
            .await
            .expect("send");
        exchange.next_record().await.expect("payload")
    }

    fn peer(root: &Path, hook: &Extension) -> Exchange {
        let path = env::var_os("PATH").expect("test PATH");
        let node = env::split_paths(&path)
            .map(|p| p.join("node"))
            .find(|p| p.is_absolute() && p.is_file())
            .expect("Node for Pi");
        let mut command = Command::new(node);
        command
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pi-tiers.mjs"))
            .env_clear()
            .env("HOME", root)
            .current_dir(root);
        hook.attach(&mut command);
        let (_, process) = Client::spawn(command).expect("private child");
        let limits = Limits {
            timeout: Some(Duration::from_secs(15)),
            ..Limits::default()
        };
        process
            .exchange(Vec::new(), InputMode::Interactive, limits)
            .expect("private RPC")
    }

    #[test]
    fn hook_switches_tiers_on_one_child_and_releases_private_state() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let temp = tempfile::tempdir().unwrap();
                let hook = Extension::new(temp.path()).unwrap();
                let directory = hook.path().parent().unwrap().to_path_buf();
                assert_eq!(
                    fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
                    0o700
                );
                let mut exchange = peer(temp.path(), &hook);
                let original = json!({"model":"alpha","input":"user text","other":7});
                let response = model("responses", "alpha", &json!([{"id":"flex"}]));
                let selected = response.tier(Preset::Advertised, "flex").unwrap().unwrap();
                assert_eq!(
                    render(&mut exchange, "acme", "responses", "alpha", &original).await,
                    original
                );
                hook.set(Some(&selected)).unwrap();
                let mut expected = original.clone();
                expected["service_tier"] = json!("flex");
                assert_eq!(
                    render(&mut exchange, "acme", "responses", "alpha", &original).await,
                    expected
                );
                for (provider, api, id) in [
                    ("other", "responses", "alpha"),
                    ("acme", "other", "alpha"),
                    ("acme", "responses", "beta"),
                ] {
                    assert_eq!(
                        render(&mut exchange, provider, api, id, &original).await,
                        original
                    );
                }
                let routed = json!({"model":"beta"});
                assert_eq!(
                    render(&mut exchange, "acme", "responses", "alpha", &routed).await,
                    routed
                );
                let id = "claude-opus-5-5";
                let messages = model("anthropic-messages", id, &Value::Null);
                let fast = messages
                    .tier(Preset::AnthropicFast, "fast")
                    .unwrap()
                    .unwrap();
                hook.set(Some(&fast)).unwrap();
                let body = json!({"model":id,"messages":[]});
                let actual = render(&mut exchange, "acme", "anthropic-messages", id, &body).await;
                assert_eq!(actual, json!({"model":id,"messages":[],"speed":"fast"}));
                hook.set(None).unwrap();
                assert_eq!(
                    render(&mut exchange, "acme", "anthropic-messages", id, &body).await,
                    body
                );
                drop(exchange);
                drop(hook);
                assert!(!directory.exists());
            });
    }
}
