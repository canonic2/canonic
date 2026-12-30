use super::sdk;
use super::{
    Api, Delayed, Error, Language, Proxy, Settings, choice, client, location, request, schema, send,
};
use canonic_agent_kit::opencode::{
    ai::Connection,
    models::{Binding, Selection},
};
use futures_util::future::join;
use futures_util::{StreamExt as _, future::BoxFuture, stream};
use std::sync::Arc;
use tokio::sync::Notify;

struct Interrupted(Arc<Notify>);

impl sdk::Transport for Interrupted {
    fn send(
        &self,
        _: sdk::HttpRequest,
    ) -> BoxFuture<'_, Result<sdk::HttpResponse, sdk::TransportError>> {
        let blocked = self.0.clone();
        let start = concat!(
            r#"data: {"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"answer","role":"assistant","status":"in_progress","content":[]}}"#,
            "\n\n",
            r#"data: {"type":"response.output_text.delta","output_index":0,"item_id":"answer","content_index":0,"delta":"partial"}"#,
            "\n\n"
        );
        Box::pin(async move {
            let body = stream::iter([Ok(start.as_bytes().to_vec().into())]).chain(stream::poll_fn(
                move |_| {
                    blocked.notify_one();
                    std::task::Poll::Pending
                },
            ));
            Ok(sdk::HttpResponse {
                status: 200,
                headers: [("content-type".into(), "text/event-stream".into())].into(),
                body: Box::pin(body),
            })
        })
    }
}

#[test]
fn revoke_wakes_a_stream_without_another_network_event() {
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
    let blocked = Arc::new(Notify::new());
    let transport = Arc::new(Interrupted(blocked.clone()));
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let account = Connection::new(client(transport).unwrap(), &route);
            let revoke = account.revocation();
            let read = async {
                let mut stream = account
                    .stream(&route, |_| Some(request("gpt-4.1-mini")))
                    .await
                    .unwrap();
                loop {
                    match stream.next().await {
                        Ok(Some(_)) => {}
                        Err(Error::Unavailable) => break,
                        _ => panic!("stream ended before cancellation"),
                    }
                }
                assert!(stream.next().await.unwrap().is_none());
            };
            let cancel = async {
                blocked.notified().await;
                revoke.revoke();
            };
            tokio::time::timeout(std::time::Duration::from_secs(5), join(read, cancel))
                .await
                .unwrap();
            account.close().await;
        });
}

#[test]
fn retired_connection_interrupts_a_pending_request_and_rejects_foreign_accounts() {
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
    let other = Language {
        choice: Selection {
            binding: Binding::Environment("TEAM_TOKEN"),
            ..choice()
        },
        catalog: &catalog,
        policies: settings.policies(),
        native_provider: "openai",
    };
    let pending = Arc::new(Delayed {
        proxy: Proxy::default(),
        sent: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let account = Connection::new(client(pending.clone()).unwrap(), &route);
            let revoke = account.revocation();
            assert_eq!(
                account.text(&other, |_| panic!("wrong account")).await,
                Err(Error::Route)
            );
            let blocked = account.text(&route, |_| Some(request("gpt-4.1-mini")));
            let cancel = async {
                pending.sent.notified().await;
                revoke.revoke();
            };
            let (result, ()) =
                tokio::time::timeout(std::time::Duration::from_secs(5), join(blocked, cancel))
                    .await
                    .unwrap();
            assert_eq!(result, Err(Error::Unavailable));
            assert!(pending.proxy.bodies.lock().unwrap().is_empty());
            assert_eq!(
                account.text(&route, |_| panic!("retired")).await,
                Err(Error::Unavailable)
            );
            account.close().await;
            let replacement = Connection::new(client(Arc::new(Proxy::default())).unwrap(), &route);
            revoke.revoke();
            let mut stream = replacement
                .stream(&route, |_| Some(request("gpt-4.1-mini")))
                .await
                .unwrap();
            assert!(stream.next().await.unwrap().is_some());
            replacement.close().await;
            assert!(matches!(stream.next().await, Err(Error::Unavailable)));
            assert!(stream.next().await.unwrap().is_none());
        });
}

#[test]
fn revocation_during_review_prevents_dispatch_and_a_dropped_owner_ends_detached_streams() {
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
    let capture = Arc::new(Proxy::default());
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let account = Connection::new(client(capture.clone()).unwrap(), &route);
            let guard = account.revocation();
            let result = account
                .text(&route, |_| {
                    guard.revoke();
                    Some(request("gpt-4.1-mini"))
                })
                .await;
            assert_eq!(result, Err(Error::Unavailable));
            assert!(capture.bodies.lock().unwrap().is_empty());
            account.close().await;
            let mut stream = {
                let owner = Connection::new(client(capture.clone()).unwrap(), &route);
                owner
                    .stream(&route, |_| Some(request("gpt-4.1-mini")))
                    .await
                    .unwrap()
            };
            assert!(matches!(stream.next().await, Err(Error::Unavailable)));
        });
}
