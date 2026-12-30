//! Gateway credentials stay in the host. No listener or real provider.
#![cfg(all(feature = "opencode", feature = "relay"))]
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use canonic_agent_kit::opencode::models::gateway::{
    Reply,
    litellm::{Action, Attempt, Contract, Error, Grant},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, num::NonZeroU16, time::Duration};
use url::form_urlencoded;

const BASE: &str = "https://gateway.invalid/team/v1";
const REDIRECT: &str = "http://127.0.0.1:12577/callback";

fn metadata() -> Value {
    json!({
        "contract_version":1,"issuer":"https://gateway.invalid/team/",
        "authorization_endpoint":"https://gateway.invalid/start",
        "registration_endpoint":"https://gateway.invalid/clients",
        "revocation_endpoint":"https://gateway.invalid/logout",
        "token_endpoint":"https://gateway.invalid/token",
        "resource":BASE,"code_challenge_methods_supported":["S256"]
    })
}

fn reply(value: &Value) -> Reply {
    Reply {
        status: 200,
        body: value.to_string(),
    }
}

fn contract(principal: &str, body: &Value) -> Result<Contract, Error> {
    Contract::discover(principal, "custom", BASE, |r| {
        assert!(matches!(r.action, Action::Discover));
        assert_eq!(r.url.path(), "/team/.well-known/litellm-cli-auth");
        assert_eq!(r.timeout, Duration::from_secs(15));
        Ok(reply(body))
    })
}

fn begin(contract: &Contract) -> Result<Attempt<'_>, Error> {
    contract.begin(
        "Acme",
        NonZeroU16::new(12577).expect("listener"),
        |request| {
            let Action::Register(body) = request.action else {
                panic!("registration")
            };
            assert_eq!(request.url.path(), "/clients");
            assert_eq!(body["client_name"], "Acme");
            assert_eq!(body["redirect_uris"], json!([REDIRECT]));
            assert_eq!(body["token_endpoint_auth_method"], "none");
            Ok(reply(&json!({"client_id":"client"})))
        },
    )
}

fn params(query: &str) -> BTreeMap<String, String> {
    form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

fn tokens() -> Value {
    json!({"access_token":"access","refresh_token":"rotation","expires_in":1.5,"team_id":"a+b","user_id":"one"})
}

#[test]
fn an_empty_denial_description_reports_the_code_only_to_the_private_handler() {
    let gateway = contract("one", &metadata()).unwrap();
    let attempt = begin(&gateway).unwrap();
    let query = params(attempt.url().query().unwrap());
    let callback = format!(
        "{REDIRECT}?state={}&error=access_denied&error_description=",
        query["state"]
    );
    let mut reported = false;
    let result = attempt.complete_with_denial(
        &callback,
        10,
        |reason| {
            assert_eq!(reason.message(), "access_denied");
            assert!(reason.description.is_none());
            reported = true;
        },
        |_| panic!("no token exchange"),
    );
    assert!(reported);
    assert!(matches!(result, Err(Error::Callback)));
    assert!(!Error::Callback.to_string().contains("access_denied"));
}

fn issue(contract: &Contract) -> Result<Grant, Error> {
    let attempt = begin(contract)?;
    let q = params(attempt.url().query().expect("authorization query"));
    assert_eq!(q["redirect_uri"], REDIRECT);
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["resource"], BASE);
    let callback = format!("{REDIRECT}?state={}&code=a%2Bb", q["state"]);
    attempt.complete(&callback, 500, |request| {
        let Action::Exchange(body) = request.action else {
            panic!("exchange")
        };
        assert_eq!(request.url.path(), "/token");
        let pairs = params(body);
        assert_eq!(pairs["resource"], BASE);
        assert_eq!(pairs["client_id"], "client");
        assert_eq!(pairs["redirect_uri"], REDIRECT);
        assert_eq!(pairs["code"], "a+b");
        assert_eq!(pairs["grant_type"], "authorization_code");
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(pairs["code_verifier"].as_bytes())),
            q["code_challenge"]
        );
        Ok(reply(&tokens()))
    })
}

#[test]
fn provider_metadata_and_callback_are_checked_before_sending_a_code() -> Result<(), Error> {
    for field in [
        "issuer",
        "resource",
        "authorization_endpoint",
        "registration_endpoint",
        "token_endpoint",
        "revocation_endpoint",
    ] {
        let mut data = metadata();
        data[field] = "https://foreign.invalid/team".into();
        assert!(matches!(contract("one", &data), Err(Error::Unsupported)));
    }
    for (field, value) in [
        ("contract_version", json!(2)),
        ("code_challenge_methods_supported", json!(["plain"])),
        ("issuer", json!("https://gateway.invalid/other")),
    ] {
        let mut data = metadata();
        data[field] = value;
        assert!(matches!(contract("one", &data), Err(Error::Unsupported)));
    }
    assert!(Contract::discover("one", "example", "http://gateway.invalid", |_| panic!()).is_err());
    let bound = contract("one", &metadata())?;
    let old = begin(&bound)?;
    let q = params(old.url().query().unwrap());
    for suffix in [
        "&code=one",
        "&code=one&code=two",
        "&code=one&error=private",
        "&code=one&state=duplicate",
        "&code=one&iss=other",
        "&code=one#",
    ] {
        let attempt = begin(&bound)?;
        let state = params(attempt.url().query().unwrap());
        assert_ne!(state["state"], q["state"]);
        let selected = if suffix == "&code=one" { &q } else { &state };
        let callback = format!("{REDIRECT}?state={}{suffix}", selected["state"]);
        assert!(matches!(
            attempt.complete(&callback, 10, |_| panic!()),
            Err(Error::Callback)
        ));
    }
    assert!(matches!(
        old.complete(
            &format!("{REDIRECT}/other?state={}&code=one", q["state"]),
            1,
            |_| panic!()
        ),
        Err(Error::Callback)
    ));
    Ok(())
}

#[test]
fn rotating_grants_keep_team_identity_until_explicit_revocation() -> Result<(), Error> {
    let binding = contract("a", &metadata())?;
    let mut grant = issue(&binding)?;
    assert_eq!(grant.user(), Some("one"));
    assert_eq!(grant.expires_ms(), 2000);
    assert!(matches!(grant.access(&binding, 1999), Some("access")));
    assert!(grant.access(&binding, 2000).is_none());
    grant.lookup_team(&binding, 1000, |r| {
        assert_eq!(r.url.path(), "/team/team/info");
        assert_eq!(r.url.query(), Some("team_id=a%2Bb"));
        assert!(matches!(r.action, Action::Team("access")));
        Ok(reply(&json!({"team_info":{"team_alias":"example"}})))
    })?;
    let private = serde_json::to_value(grant).unwrap();
    let restore = || serde_json::from_value::<Grant>(private.clone()).unwrap();
    let other = contract("b", &metadata())?;
    assert!(restore().access(&other, 1000).is_none());
    assert!(restore().renew(&other, 1000, |_| panic!()).is_err());
    let mut moved = metadata();
    moved["revocation_endpoint"] = "https://gateway.invalid/later".into();
    assert!(
        restore()
            .revoke(&contract("a", &moved)?, |_| panic!())
            .is_err()
    );
    let rotated = restore().renew(&binding, 2000, |request| {
        let Action::Renew(body) = request.action else {
            panic!("renew")
        };
        let pairs = params(body);
        assert_eq!(pairs["resource"], BASE);
        assert_eq!(pairs["refresh_token"], "rotation");
        assert_eq!(pairs["grant_type"], "refresh_token");
        Ok(reply(
            &json!({"access_token":"fresh","refresh_token":"replacement","expires_in":30}),
        ))
    })?;
    assert!(matches!(rotated.access(&binding, 2001), Some("fresh")));
    assert_eq!(rotated.team_id(), Some("a+b"));
    assert_eq!(rotated.team_name(), Some("example"));
    rotated.revoke(&binding, |request| {
        assert_eq!(request.url.path(), "/logout");
        let Action::Revoke(body) = request.action else {
            panic!("revoke")
        };
        let pairs = params(body);
        assert_eq!(pairs["token_type_hint"], "refresh_token");
        assert_eq!(pairs["token"], "replacement");
        Ok(Reply {
            status: 204,
            body: String::new(),
        })
    })
}

#[test]
fn renewal_refusals_and_malformed_replies_never_publish_credentials() -> Result<(), Error> {
    let binding = contract("one", &metadata())?;
    for (field, value) in [
        ("team_id", json!("other")),
        ("user_id", json!("other")),
        ("expires_in", json!(0)),
        ("refresh_token", Value::Null),
    ] {
        let mut bad = tokens();
        bad[field] = value;
        assert!(
            issue(&binding)?
                .renew(&binding, 2000, |_| Ok(reply(&bad)))
                .is_err()
        );
    }
    let error = issue(&binding)?
        .renew(&binding, 2000, |_| {
            Ok(Reply {
                status: 400,
                body: json!({"error":"invalid_grant","error_description":"sensitive"}).to_string(),
            })
        })
        .err()
        .expect("refusal");
    assert_eq!(error, Error::SignInRequired);
    assert!(!error.to_string().contains("sensitive"));
    let ambiguous =
        r#"{"access_token":"one","access_token":"two","refresh_token":"r","expires_in":1}"#;
    assert!(matches!(
        issue(&binding)?.renew(&binding, 2000, |_| Ok(Reply {
            status: 200,
            body: ambiguous.into()
        })),
        Err(Error::Uncertain)
    ));
    Ok(())
}
