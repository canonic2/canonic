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
