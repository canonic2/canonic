#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::{
    api::{
        Api, Error, Location, Response,
        remote::{Directory, Package},
    },
    approval::Context,
    config::{Layer, Settings},
    definitions::Effect,
    policy::Source,
};
use serde_json::{Value, json};
use std::time::Duration;

#[path = "fixtures/service.rs"]
mod service;

const ROUTES: &[service::Route] = &[
    ("server.info", "get", "/api/info", "", false, 200),
    ("server.pair", "post", "/api/pair", "", false, 200),
    (
        "server.connect",
        "get",
        "/auth/connect/{code}",
        "",
        false,
        200,
    ),
    ("agent.list", "get", "/api/agent", "location", false, 200),
    (
        "agent.get",
        "get",
        "/api/agent/{agentID}",
        "location",
        false,
        200,
    ),
    ("plugin.list", "get", "/api/plugin", "location", false, 200),
    (
        "plugin.check",
        "post",
        "/api/plugin/check",
        "location",
        true,
        200,
    ),
    (
        "plugin.update",
        "post",
        "/api/plugin/update",
        "location",
        true,
        204,
    ),
    ("form.list", "get", "/api/form", "location", false, 200),
    (
        "permission.request.list",
        "get",
        "/api/permission/request",
        "location",
        false,
        200,
    ),
    (
        "permission.saved.list",
        "get",
        "/api/permission/saved",
        "projectID",
        false,
        200,
    ),
    (
        "permission.saved.update",
        "patch",
        "/api/permission/saved/{id}",
        "",
        true,
        200,
    ),
    (
        "permission.saved.remove",
        "delete",
        "/api/permission/saved/{id}",
        "",
        false,
        204,
    ),
    (
        "command.list",
        "get",
        "/api/command",
        "location",
        false,
        200,
    ),
    ("skill.list", "get", "/api/skill", "location", false, 200),
    (
        "experimental.skill.file",
        "get",
        "/api/experimental/skill/{skillID}/file/*",
        "location",
        false,
        200,
    ),
];

fn schema() -> Value {
    let mut root = service::schema(ROUTES);
    root["paths"]["/api/experimental/skill/{skillID}/file/*"]["get"]["responses"]["200"]["content"] =
        json!({"application/octet-stream":{"schema":{"type":"string","format":"binary"}}});
    root
}

fn ok(body: Value) -> Response {
    Response {
        status: 200,
        body: Some(body),
    }
}

fn scoped(data: &Value) -> Response {
    ok(json!({"location":{"directory":"/demo"},"data":data}))
}

fn scope<'a>(api: &'a Api<'a>) -> Location<'a> {
    api.location(None, |_| {
        Ok(ok(json!({"directory":"/demo","project":{
            "id":"p","directory":"/demo","canonical":"/demo"
        }})))
    })
    .expect("location")
}

#[test]
fn invitations_require_consent_and_lifetime_and_json_redemption_is_explicit() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let policies = settings.policies();
    assert_eq!(
        api.server_info(|_| Ok(ok(json!({"version":"fixture"}))))
            .unwrap()["version"],
        "fixture"
    );
    assert!(
        api.pair(
            "peer",
            policies,
            |_| false,
            Duration::from_secs,
            |_| panic!()
        )
        .is_err()
    );
    let grant = json!({"code":"single","expires_in":30});
    assert!(
        api.pair(
            "peer",
            policies,
            |_| true,
            |_| Duration::ZERO,
            |_| Ok(ok(grant.clone()))
        )
        .is_err()
    );
    let invite = api
        .pair(
            "peer",
            policies,
            |peer| peer == "peer",
            Duration::from_secs,
            |r| {
                assert_eq!(r.path, "/api/pair");
                Ok(ok(grant))
            },
        )
        .unwrap();
    assert_eq!(invite.code().unwrap(), "single");
    let paired = invite
        .redeem(|r, h| {
            assert_eq!(r.path, "/auth/connect/single");
            assert_eq!(h, ("accept", "application/json"));
            Ok(ok(json!({"token":"fixture"})))
        })
        .unwrap();
    assert_eq!(paired.into_token(), "fixture");
}

#[test]
fn transport_independent_pairing_uses_server_policy_and_private_single_use_inputs() {
    use canonic_agent_kit::opencode::api::server::{Issue, Paired};
    let settings = Settings::resolve([]).unwrap();
    let denied = Settings::resolve([Layer::parse(
        Source::Managed,
        r#"{"policies":[
        {"action":"experimental.server.pair","resource":"*","effect":"deny"},
        {"action":"experimental.server.pair","resource":"peer","effect":"allow"}
    ]}"#,
    )
    .unwrap()])
    .unwrap();
    assert!(Issue::review("peer", denied.policies(), |_| panic!()).is_err());
    let approve = || Issue::review("peer", settings.policies(), |name| name == "peer").unwrap();
    let offer = json!({"code":"try_1-first","expires_in":300});
    let request = approve()
        .accept(offer.clone(), Duration::from_secs)
        .unwrap();
    assert_eq!(request.into_input().unwrap(), json!({"code":"try_1-first"}));
    assert!(approve().accept(offer, |_| Duration::ZERO).is_err());
    for code in ["", "one/two", "../three", "x?y", "one\ntwo"] {
        assert!(
            approve()
                .accept(json!({"code":code,"expires_in":10}), Duration::from_secs)
                .is_err()
        );
    }
    for body in [
        json!([]),
        json!({}),
        json!({"token":null}),
        json!({"token":"one\ntwo"}),
        json!({"token":""}),
    ] {
        assert!(Paired::accept(body).is_err());
    }
}

#[test]
fn location_catalogs_preserve_agent_state_and_qualify_pending_items_by_session() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = scope(&api);
    let agent = json!({"id":"review","hidden":true,"instructions":"private"});
    assert_eq!(
        location
            .records(Directory::Agents, |_| Ok(scoped(&json!([agent]))))
            .unwrap()[0],
        agent
    );
    assert!(location.agent("other", |_| Ok(scoped(&agent))).is_err());
    assert!(
        location
            .records(Directory::Commands, |_| Ok(scoped(
                &json!([{"name":"a"},{"name":"a"}])
            )))
            .is_err()
    );
    for dir in [Directory::Forms, Directory::Requests] {
        let items = json!([{"id":"one","sessionID":"ses_a"},{"id":"one","sessionID":"ses_b"}]);
        assert_eq!(
            location.records(dir, |_| Ok(scoped(&items))).unwrap().len(),
            2
        );
        assert!(
            location
                .records(dir, |_| Ok(scoped(&json!([items[0], items[0]]))))
                .is_err()
        );
    }
}

#[test]
fn deferred_skills_reuse_review_policy_and_validate_every_path_segment() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = scope(&api);
    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::System,
        r#"{
        "permissions":[{"action":"skill","resource":"review","effect":"ask"}],
        "policies":[{"action":"skill.use","resource":"blocked","effect":"deny"}]
    }"#,
    )
    .unwrap()])
    .unwrap();
    let ctx = Context {
        settings: &settings,
        home: "/home/acme",
        fallback: Effect::Deny,
    };
    let row = json!({"id":"review","name":"review","content":"","path":"/review"});
    let records = location
        .records(Directory::Skills, |_| Ok(scoped(&json!([row]))))
        .unwrap();
    assert_eq!(records[0]["content"], "");
    assert!(
        location
            .skill_file("review", "../note", &ctx, "build", |_, _| panic!())
            .is_err()
    );
    assert!(
        location
            .skill_file("blocked", "SKILL.md", &ctx, "build", |_, _| panic!())
            .is_err()
    );
    assert!(
        location
            .skill_file("review", "SKILL.md", &ctx, "build", |_, _| false)
            .is_err()
    );
    let request = location
        .skill_file("review", "docs/a b", &ctx, "build", |id, path| {
            id == "review" && path == "docs/a b"
        })
        .unwrap();
    assert_eq!(
        request.path,
        "/api/experimental/skill/review/file/docs/a%20b"
    );
}

#[test]
fn a_denied_package_blocks_the_batch_and_ambiguous_updates_retire_other_locations() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = scope(&api);
    let other = scope(&api);
    let list = json!([{"source":{"type":"package","target":"alias"}}]);
    let check = || {
        location
            .check_plugins(Some("alias"), |r| {
                assert_eq!(r.body.unwrap()["target"], "alias");
                Ok(scoped(&list))
            })
            .expect("plugin inventory")
    };
    let blocked = Settings::resolve([Layer::parse(
        Source::Managed,
        r#"{"policies":[{"action":"plugin.use","resource":"resolved","effect":"deny"}]}"#,
    )
    .unwrap()])
    .unwrap();
    let packages = [Package {
        configured: "alias",
        resolved: "resolved",
    }];
    assert!(
        check()
            .update(&packages, blocked.policies(), |_| panic!(), |_| panic!())
            .is_err()
    );
    let settings = Settings::resolve([]).unwrap();
    assert!(
        check()
            .update(&packages, settings.policies(), |_| false, |_| panic!())
            .is_err()
    );
    assert!(
        check()
            .update(
                &packages,
                settings.policies(),
                |_| true,
                |r| {
                    assert_eq!(r.body.unwrap()["targets"], json!(["alias"]));
                    Err(Error::Transport)
                }
            )
            .is_err()
    );
    assert!(other.plugins(|_| panic!()).is_err());
}

#[test]
fn saved_permissions_require_project_and_record_identity_on_every_refresh() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = scope(&api);
    let entry = json!({"id":"g","projectID":"p","action":"read","resource":"src"});
    let mut foreign = entry.clone();
    foreign["projectID"] = json!("other");
    let load = |value: &Value| {
        location.saved_permissions(|r| {
            assert_eq!(r.query, [("projectID".into(), "p".into())]);
            Ok(ok(json!({"data":[value]})))
        })
    };
    assert!(load(&foreign).is_err());
    let grant = load(&entry).unwrap().pop().unwrap();
    assert!(
        grant
            .update(json!({"action":"edit"}), |_| Ok(ok(
                json!({"data":foreign})
            )))
            .is_err()
    );
    let grant = load(&entry).unwrap().pop().unwrap();
    let updated = grant
        .update(json!({"resource":"docs"}), |r| {
            assert_eq!(r.path, "/api/permission/saved/g");
            let mut next = entry.clone();
            next["resource"] = json!("docs");
            Ok(ok(json!({"data":next})))
        })
        .unwrap();
    assert_eq!(updated.info()["resource"], "docs");
    updated
        .remove(|r| {
            assert_eq!(r.method, "DELETE");
            Ok(Response {
                status: 204,
                body: None,
            })
        })
        .unwrap();
}
