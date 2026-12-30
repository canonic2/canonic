//! One explicit custom provider per native streaming protocol. Use the
//! same synthetic event sequences as the Promise adapter tests.
use super::{Api, Settings, choice, location, schema, send};
use canonic_agent_kit::opencode::ai::{Connection, Error, Language, client, sdk};
use futures_util::{future::BoxFuture, stream};
use sdk::{AuthSource, HttpRequest, HttpResponse, Provider, Request, TransportError, apis};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[path = "presets.rs"]
mod presets;

struct Peer {
    events: Vec<u8>,
    spend: bool,
    calls: AtomicUsize,
}

impl Peer {
    fn new(name: &str) -> Self {
        let records: Value =
            serde_json::from_str(include_str!("../fixtures/opencode-provider-events.json"))
                .expect("wire events");
        let mut events = Vec::new();
        for item in records[name].as_array().expect("known API") {
            events.extend_from_slice(b"data: ");
            serde_json::to_writer(&mut events, item).expect("fixture JSON");
            events.extend_from_slice(b"\n\n");
        }
        Self {
            events,
            spend: name == "messages",
            calls: AtomicUsize::new(0),
        }
    }
}

impl sdk::Transport for Peer {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let input = std::str::from_utf8(request.body.as_deref().expect("request")).expect("JSON");
        assert!(input.contains("agent fixture"));
        assert!(!input.contains("unapproved"));
        assert!(!input.contains("metadata only"));
        let index = self.calls.fetch_add(1, Ordering::Relaxed);
        assert!(index < 2, "unexpected retry");
        let (status, kind, bytes) = if index == 0 {
            (200, "text/event-stream", self.events.clone())
        } else if self.spend {
            (429,"application/json",br#"{"type":"error","error":{"type":"rate_limit_error","message":"private","details":{"error_code":"contract_spend_limit_reached"}}}"#.to_vec())
        } else {
            (
                400,
                "application/json",
                br#"{"error":{"message":"private upstream message"}}"#.to_vec(),
            )
        };
        let fragments = bytes
            .chunks(15)
            .map(|chunk| Ok(chunk.to_vec().into()))
            .collect::<Vec<_>>();
        Box::pin(async move {
            Ok(HttpResponse {
                status,
                headers: BTreeMap::from([("content-type".into(), kind.into())]),
                body: Box::pin(stream::iter(fragments)),
            })
        })
    }
}

async fn exercise(name: &str, protocol: sdk::Api) {
    let doc = schema();
    let api = Api::discover(&doc).expect("reference");
    let scope = location(&api);
    let catalog = scope
        .catalog(&[], &["remote"], |r| send(&r))
        .expect("catalog");
    let settings = Settings::resolve([]).expect("settings");
    let route = Language {
        catalog: &catalog,
        choice: choice(),
        policies: settings.policies(),
        native_provider: "fixture",
    };
    let peer = Arc::new(Peer::new(name));
    let session = Connection::new(client(peer.clone()).expect("SDK client"), &route);
    let gateway = Provider::builder("fixture")
        .base_url("https://provider.invalid/v1")
        .auth(AuthSource::bearer_env(["AGENT_KIT_UNUSED_FIXTURE"]))
        .api(protocol)
        .build()
        .expect("gateway")
        .api_key("fixture");
    let request = || {
        let mut input = Request::prompt(
            gateway.try_model("gpt-4.1-mini").expect("model"),
            "agent fixture",
        );
        input.include_raw = matches!(name, "chat-reasoning" | "gemini-policy");
        Some(input)
    };
    let mut events = session.stream(&route, |_| request()).await.expect("start");
    let mut body = String::new();
    let mut finishes = 0;
    let mut display = canonic_agent_kit::opencode::models::reasoning::ChatReasoning::default();
    let mut reasoning = String::new();
    let mut signature = false;
    while let Some(event) = events.next().await.expect("stream") {
        match event {
            sdk::StreamEvent::Raw(frame) if name == "chat-reasoning" => {
                let delta = &frame.data["choices"][0]["delta"];
                if let Some(text) = display.push(delta) {
                    reasoning.push_str(&text);
                }
                signature |= delta["reasoning_details"][0]["signature"] == "opaque";
            }
            sdk::StreamEvent::TextDelta(delta) => body.push_str(&delta.text),
            sdk::StreamEvent::Finish(done) => {
                if name == "gemini-policy" {
                    assert_eq!(done.finish.reason, sdk::FinishReason::ContentFilter);
                    assert_eq!(done.finish.raw.as_deref(), Some("ESCALATION"));
                    assert_eq!(done.finish.detail.as_deref(), Some("private notice"));
                }
                if name == "mistral-chat" {
                    let mut usage = done.usage.expect("final usage");
                    assert_eq!(usage.total_tokens, Some(13));
                    assert_eq!(usage.output_tokens, Some(8));
                    assert_eq!(usage.reasoning_tokens, Some(6));
                    let raw = usage.native.as_ref().expect("native Mistral usage");
                    assert_eq!(
                        raw["mistral"]["completion_tokens_details"]["reasoning_tokens"],
                        6
                    );
                    usage.reasoning_tokens = Some(0);
                    canonic_agent_kit::opencode::ai::mistral_usage(&mut usage);
                    assert_eq!(usage.reasoning_tokens, Some(0));
                }
                finishes += 1;
            }
            _ => {}
        }
    }
    assert_eq!(body, "AB", "{name}");
    assert_eq!(finishes, 1, "{name}");
    if name == "chat-reasoning" {
        assert_eq!(reasoning, "first second");
        assert!(signature);
    }
    let refusal = session
        .text(&route, |_| request())
        .await
        .expect_err("refusal");
    assert!(matches!(refusal, Error::Provider { .. }));
    if peer.spend {
        assert_eq!(refusal, Error::Provider { retryable: false });
    }
    assert!(!refusal.to_string().contains("private"));
    assert_eq!(peer.calls.load(Ordering::Relaxed), 2);
    session.close().await;
}

macro_rules! protocol {
    ($method:ident,$name:literal) => {
        #[test]
        fn $method() {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap()
                .block_on(exercise($name, apis::$method()));
        }
    };
}

struct CacheCheck {
    peer: Peer,
    field: &'static str,
    mode: Option<&'static str>,
}

impl sdk::Transport for CacheCheck {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let body: Value =
            serde_json::from_slice(request.body.as_deref().expect("request body")).expect("JSON");
        assert_eq!(body["fixture"], true);
        for field in ["cacheControl", "cache_control"] {
            if field == self.field
                && let Some(mode) = self.mode
            {
                assert_eq!(body[field], serde_json::json!({"mode":mode}));
            } else {
                assert!(body.get(field).is_none());
            }
            for group in ["generationConfig", "generation_config"] {
                assert!(body[group].get(field).is_none());
            }
        }
        self.peer.send(request)
    }
}

#[test]
fn gemini_opt_out_is_only_sent_to_the_developer_api() {
    use sdk::CachePolicy::{Auto, None as Disabled};
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let catalog = scope.catalog(&[], &["remote"], |r| send(&r)).unwrap();
    let settings = Settings::resolve([]).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            for (protocol, field, off) in [
                (apis::gemini(), "cacheControl", "OFF"),
                (apis::google_interactions(), "cache_control", "off"),
            ] {
                for (provider, cache, override_mode, mode) in [
                    ("google", Disabled, false, Some(off)),
                    ("google", Auto, false, None),
                    ("google", Disabled, true, Some("explicit")),
                    ("google-vertex", Disabled, false, None),
                    ("gateway", Disabled, false, None),
                ] {
                    let route = Language {
                        catalog: &catalog,
                        choice: choice(),
                        policies: settings.policies(),
                        native_provider: provider,
                    };
                    let peer = Arc::new(CacheCheck {
                        peer: Peer::new(protocol.name()),
                        field,
                        mode,
                    });
                    let session = Connection::new(client(peer.clone()).unwrap(), &route);
                    let gateway = Provider::builder(provider)
                        .base_url("https://provider.invalid/v1")
                        .auth(AuthSource::bearer_env(["AGENT_KIT_UNUSED_FIXTURE"]))
                        .api(protocol.clone())
                        .build()
                        .unwrap()
                        .api_key("fixture");
                    let model = gateway.try_model("gpt-4.1-mini").unwrap();
                    let mut input = Request::prompt(model, "agent fixture").cache(cache);
                    let mut body = serde_json::json!({"fixture":true});
                    if override_mode {
                        body[field] = serde_json::json!({"mode":"explicit"});
                    }
                    input.http.body = Some(body);
                    let mut stream = session.stream(&route, |_| Some(input)).await.unwrap();
                    while stream.next().await.unwrap().is_some() {}
                    assert_eq!(peer.peer.calls.load(Ordering::Relaxed), 1);
                    session.close().await;
                }
            }
        });
}

#[test]
fn gemini_policy_finish() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(exercise("gemini-policy", apis::gemini()));
}

#[test]
fn gemini_details_do_not_cross_request_boundaries() {
    use canonic_agent_kit::opencode::ai::gemini::{Finish, content_filter};
    use serde_json::json;
    assert!(content_filter("IMAGE_SAFETY"));
    assert!(!content_filter("IMAGE_OTHER"));
    let mut projection = Finish::default();
    for value in [json!("private"), Value::Null, json!("")] {
        projection
            .observe(&json!({"candidates":[{"finishMessage":value}]}))
            .unwrap();
    }
    let mut finish =
        sdk::FinishDetails::new(sdk::FinishReason::Unknown).with_raw("PUP_LIMITED_DISABLED");
    projection.apply(&mut finish);
    assert_eq!(finish.reason, sdk::FinishReason::ContentFilter);
    assert_eq!(finish.detail.as_deref(), Some("private"));
    projection
        .observe(&json!({"candidates":[{"finishReason":"CONTINUATION","finishMessage":"next"}]}))
        .unwrap();
    let mut stop = sdk::FinishDetails::new(sdk::FinishReason::Stop);
    projection.apply(&mut stop);
    assert!(stop.detail.is_none());
    assert!(
        projection
            .observe(&json!({"candidates":[{"finishMessage":true}]}))
            .is_err()
    );
}

#[test]
fn quota_requires_a_structured_spending_code() {
    use canonic_agent_kit::opencode::api::session::failure::Provider as Failure;
    use serde_json::json;
    let classify = |code| {
        Failure::resolve(&json!({"_tag":"RateLimit","message":"private",
        "body":json!({"error":{"type":"rate_limit_error","details":{"error_code":code},
            "message":"enforced_spend_limit_reached"}}).to_string()}))
        .expect("classification")
        .trace
        .kind
    };
    for code in [
        "contract_spend_limit_reached",
        "enforced_spend_limit_reached",
    ] {
        assert_eq!(classify(code), "quota-exceeded");
    }
    assert_eq!(classify("ramp_limit_exceeded"), "rate-limit");
}

#[test]
fn signed_chat_reasoning() {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(exercise("chat-reasoning", apis::chat_completions()));
}

protocol!(chat_completions, "chat-completions");
protocol!(mistral_chat, "mistral-chat");
protocol!(cohere_chat, "cohere-chat");
protocol!(messages, "messages");
protocol!(responses, "responses");
protocol!(gemini, "generate-content");
protocol!(google_interactions, "interactions");
