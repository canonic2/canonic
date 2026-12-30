//! Antigravity extensions stay scoped to the selected v1 connection.
use super::{Client, Content, Open, Session, json, permission, relay, reply};
use canonic_agent_kit::acp::antigravity::{
    Login, Setup,
    mcp::{self, Plugin, State},
    model::Options,
};

fn connect(version: &str, append: bool, methods: &[&str]) -> Client {
    let mut c = Client::default();
    let first = c
        .initialize(
            &relay::Client {
                name: "acme",
                version: "1",
            },
            json!({}),
        )
        .expect("initialize v1");
    let methods = methods
        .iter()
        .map(|id| json!({"id":id}))
        .collect::<Vec<_>>();
    reply(
        &mut c,
        &first,
        json!({"protocolVersion":1,"agentInfo":{"name":"acme","version":version},
    "authMethods":methods,"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"resume":{}},
    "_meta":{"antigravity":{"systemPrompt":{"append":append}}}}}),
    );
    c
}

fn observe(c: &mut Client, id: &str, kind: &str) {
    c.receive(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":id,"update":{"sessionUpdate":kind}}})).expect("valid session update");
}

#[test]
fn advertised_extensions_never_change_the_user_turn_or_other_sessions() {
    let dir = std::env::current_dir().unwrap();
    let servers = [
        json!({"name":"existing","command":"ignored"}),
        json!({"name":"acme","type":"http","url":"https://example.com/mcp"}),
    ];
    let workspace = Session {
        cwd: &dir,
        servers: &servers,
        additional_directories: None,
    };
    let setup = Setup {
        append: Some("app rules"),
        profile_servers: &["existing"],
        eager: &["acme"],
        allow_unadvertised_http: true,
    };
    let mut client = connect("agy_acp_server_1.5.26", true, &[]);
    assert!(client.open(Open::New, &workspace).is_err());
    let open = client
        .open_antigravity(Open::Resume("s"), &workspace, &setup)
        .unwrap();
    assert_eq!(open["method"], "session/resume");
    assert_eq!(
        open["params"]["_meta"],
        json!({"antigravity":{"systemPrompt":{"append":"app rules"},"eagerMcpServers":["acme"]}})
    );
    assert_eq!(open["params"]["mcpServers"], json!([servers[1]]));
    assert!(client.open(Open::New, &workspace).is_err());
    reply(&mut client, &open, json!({}));
    let turn = client.prompt("s", &[Content::Text("user")]).unwrap();
    assert_eq!(
        turn["params"],
        json!({"sessionId":"s","prompt":[{"type":"text","text":"user"}]})
    );
    let empty = Session {
        servers: &[],
        ..workspace
    };
    let other = client
        .open_antigravity(Open::New, &empty, &Setup::default())
        .unwrap();
    assert!(other["params"].get("_meta").is_none());
    let mut disabled = connect("1.5.26", false, &[]);
    assert!(
        disabled
            .open_antigravity(
                Open::New,
                &empty,
                &Setup {
                    append: Some("refused"),
                    ..Setup::default()
                }
            )
            .is_err()
    );
}

#[test]
fn versions_ambiguous_methods_and_profile_collisions_require_review() {
    let dir = std::env::current_dir().unwrap();
    let servers = [json!({"name":"s","command":"acme"})];
    let workspace = Session {
        cwd: &dir,
        servers: &servers,
        additional_directories: None,
    };
    for (v, steering, eager) in [
        ("1.4.99", false, false),
        ("v1.5.0", true, false),
        ("1.5.25", true, false),
        ("1.5.26", true, true),
        ("unknown", false, false),
    ] {
        let mut c = connect(v, true, &["oauth-personal"]);
        assert_eq!(c.antigravity_capabilities().unwrap().steering, steering);
        assert_eq!(
            c.open_antigravity(
                Open::New,
                &workspace,
                &Setup {
                    eager: &["s"],
                    ..Setup::default()
                }
            )
            .is_ok(),
            eager
        );
    }
    let mut c = connect("1.5.30", true, &["oauth-personal"]);
    assert_eq!(
        c.antigravity_login("oauth-business").unwrap(),
        Login::OfferGoogle
    );
    assert_eq!(
        c.antigravity_login("oauth-personal").unwrap(),
        Login::Advertised
    );
    assert_eq!(c.antigravity_login("other").unwrap(), Login::Unlisted);
    assert_eq!(
        c.authenticate("oauth-personal").unwrap()["params"]["methodId"],
        "oauth-personal"
    );
    assert!(
        connect("1.5.30", true, &["x", "x"])
            .antigravity_login("x")
            .is_err()
    );
    for eager in [&["s", "s"][..], &["not-present"], &["s"]] {
        assert!(
            c.open_antigravity(
                Open::New,
                &workspace,
                &Setup {
                    eager,
                    profile_servers: &["s"],
                    ..Setup::default()
                }
            )
            .is_err()
        );
    }
}

#[test]
fn a_steer_needs_activity_on_the_exact_turn_and_stop_blocks_late_submissions() {
    use canonic_agent_kit::acp::SteerEnd;
    let mut c = connect("1.5.1", false, &[]);
    let input = [Content::Text("primary")];
    let blocks = [Content::Text("follow-up")];
    let first = c.prompt_antigravity("s", &input).unwrap();
    let id = first["id"].as_u64().unwrap();
    assert!(c.steer_watch("other", id).is_none());
    let watch = c.steer_watch("s", id).unwrap();
    observe(&mut c, "foreign", "agent_message_chunk");
    observe(&mut c, "s", "usage_update");
    assert!(c.steer_antigravity("s", id, &blocks).is_err());
    observe(&mut c, "s", "tool_call");
    assert!(c.can_steer_antigravity("s", id));
    assert!(c.steer_antigravity("other", id, &blocks).is_err());
    assert!(c.prompt("s", &blocks).is_err());
    let extra = c.steer_antigravity("s", id, &blocks).unwrap();
    assert!(c.steer_watch("s", extra["id"].as_u64().unwrap()).is_none());
    assert_eq!(watch.end(), None);
    assert_eq!(extra["params"]["prompt"][0]["text"], "follow-up");
    observe(&mut c, "s", "agent_message_chunk");
    assert!(!c.can_steer_antigravity("s", extra["id"].as_u64().unwrap()));
    let key = permission(&mut c, "s", 17);
    reply(&mut c, &first, json!({"stopReason":"end_turn"}));
    assert_eq!(watch.end(), Some(SteerEnd::Finished));
    assert!(c.steer_watch("s", id).is_none());
    assert!(c.steer_antigravity("s", id, &blocks).is_err());
    assert!(c.prompt("s", &blocks).is_err());
    c.reply(key, Ok(json!({"outcome":{"outcome":"cancelled"}})))
        .unwrap();
    reply(&mut c, &extra, json!({"stopReason":"end_turn"}));
    let second = c.prompt_antigravity("s", &input).unwrap();
    let second_id = second["id"].as_u64().unwrap();
    let stopped = c.steer_watch("s", second_id).unwrap();
    observe(&mut c, "s", "plan");
    c.cancel("s").unwrap();
    assert_eq!(stopped.end(), Some(SteerEnd::Stopped));
    observe(&mut c, "s", "tool_call_update");
    assert!(c.steer_antigravity("s", second_id, &blocks).is_err());
    reply(&mut c, &second, json!({"stopReason":"cancelled"}));
    assert_eq!(watch.end(), Some(SteerEnd::Finished));
    let ordinary = c.prompt("s", &input).unwrap();
    assert!(
        c.steer_watch("s", ordinary["id"].as_u64().unwrap())
            .is_none()
    );
    observe(&mut c, "s", "user_message_chunk");
    assert!(!c.can_steer_antigravity("s", ordinary["id"].as_u64().unwrap()));
}

#[test]
fn cold_resume_can_rebind_the_saved_model_and_report_its_listed_family() {
    let mut c = connect("1.5.1", false, &[]);
    let menu = json!([
       {"type":"select","id":"model","currentValue":"demo","options":[{"value":"demo"},{"group":"studio","options":[{"value":"demo-pro"}]}]},
       {"type":"select","id":"thinking","category":"thought_level","currentValue":"low","options":[{"value":"high"},{"value":"low"}]}
    ]);
    let options = Options::parse(&menu).unwrap();
    let model = options.model.unwrap();
    assert_eq!(model.family("demo-pro-high"), Some("demo-pro"));
    assert_eq!(model.family("demoOther"), None);
    assert_eq!(
        model.bind(&mut c, "s", "demo", false).unwrap()["method"],
        "session/set_config_option"
    );
    assert!(model.bind(&mut c, "s", "demo-pro-high", false).is_err());
    let request = model.bind(&mut c, "s", "demo-pro-high", true).unwrap();
    assert_eq!(
        request["params"],
        json!({"sessionId":"s","configId":"model","value":"demo-pro-high"})
    );
    let thinking = options.thinking.unwrap();
    assert!(thinking.bind(&mut c, "s", "medium", true).is_err());
    assert_eq!(
        thinking.bind(&mut c, "s", "high", false).unwrap()["params"]["configId"],
        "thinking"
    );
    assert!(Options::parse(&json!([menu[0], menu[0]])).is_err());
}

fn thinking_menu(current: &str) -> serde_json::Value {
    json!([
        {"type":"select","id":"model","currentValue":"demo","options":[{"value":"demo"},{"value":"demo-pro"}]},
        {"type":"select","id":"thinking","category":"thought_level","currentValue":current,
        "options":[{"value":"high"},{"value":"medium"},{"value":"low"}]}
    ])
}

#[test]
fn a_fresh_session_or_restart_keeps_the_catalog_default_after_clearing_an_override() {
    use canonic_agent_kit::acp::antigravity::model::DefaultLevel;
    let menu = thinking_menu("medium");
    let mut saved = None;
    DefaultLevel::remember(&mut saved, "one", "demo", &Options::parse(&menu).unwrap()).unwrap();
    let bytes = serde_json::to_vec(&saved).unwrap();
    let mut restored = serde_json::from_slice(&bytes).unwrap();
    let mut c = connect("1.6.4", false, &[]);
    for (session, current, explicit, expected) in [
        ("chat", "high", None, "medium"),
        ("chat", "medium", Some("high"), "high"),
        ("chat", "high", None, "medium"),
        ("title", "low", None, "medium"),
    ] {
        let incoming = thinking_menu(current);
        let options = Options::parse(&incoming).unwrap();
        DefaultLevel::remember(&mut restored, "one", "demo", &options).unwrap();
        let request = options
            .bind_level(&mut c, session, "one", "demo", restored.as_ref(), explicit)
            .unwrap()
            .unwrap();
        assert_eq!(
            request["params"],
            json!({"sessionId":session,"configId":"thinking","value":expected})
        );
        reply(
            &mut c,
            &request,
            json!({"configOptions":thinking_menu(expected)}),
        );
    }
    assert_eq!(restored.unwrap().level(), "medium");
}

#[test]
fn unlisted_levels_and_combined_model_ids_never_trigger_a_default_write() {
    use canonic_agent_kit::acp::antigravity::model::DefaultLevel;
    let menu = thinking_menu("medium");
    let mut saved = None;
    DefaultLevel::remember(&mut saved, "one", "demo", &Options::parse(&menu).unwrap()).unwrap();
    let mut changed = thinking_menu("low");
    changed[1]["options"] = json!([{"value":"low"}]);
    let options = Options::parse(&changed).unwrap();
    assert!(DefaultLevel::remember(&mut saved, "two", "demo", &options).is_err());
    let mut c = connect("1.6.4", false, &[]);
    assert!(
        options
            .bind_level(&mut c, "s", "one", "demo", saved.as_ref(), None)
            .unwrap()
            .is_none()
    );
    assert!(
        options
            .bind_level(&mut c, "s", "one", "demo-pro-high", saved.as_ref(), None)
            .unwrap()
            .is_none()
    );
    assert!(
        options
            .bind_level(&mut c, "s", "one", "demo", saved.as_ref(), Some("unlisted"))
            .is_err()
    );
    assert!(
        options
            .bind_level(&mut c, "s", "two", "demo", saved.as_ref(), None)
            .is_err()
    );
    assert!(
        options
            .bind_level(&mut c, "s", "one", "demo-pro", saved.as_ref(), None)
            .is_err()
    );
}

#[test]
fn profile_and_plugin_readiness_keep_policy_failures_distinct() {
    let config = json!({"mcpServers":{"acme":{},"off":{"disabled":true}}});
    let plugin = json!({"disabled":true});
    let names = mcp::profile(
        Some(&config),
        &[
            Plugin {
                name: "excluded",
                enabled: None,
                manifest: Some(&plugin),
                config: &config,
            },
            Plugin {
                name: "missing",
                enabled: Some(true),
                manifest: None,
                config: &config,
            },
            Plugin {
                name: "extra",
                enabled: Some(true),
                manifest: Some(&plugin),
                config: &config,
            },
        ],
    )
    .unwrap();
    assert_eq!(
        names.into_iter().collect::<Vec<_>>(),
        ["acme", "extra_acme"]
    );
    let snapshot = json!({"states":[
        {"spec":{"serverName":"acme"},"status":"MCP_SERVER_STATUS_READY"},
        {"spec":{"serverName":"extra_acme"},"status":"MCP_SERVER_STATUS_DISABLED_BY_ADMIN"},
        {"spec":{"serverName":"bad"},"status":"MCP_SERVER_STATUS_ERROR"}
    ]});
    let states = mcp::observe(&["acme", "extra_acme", "bad", "missing"], &snapshot).unwrap();
    assert_eq!(states["acme"], State::Ready);
    assert_eq!(states["bad"], State::Failed);
    assert_eq!(states["extra_acme"], State::DisabledByAdmin);
    assert_eq!(states["missing"], State::Pending);
    assert!(
        mcp::observe(
            &["acme"],
            &json!({"states":[snapshot["states"][0],snapshot["states"][0]]})
        )
        .is_err()
    );
}
