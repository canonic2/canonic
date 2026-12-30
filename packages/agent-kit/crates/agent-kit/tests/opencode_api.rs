#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::api::Api;
use serde_json::json;

#[test]
fn queued_prompt_waits_for_idle_before_reading_and_preflights_the_catalog() {
    use canonic_agent_kit::opencode::api::Response;
    let mut schema = json!({"paths":{
        "/api/session/{sessionID}/prompt":{"post":{"operationId":"session.prompt"}},
        "/api/session/{sessionID}/message":{"get":{"operationId":"session.message.list"}}
    }});
    let input = json!({"text":"review","id":"unique"});
    assert!(
        Api::discover(&schema)
            .unwrap()
            .turn("a", input.clone(), |_| panic!("no wait route"))
            .is_err()
    );
    schema["paths"]["/api/experimental/session/{sessionID}/wait"] =
        json!({"post":{"operationId":"experimental.session.wait"}});
    let api = Api::discover(&schema).unwrap();
    let mut paths = Vec::new();
    let page = api
        .turn("a", input, |r| {
            paths.push(r.path);
            Ok(match paths.len() {
                1 => {
                    assert_eq!(r.body.unwrap()["id"], "unique");
                    Response {
                        status: 200,
                        body: Some(json!({"data":{"sessionID":"a"}})),
                    }
                }
                2 => Response {
                    status: 204,
                    body: None,
                },
                _ => Response {
                    status: 200,
                    body: Some(json!({"data":[{"text":"result"}]})),
                },
            })
        })
        .unwrap();
    assert_eq!(
        paths,
        [
            "/api/session/a/prompt",
            "/api/experimental/session/a/wait",
            "/api/session/a/message"
        ]
    );
    assert_eq!(page.messages["data"][0]["text"], "result");
}

#[test]
fn agent_layers_apply_permissions_in_order_without_executing_anything() {
    use canonic_agent_kit::opencode::definitions::{Catalog, Effect, FileKind, Resource};
    let mut catalog = Catalog::default();
    catalog.layer(&json!({"permissions":[{"action":"shell","resource":"*","effect":"ask"},{"action":"read","resource":"*","effect":"allow"}],
        "agents":{"team/review":{"model":"acme/one","options":{"keep":true}}}})).unwrap();
    let id=catalog.markdown(FileKind::Agent,"team/review.md","---\nmode: subagent\npermissions:\n  - action: shell\n    resource: 'git status *'\n    effect: allow\n  - action: read\n    resource: 'src/*/key?.txt'\n    effect: deny\n---\nReview.").unwrap();
    catalog
        .layer(&json!({"agents":{"team/review":{"options":{"level":"high"}}}}))
        .unwrap();
    assert!(
        catalog
            .layer(&json!({"agents":{"team/review":{"mode":"invalid","model":"bad"}}}))
            .is_err()
    );
    let (_, definition) = catalog.agents().next().unwrap();
    assert_eq!(definition["model"], "acme/one");
    assert_eq!(definition["options"], json!({"keep":true,"level":"high"}));
    assert_eq!(definition["system"], "Review.");
    for (action, input, effect) in [
        (
            "shell",
            Resource::Literal("git status"),
            Some(Effect::Allow),
        ),
        (
            "shell",
            Resource::Literal("git status --short"),
            Some(Effect::Allow),
        ),
        ("shell", Resource::Literal("git status2"), Some(Effect::Ask)),
        (
            "read",
            Resource::WindowsPath(r"SRC\a\b\keyé.TXT"),
            Some(Effect::Deny),
        ),
        (
            "read",
            Resource::Path("src/keys/key12.txt"),
            Some(Effect::Allow),
        ),
        ("mcp", Resource::Literal("unknown"), None),
    ] {
        assert_eq!(catalog.decision(&id, action, input).unwrap(), effect);
    }
}

#[test]
fn command_expansion_preserves_raw_input_and_never_reexpands_arguments() {
    use canonic_agent_kit::opencode::definitions::{Catalog, FileKind};
    let mut catalog = Catalog::default();
    catalog
        .markdown(
            FileKind::Command,
            "team/check.md",
            "---\nagent: review\n---\n$1 vs $2 ($ARGUMENTS)",
        )
        .unwrap();
    let (config, text) = catalog
        .command("team/check", r#""$2 one" stable branch"#)
        .unwrap();
    assert_eq!(config["agent"], "review");
    assert_eq!(text, r#"$2 one vs stable branch ("$2 one" stable branch)"#);
    catalog
        .markdown(FileKind::Command, "simple.md", "Explain")
        .unwrap();
    assert_eq!(
        catalog.command("simple", "source").unwrap().1,
        "Explain\n\nsource"
    );
    assert!(catalog.markdown(FileKind::Agent, "../x.md", "bad").is_err());
}

#[test]
fn server_operations_use_the_selected_version_and_bind_paths_separately_from_content() {
    let schema = json!({"paths":{
        "/api/session/{sessionID}/prompt":{"post":{"operationId":"session.prompt","requestBody":{"required":true}}},
        "/api/session":{"get":{"operationId":"session.list"}},
        "/api/experimental/session/{sessionID}/export":{"get":{"operationId":"experimental.session.export"}}
    }});
    let api = Api::discover(&schema).unwrap();
    assert_eq!(api.operations().count(), 3);
    let body = json!({"parts":[{"type":"text","text":"hello"}]});
    let request = api
        .prepare(
            "session.prompt",
            &[("sessionID", "a")],
            vec![],
            Some(body.clone()),
        )
        .unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/api/session/a/prompt");
    assert_eq!(request.body.unwrap(), body);
    assert!(
        api.prepare("session.prompt", &[("sessionID", "a")], vec![], None)
            .is_err()
    );
    assert!(
        api.prepare("session.remove", &[("sessionID", "a")], vec![], None)
            .is_err()
    );
    for id in ["..", "/other", "%2F", "secret?query"] {
        assert!(
            api.prepare(
                "experimental.session.export",
                &[("sessionID", id)],
                vec![],
                None
            )
            .is_err()
        );
    }
    let query = vec![("directory".to_owned(), "/path with spaces".to_owned())];
    let list = api
        .prepare("session.list", &[], query.clone(), None)
        .unwrap();
    assert_eq!(list.query, query);
    assert_eq!(list.path, "/api/session");
}

#[test]
fn ambiguous_or_remote_catalog_entries_cannot_redirect_a_request() {
    for paths in [
        json!({"//example.com/api":{"post":{"operationId":"session.prompt"}}}),
        json!({"/api":{"post":{"operationId":"acme"},"get":{"operationId":"acme"}}}),
    ] {
        assert!(Api::discover(&json!({"paths":paths})).is_err());
    }
}

#[test]
fn file_routes_round_trip_relative_paths_and_reject_aliases_before_dispatch() {
    let schema = json!({"paths":{
        "/api/fs/read/*":{"get":{"operationId":"fs.read"}},
        "/api/experimental/skill/{skillID}/file/*":{"get":{"operationId":"experimental.skill.file"}},
        "/api/experimental/artifacts/{artifactID}/view/*":{"get":{"operationId":"experimental.artifacts.view"}},
        "/api/session/active":{"get":{"operationId":"session.active"}},
        "/api/session/{id}":{"get":{"operationId":"session.get"}},
        "/api/fs/find":{"get":{"operationId":"fs.find","parameters":[{"in":"query","name":"query","required":true}]}}
    }});
    let api = Api::discover(&schema).unwrap();
    let file = "notes/Résumé 1.md";
    let request = api
        .prepare(
            "experimental.skill.file",
            &[("skillID", "team:review"), ("*", file)],
            vec![],
            None,
        )
        .unwrap();
    assert_eq!(
        request.path,
        "/api/experimental/skill/team%3Areview/file/notes/R%C3%A9sum%C3%A9%201.md"
    );
    let route = api.route("GET", &request.path).unwrap();
    assert_eq!(route.operation, "experimental.skill.file");
    assert_eq!(route.ids["skillID"], "team:review");
    assert_eq!(route.ids["*"], file);
    assert!(
        api.prepare("session.get", &[("id", "active")], vec![], None)
            .is_err()
    );
    assert_eq!(
        api.route("GET", "/api/session/active").unwrap().operation,
        "session.active"
    );
    assert!(api.prepare("fs.find", &[], vec![], None).is_err());
    for bad in [
        "",
        "/outside",
        "a//b",
        "..",
        "a/../b",
        "%2Froot",
        "%2e%2e/file",
        "./x",
        "c:/tmp",
        "ab\\cd",
        "foo?x",
        "x#section",
    ] {
        assert!(api.prepare("fs.read", &[("*", bad)], vec![], None).is_err());
        assert!(api.route("GET", &format!("/api/fs/read/{bad}")).is_err());
    }
    let malformed = json!({"paths":{"/api/read/*/suffix":{"get":{"operationId":"a"}}}});
    assert!(Api::discover(&malformed).is_err());
}

#[test]
fn sdk_message_history_follows_short_pages_until_the_terminal_empty_page() {
    use canonic_agent_kit::opencode::api::MessagePages;
    let mut reader = MessagePages::new("ses_a", 3, 2).unwrap();
    let (op, input) = reader.operation().unwrap().unwrap();
    assert_eq!(op, "session.message.list");
    assert_eq!(input, json!({"sessionID":"ses_a","order":"asc","limit":3}));
    assert!(reader.operation().is_err());
    let rows = reader
        .accept_bound(json!({"data":[{"id":"msg_first"}],"cursor":{"next":"opaque"}}))
        .unwrap();
    assert_eq!(rows[0]["id"], "msg_first");
    assert_eq!(rows[0]["sessionID"], "ses_a");
    let (_, input) = reader.operation().unwrap().unwrap();
    assert_eq!(
        input,
        json!({"sessionID":"ses_a","cursor":"opaque","limit":3})
    );
    let last = reader.accept(json!({"data":[],"cursor":{}})).unwrap();
    assert_eq!(last.len(), 0);
    assert!(reader.operation().unwrap().is_none());
}

#[test]
fn sdk_message_history_refuses_duplicates_cycles_and_exhaustion() {
    use canonic_agent_kit::opencode::api::MessagePages;
    let first = json!({"data":[{"id":"msg_first"}],"cursor":{"next":"opaque"}});
    for malformed in [
        json!({"data":[{"id":"msg_second"}],"cursor":{"next":"opaque"}}),
        json!({"data":[{"id":"msg_first"}],"cursor":{}}),
        json!({"data":[{"id":"msg_b","sessionID":"ses_b"}],"cursor":{}}),
        json!({"data":[{"id":"msg_b"},{"id":"msg_c"}],"cursor":{}}),
        json!({"data":[]}),
    ] {
        let mut reader = MessagePages::new("ses_a", 1, 3).unwrap();
        reader.operation().unwrap().unwrap();
        reader.accept(first.clone()).unwrap();
        reader.operation().unwrap().unwrap();
        assert!(reader.accept_bound(malformed).is_err());
        assert!(reader.operation().is_err());
    }
    let mut short = MessagePages::new("ses_a", 1, 1).unwrap();
    short.operation().unwrap().unwrap();
    short.accept(first).unwrap();
    assert!(short.operation().is_err());
}

#[test]
fn following_a_message_cursor_retains_scope_and_filters_and_retires_on_cycles() {
    use canonic_agent_kit::opencode::api::{Direction, Pages, Response};
    let schema = json!({"paths":{"/api/session/{id}/message":{"get":{"operationId":"session.message.list"}}}});
    let api = Api::discover(&schema).unwrap();
    let mut pages = Pages::new(
        &api,
        "session.message.list",
        &[("id", "s")],
        vec![
            ("type".into(), "user".into()),
            ("order".into(), "desc".into()),
        ],
        Direction::Next,
        3,
    )
    .unwrap();
    let page = || {
        Ok(Response {
            status: 200,
            body: Some(json!({"data":[{"id":"m"}],"cursor":{"next":"opaque"}})),
        })
    };
    assert_eq!(
        pages
            .next(|r| {
                assert_eq!(r.query[1].0, "order");
                page()
            })
            .unwrap()
            .unwrap()[0]["id"],
        "m"
    );
    assert!(
        pages
            .next(|r| {
                assert_eq!(r.path, "/api/session/s/message");
                assert_eq!(
                    r.query,
                    [
                        ("type".into(), "user".into()),
                        ("cursor".into(), "opaque".into())
                    ]
                );
                page()
            })
            .is_err()
    );
    assert!(pages.next(|_| panic!("cycle")).unwrap().is_none());
}
