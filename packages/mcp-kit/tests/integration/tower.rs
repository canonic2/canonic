//! Exercise the Tower service as a host would, without opening a socket.
use crate::fixture::{self, WAIT};
use ::http::Request;
use canonic_mcp_kit::{
    ModernOptions, ServerInfo, SubscriptionOptions, ToolResult,
    http::{
        BearerToken, EndpointPolicy, Grant, HttpAuthorization, HttpOptions, Rejection,
        ResourceOptions, ResourceServer, TokenVerifier,
        tower::{AsyncHandler, Body, McpService},
    },
    modern, rpc,
    stdio::{Options, Outcome},
    subscription::SUBSCRIPTION_KEY,
};
use http_body::Body as _;
use serde_json::{Value, json};
use std::{
    future::poll_fn,
    pin::Pin,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    runtime::{Builder, Handle},
    sync::Notify,
};
use tower_service::Service;

fn run(test: impl Future<Output = ()>) {
    Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime")
        .block_on(async {
            tokio::time::timeout(WAIT, test)
                .await
                .expect("service timed out");
        });
}

fn options() -> Options {
    let mut options = Options::default();
    options.session.modern = Some(ModernOptions::new(ServerInfo::new("acme", "1")));
    options
}

fn request(method: &str, mut params: Value) -> Request<String> {
    params["_meta"][modern::VERSION_KEY] = json!(modern::PROTOCOL_VERSION);
    params["_meta"][modern::CAPABILITIES_KEY] = json!({});
    let mut request = Request::post("/mcp")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", modern::PROTOCOL_VERSION)
        .header("Mcp-Method", method);
    if method == "tools/call" {
        request = request.header("Mcp-Name", "acme_echo");
    }
    request
        .body(rpc::request(json!(7), method, params).to_string())
        .expect("request")
}

fn call(message: &str, stream: bool) -> Request<String> {
    let mut params = json!({"name":"acme_echo","arguments":{"message":message}});
    if stream {
        params["_meta"]["progressToken"] = json!("updates");
    }
    request("tools/call", params)
}

async fn frame(body: &mut Body) -> Value {
    let bytes = poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx))
        .await
        .expect("frame")
        .expect("infallible")
        .into_data()
        .expect("data");
    let data = bytes
        .strip_prefix(b"event: message\ndata: ")
        .unwrap_or(&bytes);
    serde_json::from_slice(data).expect("JSON-RPC message")
}

struct Signal(Arc<Notify>);
impl Drop for Signal {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

#[test]
fn progress_drop_and_backpressure_use_the_normal_scheduler() {
    run(async {
        let stopped = Arc::new(Notify::new());
        let signal = stopped.clone();
        let handler = AsyncHandler::new(
            Handle::current(),
            ServerInfo::new("acme", "1"),
            async move |req, ctx| {
                tokio::task::yield_now().await;
                if fixture::arguments(&req)["message"] != "json" {
                    let _signal = Signal(signal.clone());
                    assert!(ctx.progress(1.0, Some(2.0), None));
                    if fixture::arguments(&req)["message"] == "wait" {
                        std::future::pending::<()>().await;
                    }
                }
                Outcome::Tool(ToolResult::success(vec![]))
            },
        );
        let config = options();
        let http = HttpOptions {
            max_connections: 1,
            ..HttpOptions::default()
        };
        let (mut service, server) = McpService::start(
            Arc::new(handler),
            fixture::catalog(),
            http,
            config,
            EndpointPolicy::default(),
        )
        .expect("service");
        let mut response = service.call(call("wait", true)).await.expect("response");
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        assert_eq!(
            frame(response.body_mut()).await["params"]["progressToken"],
            "updates"
        );
        assert_eq!(
            service
                .call(call("json", false))
                .await
                .expect("overloaded")
                .status(),
            503
        );
        drop(response);
        stopped.notified().await;
        let mut response = service.call(call("json", false)).await.expect("response");
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "application/json");
        assert_eq!(frame(response.body_mut()).await["id"], 7);
        assert!(response.body().is_end_stream());
        let mut response = service
            .call(call("progress", true))
            .await
            .expect("response");
        assert_eq!(
            frame(response.body_mut()).await["method"],
            "notifications/progress"
        );
        assert_eq!(
            frame(response.body_mut()).await["result"]["resultType"],
            "complete"
        );
        assert!(response.body().is_end_stream());
        server.shutdown().await.expect("clean shutdown");
    });
}

#[test]
fn deadline_interrupts_an_async_worker_after_progress() {
    run(async {
        let handler = AsyncHandler::new(
            Handle::current(),
            ServerInfo::new("acme", "1"),
            async |_, context| {
                assert!(context.progress(1.0, None, None));
                std::future::pending::<Outcome>().await
            },
        );
        let mut config = options();
        config.timeout = Duration::from_millis(800);
        let (mut service, server) = McpService::start(
            Arc::new(handler),
            fixture::catalog(),
            HttpOptions::default(),
            config,
            EndpointPolicy::default(),
        )
        .expect("service");
        let mut response = service.call(call("wait", true)).await.expect("response");
        assert_eq!(
            frame(response.body_mut()).await["method"],
            "notifications/progress"
        );
        assert_eq!(
            frame(response.body_mut()).await["error"]["code"],
            rpc::DEADLINE_EXCEEDED
        );
        assert!(response.body().is_end_stream());
        server.shutdown().await.expect("clean shutdown");
    });
}

struct Brief;
impl TokenVerifier for Brief {
    fn verify(&self, _: BearerToken<'_>, resource: &str) -> Result<Grant, Rejection> {
        Ok(Grant::new(vec![resource.to_owned()])
            .with_subject("alice")
            .with_expiry(SystemTime::now() + Duration::from_millis(500)))
    }
}

#[test]
fn verified_scopes_govern_calls_and_extension_notifications() {
    use canonic_mcp_kit::http::{Operation, ScopePolicy};
    struct Write;
    impl ScopePolicy for Write {
        fn required(&self, _: &Operation<'_>) -> Vec<String> {
            vec!["acme:write".into()]
        }
    }
    run(async {
        let resource = ResourceServer::new(ResourceOptions::new(
            "https://acme.example/mcp",
            vec!["https://login.example".into()],
        ))
        .expect("resource");
        let http = HttpOptions {
            authorization: Some(
                HttpAuthorization::new(resource, Arc::new(Brief)).with_policy(Arc::new(Write)),
            ),
            ..HttpOptions::default()
        };
        let mut config = options();
        config.session.extension_notifications = vec!["notifications/acme/changed".into()];
        let handler = fixture::Script::new(|_, _| panic!("scope must refuse dispatch"));
        let (mut service, server) = McpService::start(
            Arc::new(handler),
            fixture::catalog(),
            http,
            config,
            EndpointPolicy::default(),
        )
        .expect("service");
        let notification = Request::post("/mcp")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(
                rpc::notification(
                    "notifications/acme/changed",
                    json!({"_meta":{modern::VERSION_KEY:modern::PROTOCOL_VERSION}}),
                )
                .to_string(),
            )
            .expect("notification");
        for mut message in [call("json", false), notification] {
            message
                .headers_mut()
                .insert("authorization", "Bearer brief".parse().expect("token"));
            assert_eq!(service.call(message).await.expect("response").status(), 403);
        }
        server.shutdown().await.expect("shutdown");
    });
}

#[test]
fn a_slow_body_cannot_outlive_read_or_authorization_limits() {
    struct Upload {
        payload: Option<bytes::Bytes>,
        wait: Duration,
        timer: Option<Pin<Box<tokio::time::Sleep>>>,
    }
    impl http_body::Body for Upload {
        type Data = bytes::Bytes;
        type Error = std::convert::Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
            let wait = self.wait;
            let sleep = self
                .timer
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(wait)));
            std::task::ready!(sleep.as_mut().poll(cx));
            std::task::Poll::Ready(
                self.payload
                    .take()
                    .map(|body| Ok(http_body::Frame::data(body))),
            )
        }
    }
    run(async {
        let resource = ResourceServer::new(ResourceOptions::new(
            "https://acme.example/mcp",
            vec!["https://login.example".into()],
        ))
        .expect("resource");
        let http = HttpOptions {
            read_timeout: Duration::from_secs(2),
            authorization: Some(HttpAuthorization::new(resource, Arc::new(Brief))),
            ..HttpOptions::default()
        };
        let handler = fixture::Script::new(|_, _| panic!("expired upload must not dispatch"));
        let (mut service, server) = McpService::start(
            Arc::new(handler),
            fixture::catalog(),
            http,
            options(),
            EndpointPolicy::default(),
        )
        .expect("service");
        for (wait, status) in [(Duration::from_millis(600), 401), (WAIT, 408)] {
            let mut message = call("json", false).map(|body| Upload {
                payload: Some(body.into()),
                wait,
                timer: None,
            });
            message
                .headers_mut()
                .insert("authorization", "Bearer brief".parse().expect("token"));
            assert_eq!(
                service.call(message).await.expect("response").status(),
                status
            );
        }
        server.shutdown().await.expect("shutdown");
    });
}

#[test]
fn listen_ends_with_the_bearer_grant() {
    run(async {
        let resource = ResourceServer::new(ResourceOptions::new(
            "https://acme.example/mcp",
            vec!["https://login.example".into()],
        ))
        .expect("resource");
        let http = HttpOptions {
            authorization: Some(HttpAuthorization::new(resource, Arc::new(Brief))),
            ..HttpOptions::default()
        };
        let mut config = options();
        config.session.subscriptions = Some(SubscriptionOptions::default());
        let handler = fixture::Script::new(|_, _| panic!("listen bypasses tool dispatch"));
        let (mut service, server) = McpService::start(
            Arc::new(handler),
            fixture::catalog(),
            http,
            config,
            EndpointPolicy::default(),
        )
        .expect("service");
        let mut listen = request(
            "subscriptions/listen",
            json!({"notifications":{"toolsListChanged":true}}),
        );
        assert_eq!(
            service
                .call(listen.clone())
                .await
                .expect("refused")
                .status(),
            401
        );
        listen
            .headers_mut()
            .insert("authorization", "Bearer brief".parse().expect("token"));
        let mut response = service.call(listen).await.expect("stream");
        assert_eq!(
            frame(response.body_mut()).await["method"],
            "notifications/subscriptions/acknowledged"
        );
        let ended = frame(response.body_mut()).await;
        assert_eq!(ended["id"], 7);
        assert_eq!(ended["result"]["resultType"], "complete");
        assert_eq!(ended["result"]["_meta"][SUBSCRIPTION_KEY], 7);
        assert!(response.body().is_end_stream());
        server.shutdown().await.expect("shutdown");
    });
}
