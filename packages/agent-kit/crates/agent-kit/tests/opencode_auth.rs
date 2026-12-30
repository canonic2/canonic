#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::{
    api::{
        Api, Error, Response,
        auth::{Change, Credential, Direct, Flow, Integration, Phase},
    },
    config::{Layer, Settings},
    policy::Source,
};
use serde_json::{Value, json};

fn schema() -> Value {
    json!({"paths":{
        "/api/integration":{"get":{"operationId":"integration.list"}},
        "/api/integration/{integrationID}":{"get":{"operationId":"integration.get"}},
        "/api/integration/{integrationID}/connect/key":{"post":{"operationId":"integration.connect.key"}},
        "/api/integration/{integrationID}/connect/external":{"post":{"operationId":"integration.connect.external"}},
        "/api/integration/{integrationID}/connect/oauth":{"post":{"operationId":"integration.oauth.connect"}},
        "/api/integration/{integrationID}/connect/oauth/{attemptID}":{"get":{"operationId":"integration.oauth.status"},"delete":{"operationId":"integration.oauth.cancel"}},
        "/api/integration/{integrationID}/connect/oauth/{attemptID}/complete":{"post":{"operationId":"integration.oauth.complete"}},
        "/api/integration/{integrationID}/connect/command":{"post":{"operationId":"integration.command.connect"}},
        "/api/integration/{integrationID}/connect/command/{attemptID}":{"get":{"operationId":"integration.command.status"},"delete":{"operationId":"integration.command.cancel"}},
        "/api/credential":{"get":{"operationId":"credential.list"},"post":{"operationId":"credential.create"}},
        "/api/credential/{credentialID}":{"patch":{"operationId":"credential.update"},"delete":{"operationId":"credential.remove"}},
        "/api/credential/{credentialID}/activate":{"post":{"operationId":"credential.activate"}}
    }})
}

fn ok(data: Value) -> Response {
    let mut body = json!({"location":{"directory":"/work"}});
    body["data"] = data;
    Response {
        status: 200,
        body: Some(body),
    }
}

fn scope() -> Integration<'static> {
    Integration {
        id: "team",
        directory: Some("/work"),
    }
}

fn denied() -> Settings {
    let layer = Layer::parse(
        Source::Managed,
        r#"{"policies":[{"action":"integration.connect","resource":"team","effect":"deny"}]}"#,
    )
    .expect("valid connection rule");
    Settings::resolve([layer]).expect("valid policy")
}

#[test]
fn uncertain_submission_can_only_be_reconciled_by_polling_the_original_attempt() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let policies = settings.policies();
    let mut attempt = scope().begin(&api,policies,Flow::OAuth,json!({"methodID":"login"}), |req| {
        assert_eq!(req.query,[("location[directory]".to_owned(),"/work".to_owned())]);
        assert_eq!(req.path,"/api/integration/team/connect/oauth");
        Ok(ok(json!({"attemptID":"a","mode":"code","url":"https://example.com","instructions":"go","time":{"created":0,"expires":30}})))
    }).unwrap();
    assert_eq!(attempt.instructions()["mode"], "code");
    assert!(
        attempt
            .submit(denied().policies(), "unused".into(), |_| panic!())
            .is_err()
    );
    assert_eq!(attempt.phase(), Phase::Pending);
    let error = attempt
        .submit(policies, "one-time".into(), |req| {
            assert_eq!(req.path, "/api/integration/team/connect/oauth/a/complete");
            assert_eq!(req.body.unwrap(), json!({"code":"one-time"}));
            Err(Error::Transport)
        })
        .unwrap_err();
    assert!(!error.to_string().contains("one-time"));
    assert_eq!(attempt.phase(), Phase::Uncertain);
    assert!(
        attempt
            .submit(policies, "again".into(), |_| panic!())
            .is_err()
    );
    assert!(attempt.cancel(|_| panic!()).is_err());
    let status = attempt
        .status(|req| {
            assert_eq!(req.method, "GET");
            assert_eq!(req.path, "/api/integration/team/connect/oauth/a");
            assert_eq!(req.query[0].1, "/work");
            Ok(ok(
                json!({"status":"complete","time":{"created":0,"expires":30}}),
            ))
        })
        .unwrap();
    assert_eq!(status["status"], "complete");
    assert_eq!(attempt.phase(), Phase::Complete);
    assert!(
        attempt
            .status(|_| Ok(ok(
                json!({"attemptID":"b","status":"pending","time":{"created":0,"expires":30}})
            )))
            .is_err()
    );
}

#[test]
fn cancellation_is_scoped_and_start_preflights_lifecycle_routes_and_policy() {
    let mut schema = schema();
    let open = Settings::resolve([]).unwrap();
    let policies = open.policies();
    let api = Api::discover(&schema).unwrap();
    let params = || json!({"methodID":"command"});
    assert!(
        scope()
            .begin(&api, policies, Flow::Command, params(), |_| {
                let mut response =
                    ok(json!({"attemptID":"foreign","time":{"created":0,"expires":30}}));
                response.body.as_mut().unwrap()["location"]["directory"] = "/other".into();
                Ok(response)
            })
            .is_err()
    );
    assert!(
        scope()
            .begin(
                &api,
                denied().policies(),
                Flow::Command,
                params(),
                |_| panic!()
            )
            .is_err()
    );
    let mut attempt = scope()
        .begin(&api, policies, Flow::Command, params(), |_| {
            Ok(ok(
                json!({"attemptID":"task","time":{"created":0,"expires":30}}),
            ))
        })
        .unwrap();
    assert!(
        attempt
            .submit(policies, "invalid".into(), |_| panic!())
            .is_err()
    );
    attempt
        .cancel(|req| {
            assert_eq!(req.method, "DELETE");
            assert_eq!(req.path, "/api/integration/team/connect/command/task");
            Ok(Response {
                status: 204,
                body: None,
            })
        })
        .unwrap();
    assert_eq!(attempt.phase(), Phase::Cancelled);
    assert!(attempt.cancel(|_| panic!()).is_err());
    schema["paths"]["/api/integration/{integrationID}/connect/command/{attemptID}"]
        .as_object_mut()
        .unwrap()
        .remove("delete");
    let incomplete = Api::discover(&schema).unwrap();
    assert!(
        scope()
            .begin(&incomplete, policies, Flow::Command, params(), |_| panic!())
            .is_err()
    );
}

#[test]
fn sdk_credentials_preserve_explicit_choices_and_reconcile_only_matching_receipts() {
    let settings = Settings::resolve([]).unwrap();
    let input = json!({"integrationID":"team","id":"one","activate":false,
        "label":"example","value":{"type":"external","methodID":"helper","metadata":{"source":"a"}}});
    let checked = Credential::create_input(settings.policies(), input.clone()).unwrap();
    assert_eq!(checked, input);
    assert!(Credential::create_input(denied().policies(), input.clone()).is_err());
    for field in [
        "/id",
        "/label",
        "/activate",
        "/value/metadata",
        "/value/methodID",
    ] {
        let mut malformed = input.clone();
        *malformed.pointer_mut(field).unwrap() = Value::Null;
        assert!(Credential::create_input(settings.policies(), malformed).is_err());
    }
    let mut entry = input;
    entry["active"] = false.into();
    let item = Credential::created(&entry, "team", Some("one")).unwrap();
    assert!(item.label == "example" && !item.active);
    assert!(Credential::created(&entry, "team", Some("two")).is_err());
    assert!(Credential::created(&entry, "foreign", None).is_err());
    assert!(Credential::from_entries(&json!([entry, entry])).is_err());
    assert!(Change::Remove("other/id").operation().is_err());
    assert_eq!(
        Change::Rename("one", "renamed").operation().unwrap(),
        (
            "credential.update",
            json!({"credentialID":"one","label":"renamed"})
        )
    );
    assert_eq!(
        Change::Activate("one").operation().unwrap(),
        ("credential.activate", json!({"credentialID":"one"}))
    );
}

#[test]
fn login_binds_the_returned_directory_and_lifetime_and_rejects_unconfirmed_retries() {
    let settings = Settings::resolve([]).unwrap();
    let allowed = settings.policies();
    let initial = json!({"location":{"directory":"/selected"},"data":{"attemptID":"A","mode":"auto",
        "paste":true,"instructions":"example","url":"https://example.invalid","time":{"created":4,"expires":8}}});
    let body = json!({"methodID":"login"});
    assert!(
        scope()
            .authorize(denied().policies(), Flow::OAuth, body.clone())
            .is_err()
    );
    assert!(
        scope()
            .authorize(allowed, Flow::OAuth, body.clone())
            .unwrap()
            .accept(initial.clone())
            .is_err()
    );
    for field in ["location", "integrationID", "attemptID"] {
        let mut input = json!({"key":"fixture"});
        input[field] = Value::Null;
        assert!(scope().direct(allowed, Direct::Key, input).is_err());
    }
    let open = Integration {
        id: "team",
        directory: None,
    };
    let plan = open.authorize(allowed, Flow::OAuth, body).unwrap();
    assert_eq!(
        plan.operation().1,
        &json!({"integrationID":"team","methodID":"login"})
    );
    let mut login = plan.accept(initial).unwrap();
    let mut status = json!({"location":{"directory":"/selected"},"data":{"status":"complete","time":{"created":5,"expires":8}}});
    assert!(login.update(status.clone()).is_err());
    assert_eq!(login.phase(), Phase::Pending);
    let pending = login.submit(allowed, "test".into()).unwrap();
    let (op, input) = pending.operation();
    assert_eq!(op, "integration.oauth.complete");
    assert_eq!(input["location"]["directory"], "/selected");
    drop(pending);
    assert_eq!(login.phase(), Phase::Uncertain);
    assert!(login.cancel().is_err());
    assert!(login.submit(allowed, "second".into()).is_err());
    let (op, key) = login.status();
    assert_eq!(op, "integration.oauth.status");
    assert_eq!(key["attemptID"], "A");
    status["data"]["time"]["created"] = json!(4);
    login.update(status).unwrap();
    assert_eq!(login.phase(), Phase::Complete);
}

#[test]
fn registration_checks_the_receipt_and_never_replays_a_conflict_or_unknown_write() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let input =
        || json!({"id":"requested","integrationID":"team","value":{"type":"key","key":"fake"}});
    assert!(
        Credential::register(&api, denied().policies(), input(), |_| panic!("denied")).is_err()
    );
    let register = |response| {
        Credential::register(&api, settings.policies(), input(), |request| {
            assert!(
                request.method == "POST"
                    && request.path == "/api/credential"
                    && request.body == Some(input())
            );
            response
        })
    };
    let receipt = json!({"id":"requested","integrationID":"team","label":"work","active":true,"value":{"type":"key","key":"fake"}});
    let created = register(Ok(ok(receipt.clone()))).unwrap().unwrap();
    assert!(created.active && created.label == "work" && created.id == "requested");
    for field in ["id", "integrationID"] {
        let mut foreign = receipt.clone();
        foreign[field] = "other".into();
        assert!(register(Ok(ok(foreign))).is_err());
    }
    assert!(
        register(Ok(Response {
            status: 409,
            body: None
        }))
        .unwrap()
        .is_none()
    );
    assert!(
        register(Ok(Response {
            status: 503,
            body: None
        }))
        .is_err()
    );
    assert!(register(Err(Error::Transport)).is_err());
}

#[test]
fn global_account_selection_uses_metadata_and_refuses_split_active_state() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let settings = Settings::resolve([]).unwrap();
    let body = || json!({"integrationID":"team","value":{"type":"key","key":"fixture"}});
    assert!(Credential::create(&api, denied().policies(), body()).is_err());
    let create = Credential::create(&api, settings.policies(), body()).unwrap();
    assert_eq!(create.path, "/api/credential");
    assert_eq!(create.query, [] as [(String, String); 0]);
    let key = scope()
        .connect(
            &api,
            settings.policies(),
            Direct::Key,
            json!({"key":"fixture"}),
        )
        .unwrap();
    assert_eq!(key.path, "/api/integration/team/connect/key");
    let accounts = |entries: Value| Response {
        status: 200,
        body: Some(json!({"data":entries})),
    };
    let make = |id: &str| json!({"id":id,"integrationID":"team","label":"test","active":true,"value":{"type":"key","key":"fixture"}});
    assert!(Credential::list(&api, |_| Ok(accounts(json!([make("one"), make("two")])))).is_err());
    let entries = Credential::list(&api, |_| Ok(accounts(json!([make("one")])))).unwrap();
    assert_eq!(entries[0].id, "one");
    assert_eq!(entries[0].label, "test");
    for (change, verb, suffix) in [
        (Change::Rename("one", "demo"), "PATCH", ""),
        (Change::Activate("one"), "POST", "/activate"),
        (Change::Remove("one"), "DELETE", ""),
    ] {
        change
            .apply(&api, |req| {
                assert_eq!(req.method, verb);
                assert_eq!(req.path, format!("/api/credential/one{suffix}"));
                assert_eq!(req.query, [] as [(String, String); 0]);
                Ok(Response {
                    status: 204,
                    body: None,
                })
            })
            .unwrap();
    }
}
