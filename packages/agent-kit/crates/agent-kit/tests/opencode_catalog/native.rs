use super::{Api, Settings, choice, location, schema, send};
use canonic_agent_kit::opencode::ai::{Error, Language, client, sdk};
use futures_util::future::BoxFuture;
#[path = "connection.rs"]
mod connection;
#[path = "media.rs"]
mod media;
use sdk::{HttpRequest, HttpResponse, Request, TransportError, providers::openai::OpenAi};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Proxy {
    bodies: Mutex<Vec<Value>>,
}

impl sdk::Transport for Proxy {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let bytes = request.body.as_deref().expect("native POST body");
        let body: Value = serde_json::from_slice(bytes).expect("native JSON request");
        self.bodies.lock().expect("proxy capture").push(body);
        let data = [
            json!({"type":"response.output_item.added","output_index":0,
                "item":{"type":"message","id":"answer","role":"assistant","status":"in_progress","content":[]}}),
            json!({"type":"response.output_text.delta","output_index":0,"item_id":"answer","content_index":0,"delta":"first "}),
            json!({"type":"response.output_text.delta","output_index":0,"item_id":"answer","content_index":0,"delta":"second"}),
            json!({"type":"response.completed","response":{"id":"r_demo","status":"completed","output":[],"usage":null}}),
        ];
        let mut wire = String::new();
        for event in data {
            wire.push_str("data: ");
            wire.push_str(&event.to_string());
            wire.push_str("\n\n");
        }
        let chunks = wire.into_bytes();
        let frames = vec![
            Ok(chunks[..23].to_vec().into()),
            Ok(chunks[23..].to_vec().into()),
        ];
        Box::pin(async move {
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::from([("content-type".into(), "text/event-stream".into())]),
                body: Box::pin(futures_util::stream::iter(frames)),
            })
        })
    }
}

fn request(id: &str) -> Request {
    Request::prompt(
        OpenAi::from_env().api_key("fixture").model(id),
        "client text",
    )
}

#[test]
fn native_responses_preserve_client_input_and_deliver_fragmented_events() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let catalog = scope.catalog(&[], &["remote"], |r| send(&r)).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let route = Language {
        catalog: &catalog,
        choice: choice(),
        policies: settings.policies(),
        native_provider: "openai",
    };
    let proxy = Arc::new(Proxy::default());
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let client = client(proxy.clone()).unwrap();
            let text = route
                .text(&client, |resolved| {
                    assert_eq!(resolved.request["body"]["instructions"], "unapproved");
                    Some(request(resolved.model["modelID"].as_str().unwrap()))
                })
                .await
                .unwrap();
            assert_eq!(text, "first second");
            let mut stream = route
                .stream(&client, |_| Some(request("gpt-4.1-mini")))
                .await
                .unwrap();
            let mut deltas = Vec::new();
            let mut complete = false;
            while let Some(item) = stream.next().await {
                match item.unwrap() {
                    sdk::StreamEvent::TextDelta(delta) => deltas.push(delta.text),
                    sdk::StreamEvent::Finish(_) => complete = true,
                    _ => {}
                }
            }
            assert!(complete);
            assert_eq!(deltas.concat(), "first second");
            drop(stream);
            client.close().await;
        });
    let sent = proxy.bodies.lock().unwrap();
    assert_eq!(sent.len(), 2);
    for body in &*sent {
        assert_eq!(body["model"], "gpt-4.1-mini");
        let json = body.to_string();
        assert!(json.contains("client text"));
        assert!(!json.contains("unapproved"));
        assert!(!json.contains("metadata only"));
    }
}

struct Delayed {
    proxy: Proxy,
    sent: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl sdk::Transport for Delayed {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            self.sent.notify_one();
            self.release.notified().await;
            sdk::Transport::send(&self.proxy, request).await
        })
    }
}

#[test]
fn invalidation_discards_late_text_and_closes_checked_streams() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let proxy = Arc::new(Delayed {
        proxy: Proxy::default(),
        sent: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let client_for_stream = client(Arc::new(Proxy::default())).unwrap();
            let client = client(proxy.clone()).unwrap();
            let scope = location(&api);
            let catalog = scope.catalog(&[], &["remote"], |r| send(&r)).unwrap();
            let route = Language {
                catalog: &catalog,
                choice: choice(),
                policies: settings.policies(),
                native_provider: "openai",
            };
            let (text, ()) = futures_util::future::join(
                route.text(&client, |_| Some(request("gpt-4.1-mini"))),
                async {
                    proxy.sent.notified().await;
                    scope.invalidate();
                    proxy.release.notify_one();
                },
            )
            .await;
            assert_eq!(text, Err(Error::Unavailable));
            client.close().await;

            let scope = location(&api);
            let catalog = scope.catalog(&[], &["remote"], |r| send(&r)).unwrap();
            let route = Language {
                catalog: &catalog,
                choice: choice(),
                policies: settings.policies(),
                native_provider: "openai",
            };
            let mut stream = route
                .checked_stream(&client_for_stream, |_| Some(request("gpt-4.1-mini")))
                .await
                .unwrap();
            loop {
                if let sdk::StreamEvent::TextDelta(delta) = stream.next().await.unwrap().unwrap() {
                    assert_eq!(delta.text, "first ");
                    break;
                }
            }
            api.invalidate_locations();
            assert!(matches!(stream.next().await, Err(Error::Unavailable)));
            assert!(stream.next().await.unwrap().is_none());
            client_for_stream.close().await;
        });
}

#[test]
fn application_approval_cannot_retarget_the_selected_native_model_or_revive_a_stale_scope() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let catalog = scope.catalog(&[], &["remote"], |r| send(&r)).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let mut route = Language {
        catalog: &catalog,
        choice: choice(),
        policies: settings.policies(),
        native_provider: "openai",
    };
    assert!(matches!(route.prepare(|_| None), Err(Error::Declined)));
    assert!(matches!(
        route.prepare(|_| Some(request("wrong"))),
        Err(Error::Route)
    ));
    route.native_provider = "other";
    assert!(matches!(
        route.prepare(|_| Some(request("gpt-4.1-mini"))),
        Err(Error::Route)
    ));
    route.native_provider = "openai";
    assert!(matches!(
        route.prepare(|_| {
            scope.invalidate();
            Some(request("gpt-4.1-mini"))
        }),
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        route.prepare(|_| panic!()),
        Err(Error::Unavailable)
    ));
}
