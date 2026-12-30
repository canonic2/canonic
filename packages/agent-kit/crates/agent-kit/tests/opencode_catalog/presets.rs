//! Built-in endpoints, distinct from the custom protocol gateway tests.
//! Credential values are synthetic. This transport has no network client.
use super::{
    Api, Connection, Error, HttpRequest, HttpResponse, Language, Peer, Request, Settings,
    TransportError, choice, client, location, schema, sdk,
};
use crate::{envelope, row};
use futures_util::future::BoxFuture;
use sdk::providers;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering},
};
use url::Url;

#[derive(Deserialize)]
struct Preset {
    model: String,
    provider: String,
    api: String,
    host: String,
    auth: String,
    path: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

struct Capture {
    preset: Preset,
    peer: Peer,
}

impl sdk::Transport for Capture {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let expected = &self.preset;
        let url = Url::parse(&request.url).expect("built-in URL");
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some(expected.host.as_str()));
        assert!(
            url.path().ends_with(&expected.path),
            "unexpected route for {}",
            expected.provider
        );
        let credential = if expected.auth == "authorization" {
            "Bearer fixture"
        } else {
            "fixture"
        };
        assert!(
            request.headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case(&expected.auth) && value == credential
            }),
            "unexpected credential scheme for {}",
            expected.provider
        );
        for (key, required) in &expected.headers {
            assert!(
                request
                    .headers
                    .iter()
                    .any(|(name, value)| name.eq_ignore_ascii_case(key) && value == required),
                "missing provider header {key}"
            );
        }
        self.peer.send(request)
    }
}

async fn compare(name: &str, build: impl FnOnce(&str) -> sdk::Model) {
    let mut entries: BTreeMap<String, Preset> =
        serde_json::from_str(include_str!("../fixtures/opencode-presets.json"))
            .expect("shared presets");
    let preset = entries.remove(name).expect("provider fixture");
    let model = build(&preset.model);
    assert_eq!(model.id(), preset.model.as_str());
    assert_eq!(model.provider(), preset.provider.as_str());
    assert_eq!(model.api().name(), preset.api);

    let doc = schema();
    let api = Api::discover(&doc).expect("reference");
    let scope = location(&api);
    let catalog = scope
        .catalog(&[], &["remote"], |r| {
            let mut data = row(&r.path);
            if r.path == "/model" {
                data[0]["modelID"] = preset.model.clone().into();
            }
            Ok(envelope(&data))
        })
        .expect("catalog");
    let settings = Settings::resolve([]).expect("settings");
    let capture = Arc::new(Capture {
        peer: Peer::new(&preset.api),
        preset,
    });
    let route = Language {
        catalog: &catalog,
        choice: choice(),
        policies: settings.policies(),
        native_provider: &capture.preset.provider,
    };
    let request = || Some(Request::prompt(model.clone(), "agent fixture"));
    let wrong = Connection::for_api(
        client(capture.clone()).expect("SDK client"),
        &route,
        "other",
    );
    assert_eq!(wrong.text(&route, |_| request()).await, Err(Error::Route));
    assert_eq!(capture.peer.calls.load(Ordering::Relaxed), 0);
    wrong.close().await;

    let session = Connection::for_api(
        client(capture.clone()).expect("SDK client"),
        &route,
        &capture.preset.api,
    );
    let mut events = session.stream(&route, |_| request()).await.expect("stream");
    let mut answer = String::new();
    while let Some(event) = events.next().await.expect("event") {
        if let sdk::StreamEvent::TextDelta(delta) = event {
            answer.push_str(&delta.text);
        }
    }
    assert_eq!(answer, "AB");
    assert_eq!(capture.peer.calls.load(Ordering::Relaxed), 1);
    session.close().await;
}

macro_rules! preset {
    ($name:ident, $provider:ident, $key:literal) => {
        preset!(
            $name,
            $key,
            providers::$provider::from_env().api_key("fixture")
        );
    };
    ($name:ident, $key:literal, $handle:expr) => {
        preset!($name, $key, |id| ($handle).model(id), select);
    };
    ($name:ident, $key:literal, $select:expr, select) => {
        #[test]
        fn $name() {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap()
                .block_on(compare($key, $select));
        }
    };
}

preset!(
    alibaba,
    "alibaba",
    providers::alibaba::Alibaba::region("ap-southeast-1")
        .expect("region")
        .api_key("fixture")
);
preset!(
    azure,
    "azure",
    providers::azure::Azure::resource("example")
        .api_key("fixture")
        .build()
        .expect("deployment")
);
preset!(
    cloudflare_workers,
    "cloudflareWorkersAI",
    providers::cloudflare_workers_ai::CloudflareWorkersAi::account("example")
        .build()
        .api_key("fixture")
);
preset!(
    cloudflare_gateway,
    "cloudflareAIGateway",
    providers::cloudflare_ai_gateway::CloudflareAiGateway::account("example")
        .gateway_id("test")
        .gateway_api_key("fixture")
        .build()
);
preset!(meta, Meta, "meta");
preset!(vercel_gateway, VercelAiGateway, "vercelAIGateway");
preset!(
    bedrock_mantle,
    "amazonBedrock",
    |id| providers::AmazonBedrock::builder()
        .region("us-east-1")
        .api_key("fixture")
        .build()
        .expect("region")
        .chat(id),
    select
);
preset!(
    vertex_express,
    "googleVertex",
    |id| providers::GoogleVertex::builder()
        .api_key("fixture")
        .build()
        .model(id)
        .expect("Express model"),
    select
);
preset!(
    openai_compatible,
    "openaiCompatible",
    providers::OpenAiCompatible::new("https://adapter.invalid/v1").api_key("fixture")
);
preset!(
    anthropic_compatible,
    "anthropicCompatible",
    providers::AnthropicCompatible::new("https://adapter.invalid/v1").api_key("fixture")
);
preset!(anthropic, Anthropic, "anthropic");
preset!(baseten, Baseten, "baseten");
preset!(cerebras, Cerebras, "cerebras");
preset!(cohere, Cohere, "cohere");
preset!(deepinfra, DeepInfra, "deepinfra");
preset!(deepseek, DeepSeek, "deepseek");
preset!(digitalocean, DigitalOcean, "digitalocean");
preset!(fireworks, Fireworks, "fireworks");
preset!(google, Google, "google");
preset!(groq, Groq, "groq");
preset!(minimax, MiniMax, "minimax");
preset!(mistral, Mistral, "mistral");
preset!(moonshot, Moonshot, "moonshot");
preset!(openai, OpenAi, "openai");
preset!(opencode, OpenCode, "opencode");
preset!(openrouter, OpenRouter, "openrouter");
preset!(togetherai, TogetherAi, "togetherai");
preset!(venice, Venice, "venice");
preset!(xai, Xai, "xai");
preset!(zai, Zai, "zai");
preset!(zai_coding_plan, ZaiCodingPlan, "zaiCodingPlan");
