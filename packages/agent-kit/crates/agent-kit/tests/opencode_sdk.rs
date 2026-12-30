#![cfg(all(unix, feature = "opencode", feature = "sessions"))]
use canonic_agent_kit::{
    opencode::sdk::{Headers, Host, Input, Mode, Modules, Output, Poll, Runtime, Target, Ticket},
    sessions::Limits,
};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[cfg(target_os = "macos")]
#[path = "opencode_sdk/live.rs"]
mod live;
#[cfg(target_os = "macos")]
use live::{Scenario, isolated};
#[path = "opencode_sdk/tools.rs"]
mod tools;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

fn limits() -> Limits {
    Limits {
        timeout: Some(Duration::from_secs(20)),
        ..Limits::default()
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn node(root: &Path) -> Command {
    let path = std::env::var_os("PATH").expect("test PATH");
    let exe = std::env::split_paths(&path)
        .map(|dir| dir.join("node"))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("Node is required for the executable SDK fixture");
    let mut cmd = Command::new(exe);
    cmd.current_dir(root).env_clear().env("HOME", root);
    cmd
}
async fn open(root: &Path) -> Host {
    let entry = fixture("opencode-sdk.mjs");
    Host::open(
        node(root),
        &entry,
        Mode::Embedded { plugins: &[&entry] },
        2,
        limits(),
    )
    .await
    .expect("SDK")
}

async fn result(client: &mut Host, request: &Ticket) -> Poll {
    let outcome = client.poll(request, 5000).await.expect("valid poll");
    #[cfg(target_os = "macos")]
    live::observe(request, &outcome);
    outcome
}

#[test]
fn embedded_options_preserve_host_settings_and_reserve_the_plugin_list() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let entry = fixture("opencode-sdk.mjs");
        let plugins = [entry.as_path()];
        let fetch = fixture("opencode-offline.mjs");
        let invalid = [
            json!(null),
            json!({"plugins":["module"]}),
            json!({"fetch":"module"}),
            json!({"instances":"module"}),
            json!({"workspaceProviders":"module"}),
        ];
        let launch = |options| {
            Host::open(
                node(root.path()),
                &entry,
                Mode::EmbeddedWithOptions {
                    plugins: &plugins,
                    options,
                    transport: Some(&fetch),
                },
                1,
                limits(),
            )
        };
        for bad in &invalid {
            assert!(matches!(
                launch(bad).await,
                Err(canonic_agent_kit::sessions::Error::Configuration)
            ));
        }
        let options = json!({"database":{"path":"profile.db"},"flag":false});
        let mut client = launch(&options).await.unwrap();
        let ticket = client
            .start(
                Target::Native("session.settings"),
                Input::Omitted,
                &Headers::new(),
            )
            .await
            .unwrap();
        assert!(
            result(&mut client, &ticket).await
                == Poll::Complete(Output::Json(
                    json!({"plugins":["reviewed"],"path":"profile.db","enabled":false,"status":403})
                ))
        );
        client.close().await.unwrap();
    });
}

#[test]
fn instance_selection_belongs_to_the_application_and_requires_a_local_host() {
    use canonic_agent_kit::sessions::Error;
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let entry = fixture("opencode-sdk.mjs");
        let selector = fixture("opencode-instances.mjs");
        let modules = Modules {
            instances: Some(&selector),
            workspace_providers: None,
        };
        let local = Mode::Embedded { plugins: &[] };
        let launch = |mode, options| {
            Host::open_with(
                node(root.path()),
                Runtime::Promise(&entry),
                mode,
                options,
                1,
                limits(),
            )
        };
        let headers = Headers::new();
        let remote = Mode::Client {
            url: "https://example.invalid",
            headers: &headers,
        };
        assert!(matches!(
            launch(remote, modules).await,
            Err(Error::Configuration)
        ));
        let drivers = Modules {
            instances: None,
            workspace_providers: Some(&selector),
        };
        assert!(matches!(
            launch(local, drivers).await,
            Err(Error::Configuration)
        ));
        let relative = Modules {
            instances: Some(Path::new("relative.mjs")),
            ..modules
        };
        assert!(matches!(
            launch(local, relative).await,
            Err(Error::Configuration)
        ));
        let invalid = Modules {
            instances: Some(&entry),
            ..modules
        };
        assert!(launch(local, invalid).await.is_err());
        let mut host = launch(local, modules).await.unwrap();
        let reply = offline_call(&mut host, "session.instance", &json!({"id":"ses_a"})).await;
        assert!(reply == Output::Json(json!(["local-instance"])));
        assert_eq!(
            std::fs::read_to_string(root.path().join("instance-keys")).unwrap(),
            "ses_a\n"
        );
        host.close().await.unwrap();
    });
}

#[test]
fn events_remain_readable_while_prompts_and_other_requests_run() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut client = open(root.path()).await;
        let empty = Headers::new();
        let events = client
            .start(Target::Events(&["updated"]), Input::Omitted, &empty)
            .await
            .unwrap();
        assert_eq!(events.operation(), Some("event.subscribe"));
        assert!(
            result(&mut client, &events).await
                == Poll::Item(Output::Json(
                    json!({"type":"server.connected","types":["updated"]})
                ))
        );
        for _ in 0..3 {
            assert!(client.poll(&events, 0).await.unwrap() == Poll::Pending);
        }
        let update = json!({"type":"updated","text":"unchanged"});
        let prompt = client
            .start(
                Target::Native("session.prompt"),
                Input::Json(&update),
                &empty,
            )
            .await
            .unwrap();
        assert!(prompt.operation().is_none());
        assert!(
            client
                .start(Target::Native("session.create"), Input::Omitted, &empty)
                .await
                .is_err()
        );
        assert!(result(&mut client, &prompt).await == Poll::Complete(Output::Undefined));
        assert!(result(&mut client, &events).await == Poll::Item(Output::Json(update)));
        assert!(result(&mut client, &events).await == Poll::Complete(Output::Undefined));
        assert!(client.poll(&events, 0).await.is_err());
        client.close().await.unwrap();
    });
}

#[test]
fn promise_registration_preserves_location_and_rejects_relative_modules() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut client = open(root.path()).await;
        assert!(
            client
                .promise_plugin(Path::new("relative.mjs"))
                .await
                .is_err()
        );
        client
            .promise_plugin(&fixture("opencode-sdk.mjs"))
            .await
            .unwrap();
        let location = json!({"directory":root.path()});
        let reply = offline_call(&mut client, "plugin.list", &json!({"location":location})).await;
        assert!(reply == Output::Json(json!({"location":location,"data":["reviewed","reviewed"]})));
        client.close().await.unwrap();
    });
}

#[test]
fn approved_modules_survive_rejection_and_cancel_only_the_selected_handle() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut client = open(root.path()).await;
        client.plugin(&fixture("opencode-sdk.mjs")).await.unwrap();
        let empty = Headers::new();
        let pending = client
            .start(Target::Native("session.wait"), Input::Omitted, &empty)
            .await
            .unwrap();
        let failed = client
            .start(Target::Native("session.reject"), Input::Omitted, &empty)
            .await
            .unwrap();
        assert!(result(&mut client, &failed).await == Poll::Failed);
        let failure = client
            .start(Target::Native("session.reject"), Input::Omitted, &empty)
            .await
            .expect("start a distinct rejection");
        assert!(
            client
                .poll_with_failure(&failure, 0, Path::new("local.mjs"))
                .await
                .is_err()
        );
        let mapper = fixture("opencode-failure.mjs");
        let (state, detail) = client
            .poll_with_failure(&failure, 4000, &mapper)
            .await
            .expect("map rejection");
        assert!(state == Poll::Failed);
        assert_eq!(detail, Some(json!({"reason":"rejected"})));
        assert!(client.poll(&failure, 0).await.is_err());
        client.cancel(&pending).await.unwrap();
        assert!(client.cancel(&pending).await.is_err());
        let read = client
            .start(
                Target::Native("session.create"),
                Input::Json(&json!(null)),
                &empty,
            )
            .await
            .unwrap();
        assert!(
            result(&mut client, &read).await
                == Poll::Complete(Output::Json(json!({
                    "plugins":["reviewed","reviewed"],"cancelled":1,"input":null
                })))
        );
        let events = client
            .start(Target::Events(&[]), Input::Omitted, &empty)
            .await
            .unwrap();
        assert!(matches!(result(&mut client, &events).await, Poll::Item(_)));
        assert!(client.poll(&events, 0).await.unwrap() == Poll::Pending);
        let _waiting = client
            .start(Target::Native("session.wait"), Input::Omitted, &empty)
            .await
            .unwrap();
        client.close().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("closed")).unwrap(),
            "2"
        );
    });
}

#[test]
fn embedded_plugin_methods_are_available_without_exposing_function_members() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut host = open(root.path()).await;
        let methods = host
            .inspect(&[
                "plugin.list",
                "plugin.gui",
                "plugin.check",
                "plugin.update",
                "plugin.call",
                "plugin.bind",
                "plugin.internal",
            ])
            .await
            .unwrap();
        for name in ["plugin.list", "plugin.gui", "plugin.check", "plugin.update"] {
            assert_eq!(methods[name].as_deref(), Some(name));
        }
        assert!(methods["plugin.call"].is_none());
        assert!(methods["plugin.bind"].is_none());
        assert!(methods["plugin.internal"].is_none());
        let args = json!({"location":{"directory":"/example"}});
        let output = offline_call(&mut host, "plugin.list", &args).await;
        assert!(output == Output::Json(json!({"location":args["location"],"data":["reviewed"]})));
        host.close().await.unwrap();
    });
}

#[test]
fn sdk_methods_distinguish_bytes_false_null_and_absent_values() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut client = open(root.path()).await;
        let empty = Headers::new();
        for name in [
            "close",
            "constructor.prototype",
            "event.subscribe",
            "session.then",
            "session.__proto__.close",
        ] {
            assert!(
                client
                    .start(Target::Native(name), Input::Omitted, &empty)
                    .await
                    .is_err()
            );
        }
        let upload = client
            .start(
                Target::Native("session.read"),
                Input::Bytes {
                    object: &json!({}),
                    field: "bytes",
                    data: &[1, 0, 255],
                },
                &empty,
            )
            .await
            .unwrap();
        assert!(result(&mut client, &upload).await == Poll::Complete(Output::Bytes(vec![0, 255])));
        let items = client
            .start(Target::Native("session.items"), Input::Omitted, &empty)
            .await
            .unwrap();
        for value in [json!(false), json!(null), json!(0)] {
            assert!(result(&mut client, &items).await == Poll::Item(Output::Json(value)));
        }
        assert!(result(&mut client, &items).await == Poll::Complete(Output::Undefined));
        client.close().await.unwrap();
    });
}

#[test]
fn network_adapter_has_distinct_headers_rpc_locations_and_ticket_ownership() {
    runtime().block_on(async{
        let root=tempfile::tempdir().unwrap();
        let empty=Headers::new();
        let base=Headers::from([("authorization".into(),"fixture".into())]);
        let entry=fixture("opencode-sdk.mjs");
        let mode=Mode::Client{url:"https://example.com",headers:&base};
        let mut client=Host::open(node(root.path()),&entry,mode,2,limits()).await.unwrap();
        let mut other=open(root.path()).await;
        assert!(client.plugin(&entry).await.is_err());
        assert!(client.promise_plugin(&entry).await.is_err());
        let request_headers=Headers::from([("tenant".into(),"one".into())]);
        let create=client.start(Target::Native("session.create"),Input::Omitted,&request_headers).await.unwrap();
        assert!(other.poll(&create,0).await.is_err());
        assert!(other.cancel(&create).await.is_err());
        assert!(result(&mut client,&create).await==Poll::Complete(Output::Json(json!({
            "plugins":[],"cancelled":0,"base":"https://example.com","auth":"fixture","headers":{"tenant":"one"}
        }))));
        let location=json!({"directory":"/work"});
        let target=Target::Rpc{definition:&entry,method:"search",location:Some(&location)};
        let call=client.start(target,Input::Json(&json!(false)),&empty).await.unwrap();
        assert_eq!(call.operation(),Some("rpc.call"));
        assert!(result(&mut client,&call).await==Poll::Complete(Output::Json(json!({
            "input":false,"location":{"directory":"/work"},"id":"reviewed"
        }))));
        let event=Target::RpcEvents{definition:&entry,event:"updated"};
        assert!(client.start(event,Input::Omitted,&base).await.is_err());
        let subscribed=client.start(event,Input::Omitted,&empty).await.unwrap();
        assert!(subscribed.operation().is_none());
        assert!(result(&mut client,&subscribed).await==Poll::Item(Output::Json(json!({"name":"updated"}))));
        client.close().await.unwrap();
        other.close().await.unwrap();
    });
}

#[cfg(feature = "relay")]
#[test]
fn package_updates_recheck_the_scope_and_retire_all_bindings_on_dispatch() {
    use canonic_agent_kit::opencode::{
        api::remote::Package, config::Settings, sdk::directory::Directory,
    };
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut host = open(root.path()).await;
        let mut other = open(root.path()).await;
        let location =
            json!({"directory":"/p","project":{"id":"p","directory":"/p","canonical":"/p"}});
        let lookup = host.directories();
        let binding = lookup.bind("/p", location.clone()).unwrap();
        let row = json!({"source":{"type":"package","target":"fixture"}});
        let package = [Package {
            configured: "fixture",
            resolved: "verified",
        }];
        let headers = Headers::new();
        let settings = Settings::resolve([]).unwrap();
        let policies = settings.policies();
        let inventory = json!({"location":{"directory":"/p"},"data":[row]});
        assert!(
            binding
                .update_plugins(
                    &mut other,
                    &inventory,
                    &package,
                    policies,
                    |_| panic!(),
                    &headers
                )
                .await
                .is_err()
        );
        let invalid_flag = |value: serde_json::Value| {
            json!({"location":{"directory":"/p"},
            "data":[{"source":{"type":"package","target":"fixture","updating":value}}]})
        };
        for bad in [
            json!({"location":{"directory":"/q"},"data":[row]}),
            json!({"location":{"directory":"/p"},"data":[]}),
            json!({"location":{"directory":"/p"},"data":[row,row]}),
            json!({"location":{"directory":"/p"},"data":[row,{"id":"x"},{"id":"x"}]}),
            invalid_flag(json!("false")),
            invalid_flag(json!(true)),
        ] {
            assert!(
                binding
                    .update_plugins(&mut host, &bad, &package, policies, |_| panic!(), &headers)
                    .await
                    .is_err()
            );
        }
        assert!(
            binding
                .update_plugins(
                    &mut host,
                    &inventory,
                    &package,
                    policies,
                    |_| false,
                    &headers
                )
                .await
                .is_err()
        );
        let ticket = binding
            .update_plugins(
                &mut host,
                &inventory,
                &package,
                policies,
                |_| true,
                &headers,
            )
            .await
            .unwrap();
        assert!(lookup.bind("/p", location.clone()).is_err());
        assert!(
            binding
                .update_plugins(
                    &mut host,
                    &inventory,
                    &package,
                    policies,
                    |_| panic!(),
                    &headers
                )
                .await
                .is_err()
        );
        assert!(result(&mut host, &ticket).await == Poll::Complete(Output::Undefined));
        assert!(Directory::bind(&host, "/p", location).is_ok());
        host.close().await.unwrap();
        other.close().await.unwrap();
    });
}

#[test]
fn directory_calls_bind_location_host_and_shape_until_the_reply() {
    use canonic_agent_kit::opencode::sdk::directory::{Directory, Reply};

    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut host = open(root.path()).await;
        let mut other = open(root.path()).await;
        let info =
            json!({"directory":"/p", "project":{"id":"a","directory":"/p","canonical":"/p"}});
        assert!(Directory::bind(&host, "/other", info.clone()).is_err());
        let directory = Directory::bind(&host, "/p", info).unwrap();
        assert_eq!(directory.project()["id"], "a");
        let headers = Headers::new();
        assert!(
            directory
                .start(&mut other, "fs.list", Input::Omitted, &headers, Reply::Data)
                .await
                .is_err()
        );
        let conflict = json!({"location":null});
        assert!(
            directory
                .start(
                    &mut host,
                    "fs.list",
                    Input::Json(&conflict),
                    &headers,
                    Reply::Data
                )
                .await
                .is_err()
        );
        let ticket = directory
            .start(&mut host, "fs.list", Input::Omitted, &headers, Reply::Data)
            .await
            .unwrap();
        assert!(matches!(
            result(&mut host, &ticket).await,
            Poll::Complete(Output::Json(serde_json::Value::Null))
        ));
        for (fields, reply) in [
            (json!({"path":"wrong"}), Reply::Data),
            (json!({}), Reply::Bytes),
            (json!({}), Reply::Empty),
        ] {
            let ticket = directory
                .start(&mut host, "fs.list", Input::Json(&fields), &headers, reply)
                .await
                .unwrap();
            assert!(host.poll(&ticket, 5000).await.is_err());
        }
        let ticket = directory
            .start(
                &mut host,
                "session.wait",
                Input::Omitted,
                &headers,
                Reply::Empty,
            )
            .await
            .unwrap();
        directory.clone().invalidate();
        assert!(host.poll(&ticket, 0).await.is_err());
        host.cancel(&ticket).await.unwrap();
        assert!(
            directory
                .start(&mut host, "fs.list", Input::Omitted, &headers, Reply::Data)
                .await
                .is_err()
        );
        host.close().await.unwrap();
        other.close().await.unwrap();
    });
}

#[test]
fn repository_changes_invalidate_only_the_owning_host_even_on_reply_loss() {
    use canonic_agent_kit::opencode::sdk::directory::Change;
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut host = open(root.path()).await;
        let mut other = open(root.path()).await;
        let pending = host.directories();
        let info = json!({"directory":"/p","project":{"id":"p","directory":"/p","canonical":"/p"}});
        let scope = pending.bind("/p", info.clone()).unwrap();
        let headers = Headers::new();
        assert!(
            scope
                .change(&mut other, Change::Evict, &headers)
                .await
                .is_err()
        );
        assert!(
            scope
                .change(&mut host, Change::Initialize(" "), &headers)
                .await
                .is_err()
        );
        let init = scope
            .change(&mut host, Change::Initialize("git"), &headers)
            .await
            .unwrap();
        assert!(pending.bind("/p", info.clone()).is_err());
        assert!(result(&mut host, &init).await == Poll::Complete(Output::Undefined));
        assert!(
            scope
                .change(&mut host, Change::Evict, &headers)
                .await
                .is_err()
        );
        let fresh = host.directories();
        let directory = fresh.bind("/p", info.clone()).unwrap();
        let evict = directory
            .change(&mut host, Change::Evict, &headers)
            .await
            .unwrap();
        assert!(result(&mut host, &evict).await == Poll::Failed);
        assert!(fresh.bind("/p", info).is_err());
        host.close().await.unwrap();
        other.close().await.unwrap();
    });
}

#[test]
fn global_invalidation_retires_lookups_bindings_and_tickets_on_one_host() {
    use canonic_agent_kit::opencode::sdk::directory::Reply;
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mut host = open(root.path()).await;
        let other = open(root.path()).await;
        let before = host.directories();
        let record = |dir: &str| json!({"directory":dir, "project":{"id":"a","directory":dir,"canonical":dir}});
        let first = before.bind("/p",record("/p")).unwrap();
        let second = host.directories().bind("/q",record("/q")).unwrap();
        let headers = Headers::new();
        let ticket = first.start(&mut host, "fs.list", Input::Omitted, &headers, Reply::Data).await.unwrap();
        host.invalidate_directories();
        assert!(host.poll(&ticket, 100).await.is_err());
        host.cancel(&ticket).await.unwrap();
        assert!(second.start(&mut host, "fs.list", Input::Omitted, &headers, Reply::Data).await.is_err());
        assert!(before.bind("/r",record("/r")).is_err());
        let fresh = host.directories().bind("/p",record("/p")).unwrap();
        let ticket = fresh.start(&mut host, "fs.list", Input::Omitted, &headers, Reply::Data).await.unwrap();
        assert!(matches!(result(&mut host, &ticket).await, Poll::Complete(_)));
        let separate = other.directories();
        host.close().await.unwrap();
        assert!(separate.bind("/p",record("/p")).is_ok());
        other.close().await.unwrap();
        assert!(separate.bind("/p",record("/p")).is_err());
    });
}

#[test]
fn proxy_answers_are_private_to_the_call_and_expire_on_cancellation() {
    use canonic_agent_kit::opencode::sdk::directory::{Directory, Reply};
    use canonic_agent_kit::opencode::sdk::http::{Answer, Body, Delivery};

    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let module = fixture("opencode-sdk.mjs");
        let base = Headers::from([("x-profile".into(), "first".into())]);
        let mut host = Host::open(
            node(root.path()),
            &module,
            Mode::Proxy {
                url: "https://example.invalid",
                headers: &base,
            },
            2,
            limits(),
        )
        .await
        .unwrap();
        let mut other = open(root.path()).await;
        let extra = Headers::from([("x-turn".into(), "read".into())]);
        let ticket = host
            .start(
                Target::Native("session.transport"),
                Input::Json(&json!({"id":"one"})),
                &extra,
            )
            .await
            .unwrap();
        assert!(other.take_request(&ticket, 0).await.is_err());
        assert!(host.take_host_request(0).await.is_err());
        let request = host.take_request(&ticket, 5000).await.unwrap().unwrap();
        assert_eq!(request.url, "https://example.invalid/api/session/one");
        assert_eq!(request.method, "GET");
        assert_eq!(request.headers["x-profile"], "first");
        assert_eq!(request.headers["x-turn"], "read");
        assert!(request.body.is_none());
        assert!(host.take_request(&ticket, 0).await.unwrap().is_none());
        assert!(other.answer(&request, Answer::Fail).await.is_err());
        assert!(host.answer(&request, Answer::End).await.is_err());
        let headers = Headers::from([("content-type".into(), "application/json".into())]);
        let response = Answer::Respond {
            status: 200,
            headers: &headers,
            body: Body::Stream,
        };
        assert!(host.answer(&request, response).await.unwrap() == Delivery::Accepted);
        for frame in [
            Answer::Chunk(br#"{"ok":"#),
            Answer::Chunk(b"true}"),
            Answer::End,
        ] {
            assert!(host.answer(&request, frame).await.unwrap() == Delivery::Accepted);
        }
        assert!(
            result(&mut host, &ticket).await == Poll::Complete(Output::Json(json!({"ok":true})))
        );
        assert!(host.answer(&request, Answer::Fail).await.is_err());

        let ticket = host
            .start(
                Target::Native("session.transport"),
                Input::Json(&json!({"id":"two"})),
                &extra,
            )
            .await
            .unwrap();
        let request = host.take_request(&ticket, 5000).await.unwrap().unwrap();
        host.cancel(&ticket).await.unwrap();
        assert!(host.answer(&request, Answer::Fail).await.is_err());
        let info =
            json!({"directory":"/p", "project":{"id":"a","directory":"/p","canonical":"/p"}});
        let directory = Directory::bind(&host, "/p", info).unwrap();
        let input = json!({"id":"three"});
        let ticket = directory
            .start(
                &mut host,
                "session.transport",
                Input::Json(&input),
                &extra,
                Reply::Data,
            )
            .await
            .unwrap();
        let claimed = host.take_request(&ticket, 5000).await.unwrap().unwrap();
        directory.invalidate();
        assert!(host.answer(&claimed, Answer::Fail).await.is_err());
        host.cancel(&ticket).await.unwrap();
        other.close().await.unwrap();
        host.close().await.unwrap();
    });
}

#[test]
fn embedded_transport_outlives_acknowledgement_and_observes_sdk_abort_and_shutdown() {
    use canonic_agent_kit::opencode::sdk::http::{Answer, Body, Delivery};

    async fn submit(host: &mut Host, id: &str) {
        let input = json!({"id":id});
        let ticket = host
            .start(
                Target::Native("session.enqueue"),
                Input::Json(&input),
                &Headers::new(),
            )
            .await
            .unwrap();
        assert!(host.take_request(&ticket, 0).await.is_err());
        assert!(result(host, &ticket).await == Poll::Complete(Output::Json(json!("queued"))));
    }

    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let mode = Mode::EmbeddedProxy {
            plugins: &[],
            options: &json!({}),
        };
        let entry = fixture("opencode-sdk.mjs");
        let mut host = Host::open(node(root.path()), &entry, mode, 1, limits())
            .await
            .unwrap();
        assert!(host.take_host_request(0).await.unwrap().is_none());
        submit(&mut host, "one").await;
        let request = host.take_host_request(5000).await.unwrap().unwrap();
        assert_eq!(request.url, "https://model.invalid/one");
        assert_eq!(request.body.as_deref(), Some(b"one".as_slice()));
        assert!(host.take_host_request(0).await.unwrap().is_none());
        let reply = Answer::Respond {
            status: 200,
            headers: &Headers::new(),
            body: Body::Stream,
        };
        assert!(host.answer(&request, reply).await.unwrap() == Delivery::Accepted);
        let last = Answer::Finish(b"answer");
        assert!(host.answer(&request, last).await.unwrap() == Delivery::Accepted);
        assert!(host.answer(&request, Answer::End).await.is_err());
        assert!(host.answer(&request, Answer::Fail).await.is_err());
        let args = json!({});
        let output = offline_call(&mut host, "session.collect", &args).await;
        assert!(output == Output::Json(json!("answer")));
        submit(&mut host, "two").await;
        let cancelled = host.take_host_request(5000).await.unwrap().unwrap();
        offline_call(&mut host, "session.interrupt", &args).await;
        assert!(host.answer(&cancelled, Answer::Fail).await.is_err());
        let output = offline_call(&mut host, "session.collect", &args).await;
        assert!(output == Output::Json(json!("interrupted")));
        submit(&mut host, "three").await;
        let _unanswered = host.take_host_request(5000).await.unwrap().unwrap();
        host.close().await.unwrap();
        assert!(root.path().join("closed").is_file());
    });
}

#[test]
fn a_separate_transport_accepts_approved_modules_and_preserves_request_options() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let base = Headers::from([("x-profile".into(), "private".into())]);
        let module = fixture("opencode-sdk.mjs");
        let mode = Mode::Fetch {
            url: "https://example.invalid",
            headers: &base,
            transport: Path::new("relative.mjs"),
        };
        assert!(
            Host::open(node(root.path()), &module, mode, 2, limits())
                .await
                .is_err()
        );
        let transport = fixture("opencode-fetch.mjs");
        let mut client = Host::open(
            node(root.path()),
            &module,
            Mode::Fetch {
                url: "https://example.invalid",
                headers: &base,
                transport: &transport,
            },
            2,
            limits(),
        )
        .await
        .unwrap();
        assert!(
            client
                .inspect(&["session.create", "session.create"])
                .await
                .is_err()
        );
        let methods = client
            .inspect(&[
                "session.transport",
                "session.missing",
                "event.subscribe",
                "rpc.call",
            ])
            .await
            .unwrap();
        assert_eq!(
            methods["session.transport"].as_deref(),
            Some("session.transport")
        );
        assert_eq!(
            methods["event.subscribe"].as_deref(),
            Some("event.subscribe")
        );
        assert!(methods["session.missing"].is_none() && methods["rpc.call"].is_none());
        let extra = Headers::from([("x-turn".into(), "read".into())]);
        let ticket = client
            .start(
                Target::Operation("session.transport"),
                Input::Json(&json!({"id":"ses_one"})),
                &extra,
            )
            .await
            .unwrap();
        assert_eq!(ticket.operation(), Some("session.transport"));
        let Poll::Complete(Output::Json(info)) = result(&mut client, &ticket).await else {
            panic!("transport")
        };
        assert_eq!(info["data"]["id"], "ses_one");
        client.close().await.unwrap();
    });
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires explicit offline SDK scope and reviewed runtime and bundle paths"]
fn isolated_embedded_session_persists_across_private_sdk_hosts() {
    isolated(Scenario::Restart);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, Effect and offline synthetic turn scope"]
fn isolated_embedded_turn_reopens_in_effect() {
    isolated(Scenario::Turn);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, Effect and Rust transport scope"]
fn isolated_embedded_turn_uses_rust_transport() {
    isolated(Scenario::Proxy);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, offline model and application tool scope"]
fn isolated_embedded_turn_dispatches_an_application_tool() {
    isolated(Scenario::Tool);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and offline image model"]
fn isolated_embedded_generation_checks_the_image_byte_budget() {
    isolated(Scenario::Media(live::Media::Image));
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and offline decisions model"]
fn isolated_embedded_generation_correlates_typed_decisions_and_refusals() {
    isolated(Scenario::Media(live::Media::Decisions));
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and offline speech model"]
fn isolated_embedded_generation_delivers_speech_deltas_as_binary_audio() {
    isolated(Scenario::Media(live::Media::Speech));
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and offline transcription model"]
fn isolated_embedded_generation_preserves_word_timing_from_audio_uploads() {
    isolated(Scenario::Media(live::Media::Transcription));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and an offline model"]
fn isolated_embedded_session_move_waits_for_the_active_turn_and_view_checks_idle() {
    isolated(Scenario::Controls);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK with session assets and an offline model"]
fn isolated_embedded_assets_retain_filtered_counts_and_verified_bytes() {
    isolated(Scenario::Gallery);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with two local directories"]
fn isolated_embedded_eviction_retires_bindings_but_keeps_other_services_loaded() {
    isolated(Scenario::Eviction);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated Node SDK without credentials or external connectivity"]
fn isolated_embedded_diagnostic_restricts_the_disposable_process_receipt() {
    isolated(Scenario::Diagnostic);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and an offline video job"]
fn isolated_embedded_video_job_resumes_after_process_replacement() {
    isolated(Scenario::Video);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and offline voice transport"]
fn isolated_embedded_voice_negotiates_keyless_token_and_sdp_transports() {
    isolated(Scenario::Voice);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and offline chat model"]
fn isolated_embedded_global_generation_uses_the_configured_pricing_tiers() {
    isolated(Scenario::Pricing);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires an isolated SDK and offline reference and search plugin"]
fn isolated_embedded_discovery_selects_a_search_provider_and_preserves_references() {
    isolated(Scenario::Discovery);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires an isolated SDK, its package manager and a disposable file-only Git source"]
fn isolated_embedded_git_package_updates_reactivate_and_persist() {
    isolated(Scenario::Package);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and synthetic integration plugin"]
fn isolated_embedded_logins_refresh_oauth_and_cancel_plugin_commands() {
    isolated(Scenario::Integrations);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, disposable settings and synthetic command login"]
fn isolated_embedded_origin_loads_remote_commands_and_clears_them_on_logout() {
    isolated(Scenario::WellKnown);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with a disposable space database"]
fn isolated_embedded_spaces_resume_pages_and_recover_after_restart() {
    isolated(Scenario::Spaces);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with a private event stream"]
fn isolated_embedded_space_subscriptions_deliver_catch_up_and_deletion() {
    isolated(Scenario::SpaceEvents);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with a local event source"]
fn isolated_embedded_events_filter_cancel_and_reconnect() {
    isolated(Scenario::Events);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and private session log storage"]
fn isolated_embedded_inbox_recovers_after_stream_and_process_loss() {
    isolated(Scenario::Recovery);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and disposable local directory"]
fn isolated_embedded_binary_files_round_trip() {
    isolated(Scenario::Files);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and private artifact storage"]
fn isolated_embedded_artifacts_stay_local() {
    isolated(Scenario::Artifacts);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and offline child process scope"]
fn isolated_embedded_shell_output_resumes_by_cursor() {
    isolated(Scenario::Shell);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and private session database"]
fn isolated_embedded_forms_reconcile_answers_and_cancellation() {
    isolated(Scenario::Forms);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and private permission database"]
fn isolated_embedded_permissions_reconcile_sessions_and_grants() {
    isolated(Scenario::Permissions);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with an offline local MCP child"]
fn isolated_embedded_mcp_reconnects_and_routes_app_calls() {
    isolated(Scenario::Mcp);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and synthetic credentials in a private database"]
fn isolated_embedded_credentials_reconcile_across_hosts() {
    isolated(Scenario::Credentials);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and project discovery scope"]
fn isolated_embedded_project_resolves_catalog_and_assets() {
    isolated(Scenario::Catalog);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, project commands and an offline model"]
fn isolated_embedded_project_activates_skills_and_runs_commands() {
    isolated(Scenario::Assets);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, private settings and scratch directories"]
fn isolated_embedded_reload_preserves_projects_and_private_scratch() {
    isolated(Scenario::Projects);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and local PTY support"]
fn isolated_embedded_terminal_changes_size_and_issues_a_ticket() {
    isolated(Scenario::Terminal);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and disposable persistent terminal service"]
fn isolated_embedded_persistent_terminal_checks_the_screen_and_stops_its_daemon() {
    isolated(Scenario::Persistent);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires an isolated SDK and a private persistent terminal daemon"]
fn isolated_embedded_terminal_survives_sdk_handoff() {
    isolated(Scenario::Handoff);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK and disposable Git project"]
fn isolated_embedded_checkout_resolves_a_collision_and_preserves_the_root() {
    isolated(Scenario::Checkout);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with a private session and offline model"]
fn isolated_embedded_session_controls_correlate_delivery_and_viewed_time() {
    isolated(Scenario::Lifecycle);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with a private session log and offline model"]
fn isolated_embedded_manual_compaction_resolves_the_delivered_message() {
    isolated(Scenario::Compact);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated runtime and the published compaction module"]
fn isolated_compaction_thresholds_match_the_native_calculator() {
    isolated(Scenario::Ceilings);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an isolated OpenCode core and private runtime"]
fn isolated_native_file_pages_and_model_tool_visibility_match() {
    isolated(Scenario::Pages);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an isolated SDK, private ripgrep and disposable files"]
fn isolated_model_reads_searches_edits_and_writes_files() {
    isolated(Scenario::FileAgent(false));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an isolated SDK, private ripgrep and disposable files"]
fn isolated_model_applies_a_patch_with_a_move() {
    isolated(Scenario::FileAgent(true));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, private ripgrep and a confined formatter"]
fn isolated_model_formats_edits_and_writes_in_order() {
    isolated(Scenario::Formatted(false));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, private ripgrep and a confined formatter"]
fn isolated_model_formats_only_the_patch_destination() {
    isolated(Scenario::Formatted(true));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with an offline model and measured usage"]
fn isolated_embedded_automatic_compaction_keeps_the_next_input() {
    isolated(Scenario::Automatic);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and an offline provider refusing one request"]
fn isolated_embedded_compaction_recovers_from_provider_overflow() {
    isolated(Scenario::Overflow);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the isolated SDK, native trigger protocol and private model"]
fn isolated_embedded_checkpoint_trigger_recovers_and_switches_models() {
    isolated(Scenario::Checkpoint("openai"));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the isolated SDK and a synthetic Responses model"]
fn isolated_embedded_persistent_mode_restores_reminders_and_retires_the_budget() {
    isolated(Scenario::PersistentMode);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, warming plugin and an offline Messages model"]
fn isolated_embedded_warming_discards_proposals_and_stops_on_a_cache_miss() {
    isolated(Scenario::Warming);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with offline local provider discovery"]
fn isolated_embedded_local_model_catalogs_match_all_three_plugins() {
    isolated(Scenario::LocalModels);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, private credential store and offline gateway"]
fn isolated_embedded_gateway_sign_in_rotates_and_revokes_a_private_grant() {
    isolated(Scenario::LiteLlm);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and offline gateway catalogs"]
fn isolated_embedded_gateway_catalogs_match_native_pages_and_metadata() {
    isolated(Scenario::Gateways);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with synthetic model and private instruction store"]
fn isolated_embedded_instruction_deltas_survive_restart_and_retire_removed_sources() {
    isolated(Scenario::Instructions);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, private skill cache and synthetic HTTP catalog"]
fn isolated_embedded_skill_catalog_reuses_and_replaces_files_across_restarts() {
    isolated(Scenario::Skills);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and an in-memory model endpoint"]
fn isolated_embedded_subagent_reports_twice_to_the_same_parent() {
    isolated(Scenario::Delegation);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated 2.7 SDK, synthetic model and disposable side sessions"]
fn isolated_embedded_side_question_follow_up_and_reviewed_handoff() {
    isolated(Scenario::Side);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK with disposable sessions and a synthetic model"]
fn isolated_embedded_joined_subagent_recovers_held_work_after_restart() {
    isolated(Scenario::Held);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and private configuration"]
fn isolated_embedded_roles_match_ordered_permissions_and_visibility() {
    isolated(Scenario::Roles);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK with a synthetic model and disposable child session"]
fn isolated_embedded_code_mode_returns_a_checked_worker_value() {
    isolated(Scenario::Workers(false));
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK with disposable worker and synthetic generation"]
fn isolated_embedded_code_mode_reuses_a_worker_and_generates_without_history() {
    isolated(Scenario::Workers(true));
}

#[cfg(all(target_os = "macos", feature = "opencode-execute"))]
#[test]
#[ignore = "requires isolated SDK and a fixed script with no external calls"]
fn isolated_embedded_program_keeps_data_and_console_output_separate() {
    isolated(Scenario::Program);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires the isolated SDK, native endpoint protocol and private model"]
fn isolated_embedded_checkpoint_endpoint_recovers_and_switches_models() {
    isolated(Scenario::Checkpoint("xai"));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and private attachment storage"]
fn isolated_embedded_blobs_keep_shared_bytes_after_one_removal() {
    isolated(Scenario::Blobs);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK, private histories and an offline model"]
fn isolated_embedded_history_reverts_only_the_reviewed_branch() {
    isolated(Scenario::History);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK, private scheduler and an offline model"]
fn isolated_embedded_timer_retains_one_manual_delivery_after_restart() {
    isolated(Scenario::Timers);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK, local MCP publisher, scheduler and an offline model"]
fn isolated_embedded_event_watch_resumes_from_the_accepted_delivery() {
    isolated(Scenario::EventWatch);
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK, a bounded local child and an offline tool model"]
fn isolated_embedded_background_job_cancels_only_the_selected_shell() {
    isolated(Scenario::Jobs(live::Work::Detached));
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK, a bounded local child and an offline tool model"]
fn isolated_embedded_blocking_shell_moves_to_the_background() {
    isolated(Scenario::Jobs(live::Work::Background));
}

#[cfg(all(target_os = "macos", feature = "relay"))]
#[test]
#[ignore = "requires isolated SDK, a bounded local child and an offline tool model"]
fn isolated_embedded_interrupt_stops_only_running_work() {
    isolated(Scenario::Jobs(live::Work::Interrupt));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and application instance configuration"]
fn isolated_embedded_instances_share_and_restore_plugins() {
    isolated(Scenario::Instances);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated Effect SDK and application workspace drivers"]
fn isolated_embedded_workspaces_recover_and_replace_bindings() {
    isolated(Scenario::Workspace);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and separate private databases"]
fn isolated_embedded_transfer_checks_redaction_and_conflict() {
    isolated(Scenario::Transfer);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an isolated SDK, approved plugin and matching RPC module"]
fn isolated_embedded_plugin_dispatches_typed_rpc() {
    isolated(Scenario::Plugin);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated SDK and reviewed plugin revisions"]
fn isolated_embedded_plugin_replacement_preserves_the_admitted_callback() {
    isolated(Scenario::PluginUpdate);
}

async fn offline_call(client: &mut Host, operation: &str, input: &serde_json::Value) -> Output {
    offline_request(client, operation, Input::Json(input)).await
}

async fn offline_request(client: &mut Host, operation: &str, input: Input<'_>) -> Output {
    let ticket = client
        .start(Target::Operation(operation), input, &Headers::new())
        .await
        .expect("start operation");
    let Poll::Complete(output) = result(client, &ticket).await else {
        panic!("offline {operation} did not complete")
    };
    output
}
