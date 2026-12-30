#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    api::auth::Integration,
    config::{
        Layer, Settings,
        origin::{Connected, Endpoint, LOGIN_LIMIT, credential},
    },
    definitions::Invalid,
    policy::{Action, Source},
};
use serde_json::json;
use std::time::Duration;

fn endpoint() -> Endpoint {
    Endpoint::new("https://gateway.example/").expect("fixture origin")
}

fn manifest() -> String {
    json!({
        "auth":{"command":["sample","key","one argument"],"env":"ACME_KEY"},
        "config":{"model":"base","providers":{"acme":{"settings":{"apiKey":"{env:ACME_KEY}"}}},
            "policies":[{"action":"tool.use","resource":"blocked","effect":"deny"}]},
        "remote_config":{"url":"https://config.example/settings",
            "headers":{"Authorization":"Bearer {env:ACME_KEY}"}}
    })
    .to_string()
}

#[test]
fn discovery_and_command_login_are_separate_decisions() {
    let allow = Settings::resolve([]).unwrap();
    let deny=Layer::parse(Source::Managed,r#"{"policies":[{"action":"integration.connect","resource":"https://gateway.example","effect":"deny"}]}"#).unwrap();
    let denied = Settings::resolve([deny]).unwrap();
    let endpoint = endpoint();
    let scope = Integration {
        id: endpoint.id(),
        directory: Some("/work"),
    };
    let (operation, request) = scope
        .register_source(allow.policies(), |review| {
            review.directory == Some("/work") && review.id == endpoint.id()
        })
        .unwrap();
    assert_eq!(operation, "experimental.integration.wellknown.add");
    assert_eq!(
        request,
        json!({"location":{"directory":"/work"},"url":"https://gateway.example"})
    );
    assert!(scope.register_source(allow.policies(), |_| false).is_err());
    assert!(
        scope
            .register_source(denied.policies(), |_| panic!())
            .is_err()
    );
    for id in [
        "http://gateway.example",
        "https://gateway.example/",
        "https://gateway.example/path",
    ] {
        assert!(
            (Integration { id, ..scope })
                .register_source(allow.policies(), |_| panic!())
                .is_err()
        );
    }
    let unscoped = Integration {
        directory: None,
        ..scope
    };
    let (_, request) = unscoped
        .register_source(allow.policies(), |_| true)
        .unwrap();
    assert_eq!(request, json!({"url":endpoint.id()}));
}

#[test]
fn remote_only_settings_use_explicit_values_and_preserve_the_last_reviewed_layer() {
    let endpoint = endpoint();
    let document = json!({
        "auth":{"command":["sample"],"env":"ACME_KEY"},
        "config":null,
        "remote_config":{
            "url":"https://config.example/{env:TEAM}",
            "headers":{"X-Team":"{env:TEAM}", "Authorization":"Bearer {env:ACME_KEY}"}
        }
    })
    .to_string();
    assert!(endpoint.manifest(200, &document).is_err());
    let resolve = |name: &str| {
        if name == "TEAM" {
            Ok("demo".into())
        } else {
            Err(Invalid)
        }
    };
    let parsed = endpoint.manifest_with(200, &document, resolve).unwrap();
    let deny = |_: &str| Err(Invalid);
    for reference in ["{file:path}", "{env:OTHER}"] {
        let changed = document.replace("{env:TEAM}", reference);
        assert!(endpoint.manifest_with(200, &changed, resolve).is_err());
    }
    let mut active = Connected::new(parsed);
    active
        .refresh_with(
            None,
            "opaque",
            resolve,
            |request| {
                assert_eq!(request.url.as_str(), "https://config.example/demo");
                assert_eq!(request.headers["authorization"], "Bearer opaque");
                assert_eq!(request.headers["x-team"], "demo");
                Ok((200, r#"{"config":{"username":"{env:TEAM}"}}"#.to_owned()))
            },
            |layers| layers.len() == 1 && layers[0].document()["username"] == "demo",
        )
        .unwrap();
    for invalid in ["one\rtwo", "one\ntwo"] {
        assert!(
            active
                .refresh_with(
                    None,
                    "opaque",
                    |_| Ok(invalid.into()),
                    |_| panic!(),
                    |_| panic!()
                )
                .is_err()
        );
    }
    assert!(
        active
            .refresh_with(None, "opaque", deny, |_| panic!(), |_| panic!())
            .is_err()
    );
    assert_eq!(
        Settings::resolve(active.layers()).unwrap().values()["username"],
        "demo"
    );
    assert_eq!(active.manifest().source(), document);
}

#[test]
fn login_requires_an_explicit_command_review_and_a_bounded_result() {
    let origin = endpoint();
    assert_eq!(origin.id(), "https://gateway.example");
    assert_eq!(
        origin.manifest_url(),
        "https://gateway.example/.well-known/opencode"
    );
    let doc = origin.manifest(200, &manifest()).unwrap();
    let none = Settings::resolve([]).unwrap();
    let argv = doc
        .login(none.policies(), |args, key, request| {
            args[0] == "sample"
                && key == "ACME_KEY"
                && request.is_some_and(|r| r.url.host_str() == Some("config.example"))
        })
        .unwrap();
    assert_eq!(argv, ["sample", "key", "one argument"]);
    assert!(doc.login(none.policies(), |_, _, _| false).is_err());
    let policy=Layer::parse(Source::Managed,r#"{"policies":[{"action":"integration.connect","resource":"https://gateway.example","effect":"deny"}]}"#).unwrap();
    let denied = Settings::resolve([policy]).unwrap();
    assert!(doc.login(denied.policies(), |_, _, _| panic!()).is_err());
    assert_eq!(
        credential(true, LOGIN_LIMIT, b"  fixture\n").unwrap(),
        "fixture"
    );
    assert!(credential(true, LOGIN_LIMIT + Duration::from_secs(1), b"fixture").is_err());
    assert!(credential(false, Duration::ZERO, b"fixture").is_err());
    assert!(credential(true, Duration::ZERO, b"one\ntwo").is_err());
    assert!(credential(true, Duration::ZERO, b" ").is_err());
}

#[test]
fn remote_settings_are_defaults_but_remote_restrictions_outlast_local_overrides() {
    let origin = endpoint();
    let mut active = Connected::new(origin.manifest(200, &manifest()).unwrap());
    active.refresh(None,"fixture",|request|{
        assert_eq!(request.url.host_str(),Some("config.example"));
        assert_eq!(request.headers["authorization"],"Bearer fixture");
        Ok((200,json!({"config":{"model":"remote","providers":{"acme":{"headers":{"x-example":"{env:ACME_KEY}"}}}}}).to_string()))
    },|layers|layers[1].document()["model"]=="remote").unwrap();
    let local=Layer::parse(Source::Global,r#"{"model":"local","policies":[{"action":"tool.use","resource":"blocked","effect":"allow"}]}"#).unwrap();
    let remote = Settings::resolve(active.layers()).unwrap();
    assert_eq!(remote.values()["model"], "remote");
    let settings = Settings::resolve(active.layers().chain([local.clone()])).unwrap();
    assert_eq!(settings.values()["model"], "local");
    assert_eq!(
        settings.values()["providers"]["acme"]["settings"]["apiKey"],
        "fixture"
    );
    assert_eq!(
        settings.values()["providers"]["acme"]["headers"]["x-example"],
        "fixture"
    );
    assert!(settings.policies().blocked(Action::Tool, "blocked"));
    let restored = origin.manifest(200, active.manifest().source()).unwrap();
    assert!(!restored.source().contains("fixture"));
    let mut restarted = Connected::new(restored);
    restarted
        .refresh(
            None,
            "fresh",
            |request| {
                assert_eq!(request.headers["authorization"], "Bearer fresh");
                Ok((200, r#"{"model":"direct"}"#.into()))
            },
            |_| true,
        )
        .unwrap();
    assert_eq!(
        Settings::resolve(restarted.layers()).unwrap().values()["model"],
        "direct"
    );
    assert!(
        active
            .refresh(None, "unused", |_| Err(Invalid), |_| panic!())
            .is_err()
    );
    assert!(
        active
            .refresh(None, "unused", |_| Ok((200, "{}".into())), |_| false)
            .is_err()
    );
    assert_eq!(
        Settings::resolve(active.layers()).unwrap().values(),
        remote.values()
    );
    drop(active);
    let logged_out = Settings::resolve([local]).unwrap();
    assert!(logged_out.values().get("providers").is_none());
    assert!(!logged_out.policies().blocked(Action::Tool, "blocked"));
}

#[test]
fn a_new_origin_or_login_binding_cannot_inherit_access() {
    for input in [
        "http://example.com",
        "https://example.com/path",
        "https://user@example.com",
        "https://example.com/?x=1",
    ] {
        assert!(Endpoint::new(input).is_err());
    }
    let origin = endpoint();
    let body = manifest();
    for bad in [
        "{}".into(),
        body.replace("ACME_KEY", "INVALID KEY"),
        body.replace("https://config", "http://config"),
        body.replace("Authorization", "Content-Length"),
    ] {
        assert!(origin.manifest(200, &bad).is_err());
    }
    let mut active = Connected::new(origin.manifest(200, &body).unwrap());
    let other = Endpoint::new("https://other.example").unwrap();
    for changed in [
        other.manifest(200, &body).unwrap(),
        origin
            .manifest(200, &body.replace("sample", "changed"))
            .unwrap(),
        origin
            .manifest(200, &body.replace("ACME_KEY", "OTHER_KEY"))
            .unwrap(),
        origin
            .manifest(200, &body.replace("{env:ACME_KEY}", "{file:/private}"))
            .unwrap(),
    ] {
        assert!(
            active
                .refresh(Some(changed), "dummy", |_| panic!(), |_| panic!())
                .is_err()
        );
    }
    assert!(
        active
            .refresh(None, "one\r\ntwo", |_| panic!(), |_| panic!())
            .is_err()
    );
    assert_eq!(active.layers().count(), 0);
}

#[test]
fn administrative_policy_can_withhold_workspace_settings_without_losing_its_denials() {
    let workspace = Layer::workspace(
        "console",
        Some("org"),
        r#"{
        "model":"workspace","mcp":{"service":{"type":"remote"}},
        "policies":[{"action":"tool.use","resource":"check","effect":"deny"}]
    }"#,
    )
    .unwrap();
    let deny = |source| {
        Layer::parse(source,r#"{"policies":[{"action":"integration.use","resource":"console#org","effect":"deny"}]}"#).expect("fixture policy")
    };
    for source in [
        Source::Project(0),
        Source::Workspace,
        Source::Global,
        Source::System,
        Source::Managed,
    ] {
        let settings = Settings::resolve([deny(source), workspace.clone()]).unwrap();
        let delivered = !matches!(source, Source::System | Source::Managed);
        assert_eq!(settings.values().get("mcp").is_some(), delivered);
        assert_eq!(settings.values().get("model").is_some(), delivered);
        assert!(settings.policies().blocked(Action::Tool, "check"));
    }
    assert!(Layer::workspace("console#other", None, "{}").is_err());
}
