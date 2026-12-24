#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::api::{
    Api, Response,
    rpc::{Call, Reply},
};
use serde_json::json;

#[test]
fn invoke_keeps_location_out_of_the_input_and_separates_http_and_method_failures() {
    let schema = json!({"paths":{"/api/rpc/{rpcID}/{method}":{"post":{"operationId":"rpc.call"}}}});
    let api = Api::discover(&schema).unwrap();
    let call = Call {
        id: "notes",
        method: "lookup",
        directory: Some("/work & files"),
    };
    let input = json!({"name":"a"});
    let reply = call
        .invoke(&api, &input, |request| {
            assert_eq!(
                request.query,
                [("location[directory]".to_owned(), "/work & files".to_owned())]
            );
            assert_eq!(request.body.unwrap(), json!({"input":input}));
            let route = api.route(request.method, &request.path)?;
            assert_eq!(route.ids["rpcID"], "notes");
            assert_eq!(route.ids["method"], "lookup");
            Ok(Response {
                status: 200,
                body: Some(json!({"output":{}})),
            })
        })
        .unwrap();
    assert!(matches!(reply,Reply::Output(value) if value == json!({})));
    let scalar = call
        .invoke(&api, &json!(false), |request| {
            assert_eq!(request.body.unwrap(), json!({"input":false}));
            Ok(Response {
                status: 200,
                body: Some(json!({"output":17})),
            })
        })
        .unwrap();
    assert!(matches!(scalar,Reply::Output(value) if value == 17));
    let declared = Reply::decode(Response {
        status: 400,
        body: Some(json!({"_tag":"RpcError","type":"missing","message":"not available","data":3})),
    });
    assert!(matches!(declared, Ok(Reply::Declared {kind,data,..}) if kind=="missing" && data==3));
    let no_input = call.prepare_optional(&api, None).unwrap();
    assert_eq!(no_input.body, Some(json!({})));
    assert_eq!(
        call.prepare(&api, &json!(null)).unwrap().body,
        Some(json!({"input":null}))
    );
    let success = |body| Reply::decode(Response { status: 200, body });
    assert!(matches!(success(Some(json!({}))), Ok(Reply::Void)));
    assert!(matches!(success(Some(json!({"output":null}))), Ok(Reply::Output(v)) if v.is_null()));
    for missing in [None, Some(json!({"unexpected":1})), Some(json!(null))] {
        assert!(success(missing).is_err());
    }
    let unauthorized = Response {
        status: 401,
        body: Some(json!({"_tag":"RpcError"})),
    };
    assert!(matches!(
        Reply::decode(unauthorized),
        Ok(Reply::Rejected(_))
    ));
}

#[cfg(all(feature = "sessions", feature = "relay", unix))]
#[path = "support/opencode.rs"]
mod support;

#[cfg(all(feature = "sessions", feature = "relay", unix))]
mod process {
    use super::{
        Call, Reply, json,
        support::{limits, node, runtime},
    };
    use canonic_agent_kit::{
        opencode::api::events::Event,
        plugin::{EventDelivery, Host, Plugin, Reload},
    };
    use std::{
        num::NonZeroU32,
        path::Path,
        sync::{Arc, Mutex},
    };

    async fn open(
        home: &Path,
        reserved: bool,
    ) -> Result<Plugin, canonic_agent_kit::sessions::Error> {
        scoped(home, "/work", json!({"reserved":reserved})).await
    }

    async fn scoped(
        home: &Path,
        directory: &str,
        options: serde_json::Value,
    ) -> Result<Plugin, canonic_agent_kit::sessions::Error> {
        Plugin::open(
            node(home),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-rpc.mjs"),
            "rpc-test",
            options,
            json!({"directory":directory}),
            limits(),
        )
        .await
    }

    #[test]
    fn reload_retains_the_last_good_process_and_reports_retirement_separately() {
        runtime().block_on(async {
            let temp = tempfile::tempdir().expect("home");
            let home = temp.path();
            let mut live = scoped(home, "/work", json!({"failClose":true}))
                .await
                .expect("initial");
            let first = live.generation();
            assert!(open(home, true).await.is_err());
            let wrong = scoped(home, "/other", json!({}))
                .await
                .expect("other directory");
            assert!(matches!(
                live.reload(&first, wrong, |_| panic!("foreign")).await,
                Reload::Retained(Ok(()))
            ));
            let failed = open(home, false).await.expect("candidate");
            assert!(matches!(
                live.reload(&first, failed, |_| false).await,
                Reload::Retained(Ok(()))
            ));
            assert!(live.current(&first));
            let call = Call {
                id: "notes",
                method: "lookup",
                directory: Some("/work"),
            };
            live.rpc(&call, json!({"name":"before"}), |_| true)
                .await
                .expect("old process");
            let next = open(home, false).await.expect("next");
            let second = next.generation();
            let retired = live
                .reload(&first, next, |candidate| {
                    candidate.rpc_methods()["notes"].is_array()
                })
                .await;
            assert!(matches!(retired, Reload::Replaced(Err(_))));
            assert!(live.current(&second));
            assert!(!live.current(&first));
            let stale = open(home, false).await.expect("stale");
            assert!(matches!(
                live.reload(&first, stale, |_| panic!("stale")).await,
                Reload::Retained(Ok(()))
            ));
            let result = live
                .rpc(&call, json!({"name":"after"}), |_| true)
                .await
                .expect("new process");
            assert!(matches!(Reply::decode(result), Ok(Reply::Output(v)) if v["name"]=="after:2"));
            live.close().await.expect("cooperative close");
        });
    }

    #[test]
    fn private_plugin_transforms_inputs_emits_events_and_disposes_its_contract() {
        runtime().block_on(async {
            let temp = tempfile::tempdir().unwrap();
            assert!(open(temp.path(), true).await.is_err());
            let mut plugin = open(temp.path(),false).await.unwrap();
            let mut call = Call { id:"notes", method:"lookup", directory: Some("/other") };
            assert!(plugin.rpc(&call,json!({}), |_| panic!("foreign location")).await.is_err());
            call.directory = Some("/work");
            assert!(plugin.rpc(&call,json!({"name":"x"}), |_| false).await.is_err());
            let setup = plugin.take_events();
            assert_eq!(setup.len(),1);
            assert_eq!(setup[0]["data"]["name"],"setup");
            let response = plugin.rpc(&call,json!({"name":"first"}), |_| true).await.unwrap();
            assert!(matches!(Reply::decode(response), Ok(Reply::Output(value)) if value["name"]=="first:2"));
            let mut events = plugin.take_events();
            assert_eq!(events.len(),1);
            let event = Event::parse(events.pop().unwrap()).unwrap();
            assert_eq!(event.directory(),Some("/work"));
            assert_eq!(event.kind(),"rpc.notes.edited");
            assert_eq!(event.raw()["data"],json!({"name":"first"}));
            call.method = "echo";
            let reply = plugin.rpc(&call,json!({"name":"test"}), |_| true).await.unwrap();
            assert!(matches!(Reply::decode(reply), Ok(Reply::Output(value)) if value["name"]=="TEST"));
            call.method = "dispose";
            plugin.rpc(&call,json!({}), |_| true).await.unwrap();
            assert_eq!(plugin.rpc_methods(),&json!({}));
            assert!(plugin.rpc(&call,json!({}), |_| panic!("disposed")).await.is_err());
            plugin.close().await.unwrap();
        });
    }

    fn routes(shared: Arc<Mutex<Option<Plugin>>>) -> Host {
        let mut host = Host::default();
        host.events(NonZeroU32::MIN);
        let destination = Arc::clone(&shared);
        host.rpc_method_optional("notes", "flush", move |directory, input| {
            let destination = Arc::clone(&destination);
            async move {
                let mut peer = destination.lock().expect("writer").take().expect("idle");
                let call = Call {
                    id: "notes",
                    method: "flush",
                    directory: Some(&directory),
                };
                let response = peer
                    .rpc_optional_with(&call, input, |v| v.is_none(), None)
                    .await;
                *destination.lock().expect("writer") = Some(peer);
                Ok(response?.expect("completed"))
            }
        })
        .expect("flush route");
        host.rpc_method("notes", "lookup", move |directory, input| {
            let shared = Arc::clone(&shared);
            async move {
                let mut peer = shared.lock().expect("writer").take().expect("idle");
                let call = Call {
                    id: "notes",
                    method: "lookup",
                    directory: Some(&directory),
                };
                let result = peer
                    .rpc(&call, input, |value| value["name"] != "blocked")
                    .await;
                *shared.lock().expect("writer") = Some(peer);
                result
            }
        })
        .expect("route");
        assert!(
            host.rpc_method("notes", "lookup", |_, _| async { panic!("duplicate") })
                .is_err()
        );
        host
    }

    #[test]
    fn independent_plugins_exchange_only_routed_calls_and_reviewed_events() {
        runtime().block_on(async {
            let temp = tempfile::tempdir().expect("home");
            let mut source = open(temp.path(), false).await.expect("writer");
            assert_eq!(source.take_events().len(), 1);
            let writer = Arc::new(Mutex::new(Some(source)));
            let host = routes(Arc::clone(&writer));
            let mut reader = Plugin::open_with(
                node(temp.path()),
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-reader.mjs"),
                "reader",
                json!({}),
                json!({"directory":"/work"}),
                limits(),
                host,
            )
            .await
            .expect("reader");
            let flush = reader
                .hook("session.context", json!({"method":"flush"}))
                .await
                .unwrap();
            assert_eq!(flush["flushed"].as_bool(), Some(true));
            let refused = reader
                .hook("session.context", json!({"method":"flush","input":null}))
                .await
                .unwrap();
            assert_eq!(refused["error"]["type"], "rpc.unavailable");
            for (method, name, expected) in [
                ("dispose", "x", "rpc.method_not_found"),
                ("lookup", "blocked", "rpc.unavailable"),
                ("lookup", "exception", "rpc.internal"),
                ("lookup", "absent", "missing"),
            ] {
                let reply = reader
                    .hook(
                        "session.context",
                        json!({"method":method,"input":{"name":name}}),
                    )
                    .await
                    .expect("hook");
                assert_eq!(reply["error"]["type"], expected);
                assert!(!reply.to_string().contains("private plugin details"));
                if expected == "missing" {
                    assert_eq!(reply["error"]["data"]["name"], "absent");
                }
            }
            let result = reader
                .hook(
                    "session.context",
                    json!({"method":"lookup","input":{"name":"read"}}),
                )
                .await
                .expect("lookup");
            assert_eq!(result["result"]["name"], "read:2");
            assert_eq!(result["received"], json!([]));
            let mut source = writer.lock().expect("writer").take().expect("available");
            let mut events = source.take_events();
            assert_eq!(events.len(), 1);
            let event = Event::parse(events.pop().expect("event")).expect("envelope");
            let mut other = event.raw().clone();
            other["location"]["directory"] = json!("/other");
            let foreign = Event::parse(other).expect("other directory");
            assert!(
                reader
                    .rpc_event(&foreign, |_| panic!("foreign"))
                    .await
                    .is_err()
            );
            assert!(reader.rpc_event(&event, |_| false).await.is_err());
            assert_eq!(
                reader
                    .rpc_event(&event, |value| value["type"] == "rpc.notes.edited")
                    .await
                    .expect("event"),
                EventDelivery::Queued(1)
            );
            assert_eq!(reader.take_events(), [] as [serde_json::Value; 0]);
            let result = reader
                .hook("session.context", json!({"stop":true}))
                .await
                .expect("stop");
            assert_eq!(result["received"], json!(["read"]));
            assert_eq!(
                reader
                    .rpc_event(&event, |_| true)
                    .await
                    .expect("unobserved"),
                EventDelivery::Queued(0)
            );
            reader.close().await.expect("reader closed");
            source.close().await.expect("source closed");
        });
    }

    #[test]
    fn bad_inputs_outputs_and_events_never_leak_exceptions_or_end_the_plugin() {
        runtime().block_on(async {
            let temp = tempfile::tempdir().unwrap();
            let mut plugin = open(temp.path(), false).await.unwrap();
            let call = Call {
                id: "notes",
                method: "lookup",
                directory: None,
            };
            assert_eq!(plugin.take_events().len(), 1);
            for (input, expected) in [
                (json!({}), "rpc.invalid_input"),
                (json!({"name":"bad"}), "rpc.invalid_output"),
                (json!({"name":"wrong"}), "rpc.invalid_output"),
                (json!({"name":"other"}), "rpc.internal"),
                (json!({"name":"exception"}), "rpc.internal"),
                (json!({"name":"invalid-event"}), "rpc.internal"),
            ] {
                let response = plugin.rpc(&call, input, |_| true).await.unwrap();
                let Reply::Framework(response) = Reply::decode(response).unwrap() else {
                    panic!()
                };
                let body = response.body.unwrap();
                assert_eq!(body["type"], expected);
                assert!(!body.to_string().contains("private plugin details"));
            }
            let response = plugin
                .rpc(&call, json!({"name":"absent"}), |_| true)
                .await
                .unwrap();
            let Reply::Declared { kind, data, .. } = Reply::decode(response).unwrap() else {
                panic!()
            };
            assert_eq!(kind, "missing");
            assert_eq!(data["name"], "absent");
            assert_eq!(plugin.take_events(), [] as [serde_json::Value; 0]);
            plugin.close().await.unwrap();
        });
    }
}
