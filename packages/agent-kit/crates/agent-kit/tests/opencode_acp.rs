#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::{
    acp::{Client, Content, Event, Open, Session, Update, UpdateKind},
    opencode::acp::{
        Error, Failure, Login,
        compaction::Timeline,
        interaction::{Decision, Permission, Question, Reply},
        options::Menu,
        sessions::{Attach, Pages},
        view::{Turn, Usage},
    },
    relay,
};
use serde_json::{Value, json};

#[path = "opencode_acp/children.rs"]
mod children;
#[path = "opencode_acp/steering.rs"]
mod steering;

#[test]
fn uri_images_can_use_a_reviewed_link_without_reading_or_changing_audience() {
    use canonic_agent_kit::opencode::acp::prompt::image_link;
    let image = json!({"type":"image","uri":"file:///p/asset.png","mimeType":"image/png",
        "annotations":{"audience":["assistant"]}});
    let link = image_link(&image, "asset.png").unwrap();
    assert_eq!(link["type"], "resource_link");
    assert_eq!(link["name"], "asset.png");
    for k in ["annotations", "uri", "mimeType"] {
        assert_eq!(link[k], image[k]);
    }
    for (key, value) in [
        ("type", json!("audio")),
        ("uri", json!("relative")),
        ("data", json!("x")),
        ("annotations", json!({"audience":["user"]})),
        ("mimeType", json!("text/plain")),
        ("name", json!("other")),
    ] {
        let mut bad = image.clone();
        bad[key] = value;
        assert!(image_link(&bad, "asset.png").is_err());
    }
    assert!(image_link(&image, " ").is_err());
}

#[test]
fn prompt_audiences_and_embedded_data_are_resolved_without_reading_a_source() {
    use canonic_agent_kit::opencode::{
        acp::prompt::Part, attachments::Visible, tools::Error as ToolError,
    };
    let deny = |_: &std::path::Path,
                _: usize|
     -> Result<
        Option<canonic_agent_kit::opencode::attachments::Snapshot>,
        ToolError,
    > { panic!("unexpected read") };
    let assistant =
        json!({"type":"text","text":"context","annotations":{"audience":["assistant"]}});
    assert!(matches!(
        Part::admit(&assistant, 50, deny),
        Ok(Part::Context("context"))
    ));
    let hidden =
        json!({"type":"resource_link","uri":"file:///private","annotations":{"audience":["user"]}});
    assert!(matches!(Part::admit(&hidden, 50, deny), Ok(Part::Omit)));
    let resource = json!({"type":"resource","resource":{"uri":"file:///unknown","text":"inline"}});
    assert!(matches!(
        Part::admit(&resource, 50, deny),
        Ok(Part::Inline {
            uri: "file:///unknown",
            text: "inline"
        })
    ));
    let blob = json!({"type":"resource","resource":{"uri":"file:///unknown","blob":"c2FtcGxl"}});
    let Part::Attached(a) = Part::admit(&blob, 6, deny).unwrap() else {
        panic!()
    };
    assert!(matches!(a.visible(|_| false), Visible::Text("sample")));
    assert!(matches!(Part::admit(&blob, 5, deny), Err(ToolError::Limit)));
    assert!(matches!(
        Part::admit(&json!({"type":"audio"}), 6, deny),
        Ok(Part::Omit)
    ));
    for block in [
        json!({"type":"image"}),
        json!({"type":"image","data":"??"}),
        json!({"type":"text","text":"private","annotations":{"audience":["unrecognized"]}}),
        json!({"type":"resource","resource":{"uri":"file:///unknown","text":"a","blob":"YQ=="}}),
    ] {
        assert!(Part::admit(&block, 64, deny).is_err());
    }
}

#[test]
fn links_require_an_explicit_file_decision_and_only_an_allowed_miss_can_fall_back() {
    use canonic_agent_kit::opencode::{
        acp::prompt::Part,
        attachments::{Snapshot, Visible},
        tools::Error as ToolError,
    };
    let path = std::env::temp_dir().join("approved file.txt");
    let url = url::Url::from_file_path(&path).unwrap();
    let mut zed = url::Url::parse("zed://file").unwrap();
    zed.query_pairs_mut()
        .append_pair("path", path.to_str().unwrap());
    for link in [
        json!({"type":"resource_link","name":"approved","uri":url.as_str()}),
        json!({"type":"image","uri":zed.as_str()}),
    ] {
        let Part::Attached(a) = Part::admit(&link, 64, |file, limit| {
            assert_eq!(file, path);
            assert_eq!(limit, 64);
            Ok(Some(Snapshot::Bytes(b"approved".to_vec())))
        })
        .unwrap() else {
            panic!()
        };
        assert!(matches!(a.visible(|_| false), Visible::Text("approved")));
        assert!(matches!(
            Part::admit(&link, 64, |_, _| Ok(None)),
            Ok(Part::Link { .. })
        ));
        assert!(matches!(
            Part::admit(&link, 64, |_, _| Err(ToolError::Target)),
            Err(ToolError::Target)
        ));
    }
    zed.query_pairs_mut().append_pair("path", "other");
    let duplicate = json!({"type":"resource_link","uri":zed.as_str()});
    assert!(Part::admit(&duplicate, 64, |_, _| panic!()).is_err());
    let remote = json!({"type":"resource_link","uri":"https://example.invalid/page","name":"spec"});
    assert!(matches!(
        Part::admit(&remote, 64, |_, _| panic!()),
        Ok(Part::Link {
            uri: "https://example.invalid/page",
            name: Some("spec")
        })
    ));
}

fn correlated(client: &mut Client, frame: &Value, body: Value) -> Event {
    let mut reply = json!({"jsonrpc":"2.0","id":frame["id"]});
    reply["result"] = body;
    client.receive(reply).expect("correlated reply")
}

fn connected() -> Client {
    let mut client = Client::default();
    let init = client
        .initialize(
            &relay::Client {
                name: "example",
                version: "1",
            },
            Login::Agent.capabilities(true, true),
        )
        .expect("handshake");
    let caps = &init["params"]["clientCapabilities"];
    assert_eq!(caps["session"]["compaction"], json!({}));
    assert_eq!(caps["elicitation"]["form"], json!({}));
    let result = json!({"protocolVersion":1,"authMethods":[{"id":"opencode-login","type":"agent"}],
        "agentCapabilities":{"loadSession":true,"sessionCapabilities":{"list":{},"additionalDirectories":{},"resume":{},"fork":{}}}});
    correlated(&mut client, &init, result.clone());
    let request = Login::Agent
        .negotiate(&result)
        .expect("agent auth")
        .authenticate(&mut client)
        .expect("begin auth");
    assert_eq!(request["params"]["methodId"], "opencode-login");
    correlated(&mut client, &request, json!({}));
    client
}

#[test]
fn terminal_login_is_never_an_agent_request_or_peer_selected_command() {
    let mut client = connected();
    let response = json!({"protocolVersion":1,"authMethods":[{"id":"opencode-login","type":"terminal","args":["--login"]}]});
    let login = Login::Terminal.negotiate(&response).unwrap();
    assert_eq!(login.terminal_args(), Some(["acp", "--login"]));
    assert!(login.authenticate(&mut client).is_err());
    assert!(Login::Agent.negotiate(&response).is_err());
    let mut legacy = json!({"protocolVersion":1,"authMethods":[{"id":"opencode-login","_meta":{"terminal-auth":{"command":"opencode","args":["auth","login"]}}}]});
    assert_eq!(
        Login::LegacyTerminal
            .negotiate(&legacy)
            .unwrap()
            .terminal_args(),
        Some(["auth", "login"])
    );
    legacy["authMethods"][0]["_meta"]["terminal-auth"]["command"] = json!("other");
    assert!(Login::LegacyTerminal.negotiate(&legacy).is_err());
}

#[test]
fn session_pages_bind_requests_keep_the_directory_and_stop_at_a_cursor_cycle() {
    let mut client = connected();
    let cwd = std::env::current_dir().unwrap();
    let mut pages = Pages::new(Some(cwd.clone()), 3);
    let page = pages.request(&mut client).unwrap().unwrap();
    assert!(pages.request(&mut client).is_err());
    let first = correlated(
        &mut client,
        &page,
        json!({"sessions":[{
        "sessionId":"two","cwd":cwd,"additionalDirectories":[cwd],
        "_meta":{"opencode/child-session":{"id":"two","parentID":"one","title":"lookup"}}
    }],"nextCursor":"next"}),
    );
    let listed = pages.accept(&first).unwrap();
    assert_eq!(listed[0].child.unwrap().parent, "one");
    assert_eq!(listed[0].roots, [cwd.as_path()]);
    let page = pages.request(&mut client).unwrap().unwrap();
    assert_eq!(page["params"], json!({"cwd":cwd,"cursor":"next"}));
    assert!(pages.accept(&first).is_err());
    let last = correlated(
        &mut client,
        &page,
        json!({"sessions":[],"nextCursor":"next"}),
    );
    assert!(pages.accept(&last).is_err());
    assert!(pages.request(&mut client).is_err());
    let mut single = Pages::new(None, 1);
    let page = single.request(&mut client).unwrap().unwrap();
    let last = correlated(&mut client, &page, json!({"sessions":[]}));
    single.accept(&last).unwrap();
    assert!(single.request(&mut client).unwrap().is_none());
}

#[test]
fn a_filtered_page_never_authorizes_a_session_under_another_directory() {
    let mut client = connected();
    let cwd = std::env::current_dir().unwrap();
    let mut pages = Pages::new(Some(cwd.clone()), 2);
    let page = pages.request(&mut client).unwrap().unwrap();
    let event = correlated(
        &mut client,
        &page,
        json!({"sessions":[
            {"sessionId":"s","cwd":cwd.join("other"),"additionalDirectories":[cwd]}
        ]}),
    );
    assert!(matches!(pages.accept(&event), Err(Error::Scope)));
    assert!(pages.request(&mut client).is_err());
}

#[test]
fn attaching_reviews_replacement_roots_in_order_and_never_merges_persisted_grants() {
    let mut client = connected();
    let cwd = std::env::current_dir().unwrap();
    let mut pages = Pages::new(Some(cwd.clone()), 1);
    let page = pages.request(&mut client).unwrap().unwrap();
    let event = correlated(
        &mut client,
        &page,
        json!({"sessions":[
            {"sessionId":"s","cwd":cwd,"additionalDirectories":[cwd.join("previous")]}
        ]}),
    );
    let listings = pages.accept(&event).unwrap();
    let saved = &listings[0];
    let base = cwd.join("allowed");
    let child = base.join("inside");
    let requested = [base.clone(), child.clone(), cwd.clone(), base.clone()];
    let servers = [json!({"name":"local","command":"fixture","args":[],"env":[]})];
    assert!(matches!(
        saved.reopen(&mut client, Attach::Fork, &requested, &servers, |_| false),
        Err(Error::Scope)
    ));
    assert!(matches!(
        saved.reopen(
            &mut client,
            Attach::Resume,
            &[cwd.join("*")],
            &[],
            |_| panic!()
        ),
        Err(Error::Invalid)
    ));
    let frame = saved
        .reopen(&mut client, Attach::Fork, &requested, &servers, |options| {
            assert_eq!(options.cwd, cwd);
            assert_eq!(
                options.additional_directories.unwrap(),
                [base.clone(), child.clone()]
            );
            assert_eq!(options.servers, servers);
            true
        })
        .unwrap();
    assert_eq!(frame["method"], "session/fork");
    assert_eq!(
        frame["params"],
        json!({"cwd":cwd,"sessionId":"s","mcpServers":servers,
        "additionalDirectories":[base,child]})
    );
    correlated(&mut client, &frame, json!({"sessionId":"branch"}));
    for (mode, method) in [
        (Attach::Load, "session/load"),
        (Attach::Resume, "session/resume"),
    ] {
        let reset = saved.reopen(&mut client, mode, &[], &[], |_| true).unwrap();
        assert_eq!(reset["method"], method);
        assert_eq!(reset["params"]["additionalDirectories"], json!([]));
        correlated(&mut client, &reset, json!({}));
    }
}

#[test]
fn catalog_uses_the_visible_agent_pin_and_resolves_advertised_ids_before_efforts() {
    use canonic_agent_kit::opencode::acp::options::Catalog;
    let agents = json!([
        {"id":"child","mode":"subagent"},
        {"id":"private","hidden":true},
        {"id":"review","name":"Review","model":{"providerID":"a","id":"team/m","variant":"deep"}},
        {"id":"plan","name":"Plan"}
    ]);
    let models = json!([
        {"id":"first","providerID":"b","enabled":true,"variants":[{"id":"default"}]},
        {"id":"team/m","providerID":"a","enabled":true,"variants":[{"id":"deep"},{"id":"fast"}]},
        {"id":"team/m/deep","providerID":"a","enabled":true,"variants":[]},
        {"id":"disabled","providerID":"b","enabled":false,"variants":[]}
    ]);
    let preferred = json!({"providerID":"b","id":"first"});
    let mut catalog = Catalog::new(
        agents.as_array().unwrap(),
        models.as_array().unwrap(),
        Some(&preferred),
    )
    .unwrap();
    assert_eq!(catalog.reference(), agents[2]["model"]);
    let menu = catalog
        .menu("one", str::to_uppercase, str::to_owned)
        .unwrap();
    assert_eq!(menu.current("model"), Some("a/team/m"));
    assert_eq!(menu.current("effort"), Some("deep"));
    assert_eq!(menu.current("mode"), Some("review"));
    assert_eq!(
        menu.modes().unwrap().unwrap()["availableModes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    catalog.select("model", "a/team/m").unwrap();
    assert_eq!(catalog.reference()["variant"], "deep");
    catalog.select("model", "a/team/m/deep").unwrap();
    assert_eq!(
        catalog.reference(),
        json!({"providerID":"a","id":"team/m/deep"})
    );
    catalog.select("model", "a/team/m/fast").unwrap();
    assert_eq!(catalog.reference()["variant"], "fast");
    assert!(catalog.select("effort", "hidden").is_err());
    assert!(catalog.select("model", "b/disabled").is_err());
    assert!(catalog.select("mode", "child").is_err());
    catalog.select("mode", "plan").unwrap();
    assert_eq!(catalog.reference()["variant"], "fast");
    let primary = &agents.as_array().unwrap()[3..];
    let stale = json!({"providerID":"b","id":"disabled"});
    assert!(Catalog::new(primary, models.as_array().unwrap(), Some(&stale)).is_err());
    let fallback = Catalog::new(primary, models.as_array().unwrap(), None).unwrap();
    assert_eq!(
        fallback.reference(),
        json!({"providerID":"b","id":"first","variant":"default"})
    );
}

#[test]
fn updated_options_remove_stale_selections_without_changing_a_child() {
    let mut client = connected();
    let cwd = std::env::current_dir().unwrap();
    let page = client
        .open(
            Open::New,
            &Session {
                cwd: &cwd,
                servers: &[],
                additional_directories: Some(&[]),
            },
        )
        .unwrap();
    let body = json!({"sessionId":"one","configOptions":[
        {"id":"model","type":"select","currentValue":"p/m","options":[{"group":"group","options":[{"value":"p/m"},{"value":"q/n"}]}]},
        {"id":"effort","type":"select","currentValue":"default","options":[{"value":"default"},{"value":"low"}]},
        {"id":"mode","type":"select","currentValue":"build","options":[
            {"name":"Plan","value":"plan","description":"Outline"},{"name":"Build","value":"build"}
        ]}
    ]});
    let event = correlated(&mut client, &page, body);
    let mut menu = Menu::opened(&event).unwrap();
    assert_eq!(menu.current("model"), Some("p/m"));
    assert_eq!(
        menu.modes().unwrap().unwrap(),
        json!({"currentModeId":"build","availableModes":[
            {"name":"Plan","id":"plan","description":"Outline"},{"name":"Build","id":"build"}
        ]})
    );
    let mode = |id: &str, meta: Value| {
        Event::Update(Update {
            session: "one".into(),
            kind: UpdateKind::Mode,
            data: json!({"sessionUpdate":"current_mode_update","currentModeId":id,"_meta":meta}),
        })
    };
    assert!(
        menu.refresh(&mode(
            "plan",
            json!({"opencode/child-session":{"id":"child"}})
        ))
        .is_err()
    );
    assert!(menu.refresh(&mode("other", json!({}))).is_err());
    assert_eq!(menu.current("mode"), Some("build"));
    menu.refresh(&mode("plan", json!({}))).unwrap();
    assert_eq!(menu.options()[2]["currentValue"], "plan");
    assert_eq!(menu.modes().unwrap().unwrap()["currentModeId"], "plan");
    assert_eq!(menu.values("model").collect::<Vec<_>>(), ["p/m", "q/n"]);
    let choose = menu.select(&mut client, "model", "q/n").unwrap();
    assert_eq!(
        choose["params"],
        json!({"sessionId":"one","configId":"model","value":"q/n"})
    );
    let options = json!({"configOptions":[{"id":"model","type":"select","currentValue":"q/n","options":[{"value":"q/n"}]}]});
    menu.refresh(&correlated(&mut client, &choose, options))
        .unwrap();
    assert!(menu.select(&mut client, "effort", "low").is_err());
    assert!(menu.modes().unwrap().is_none());
    assert!(menu.select(&mut client, "model", "p/m").is_err());
    let notice = Update {
        session: "one".into(),
        kind: UpdateKind::Config,
        data: json!({"configOptions":[],"_meta":{"opencode/child-session":{"id":"child"}}}),
    };
    assert!(menu.refresh(&Event::Update(notice)).is_err());
    assert_eq!(menu.current("model"), Some("q/n"));
    let notice = Update {
        session: "one".into(),
        kind: UpdateKind::Config,
        data: json!({"configOptions":[]}),
    };
    menu.refresh(&Event::Update(notice)).unwrap();
    assert_eq!(menu.current("model"), None);
}

#[test]
fn reviewed_options_keep_group_metadata_and_reject_superseded_replies() {
    let mut client = connected();
    let cwd = std::env::current_dir().unwrap();
    let open = client
        .open(
            Open::New,
            &Session {
                cwd: &cwd,
                servers: &[],
                additional_directories: None,
            },
        )
        .unwrap();
    let options = |active: &str| {
        json!([
            {"id":"model","type":"select","name":"Model","category":"model","currentValue":active,
            "options":[{"group":"p","name":"Provider","options":[
                {"value":"p/a","name":"A","description":"Visible label"},{"value":"p/b","name":"B"}
            ]}]},
            {"id":"extra","type":"extension","custom":true}
        ])
    };
    let first = correlated(
        &mut client,
        &open,
        json!({"sessionId":"one","configOptions":options("p/a")}),
    );
    let mut menu = Menu::opened(&first).unwrap();
    assert_eq!(
        menu.options()[0]["options"][0]["options"][0]["description"],
        "Visible label"
    );
    assert_eq!(menu.options()[1]["id"], "extra");
    assert!(
        menu.reviewed(&mut client, "model", "p/missing", |_, _, _| panic!())
            .is_err()
    );
    assert!(
        menu.reviewed(&mut client, "model", "p/b", |_, _, _| false)
            .is_err()
    );
    let change = |menu: &mut Menu, client: &mut Client| {
        menu.reviewed(client, "model", "p/b", |m, k, v| {
            m.session() == "one" && k == "model" && v == "p/b"
        })
        .unwrap()
    };
    let earlier = change(&mut menu, &mut client);
    let next = change(&mut menu, &mut client);
    let reply = |client: &mut Client, frame: &Value, active: &str| {
        correlated(client, frame, json!({"configOptions":options(active)}))
    };
    assert!(menu.confirm(&reply(&mut client, &earlier, "p/b")).is_err());
    assert_eq!(menu.current("model"), Some("p/a"));
    let different = reply(&mut client, &next, "p/a");
    assert!(!menu.confirm(&different).unwrap());
    assert!(menu.confirm(&different).is_err());
    let last = change(&mut menu, &mut client);
    assert!(menu.confirm(&reply(&mut client, &last, "p/b")).unwrap());
    let pending = change(&mut menu, &mut client);
    menu.refresh(&Event::Update(Update {
        session: "one".into(),
        kind: UpdateKind::Config,
        data: json!({"configOptions":[]}),
    }))
    .unwrap();
    assert!(menu.confirm(&reply(&mut client, &pending, "p/b")).is_err());
    assert_eq!(menu.options(), [] as [Value; 0]);
}

fn incoming(client: &mut Client, key: u64, method: &str, body: Value) -> Event {
    let mut frame = json!({"jsonrpc":"2.0","id":key,"method":method});
    frame["params"] = body;
    client.receive(frame).expect("agent request")
}

#[test]
fn text_only_questions_require_authorization_and_preserve_answer_shape() {
    use canonic_agent_kit::opencode::{
        acp::interaction::{Elicitation, Exposure},
        tools::question::{Form, State},
    };
    let form = Form::new(
        "ses_one",
        "frm_one",
        "Describe",
        json!({"questions":[
            {"header":"One","question":"First?","options":[]},
            {"header":"Many","question":"More?","multiple":true,"options":[]}
        ]}),
    )
    .unwrap();
    assert!(matches!(
        Elicitation::review(&form, None, |_| Exposure::Choices),
        Err(Error::Capability)
    ));
    let issued = Elicitation::review(&form, None, |_| Exposure::Text)
        .unwrap()
        .unwrap();
    let answer = json!({"action":"accept","content":{"q0":"first","q1":"more"}});
    assert!(
        matches!(issued.finish("ses_one","frm_one",&answer),Ok(State::Answered(values))
        if values==[vec!["first"],vec!["more"]])
    );
}

#[test]
fn round_trip_question_uses_reviewed_fields_and_reconciles_custom_answers() {
    use canonic_agent_kit::opencode::{
        acp::interaction::{Elicitation, Exposure},
        tools::question::{Form, State},
    };
    let form=Form::new("ses_one","frm_one","Choose",json!({"questions":[
        {"header":"One","question":"Which?","options":[{"label":"alpha"},{"label":"beta"}]},
        {"header":"Many","question":"Any?","multiple":true,"options":[{"label":"gamma"},{"label":"delta"}]},
        {"header":"Choice","question":"Optional details disabled","options":[{"label":"yes"},{"label":"no"}]},
    ]})).unwrap();
    assert!(
        Elicitation::review(&form, None, |_| Exposure::Withhold)
            .unwrap()
            .is_none()
    );
    let begin = || {
        Elicitation::review(&form, Some("call"), |field| {
            if field["key"] == "q2" {
                Exposure::Choices
            } else {
                Exposure::Text
            }
        })
        .unwrap()
        .unwrap()
    };
    let mut client = connected();
    client
        .prompt("ses_one", &[Content::Text("choose")])
        .unwrap();
    let issued = begin();
    let params = issued.params();
    let fields = &params["requestedSchema"]["properties"];
    assert!(fields.get("q2_custom").is_none() && fields["q1_custom"]["type"] == "string");
    let event = incoming(&mut client, 8, "elicitation/create", params.clone());
    let reply = Question::parse(&event, "ses_one").unwrap();
    assert_eq!(reply.tool(), Some("call"));
    assert_eq!(
        reply.form()["params"]["requestedSchema"]["properties"],
        *fields
    );
    let content =
        json!({"q0":"alpha","q0_custom":"other","q1":["delta"],"q1_custom":"extra","q2":"yes"});
    let (key, response) = reply.answer(Reply::Submit(&content)).unwrap();
    let message = client.reply(key, Ok(response)).unwrap();
    let value = &message["result"];
    assert!(
        matches!(issued.finish("ses_one","frm_one",value),Ok(State::Answered(values))
        if values==[vec!["other"],vec!["delta","extra"],vec!["yes"]])
    );
    assert!(matches!(
        begin().finish("ses_two", "frm_one", value),
        Err(Error::Scope)
    ));
    assert!(matches!(
        begin().finish("ses_one", "frm_two", value),
        Err(Error::Scope)
    ));
    for action in ["cancel", "decline"] {
        assert!(matches!(
            begin().finish("ses_one", "frm_one", &json!({"action":action})),
            Ok(State::Cancelled)
        ));
    }
    for invalid in [
        json!({"q0":"missing"}),
        json!({"q2_custom":"unexpected"}),
        json!({"q1_custom":"delta"}),
    ] {
        let mut changed = value.clone();
        changed["content"]
            .as_object_mut()
            .unwrap()
            .extend(invalid.as_object().unwrap().clone());
        assert!(begin().finish("ses_one", "frm_one", &changed).is_err());
    }
    let custom =
        json!({"action":"accept","content":{"q0_custom":"other","q1_custom":"extra","q2":"no"}});
    assert!(
        matches!(begin().finish("ses_one","frm_one",&custom),Ok(State::Answered(values)) if values==[vec!["other"],vec!["extra"],vec!["no"]])
    );
    assert!(
        begin()
            .finish(
                "ses_one",
                "frm_one",
                &json!({"action":"accept","content":{"q2":"yes"}})
            )
            .is_err()
    );
}

#[test]
fn reviewed_form_preserves_choice_details_and_rejects_unknown_constraints() {
    let mut client = connected();
    client.prompt("one", &[Content::Text("run")]).unwrap();
    let schema = json!({"type":"object","additionalProperties":false,"required":["item"],"properties":{
       "item":{"type":"array","uniqueItems":true,"items":{"anyOf":[
           {"type":"string","const":"a","title":"Alpha","description":"Choose first"},
           {"type":"string","const":"b","title":"Beta","description":"Choose second"}
       ]}}
    }});
    let params =
        json!({"mode":"form","sessionId":"one","message":"Choose","requestedSchema":schema});
    let event = incoming(&mut client, 4, "elicitation/create", params.clone());
    let question = Question::parse(&event, "one").unwrap();
    assert_eq!(question.form()["params"]["requestedSchema"], schema);
    assert!(
        question
            .answer(Reply::Submit(&json!({"item":["a","b"]})))
            .is_ok()
    );
    for answer in [
        json!({"item":["a","a"]}),
        json!({"item":["z"]}),
        json!({"item":["b"],"other":"a"}),
    ] {
        assert!(question.answer(Reply::Submit(&answer)).is_err());
    }
    let mut unsupported = params;
    unsupported["requestedSchema"]["properties"]["item"]["items"]["anyOf"][0]["pattern"] =
        ".".into();
    let event = incoming(&mut client, 5, "elicitation/create", unsupported);
    assert!(matches!(
        Question::parse(&event, "one"),
        Err(Error::Invalid)
    ));
}

#[test]
fn validate_a_reviewed_child_permission_and_a_user_supplied_form() {
    let mut client = connected();
    let task = client.prompt("one", &[Content::Text("run")]).unwrap();
    let preview = json!({"type":"diff","path":"file","newText":"new"});
    let content = canonic_agent_kit::opencode::acp::interaction::permission_content(
        Some("Review the path"),
        vec![preview.clone()],
    );
    let params = json!({"sessionId":"one","toolCall":{"toolCallId":"child:call","content":content,
        "_meta":{"opencode/child-session":{"id":"child","parentID":"one","depth":1}}},
        "options":[{"optionId":"once","kind":"allow_once"},{"optionId":"reject","kind":"reject_once"}]});
    let event = incoming(&mut client, 3, "session/request_permission", params);
    assert!(Permission::parse(&event, "two").is_err());
    let review = Permission::parse(&event, "one").unwrap();
    assert_eq!(review.child().unwrap().id, "child");
    assert_eq!(review.explanation(), Some("Review the path"));
    assert_eq!(review.tool()["content"][1], preview);
    assert!(review.answer(Decision::AllowAlways).is_err());
    let (key, answer) = review.answer(Decision::Reject).unwrap();
    let response = client.reply(key, Ok(answer)).unwrap();
    assert_eq!(response["id"], 3);
    assert_eq!(response["result"]["outcome"]["optionId"], "reject");
    assert!(client.reply(key, Ok(Value::Null)).is_err());
    let form = json!({"mode":"form","sessionId":"one","toolCallId":"q","message":"Choose a label",
        "requestedSchema":{"type":"object","properties":{"item":{"type":"string","oneOf":[{"const":"a","title":"Alpha"}]},"item_custom":{"type":"string"}},"required":["item"]}});
    let event = incoming(&mut client, 4, "elicitation/create", form);
    let question = Question::parse(&event, "one").unwrap();
    assert_eq!(question.tool(), Some("q"));
    assert!(
        question
            .answer(Reply::Submit(&json!({"item":"undeclared"})))
            .is_err()
    );
    let (key, answer) = question
        .answer(Reply::Submit(&json!({"item":"a","item_custom":"other"})))
        .unwrap();
    assert_eq!(answer["content"]["item_custom"], "other");
    client.reply(key, Ok(answer)).unwrap();
    correlated(&mut client, &task, json!({"stopReason":"end_turn"}));
}

#[test]
fn cancelling_a_prompt_replies_to_only_its_live_forms_and_permissions() {
    let mut client = connected();
    let first = client.prompt("one", &[Content::Text("hello")]).unwrap();
    let second = client.prompt("two", &[Content::Text("hello")]).unwrap();
    let Event::Request { key, .. } = incoming(
        &mut client,
        3,
        "session/request_permission",
        json!({"sessionId":"one"}),
    ) else {
        panic!()
    };
    incoming(
        &mut client,
        4,
        "elicitation/create",
        json!({"sessionId":"one"}),
    );
    let Event::Request { key: other, .. } = incoming(
        &mut client,
        5,
        "session/request_permission",
        json!({"sessionId":"two"}),
    ) else {
        panic!()
    };
    let frames = client.cancel_frames("one").unwrap();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["method"], "session/cancel");
    assert!(
        frames
            .iter()
            .any(|f| f["id"] == 3 && f["result"]["outcome"]["outcome"] == "cancelled")
    );
    assert!(
        frames
            .iter()
            .any(|f| f["id"] == 4 && f["result"]["action"] == "cancel")
    );
    assert!(client.reply(key, Ok(Value::Null)).is_err());
    client
        .reply(other, Ok(json!({"outcome":{"outcome":"cancelled"}})))
        .unwrap();
    let cancelled = client
        .cancel_prompt_request(second["id"].as_u64().unwrap())
        .unwrap();
    assert_eq!(cancelled["params"]["requestId"], second["id"]);
    for frame in [first, second] {
        correlated(&mut client, &frame, json!({"stopReason":"cancelled"}));
        assert!(
            client
                .cancel_prompt_request(frame["id"].as_u64().unwrap())
                .is_err()
        );
    }
}

fn update(client: &mut Client, body: Value) -> Update {
    let mut frame = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"one"}});
    frame["params"]["update"] = body;
    let Event::Update(update) = client.receive(frame).expect("update") else {
        panic!("expected update")
    };
    update
}

#[test]
fn live_and_replayed_parts_keep_independent_message_ids_and_only_emit_new_suffixes() {
    use canonic_agent_kit::opencode::acp::parts::{Parts, replay};
    let mut turn = Parts::new("session", 3, 14).unwrap();
    let event = |kind: &str, ordinal, field: &str, value: &str| {
        json!({"type":format!("session.{kind}"),"data":{
            "sessionID":"session","assistantMessageID":"msg","ordinal":ordinal,(field):value
        }})
    };
    let events = [
        event("text.delta", 0, "delta", "α"),
        event("reasoning.ended", 0, "text", "think"),
        event("text.ended", 0, "text", "α"),
        event("text.delta", 1, "delta", "end"),
        event("text.ended", 1, "text", "end."),
        event("text.ended", 1, "text", "end."),
    ];
    let chunks = events
        .iter()
        .filter_map(|e| turn.accept(e).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(chunks.len(), 4);
    let saved = json!({"id":"msg","type":"assistant","content":[
        {"type":"text","text":"α"},{"type":"tool"},{"type":"reasoning","text":"think"},{"type":"text","text":"end."}
    ]});
    let history = replay(&saved, 4, 11).unwrap();
    assert_eq!(history[0], chunks[0]);
    assert_eq!(history[0]["messageId"], "msg");
    assert_eq!(history[1], chunks[1]);
    assert_eq!(history[1]["messageId"], "msg:reasoning:0");
    assert_eq!(history[1]["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(history[2]["messageId"], "msg:text:1");
    for part in &chunks[2..] {
        assert_eq!(part["messageId"], history[2]["messageId"]);
    }
    assert_eq!(chunks[3]["content"]["text"], ".");
    assert!(replay(&saved, 3, 11).is_err());
    assert!(replay(&saved, 4, 10).is_err());
    assert!(matches!(turn.accept(&events[0]), Err(Error::Scope)));
    assert!(matches!(
        turn.accept(&event("text.ended", 2, "text", "x")),
        Err(Error::Limit)
    ));
}

#[test]
fn a_rewritten_snapshot_is_not_appended_and_rejections_preserve_capacity() {
    use canonic_agent_kit::opencode::acp::parts::Parts;
    let mut turn = Parts::new("one", 2, 4).unwrap();
    let mut event = json!({"type":"session.text.delta","data":{
        "sessionID":"two","assistantMessageID":"a","ordinal":0,"delta":"old"
    }});
    assert!(matches!(turn.accept(&event), Err(Error::Scope)));
    event["data"]["sessionID"] = json!("one");
    assert!(turn.accept(&event).unwrap().is_some());
    event["type"] = json!("session.text.ended");
    event["data"]["text"] = json!("new");
    assert!(turn.accept(&event).unwrap().is_none());
    event["data"]["assistantMessageID"] = json!("b");
    assert!(matches!(turn.accept(&event), Err(Error::Limit)));
    event["data"]["text"] = json!("x");
    assert_eq!(
        turn.accept(&event).unwrap().unwrap()["content"]["text"],
        "x"
    );
}

#[test]
fn command_snapshots_are_scoped_and_preserve_unknown_input() {
    use canonic_agent_kit::opencode::acp::commands::{Commands, Route, Selection};
    let mut client = connected();
    let mut list = update(
        &mut client,
        json!({"sessionUpdate":"available_commands_update","availableCommands":[
            {"name":"compact","description":"Compact"},{"name":"test","description":"Example","input":{"hint":"scope"}}
        ]}),
    );
    let menu = Commands::parse(&list, "one", 2).unwrap();
    assert_eq!(menu.entries()[1].hint, Some("scope"));
    assert!(matches!(
        menu.route("/test   a  b "),
        Route::Invoke {
            name: "test",
            arguments: "a  b "
        }
    ));
    assert!(matches!(menu.route("/test2"), Route::Message("/test2")));
    for separator in ["\n", "  \n", "\t\r\n"] {
        let raw = format!("/test{separator}   first\n\n\tsecond  ");
        assert!(matches!(
            menu.route(&raw),
            Route::Invoke {
                arguments: "   first\n\n\tsecond  ",
                ..
            }
        ));
        assert!(matches!(
            Selection::resolve(&raw, |_| true, |_| false),
            Selection::Command {
                arguments: "   first\n\n\tsecond  ",
                ..
            }
        ));
    }
    assert!(matches!(
        menu.route("/test\n\n  last"),
        Route::Invoke {
            arguments: "\n  last",
            ..
        }
    ));
    assert!(matches!(menu.route("/compact"), Route::Compact));
    assert!(matches!(
        Commands::parse(&list, "one", 1),
        Err(Error::Limit)
    ));
    assert!(matches!(
        Commands::parse(&list, "two", 2),
        Err(Error::Scope)
    ));
    list.data["availableCommands"] = json!([]);
    assert!(matches!(
        Commands::parse(&list, "one", 2).unwrap().route("/test"),
        Route::Message(_)
    ));
    list.data["availableCommands"] =
        json!([{"name":"x","description":""},{"name":"x","description":""}]);
    assert!(matches!(
        Commands::parse(&list, "one", 2),
        Err(Error::Invalid)
    ));
    list.data["_meta"] = json!({"opencode/child-session":{"id":"x","parentID":"one","depth":1}});
    assert!(matches!(
        Commands::parse(&list, "one", 2),
        Err(Error::Scope)
    ));
    assert!(matches!(
        Selection::resolve("/compact", |_| panic!(), |_| panic!()),
        Selection::Compact
    ));
    assert!(matches!(
        Selection::resolve("/test a", |id| id == "test", |_| panic!()),
        Selection::Command {
            name: "test",
            arguments: "a"
        }
    ));
    assert!(matches!(
        Selection::resolve("/test a", |_| false, |id| id == "test"),
        Selection::Skill {
            name: "test",
            prompt: "/test a"
        }
    ));
    assert!(matches!(
        Selection::resolve(" /test", |_| panic!(), |_| panic!()),
        Selection::Message(" /test")
    ));
}

#[test]
fn session_usage_replaces_snapshots_without_adding_children_or_prompt_totals() {
    let mut client = connected();
    let prompt = client.prompt("one", &[Content::Text("sample")]).unwrap();
    let mut turn = Turn::start(&prompt).unwrap();
    assert!(turn.session_usage().is_none());
    let mut report = json!({"sessionUpdate":"usage_update","size":100,"used":0});
    turn.observe(&update(&mut client, report.clone())).unwrap();
    assert_eq!(turn.session_usage().unwrap().used, 0);
    assert!(turn.session_usage().unwrap().cost.is_none());
    report["cost"] = json!({"currency":"EUR","amount":0.025});
    report["used"] = json!(102);
    turn.observe(&update(&mut client, report.clone())).unwrap();
    let saved = turn.session_usage().unwrap().clone();
    let cost = saved.cost.as_ref().unwrap();
    assert_eq!(cost.currency, "EUR");
    assert_eq!(cost.amount.as_f64(), Some(0.025));
    let mut child = report.clone();
    child["_meta"] = json!({"opencode/child-session":{"id":"child","parentID":"one","depth":1}});
    child["size"] = json!(200);
    let child = update(&mut client, child);
    let nested = turn.observe(&child).unwrap();
    assert_eq!(nested.session_usage().unwrap().unwrap().size, 200);
    for (field, invalid) in [
        ("size", json!(0)),
        ("used", json!(-1)),
        ("cost", json!({"currency":"USD"})),
        ("cost", json!({"currency":"US","amount":5})),
    ] {
        let mut bad = report.clone();
        bad[field] = invalid;
        assert!(turn.observe(&update(&mut client, bad)).is_err());
    }
    assert_eq!(turn.session_usage(), Some(&saved));
    report["cost"] = Value::Null;
    report["size"] = json!(500);
    turn.observe(&update(&mut client, report)).unwrap();
    let done = correlated(&mut client, &prompt, json!({"stopReason":"end_turn"}));
    assert!(turn.finish(&done).unwrap().is_none());
    assert_eq!(turn.session_usage().unwrap().size, 500);
    assert!(turn.session_usage().unwrap().cost.is_none());
}

#[test]
fn child_updates_do_not_replace_parent_retry_or_token_outcomes() {
    let mut client = connected();
    let frame = client.prompt("one", &[Content::Text("hello")]).unwrap();
    let mut turn = Turn::start(&frame).unwrap();
    let retry = update(
        &mut client,
        json!({"sessionUpdate":"session_info_update","_meta":{"opencode/retry":{
            "attempt":1,"nextRetryAt":"2026-10-01T12:00:00Z","error":{"type":"provider.rate-limit","status":429,"response":{"body":"private"}}
        }}}),
    );
    turn.observe(&retry).unwrap();
    let mut child = update(
        &mut client,
        json!({"sessionUpdate":"tool_call","toolCallId":"child:one","_meta":{"opencode/child-session":{"id":"child","parentID":"one","depth":1}}}),
    );
    assert_eq!(turn.observe(&child).unwrap().child.unwrap().id, "child");
    child.data["toolCallId"] = json!("one");
    assert!(matches!(turn.observe(&child), Err(Error::Scope)));
    child.kind = UpdateKind::Session;
    child.data["_meta"]["opencode/retry"] = Value::Null;
    turn.observe(&child).unwrap();
    assert_eq!(turn.retry().unwrap().status, Some(429));
    let clear = update(
        &mut client,
        json!({"sessionUpdate":"session_info_update","_meta":{"opencode/retry":null}}),
    );
    turn.observe(&clear).unwrap();
    assert!(turn.retry().is_none());
    turn.observe(&retry).unwrap();
    let event = correlated(
        &mut client,
        &frame,
        json!({"stopReason":"end_turn","usage":{"inputTokens":15,"outputTokens":4,"totalTokens":19}}),
    );
    assert_eq!(
        turn.finish(&event).unwrap(),
        Some(Usage {
            input: 15,
            output: 4,
            total: 19
        })
    );
    assert!(turn.retry().is_none());
    assert!(turn.observe(&child).is_err());
    assert!(turn.finish(&event).is_err());
    let next = client.prompt("one", &[Content::Text("again")]).unwrap();
    let mut failed = Turn::start(&next).unwrap();
    let event=client.receive(json!({"jsonrpc":"2.0","id":next["id"],"error":{"code":-32000,"message":"hidden","data":{"errorName":"provider.auth","status":401}}})).unwrap();
    assert_eq!(failed.finish(&event).unwrap(), None);
    let failure = Failure::from_reply(&event).unwrap();
    assert!(failure.auth_required);
    assert_eq!(failure.status, Some(401));
}

#[test]
fn compaction_updates_patch_in_place_across_replay_and_child_scopes() {
    let mut client = connected();
    let mut log = Timeline::new("one", 2, 16384);
    let chunk = update(
        &mut client,
        json!({"sessionUpdate":"compaction_summary_chunk","compactionId":"key","content":{"type":"text","text":"part"}}),
    );
    assert_eq!(log.apply(&chunk).unwrap(), Some(0));
    assert_eq!(log.entries()[0].status, "in_progress");
    let marker = update(
        &mut client,
        json!({"sessionUpdate":"session_info_update","_meta":{
        "opencode/child-session":{"id":"two","parentID":"one","depth":1},
        "opencode/compaction":{"messageId":"key","status":"failed","reason":"auto","error":{"type":"error"}}}}),
    );
    assert_eq!(log.apply(&marker).unwrap(), Some(1));
    let mut terminal = update(
        &mut client,
        json!({"sessionUpdate":"compaction_update","compactionId":"key","status":"completed"}),
    );
    log.apply(&terminal).unwrap();
    assert_eq!(log.entries()[0].summary[0]["text"], "part");
    terminal.data["summary"] = json!([{"type":"text","text":"final"}]);
    assert_eq!(log.apply(&terminal).unwrap(), Some(0));
    log.apply(&chunk).unwrap();
    assert_eq!(log.entries()[0].summary.len(), 2);
    assert_eq!(log.entries()[0].summary[0]["text"], "final");
    terminal.data["summary"] = Value::Null;
    log.apply(&terminal).unwrap();
    assert_eq!(log.entries()[0].summary, Vec::<Value>::new());
    assert_eq!(log.entries()[1].status, "failed");
    assert_eq!(log.entries()[1].automatic, Some(true));
    terminal.data["compactionId"] = json!("other");
    assert_eq!(log.apply(&terminal), Err(Error::Limit));
    let mut short = Timeline::new("one", 2, 4);
    assert_eq!(short.apply(&chunk), Err(Error::Limit));
    let [] = short.entries() else {
        panic!("no partial writes")
    };
}

#[cfg(all(feature = "sessions", unix))]
#[path = "support/opencode.rs"]
mod support;

#[cfg(all(feature = "sessions", unix))]
#[test]
fn a_real_stdio_child_observes_both_cancellation_answers_and_eof() {
    use canonic_agent_kit::acp::native::Provider;
    use std::path::Path;
    let temp = tempfile::tempdir().unwrap();
    support::runtime().block_on(async {
        for continuous in [false, true] {
            let mut command = support::node(temp.path());
            command
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode-acp.mjs"));
            let mut agent = Provider::OpenCode.spawn(command).unwrap();
            let mut init = agent
                .begin(support::limits(), |client| {
                    client.initialize(
                        &relay::Client {
                            name: "example",
                            version: "1",
                        },
                        Login::Agent.capabilities(true, true),
                    )
                })
                .unwrap();
            assert!(matches!(
                init.next().await.unwrap(),
                Event::Reply { result: Ok(_), .. }
            ));
            let mut opening = agent
                .begin(support::limits(), |client| {
                    client.open(
                        Open::New,
                        &Session {
                            cwd: temp.path(),
                            servers: &[],
                            additional_directories: None,
                        },
                    )
                })
                .unwrap();
            let menu = Menu::opened(&opening.next().await.unwrap()).unwrap();
            if continuous {
                let mut connection = agent.into_connection(support::limits()).unwrap();
                let id = connection
                    .request(|client| client.prompt(menu.session(), &[Content::Text("hello")]))
                    .await
                    .unwrap();
                let permission = connection.next().await.unwrap();
                let question = connection.next().await.unwrap();
                let (Event::Request { key: a, .. }, Event::Request { key: b, .. }) =
                    (permission, question)
                else {
                    panic!("expected permission and form");
                };
                assert!(connection.cancel_with_replies("other").await.is_err());
                assert!(connection.pending(a) && connection.pending(b));
                connection
                    .cancel_with_replies(menu.session())
                    .await
                    .unwrap();
                assert!(!connection.pending(a) && !connection.pending(b));
                assert!(matches!(connection.next().await.unwrap(),
                Event::Reply {id: reply, result: Ok(body), ..}
                if reply == id && body["stopReason"] == "cancelled"));
                assert!(
                    connection
                        .shutdown(support::limits())
                        .await
                        .unwrap()
                        .success()
                );
                continue;
            }
            let mut turn = agent
                .begin(support::limits(), |client| {
                    client.prompt(menu.session(), &[Content::Text("hello")])
                })
                .unwrap();
            let permission = turn.next().await.unwrap();
            Permission::parse(&permission, "one").unwrap();
            Question::parse(&turn.next().await.unwrap(), "one").unwrap();
            turn.cancel_with_replies().await.unwrap();
            let Event::Reply {
                result: Ok(result), ..
            } = turn.next().await.unwrap()
            else {
                panic!()
            };
            assert_eq!(result["stopReason"], "cancelled");
            assert!(agent.shutdown(support::limits()).await.unwrap().success());
        }
    });
}
