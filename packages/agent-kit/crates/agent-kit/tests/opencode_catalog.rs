#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::{
    api::{Api, Error, Location, Request, Response},
    config::{Layer, Settings},
    models::{Binding, Selection},
    policy::Source,
};
use serde_json::{Value, json};

#[path = "opencode_catalog/responses.rs"]
mod responses;

#[cfg(feature = "opencode-ai")]
#[path = "opencode_catalog/native.rs"]
mod native;
#[cfg(feature = "opencode-ai")]
#[path = "opencode_catalog/wire.rs"]
mod wire;

fn schema() -> Value {
    let mut doc = json!({"paths":{}});
    for (path, name) in [
        ("/location", "location.get"),
        ("/integration", "integration.list"),
        ("/integration/{integrationID}", "integration.get"),
        ("/provider", "provider.list"),
        ("/provider/{providerID}", "provider.get"),
        ("/model", "model.list"),
        ("/default", "model.default"),
    ] {
        doc["paths"][path] = json!({"get":{"operationId":name,
            "parameters":[{"in":"query","name":"location"}]}});
    }
    doc
}

fn location<'a>(api: &'a Api<'a>) -> Location<'a> {
    api.location(None, |_| {
        Ok(Response {
            status: 200,
            body: Some(json!({"directory":"/demo",
            "project":{"id":"workspace","directory":"/demo","canonical":"/demo"}})),
        })
    })
    .expect("fixture location")
}

fn envelope(data: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"location":{"directory":"/demo"},"data":data})),
    }
}

fn row(path: &str) -> Value {
    match path {
        "/provider" => json!([{"id":"remote","integrationID":"team","activation":"auto",
            "headers":{"x-private":"metadata only"}}]),
        "/integration" => json!([{"id":"team","connections":[
            {"type":"credential","id":"acct"},
            {"type":"env","name":"TEAM_TOKEN"},
            {"type":"credential","id":"old","status":{"status":"needs_auth"}}
        ]}]),
        "/model" => json!([{"providerID":"remote","id":"short","modelID":"gpt-4.1-mini",
            "enabled":true,"body":{"instructions":"unapproved"},"variants":[{"id":"v"}]}]),
        _ => panic!("unexpected path"),
    }
}

fn send(request: &Request) -> Result<Response, Error> {
    if request.query != [("location[directory]".into(), "/demo".into())] {
        return Err(Error::Parameters);
    }
    Ok(envelope(&row(&request.path)))
}

fn choice() -> Selection<'static> {
    Selection {
        provider: "remote",
        model: "short",
        variant: Some("v"),
        binding: Binding::Credential("acct"),
    }
}

#[test]
fn split_discovery_checks_the_original_location_and_requested_model_types() {
    use canonic_agent_kit::opencode::api::catalog::Inventory;
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let (requests, pending) = scope.prepare_catalog(&[]).unwrap();
    let models = send(&requests.models).unwrap();
    let integrations = send(&requests.integrations).unwrap();
    let providers = send(&requests.providers).unwrap();
    let replies = Inventory {
        providers,
        integrations,
        models,
    };
    let catalog = pending.finish(&["remote"], replies).unwrap();
    let sequential = scope.catalog(&[], &["remote"], |r| send(&r)).unwrap();
    assert_eq!(catalog.snapshot().unwrap(), sequential.snapshot().unwrap());
    let pages = || Inventory {
        providers: envelope(&row("/provider")),
        integrations: envelope(&row("/integration")),
        models: envelope(&row("/model")),
    };
    let (_, pending) = scope.prepare_catalog(&["image"]).unwrap();
    assert!(pending.finish(&[], pages()).is_err());
    let (_, pending) = scope.prepare_catalog(&[]).unwrap();
    let mut foreign = pages();
    foreign.integrations.body.as_mut().unwrap()["location"]["directory"] = json!("/other");
    assert!(pending.finish(&[], foreign).is_err());
    let (_, pending) = scope.prepare_catalog(&[]).unwrap();
    api.invalidate_locations();
    assert!(pending.finish(&[], pages()).is_err());
    assert!(catalog.snapshot().is_err());
}

#[test]
fn selection_requires_the_current_scope_account_modality_and_policy() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = location(&api);
    let catalog = location.catalog(&[], &["remote"], |r| send(&r)).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let select = |account| {
        catalog.select(
            &Selection {
                binding: account,
                ..choice()
            },
            "chat",
            settings.policies(),
        )
    };
    assert_eq!(
        select(Binding::Credential("acct")).unwrap().model["modelID"],
        "gpt-4.1-mini"
    );
    assert!(select(Binding::Environment("TEAM_TOKEN")).is_ok());
    for account in [
        Binding::Credential("TEAM_TOKEN"),
        Binding::Credential("old"),
        Binding::Environment("acct"),
    ] {
        assert!(select(account).is_err());
    }
    assert!(
        catalog
            .select(&choice(), "image", settings.policies())
            .is_err()
    );
    let layer = Layer::parse(
        Source::Managed,
        r#"{"policies":[{"action":"integration.use","resource":"team#acct","effect":"deny"}]}"#,
    )
    .unwrap();
    let blocked = Settings::resolve([layer]).unwrap();
    assert!(
        catalog
            .select(&choice(), "chat", blocked.policies())
            .is_err()
    );
    let inactive = location.catalog(&[], &[], |r| send(&r)).unwrap();
    assert!(
        inactive
            .select(&choice(), "chat", settings.policies())
            .is_err()
    );
    location.invalidate();
    assert!(catalog.snapshot().is_err());
    assert!(select(Binding::Credential("acct")).is_err());
}

#[test]
fn discovery_keeps_modalities_separate_and_rejects_duplicate_or_foreign_rows() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = location(&api);
    let catalog = location
        .catalog(&["image", "custom"], &["remote"], |request| {
            let mut data = row(&request.path);
            if request.path == "/model" {
                assert_eq!(
                    request.query,
                    [
                        ("types".into(), "image".into()),
                        ("types".into(), "custom".into()),
                        ("location[directory]".into(), "/demo".into())
                    ]
                );
                data[0]["type"] = json!("custom");
            }
            Ok(envelope(&data))
        })
        .unwrap();
    let settings = Settings::resolve([]).unwrap();
    assert!(
        catalog
            .select(&choice(), "custom", settings.policies())
            .is_ok()
    );
    assert!(
        catalog
            .select(&choice(), "chat", settings.policies())
            .is_err()
    );
    for target in ["/provider", "/model", "/integration"] {
        assert!(
            location
                .catalog(&[], &[], |r| {
                    let data = row(&r.path);
                    if r.path == target {
                        return Ok(envelope(&json!([data[0], data[0]])));
                    }
                    Ok(envelope(&data))
                })
                .is_err()
        );
    }
    assert!(
        location
            .catalog(&["image"], &[], |r| Ok(envelope(&row(&r.path))))
            .is_err()
    );
    assert!(
        location
            .catalog(&["chat", "chat"], &[], |_| panic!())
            .is_err()
    );
}

#[test]
fn environment_uses_the_bare_integration_and_credentials_can_map_to_an_organization() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = location(&api);
    let catalog = location.catalog(&[], &["remote"], |r| send(&r)).unwrap();
    let connected = choice();
    let environment = Selection {
        binding: Binding::Environment("TEAM_TOKEN"),
        ..choice()
    };
    let restrictions = |resource: &str| {
        let policy = json!({"policies":[
            {"action":"integration.use","resource":"*","effect":"deny"},
            {"action":"integration.use","resource":resource,"effect":"allow"}
        ]});
        let layer = Layer::parse(Source::Managed, &policy.to_string()).expect("policy");
        Settings::resolve([layer]).expect("valid settings")
    };
    let by_variable = restrictions("team#TEAM_TOKEN");
    assert!(
        catalog
            .select(&environment, "chat", by_variable.policies())
            .is_err()
    );
    let bare = restrictions("team");
    assert!(
        catalog
            .select(&environment, "chat", bare.policies())
            .is_ok()
    );
    assert!(catalog.select(&connected, "chat", bare.policies()).is_err());
    let org = restrictions("team#org");
    assert!(
        catalog
            .select_as(&environment, "chat", org.policies(), Some("org"))
            .is_err()
    );
    assert!(catalog.select(&connected, "chat", org.policies()).is_err());
    assert!(
        catalog
            .select_as(&connected, "chat", org.policies(), Some("org"))
            .is_ok()
    );
    let stale = Selection {
        binding: Binding::Credential("old"),
        ..choice()
    };
    assert!(
        catalog
            .select_as(&stale, "chat", org.policies(), Some("org"))
            .is_err()
    );
}

#[test]
fn provider_targets_transfer_only_host_selected_routing_fields() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let catalog = scope.catalog(&[], &["remote"], |r| send(&r)).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let policies = settings.policies();
    let selected = choice();
    let target = catalog
        .target(
            &selected,
            "chat",
            policies,
            "openai",
            Some("responses"),
            |resolved| {
                resolved.request["body"]["instructions"] == "unapproved"
                    && resolved.variant.is_some_and(|v| v["id"] == "v")
            },
        )
        .unwrap();
    assert_eq!(
        target,
        json!({"provider":"openai","kind":"chat","model":"gpt-4.1-mini","api":"responses"})
    );
    assert!(
        catalog
            .target(&selected, "chat", policies, "openai", None, |_| false)
            .is_err()
    );
    assert!(
        catalog
            .target(
                &selected,
                "embedding",
                policies,
                "openai",
                None,
                |_| panic!()
            )
            .is_err()
    );
    assert!(
        catalog
            .target(&selected, "chat", policies, "openai", None, |_| {
                scope.invalidate();
                true
            })
            .is_err()
    );
}

#[test]
fn recommendations_do_not_select_accounts_and_lookups_match_the_requested_identity() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let location = location(&api);
    assert_eq!(
        location
            .default_model(|_| Ok(envelope(&Value::Null)))
            .unwrap(),
        None
    );
    assert_eq!(
        location
            .default_model(|_| Ok(envelope(&row("/model")[0])))
            .unwrap()
            .unwrap()["id"],
        "short"
    );
    assert!(
        location
            .provider("other", |_| Ok(envelope(&row("/provider")[0])))
            .is_err()
    );
    let info = location
        .integration("team", |r| {
            assert_eq!(r.path, "/integration/team");
            Ok(envelope(&row("/integration")[0]))
        })
        .unwrap();
    assert_eq!(info["connections"][0]["id"], "acct");
    assert!(
        location
            .catalog(&[], &[], |_| Ok(Response {
                status: 200,
                body: Some(json!({
        "location":{"directory":"/different"},"data":[]}))
            }))
            .is_err()
    );
}
