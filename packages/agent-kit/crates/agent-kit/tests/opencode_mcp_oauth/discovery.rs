use super::*;
use canonic_agent_kit::opencode::mcp::oauth::{Account, Challenge, DocumentKind};

const TENANT: &str = "https://auth.example.com/team";
const INDICATOR: &str = "https://example.com";
const HINT: &str = "https://example.com/metadata";

fn tenant() -> Value {
    let mut value = metadata();
    value["issuer"] = json!(TENANT);
    value
}

#[test]
fn challenge_and_selected_issuer_control_discovery_and_registration() {
    let settings = plan(&json!({}));
    let mut calls = Vec::new();
    let challenge = Challenge {
        resource_metadata: Some(HINT),
        scope: Some("read write"),
    };
    let selected = settings
        .discover_oauth(
            challenge,
            |kind, url| {
                calls.push((kind, url.to_string()));
                Ok(match calls.len() {
                    1 => Some(json!({"resource":RESOURCE,"authorization_servers":[ISSUER,TENANT]})),
                    4 => Some(tenant()),
                    _ => None,
                })
            },
            |candidates| {
                assert_eq!(candidates.endpoint, RESOURCE);
                assert_eq!(candidates.resource, RESOURCE);
                assert_eq!(candidates.issuers, [ISSUER, TENANT]);
                Some(1)
            },
        )
        .expect("select second tenant");
    assert_eq!(
        calls,
        [
            (DocumentKind::ProtectedResource, HINT.to_owned()),
            (
                DocumentKind::OAuth,
                format!("{ISSUER}/.well-known/oauth-authorization-server/team")
            ),
            (
                DocumentKind::OpenId,
                format!("{ISSUER}/.well-known/openid-configuration/team")
            ),
            (
                DocumentKind::OpenId,
                format!("{TENANT}/.well-known/openid-configuration")
            ),
        ]
    );
    assert_eq!(selected.metadata()["issuer"], TENANT);
    let provider = selected.provider("one").expect("tenant");
    let client = provider
        .client(49152, "docs", None, None, |_, body| {
            assert_eq!(body["scope"], "read write");
            Ok(json!({"client_id":"app"}))
        })
        .expect("register");
    let login = client.begin().expect("attempt");
    let args = form(login.url().query().expect("query"));
    assert_eq!(args["scope"], "read write");
    assert_eq!(args["resource"], RESOURCE);
}

#[test]
fn root_resource_changes_the_indicator_without_widening_token_delivery() {
    let settings = plan(&json!({}));
    let mut calls = vec![];
    let selected = settings
        .discover_oauth(
            Challenge::default(),
            |_, url| {
                calls.push(url.path().to_owned());
                Ok(match calls.len() {
                    1 => None,
                    2 => Some(json!({"resource":INDICATOR,"authorization_servers":[ISSUER]})),
                    _ => Some(metadata()),
                })
            },
            |candidates| (candidates.resource == INDICATOR).then_some(0),
        )
        .expect("root resource");
    assert_eq!(
        calls,
        [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-authorization-server"
        ]
    );
    let provider = selected.provider("one").expect("provider");
    let client = provider
        .client(49152, "docs", None, None, |_, _| {
            Ok(json!({"client_id":"app"}))
        })
        .expect("register");
    let login = client.begin().expect("attempt");
    assert_eq!(
        form(login.url().query().expect("query"))["resource"],
        INDICATOR
    );
    let callback = redirect(&login);
    let grant = login
        .complete(&callback, |post| {
            assert_eq!(form(post.form)["resource"], INDICATOR);
            Ok(issued())
        })
        .expect("exchange")
        .refresh(&client, |post| {
            assert_eq!(form(post.form)["resource"], INDICATOR);
            Ok(issued())
        })
        .expect("renew");
    assert!(grant.access("one", "docs", RESOURCE).is_some());
    assert!(grant.access("one", "docs", INDICATOR).is_none());
    let document = metadata();
    let exact = settings
        .provider("one", ISSUER, &document, None)
        .expect("exact resource");
    let saved = client.registration().expect("saved registration");
    assert_eq!(exact.preferred_port(Some(&saved)), None);
    let changed = exact
        .client(49152, "docs", None, Some(&saved), |_, _| {
            Ok(json!({"client_id":"app"}))
        })
        .expect("new registration");
    assert_eq!(changed.method(), Method::Dynamic);
    assert!(Account::new(&changed).install(grant).is_err());
}

#[test]
fn configured_metadata_and_scope_take_precedence() {
    let settings = plan(&json!({"client_id":"app","auth_server_metadata_url":HINT,"scope":"read"}));
    let selected = settings
        .discover_oauth(
            Challenge {
                resource_metadata: Some("https://other.invalid/unused"),
                scope: Some("read write"),
            },
            |kind, url| {
                assert_eq!(kind, DocumentKind::Configured);
                assert_eq!(url.as_str(), HINT);
                Ok(Some(metadata()))
            },
            |row| (row.issuers == [ISSUER]).then_some(0),
        )
        .expect("configured override");
    let provider = selected.provider("one").expect("provider");
    let client = provider
        .client(49152, "docs", None, None, |_, _| panic!())
        .expect("configured");
    let login = client.begin().expect("attempt");
    assert_eq!(form(login.url().query().expect("query"))["scope"], "read");
}

#[test]
fn origin_fallback_requires_explicit_review_and_no_matching_document() {
    let settings = plan(&json!({}));
    let mut calls = vec![];
    let selected = settings
        .discover_oauth(
            Challenge::default(),
            |kind, url| {
                calls.push(url.path().to_owned());
                if kind != DocumentKind::OpenId {
                    return Ok(None);
                }
                let mut value = metadata();
                value["issuer"] = json!(INDICATOR);
                Ok(Some(value))
            },
            |row| (row.issuers == [INDICATOR] && row.resource == RESOURCE).then_some(0),
        )
        .expect("origin fallback");
    assert_eq!(
        calls,
        [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-authorization-server",
            "/.well-known/openid-configuration",
        ]
    );
    assert_eq!(
        selected.provider("one").expect("provider").indicator(),
        RESOURCE
    );
}

#[test]
fn mismatches_and_indeterminate_failures_stop_before_another_destination() {
    let settings = plan(&json!({}));
    let challenge = Challenge {
        resource_metadata: Some(HINT),
        scope: None,
    };
    for resource in [
        Err(Error::Unknown),
        Ok(None),
        Ok(Some(json!({"resource":INDICATOR}))),
        Ok(Some(
            json!({"resource":RESOURCE,"authorization_servers":["http://elsewhere.invalid"]}),
        )),
        Ok(Some(
            json!({"resource":RESOURCE,"authorization_servers":["https://elsewhere.invalid/#fragment"]}),
        )),
        Ok(Some(json!({"resource":"https://example.com/mcp/other"}))),
    ] {
        let mut calls = 0;
        assert!(
            settings
                .discover_oauth(
                    challenge,
                    |_, _| {
                        calls += 1;
                        resource.clone()
                    },
                    |_| panic!("invalid document")
                )
                .is_err()
        );
        assert_eq!(calls, 1);
    }
    for choice in [None, Some(1), Some(0)] {
        let mut calls = 0;
        let outcome = settings.discover_oauth(
            challenge,
            |_, _| {
                calls += 1;
                Ok(Some(if calls == 1 {
                    json!({"resource":RESOURCE,"authorization_servers":[ISSUER]})
                } else {
                    tenant()
                }))
            },
            |_| choice,
        );
        assert!(matches!(outcome, Err(Error::Provider)));
        assert_eq!(calls, if choice == Some(0) { 2 } else { 1 });
    }
    assert!(
        settings
            .discover_oauth(
                Challenge {
                    resource_metadata: Some("file:///tmp/invalid"),
                    scope: None
                },
                |_, _| panic!(),
                |_| panic!()
            )
            .is_err()
    );
    let disabled = plan(&json!(false));
    assert!(matches!(
        disabled.discover_oauth(challenge, |_, _| panic!(), |_| panic!()),
        Err(Error::Disabled)
    ));
}
