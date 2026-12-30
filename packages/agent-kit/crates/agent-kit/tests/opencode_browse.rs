#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::api::{
    Api, Error, Response,
    events::Event,
    session::{
        Session,
        assets::Assets,
        browse::{Activity, Search},
        inspect::{ContextView, Diff, Disclosure},
    },
    spaces::{self, Checkpoint, Replica},
};
use serde_json::{Value, json};

#[path = "fixtures/service.rs"]
mod service;
const ROUTES: &[service::Route] = &[
    (
        "session.list",
        "get",
        "/api/session",
        "limit order search parentID archived directory project subpath cursor",
        false,
        200,
    ),
    (
        "experimental.session.stats",
        "get",
        "/api/experimental/session/stats",
        "from to project timezone tools",
        false,
        200,
    ),
    (
        "session.active",
        "get",
        "/api/session/active",
        "",
        false,
        200,
    ),
    (
        "session.get",
        "get",
        "/api/session/{sessionID}",
        "",
        false,
        200,
    ),
    (
        "experimental.session.contextUsage",
        "get",
        "/api/experimental/session/{sessionID}/context/usage",
        "topItems includeText",
        false,
        200,
    ),
    (
        "experimental.session.contextRaw",
        "get",
        "/api/experimental/session/{sessionID}/context/raw",
        "includePrompt",
        false,
        200,
    ),
    (
        "experimental.session.asset",
        "get",
        "/api/experimental/session/{sessionID}/asset",
        "type order counts source messageID distinct limit cursor",
        false,
        200,
    ),
    (
        "session.context",
        "get",
        "/api/session/{sessionID}/context",
        "",
        false,
        200,
    ),
    (
        "session.diff",
        "get",
        "/api/session/{sessionID}/diff",
        "from to context",
        false,
        200,
    ),
    (
        "experimental.session.instructions.entry.list",
        "get",
        "/api/experimental/session/{sessionID}/instructions/entries",
        "",
        false,
        200,
    ),
    (
        "session.generate",
        "post",
        "/api/session/{sessionID}/generate",
        "",
        true,
        200,
    ),
    (
        "session.message.get",
        "get",
        "/api/session/{sessionID}/message/{messageID}",
        "",
        false,
        200,
    ),
    (
        "experimental.integration.wellknown.add",
        "post",
        "/api/experimental/integration/wellknown",
        "location",
        true,
        204,
    ),
    (
        "experimental.space.reset",
        "post",
        "/api/experimental/space/reset",
        "",
        false,
        204,
    ),
];

fn schema() -> Value {
    let mut doc = service::schema(ROUTES);
    let parameters =
        &mut doc["paths"]["/api/experimental/session/{sessionID}/asset"]["get"]["parameters"];
    for parameter in parameters.as_array_mut().expect("asset parameters") {
        if parameter["name"] == "type" {
            parameter["schema"] =
                json!({"anyOf":[{"type":"string"},{"type":"array","items":{"type":"string"}}]});
        }
    }
    doc
}
fn ok(body: Value) -> Response {
    Response {
        status: 200,
        body: Some(body),
    }
}
fn done() -> Response {
    Response {
        status: 204,
        body: None,
    }
}
fn info(id: &str) -> Value {
    json!({"id":id,"projectID":"p","location":{"directory":"/work"}})
}
fn open<'a>(api: &'a Api<'a>) -> Session<'a> {
    api.open_session("ses_1", |_| Ok(ok(json!({"data":info("ses_1")}))))
        .expect("fixture session")
}

#[test]
fn a_cursor_cannot_change_the_selected_project_or_root_filter() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let filter = Search {
        parent: Some("null"),
        directory: Some("/work"),
        project: Some("p"),
        title: Some("issue%"),
        archived: Some(false),
        order: Some("desc"),
        limit: Some(1),
        ..Search::default()
    };
    let mut search = api.sessions(filter, 2).unwrap();
    let first = search
        .next(|r| {
            assert!(
                r.query
                    .contains(&("parentID".to_owned(), "null".to_owned()))
            );
            assert!(
                r.query
                    .contains(&("search".to_owned(), "issue%".to_owned()))
            );
            Ok(ok(
                json!({"data":[info("ses_1")],"cursor":{"next":"opaque"}}),
            ))
        })
        .unwrap()
        .unwrap();
    assert_eq!(first[0].id(), "ses_1");
    assert!(
        search
            .next(|r| {
                assert!(!r.query.iter().any(|(k, _)| k == "order"));
                assert!(
                    r.query
                        .contains(&("cursor".to_owned(), "opaque".to_owned()))
                );
                let mut entry = info("ses_2");
                entry["projectID"] = "elsewhere".into();
                Ok(ok(json!({"data":[entry],"cursor":{}})))
            })
            .is_err()
    );
    assert!(search.next(|_| panic!()).unwrap().is_none());
    let mut search = api
        .sessions(
            Search {
                parent: Some("null"),
                ..Search::default()
            },
            1,
        )
        .unwrap();
    assert!(
        search
            .next(|_| {
                let mut entry = info("ses_2");
                entry["parentID"] = "ses_1".into();
                Ok(ok(json!({"data":[entry],"cursor":{}})))
            })
            .is_err()
    );
}

#[test]
fn active_process_status_and_activity_windows_are_independent() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let active = api
        .active_sessions(|_| Ok(ok(json!({"data":{"ses_1":{"type":"running"}}}))))
        .unwrap();
    assert!(active.contains("ses_1"));
    assert!(
        api.active_sessions(|_| Ok(ok(json!({"data":{"ses_1":{"type":"idle"}}}))))
            .is_err()
    );
    let window = Activity {
        from: Some(12),
        to: Some(34),
        project: Some("p"),
        timezone: Some("UTC"),
        tools: Some("detail"),
    };
    let info = api
        .activity(&window, |r| {
            assert!(r.query.contains(&("tools".to_owned(), "detail".to_owned())));
            Ok(ok(
                json!({"data":{"range":{"from":12,"to":34},"sessions":3}}),
            ))
        })
        .unwrap();
    assert_eq!(info["sessions"], 3);
    assert!(
        api.activity(&window, |_| Ok(ok(
            json!({"data":{"range":{"from":0,"to":34}}})
        )))
        .is_err()
    );
}

#[test]
fn prompt_bodies_require_explicit_disclosure_and_messages_stay_lazy() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let session = open(&api);
    let usage = ContextView::Usage { top: Some(8) };
    assert!(
        session
            .context_report(
                ContextView::Usage { top: Some(51) },
                Disclosure::Prompt,
                |_| panic!()
            )
            .is_err()
    );
    assert!(
        session
            .context_report(usage, Disclosure::Metadata, |r| {
                assert!(
                    r.query
                        .contains(&("includeText".to_owned(), "false".to_owned()))
                );
                Ok(ok(json!({"data":{"sessionID":"ses_1","throughSeq":5,
            "prompt":{"system":[],"tools":[{"text":"private"}]}}})))
            })
            .is_err()
    );
    let raw = |slot: &str| {
        ok(
            json!({"data":{"sessionID":"ses_1","throughSeq":5,"parts":[{"slot":slot,"text":"private"}]}}),
        )
    };
    assert!(
        session
            .context_report(ContextView::Raw, Disclosure::Prompt, |_| Ok(raw(
                "messages"
            )))
            .is_err()
    );
    let report = session
        .context_report(ContextView::Raw, Disclosure::Prompt, |r| {
            assert_eq!(r.query[0].0, "includePrompt");
            Ok(raw("system"))
        })
        .unwrap();
    assert_eq!(report["throughSeq"], 5);
    assert_eq!(
        ContextView::Raw
            .check("ses_1", Disclosure::Prompt, &report)
            .unwrap(),
        5
    );
    assert!(
        ContextView::Raw
            .check("ses_1", Disclosure::Metadata, &report)
            .is_err()
    );
    assert!(
        ContextView::Raw
            .check("ses_2", Disclosure::Prompt, &report)
            .is_err()
    );
    assert!(
        session
            .message("msg_a", |_| Ok(ok(json!({"data":{"id":"msg_b"}}))))
            .is_err()
    );
    let messages = session
        .context(|_| Ok(ok(json!({"data":[{"id":"msg_a"},{"id":"msg_b"}]}))))
        .unwrap();
    assert_eq!(messages[0]["id"], "msg_a");
}

#[test]
fn attachment_pages_preserve_snapshot_identity_and_stop_after_a_revert() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let session = open(&api);
    let filter = Assets {
        types: &["image", "video"],
        message: Some("msg_a"),
        distinct: true,
        counts: true,
        order: Some("desc"),
        ..Assets::default()
    };
    let asset = json!({"id":"a","key":"img","sessionID":"ses_1","messageID":"msg_a",
        "type":"image","path":"/work/screenshot.png","blobID":"blob_1"});
    let mut gallery = session.assets(filter, 2).unwrap();
    let page = gallery
        .next(|r| {
            assert_eq!(r.query.iter().filter(|(k, _)| k == "type").count(), 2);
            Ok(ok(
                json!({"data":[asset],"counts":{"image":1},"cursor":{"next":"second"}}),
            ))
        })
        .unwrap()
        .unwrap();
    assert_eq!(page.counts.unwrap()["image"], 1);
    assert_eq!(page.assets[0]["blobID"], "blob_1");
    assert!(
        gallery
            .next(|r| {
                assert!(r.query.contains(&("order".to_owned(), "desc".to_owned())));
                let mut duplicate = asset.clone();
                duplicate["id"] = "b".into();
                Ok(ok(
                    json!({"data":[duplicate],"counts":{"image":1},"cursor":{}}),
                ))
            })
            .is_err()
    );
    let mut gallery = session.assets(Assets::default(), 1).unwrap();
    let revert = |id: &str| {
        Event::parse(json!({"id":"evt_1","type":"session.revert.staged",
        "created":0,"data":{"sessionID":id}}))
    };
    assert!(!gallery.observe(&revert("ses_2").unwrap()));
    assert!(gallery.observe(&revert("ses_1").unwrap()));
    assert!(gallery.next(|_| panic!()).unwrap().is_none());
}

#[test]
fn sdk_asset_pages_retain_filters_and_refuse_stale_or_repeated_cursors() {
    let filter = || Assets {
        types: &["audio", "image"],
        order: Some("desc"),
        limit: Some(1),
        source: Some("user"),
        counts: true,
        distinct: true,
        ..Assets::default()
    };
    let mut list = filter().start("ses_1", 2).unwrap();
    let mut query = json!({"sessionID":"ses_1","type":["audio","image"],"order":"desc","limit":1,
        "source":"user","counts":true,"distinct":true});
    assert_eq!(list.input().unwrap(), Some(&query));
    let page = json!({"data":[{"id":"a","sessionID":"ses_1","key":"img","type":"image","source":"user"}],
        "counts":{"image":1,"document":3},"cursor":{"next":"2.1"}});
    assert_eq!(
        list.accept(page.clone()).unwrap().counts.unwrap()["document"],
        3
    );
    query["cursor"] = "2.1".into();
    assert_eq!(list.input().unwrap(), Some(&query));
    let repeated = json!({"data":[],"counts":{"image":1},"cursor":{"next":"2.1"}});
    assert!(list.accept(repeated).is_err());
    assert!(list.input().unwrap().is_none());
    let mut bounded = filter().start("ses_1", 1).unwrap();
    bounded.accept(page.clone()).unwrap();
    assert!(bounded.input().is_err());
    for wrong in [
        json!({"data":[{"id":"a","key":"img","sessionID":"ses_2","source":"user","type":"image"}],
        "counts":{"image":1},"cursor":{}}),
        json!({"data":[],"cursor":{},"counts":{"audio":-1}}),
        Value::Null,
    ] {
        assert!(filter().start("ses_1", 2).unwrap().accept(wrong).is_err());
    }
    let mut waiting = filter().start("ses_1", 2).unwrap();
    let change = Event::parse(
        json!({"id":"evt_1","type":"session.asset.added","created":0,"data":{"sessionID":"ses_1"}}),
    )
    .unwrap();
    assert!(waiting.observe(&change));
    assert!(waiting.accept(page).is_err());
}

#[test]
fn read_operations_and_transient_generation_leave_the_cached_session_alone() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let session = open(&api);
    let range = Diff {
        from: Some("msg_a"),
        to: Some("msg_b"),
        context: Some(0),
    };
    let changes = session
        .diff(&range, |r| {
            assert!(r.query.contains(&("context".to_owned(), "0".to_owned())));
            Ok(ok(json!({"data":[{"file":"a","more":true}]})))
        })
        .unwrap();
    assert_eq!(changes[0]["more"], true);
    assert!(
        session
            .instructions(|_| Ok(ok(json!({"data":[{"key":"a"},{"key":"a"}]}))))
            .is_err()
    );
    let input = json!({"prompt":"draft","files":[]});
    assert!(
        session
            .generate_text(input.clone(), |_, _| false, |_| panic!())
            .is_err()
    );
    let result = session
        .generate_text(
            input.clone(),
            |s, p| s.id() == "ses_1" && p == &input,
            |r| {
                assert_eq!(r.path, "/api/session/ses_1/generate");
                assert_eq!(r.body, Some(input.clone()));
                Ok(ok(
                    json!({"data":{"text":"","cost":0.01,"tokens":{"input":25}}}),
                ))
            },
        )
        .unwrap();
    assert_eq!(result["tokens"]["input"], 25);
    assert_eq!(session.info(), &info("ses_1"));
}

#[test]
fn integration_discovery_requires_consent_at_a_live_location() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = api
        .location(Some("/work"), |_| {
            Ok(ok(json!({"directory":"/work","project":{
        "id":"p","directory":"/work","canonical":"/work"}})))
        })
        .unwrap();
    let url = "https://integration.example.com";
    assert!(
        location
            .add_integration_source(url, |_, _| false, |_| panic!())
            .is_err()
    );
    location
        .add_integration_source(
            url,
            |l, u| l.directory() == "/work" && u == url,
            |r| {
                assert_eq!(r.query[0].1, "/work");
                assert_eq!(r.body, Some(json!({"url":url})));
                Ok(done())
            },
        )
        .unwrap();
    location.invalidate();
    assert!(
        location
            .add_integration_source(url, |_, _| panic!(), |_| panic!())
            .is_err()
    );
}

#[test]
fn restored_spaces_drop_old_cursors_before_an_ambiguous_reset() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let saved = Checkpoint {
        space: "ui".into(),
        epoch: "old".into(),
        revision: 7,
        cursor: "stale".into(),
        entries: std::collections::BTreeMap::new(),
    };
    let mut replicas = [Replica::open("ui".into(), Some(saved)).unwrap()];
    assert!(
        spaces::reset_after_restore(&api, &mut replicas, || Err(Error::Transport), |_| panic!())
            .is_err()
    );
    assert!(replicas[0].checkpoint().is_some());
    assert!(
        spaces::reset_after_restore(
            &api,
            &mut replicas,
            || Ok(()),
            |r| {
                assert_eq!(r.method, "POST");
                assert!(r.body.is_none());
                Err(Error::Transport)
            }
        )
        .is_err()
    );
    assert!(replicas[0].checkpoint().is_none());
    spaces::reset_after_restore(&api, &mut replicas, || Ok(()), |_| Ok(done())).unwrap();
}
