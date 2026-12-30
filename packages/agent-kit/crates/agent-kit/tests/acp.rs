//! Exercise the public ACP client over complete native records.
#![cfg(feature = "relay")]

use canonic_agent_kit::{
    acp::{Client, Content, Event, Open, Session, UpdateKind},
    relay,
};
use serde_json::{Value, json};

#[path = "acp/antigravity.rs"]
mod antigravity;
#[path = "acp/attachments.rs"]
mod attachments;
#[path = "acp/form.rs"]
mod form;
#[path = "acp/fx.rs"]
mod fx;
#[path = "acp/kiro.rs"]
mod kiro;
#[path = "acp/permission.rs"]
mod permission;
#[path = "acp/policy.rs"]
mod policy;
#[path = "acp/setup.rs"]
mod setup;
#[path = "acp/terminal.rs"]
mod terminal;

#[test]
fn setup_instructions_never_downgrade_or_leak_into_user_input() {
    use canonic_agent_kit::acp::Instructions;
    let root = std::env::current_dir().unwrap();
    let options = Session {
        cwd: &root,
        servers: &[],
        additional_directories: None,
    };
    let mut client = connected(json!({"sessionCapabilities":{"systemPrompt":{}}}));
    assert!(
        client.open(Open::New, &options).unwrap()["params"]
            .get("systemPrompt")
            .is_none()
    );
    assert!(
        client
            .open_with(
                Open::New,
                &options,
                Some(Instructions::Override("rules")),
                &[]
            )
            .is_err()
    );
    let setup = client
        .open_with(
            Open::New,
            &options,
            Some(Instructions::Append("rules")),
            &[],
        )
        .unwrap();
    assert_eq!(
        setup["params"]["systemPrompt"],
        json!({"mode":"append","content":[{"type":"text","text":"rules"}]})
    );
    let mut client =
        connected(json!({"sessionCapabilities":{"systemPrompt":{"mode":{"override":{}}}}}));
    let setup = client
        .open_with(
            Open::New,
            &options,
            Some(Instructions::Override("rules")),
            &[],
        )
        .unwrap();
    assert_eq!(setup["params"]["systemPrompt"]["mode"], "override");
}

#[test]
fn item_cancellation_respects_session_and_patch_semantics() {
    use canonic_agent_kit::acp::Target;
    let mut client = preview();
    let patch = |update: Value| json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"a","update":update}});
    client.receive(patch(json!({"sessionUpdate":"tool_call_update","toolCallId":"job","capabilities":{"cancel":{}}}))).unwrap();
    state(&mut client, "idle");
    client
        .receive(patch(
            json!({"sessionUpdate":"tool_call_update","toolCallId":"job","status":"paused"}),
        ))
        .unwrap();
    assert!(client.cancel_item("b", Target::Tool, "job").is_err());
    assert!(client.cancel_item("a", Target::Terminal, "job").is_err());
    assert_eq!(
        client.cancel_item("a", Target::Tool, "job").unwrap()["method"],
        "tool_call/cancel"
    );
    client
        .receive(patch(
            json!({"sessionUpdate":"tool_call_update","toolCallId":"job","capabilities":null}),
        ))
        .unwrap();
    assert!(client.cancel_item("a", Target::Tool, "job").is_err());
}

fn preview() -> Client {
    let mut client = Client::default();
    let init = client
        .initialize_v2(
            &relay::Client {
                name: "fixture",
                version: "2",
            },
            json!({}),
        )
        .expect("preview request");
    assert_eq!(init["params"]["protocolVersion"], 2);
    assert_eq!(init["params"]["info"]["name"], "fixture");
    reply(
        &mut client,
        &init,
        json!({"protocolVersion":2,"info":{"name":"agent","version":"2"},
        "capabilities":{"session":{"prompt":{"image":{}},"title":{},"options":{},"mcp":{"stdio":{}}}},
        "authMethods":[{"methodId":"direct","type":"agent"},{"methodId":"tty","type":"terminal"}]}),
    );
    client
}

fn state(client: &mut Client, status: &str) {
    let event = client
        .receive(
            json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"a",
      "update":{"sessionUpdate":"state_update","state":status}}}),
        )
        .expect("process state");
    assert!(matches!(event,Event::Update(update) if update.kind==UpdateKind::State));
}

#[test]
fn receipt_is_not_completion_and_work_can_precede_receipt() {
    use canonic_agent_kit::acp::Foreground;
    let mut client = preview();
    let input = [Content::Text("one")];
    let first = client.prompt("a", &input).unwrap();
    reply(&mut client, &first, json!({"messageId":"u1"}));
    assert_eq!(client.foreground("a"), Some(Foreground::Accepted));
    assert!(client.prompt("a", &input).is_err());
    state(&mut client, "requires_action");
    let second = client.insert("a", &input, Some("do-once")).unwrap();
    assert_eq!(second["params"]["idempotencyKey"], "do-once");
    reply(&mut client, &second, json!({"messageId":"u2"}));
    assert_eq!(client.foreground("a"), Some(Foreground::RequiresAction));
    client.cancel("a").unwrap();
    assert!(client.prompt("a", &input).is_err());
    state(&mut client, "idle");
    let late = client.prompt("a", &input).unwrap();
    state(&mut client, "running");
    state(&mut client, "idle");
    reply(&mut client, &late, json!({"messageId":"u3"}));
    assert!(client.prompt("a", &input).is_ok());
}

#[test]
fn negotiated_version_controls_session_replay_config_auth_and_content() {
    let mut client = preview();
    assert_eq!(client.version(), Some(2));
    assert!(client.authenticate("tty").is_err());
    assert_eq!(
        client.authenticate("direct").unwrap()["method"],
        "auth/login"
    );
    assert_eq!(client.logout().unwrap()["method"], "auth/logout");
    assert!(client.list(None, None).is_ok());
    assert!(client.delete("a").is_err());
    assert!(client.set_mode("a", "plan").is_err());
    assert_eq!(
        client.configure("a", "mode", json!("plan")).unwrap()["params"]["type"],
        "id"
    );
    let root = std::env::current_dir().unwrap();
    let options = Session {
        cwd: &root,
        additional_directories: None,
        servers: &[],
    };
    assert!(
        client.options(None, &options).unwrap()["params"]
            .get("mcpServers")
            .is_none()
    );
    let selected = client
        .open_with(
            Open::New,
            &options,
            None,
            &[("model", json!("a")), ("flag", json!(false))],
        )
        .unwrap();
    assert_eq!(
        selected["params"]["configOptions"],
        json!([{"configId":"model","type":"id","value":"a"},{"configId":"flag","type":"boolean","value":false}])
    );
    let request = client.open(Open::Load("a"), &options).unwrap();
    assert_eq!(request["method"], "session/resume");
    assert_eq!(request["params"]["replayFrom"]["type"], "start");
    assert!(
        client
            .open(
                Open::New,
                &Session {
                    servers: &[json!({"type":"stdio","command":"./file","name":"fs"})],
                    ..options
                }
            )
            .is_err()
    );
    assert!(
        client
            .prompt(
                "a",
                &[Content::Audio {
                    mime: "audio/wav",
                    data: "YQ=="
                }]
            )
            .is_err()
    );
    assert!(
        client
            .prompt(
                "a",
                &[Content::Image {
                    mime: "image/png",
                    data: "YQ=="
                }]
            )
            .is_ok()
    );
    let mut old = Client::default();
    let init = old
        .initialize_v2(
            &relay::Client {
                name: "acme",
                version: "1",
            },
            json!({}),
        )
        .unwrap();
    reply(
        &mut old,
        &init,
        json!({"protocolVersion":1,"agentCapabilities":{}}),
    );
    assert_eq!(old.version(), Some(1));
    assert!(old.list(None, None).is_err());
    assert!(old.insert("s", &[Content::Text("no")], None).is_err());
}

#[test]
fn registry_rejects_ambiguous_paths_and_never_installs_wrong_bytes() {
    use canonic_agent_kit::acp::registry::Registry;
    let mut doc = json!({"version":"1.0.0","agents":[{"id":"fixture","version":"1.0","distribution":{
        "npx":{"package":"@acme/test@1.0","args":["--acp"]},
        "binary":{"target":{"archive":"https://example.com/agent","cmd":"./bin/agent",
        "sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}}}}]});
    let catalog = Registry::discover(&doc).unwrap();
    assert_eq!(
        catalog.package("fixture", "npx").unwrap()["args"][0],
        "--acp"
    );
    assert!(catalog.binary("fixture", "other").is_err());
    let binary = catalog.binary("fixture", "target").unwrap();
    let mut ran = false;
    assert!(
        binary
            .install(b"wrong", |_, _| {
                ran = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!ran);
    binary
        .install(b"abc", |bytes, command| {
            assert_eq!(bytes, b"abc");
            assert_eq!(command, "bin/agent");
            Ok(())
        })
        .unwrap();
    doc["agents"][0]["distribution"]["binary"]["target"]["cmd"] = json!("../bad");
    assert!(
        Registry::discover(&doc)
            .unwrap()
            .binary("fixture", "target")
            .is_err()
    );
}

fn connected(caps: Value) -> Client {
    let mut client = Client::default();
    assert!(client.list(None, None).is_err());
    let request = client
        .initialize(
            &relay::Client {
                name: "acme",
                version: "1",
            },
            json!({"session":{"compaction":{}}}),
        )
        .expect("prepare the ACP handshake");
    assert_eq!(request["params"]["protocolVersion"], 1);
    let mut result = json!({"protocolVersion":1});
    result["agentCapabilities"] = caps;
    reply(&mut client, &request, result);
    client
}

fn reply(client: &mut Client, request: &Value, result: Value) -> Event {
    let mut frame = json!({"jsonrpc":"2.0","id":request["id"]});
    frame["result"] = result;
    client
        .receive(frame)
        .expect("accept the expected ACP response")
}

#[test]
fn large_agent_blocks_survive_live_delivery_and_history_without_a_display_cutoff() {
    let mut client = connected(json!({"loadSession":true}));
    let long = format!("{}🌱", "text ".repeat(15_000));
    let block = json!({"type":"text","text":long});
    for (kind, content, expected) in [
        ("agent_message_chunk", block.clone(), UpdateKind::Message),
        ("agent_thought_chunk", block.clone(), UpdateKind::Thought),
        (
            "agent_message",
            json!([
                block,
                {"type":"image","data":"AA==","mimeType":"image/png"},
                {"type":"resource","resource":{"uri":"file:///answer","text":"end"}}
            ]),
            UpdateKind::Message,
        ),
    ] {
        let Event::Update(update) = client
            .receive(json!({
                "jsonrpc":"2.0","method":"session/update","params":{
                    "sessionId":"s","update":{"sessionUpdate":kind,"content":content}
                }
            }))
            .unwrap()
        else {
            panic!("missing update")
        };
        assert_eq!(update.kind, expected);
        let mut parts = update.text_blocks();
        assert_eq!(parts.next(), Some(long.as_str()));
        assert_eq!(parts.next(), (kind == "agent_message").then_some("end"));
        assert!(parts.next().is_none());
        assert_eq!(update.data["content"], content);
    }
}

#[test]
fn replay_progress_is_scoped_to_a_pending_load_and_its_session() {
    let root = std::env::current_dir().unwrap();
    let options = Session {
        cwd: &root,
        servers: &[],
        additional_directories: None,
    };
    let mut client = connected(json!({"loadSession":true,"sessionCapabilities":{"resume":{}}}));
    let load = client.open(Open::Load("old"), &options).unwrap();
    let id = load["id"].as_u64().unwrap();
    let other = client.open(Open::Load("other"), &options).unwrap();
    let update=client.receive(json!({"jsonrpc":"2.0","method":"session/update","params":{
        "sessionId":"old","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"history"}}
    }})).unwrap();
    assert!(client.is_load_progress(id, &update));
    assert!(!client.is_load_progress(other["id"].as_u64().unwrap(), &update));
    let noise = client
        .receive(json!({"jsonrpc":"2.0","method":"$/progress","params":{"sessionId":"old"}}))
        .unwrap();
    assert!(!client.is_load_progress(id, &noise));
    reply(&mut client, &load, Value::Null);
    assert!(!client.is_load_progress(id, &update));
    let resume = client.open(Open::Resume("old"), &options).unwrap();
    assert!(!client.is_load_progress(resume["id"].as_u64().unwrap(), &update));
}

#[test]
fn acp_discovers_imports_forks_configures_and_detaches_without_implied_grants() {
    let root = std::env::current_dir().unwrap();
    let server = json!({"type":"http","name":"acme","url":"https://example.com/mcp","headers":[]});
    let options = Session {
        cwd: &root,
        servers: std::slice::from_ref(&server),
        additional_directories: Some(&[]),
    };
    let mut limited = connected(json!({}));
    assert!(limited.open(Open::New, &options).is_err());
    assert!(limited.close("a").is_err());
    assert!(
        limited
            .open(
                Open::Load("a"),
                &Session {
                    cwd: &root,
                    servers: &[],
                    additional_directories: None
                }
            )
            .is_err()
    );
    let mut client = connected(json!({"loadSession":true,"mcpCapabilities":{"http":true},
        "sessionCapabilities":{"list":{},"close":{},"delete":{},"resume":{},"fork":{},"additionalDirectories":{}}}));
    let list = client.list(Some(&root), Some("page")).unwrap();
    assert_eq!(list["params"]["cursor"], "page");
    let Event::Reply {
        result: Ok(page), ..
    } = reply(&mut client, &list, json!({"sessions":[{"sessionId":"a"}]}))
    else {
        panic!("expected page")
    };
    assert_eq!(page["sessions"][0]["sessionId"], "a");
    let load = client.open(Open::Load("a"), &options).unwrap();
    assert_eq!(load["params"]["mcpServers"][0], server);
    assert_eq!(load["params"]["additionalDirectories"], json!([]));
    reply(&mut client, &load, Value::Null);
    let fork = client.open(Open::Fork("a"), &options).unwrap();
    assert_eq!(fork["method"], "session/fork");
    reply(&mut client, &fork, json!({"sessionId":"b"}));
    let config = client.configure("b", "effort", json!("high")).unwrap();
    assert_eq!(
        config["params"],
        json!({"sessionId":"b","configId":"effort","value":"high"})
    );
    reply(&mut client, &config, json!({}));
    assert_eq!(client.close("b").unwrap()["method"], "session/close");
    assert_eq!(client.delete("c").unwrap()["method"], "session/delete");
    let resume = client.open(Open::Resume("a"), &options).unwrap();
    assert!(
        client
            .receive(json!({"jsonrpc":"2.0","id":resume["id"],"result":{"sessionId":"b"}}))
            .is_err()
    );
}

fn permission(client: &mut Client, session: &str, id: i32) -> u128 {
    let Event::Request { key, params, .. } = client
        .receive(
            json!({"jsonrpc":"2.0","id":id,"method":"session/request_permission",
        "params":{"sessionId":session,"toolCall":{"content":[{"type":"diff","newText":"new"}]}}}),
        )
        .expect("receive the native permission request")
    else {
        panic!("expected permission")
    };
    assert_eq!(params["toolCall"]["content"][0]["newText"], "new");
    key
}

#[test]
fn acp_multiplexes_turns_without_replaying_or_crossing_answers() {
    let mut client = connected(json!({"promptCapabilities":{"image":true,"embeddedContext":true}}));
    assert!(
        client
            .prompt(
                "b",
                &[Content::Audio {
                    mime: "audio/wav",
                    data: "AA=="
                }]
            )
            .is_err()
    );
    let prompt = client
        .prompt(
            "a",
            &[
                Content::Context("file"),
                Content::Text("ask"),
                Content::Image {
                    mime: "image/png",
                    data: "AA==",
                },
                Content::Resource {
                    uri: "file:///a",
                    text: "text",
                },
            ],
        )
        .unwrap();
    let blocks = &prompt["params"]["prompt"];
    assert_eq!(blocks[0]["annotations"]["audience"], json!(["assistant"]));
    assert_eq!(blocks[1]["text"], "ask");
    assert_eq!(blocks[2]["data"], "AA==");
    assert_eq!(blocks[3]["resource"]["text"], "text");
    let other = client.prompt("b", &[Content::Text("parallel")]).unwrap();
    let a = permission(&mut client, "a", 1);
    let b = permission(&mut client, "b", 2);
    let cancel = client.cancel("a").unwrap();
    assert_eq!(cancel["params"]["sessionId"], "a");
    assert!(client.prompt("a", &[Content::Text("too early")]).is_err());
    assert!(client.reply(a, Ok(Value::Null)).is_err());
    assert_eq!(
        client
            .reply(b, Ok(json!({"outcome":{"outcome":"cancelled"}})))
            .unwrap()["id"],
        2
    );
    assert!(client.reply(b, Ok(Value::Null)).is_err());
    let Event::Reply {
        session: Some(session),
        ..
    } = reply(&mut client, &other, json!({"stopReason":"end_turn"}))
    else {
        panic!("expected reply")
    };
    assert_eq!(session, "b");
    reply(&mut client, &prompt, json!({"stopReason":"cancelled"}));
    assert!(client.prompt("a", &[Content::Text("ok")]).is_ok());
    assert!(
        client
            .receive(json!({"jsonrpc":"2.0","id":other["id"],"result":null}))
            .is_err()
    );
}

#[test]
fn acp_preserves_child_metadata_unknown_updates_and_retires_withdrawals() {
    let mut client = connected(json!({}));
    for (name, kind) in [
        ("tool_call_update", UpdateKind::ToolChange),
        ("plan", UpdateKind::Plan),
        ("agent_thought_chunk", UpdateKind::Thought),
        ("compaction_update", UpdateKind::Compaction),
        ("available_commands_update", UpdateKind::Commands),
        ("usage_update", UpdateKind::Usage),
        ("acme", UpdateKind::Other),
    ] {
        let update = json!({"sessionUpdate":name,"_meta":{"opencode/child-session":{"id":"child","parentID":"a"}}});
        let Event::Update(event) = client.receive(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"a","update":update}})).unwrap() else {panic!("expected update")};
        assert_eq!(event.kind, kind);
        assert_eq!(event.child().unwrap()["id"], "child");
        assert_eq!(event.data, update);
    }
    let key = permission(&mut client, "a", 7);
    client
        .receive(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":7}}))
        .unwrap();
    assert!(client.reply(key, Ok(Value::Null)).is_err());
}
