use super::*;
use canonic_agent_kit::opencode::mcp::oauth::{Account, Client, Grant, Renewal, ScopeRetry};

fn sign_in(client: &Client<'_>) -> Grant {
    let login = client.begin().expect("private sign in");
    let callback = redirect(&login);
    login.complete(&callback, |_| Ok(issued())).expect("grant")
}

fn with_account(test: impl FnOnce(&Client<'_>, &mut Account<'_>)) {
    let discovery = metadata();
    let settings = plan(&json!({"client_id":"app","scope":"read write"}));
    let provider = settings
        .provider("one", ISSUER, &discovery, None)
        .expect("provider");
    let client = provider
        .client(4444, "app", None, None, |_, _| panic!())
        .expect("client");
    let mut selected = Account::new(&client);
    selected.install(sign_in(&client)).expect("install");
    test(&client, &mut selected);
}

#[test]
fn retirement_blocks_callbacks_presentation_and_refresh_without_deleting_saved_credentials() {
    let (mut config, plan) = live::remote();
    let discovery = metadata();
    let provider = plan.provider("one", ISSUER, &discovery, None).unwrap();
    let client = provider
        .client(4444, "app", None, None, |_, _| panic!())
        .unwrap();
    let mut account = Account::new(&client);
    account.install(sign_in(&client)).unwrap();
    assert!(account.present(RESOURCE).is_some());
    let attempt = client.begin().unwrap();
    let callback = redirect(&attempt);
    let _ = config.begin();
    assert!(matches!(
        attempt.complete(&callback, |_| panic!()),
        Err(Error::Disabled)
    ));
    assert!(matches!(client.begin(), Err(Error::Disabled)));
    assert!(account.present(RESOURCE).is_none());
    assert!(
        account
            .refresh(ScopeRetry::AllowOriginal, |_| panic!())
            .is_err()
    );
    assert!(account.saved().is_some());
    assert!(account.close(RESOURCE).is_none());
}

#[test]
fn retirement_during_renewal_never_retries_on_the_original_scope() {
    let (mut config, plan) = live::remote();
    let discovery = metadata();
    let provider = plan.provider("one", ISSUER, &discovery, None).unwrap();
    let client = provider
        .client(4444, "app", None, None, |_, _| panic!())
        .unwrap();
    let mut account = Account::new(&client);
    account.install(sign_in(&client)).unwrap();
    let mut requests = 0;
    let result = account.refresh(ScopeRetry::AllowOriginal, |_| {
        requests += 1;
        let _ = config.begin();
        Ok(Response {
            status: 400,
            body: json!({"error":"invalid_scope"}),
        })
    });
    assert!(matches!(result, Err(Error::Unknown)));
    assert_eq!(requests, 1);
    assert!(account.saved().is_none());
}

#[test]
fn dynamic_registration_is_replaced_only_for_a_matching_client_rejection() {
    let discovery = metadata();
    let settings = plan(&json!({"scope":"read write"}));
    let provider = settings.provider("one", ISSUER, &discovery, None).unwrap();
    let first = provider
        .client(4444, "app", None, None, |_, _| {
            Ok(json!({"client_id":"dcr"}))
        })
        .unwrap();
    for (status, body, replace) in [
        (400, json!({"error":"invalid_client"}), true),
        (400, json!({"error":"unauthorized_client"}), true),
        (401, json!({"code":"invalid_client"}), true),
        (400, json!({"error":"invalid_grant"}), false),
        (401, json!({"error":"invalid_scope"}), false),
        (
            401,
            json!({"error":"invalid_client","code":"invalid_grant"}),
            false,
        ),
        (
            401,
            json!({"error":"invalid_client","access_token":"ambiguous"}),
            false,
        ),
    ] {
        let mut cached = first.registration();
        let reused = provider
            .client(4444, "app", None, cached.as_ref(), |_, _| panic!())
            .unwrap();
        let mut account = Account::new(&reused);
        account.install(sign_in(&reused)).unwrap();
        let (_, sent) = account.present(RESOURCE).unwrap();
        let mut requests = 0;
        assert_eq!(
            account.unauthorized(sent, ScopeRetry::AllowOriginal, |request| {
                requests += 1;
                assert_eq!(form(request.form)["client_id"], "dcr");
                Ok(Response {
                    status,
                    body: body.clone(),
                })
            }),
            Ok(Renewal::NeedsAuth)
        );
        assert_eq!(requests, 1);
        assert!(account.saved().is_none());
        for (port, id) in [(4445, "dcr"), (4444, "newer")] {
            let mut different = provider
                .client(port, "app", None, None, |_, _| Ok(json!({"client_id":id})))
                .unwrap()
                .registration();
            assert!(!account.discard_rejected_registration(&mut different));
            assert!(different.is_some());
        }
        assert_eq!(account.discard_rejected_registration(&mut cached), replace);
        let next = provider
            .client(4444, "app", None, cached.as_ref(), |_, _| {
                assert!(replace);
                Ok(json!({"client_id":"another"}))
            })
            .unwrap();
        assert_eq!(
            next.method(),
            if replace {
                Method::Dynamic
            } else {
                Method::Reused
            }
        );
        assert!(!account.discard_rejected_registration(&mut first.registration()));
    }
}

#[test]
fn early_client_rejection_can_wait_for_sign_in_but_cannot_outlive_replacement() {
    let discovery = metadata();
    let settings = plan(&json!({"scope":"read write"}));
    let provider = settings.provider("one", ISSUER, &discovery, None).unwrap();
    let client = provider
        .client(4444, "app", None, None, |_, _| {
            Ok(json!({"client_id":"dcr"}))
        })
        .unwrap();
    for replaced in [false, true] {
        let mut cached = client.registration();
        let mut account = Account::new(&client);
        account.install(sign_in(&client)).unwrap();
        assert_eq!(
            account.refresh(ScopeRetry::Never, |_| Ok(Response {
                status: 400,
                body: json!({"error":"invalid_client"})
            })),
            Ok(Renewal::CurrentOnly)
        );
        let (_, sent) = account.present(RESOURCE).unwrap();
        if replaced {
            account.install(sign_in(&client)).unwrap();
        }
        let result = account.unauthorized(sent, ScopeRetry::Never, |_| panic!());
        assert_eq!(
            result,
            Ok(if replaced {
                Renewal::Superseded
            } else {
                Renewal::NeedsAuth
            })
        );
        assert_eq!(
            account.discard_rejected_registration(&mut cached),
            !replaced
        );
        assert_eq!(account.saved().is_some(), replaced);
        assert_eq!(cached.is_some(), replaced);
    }
}

#[test]
fn refused_resource_retires_only_the_selected_grant() {
    let discovery = metadata();
    let settings = plan(&json!({"client_id":"app","scope":"read write"}));
    let provider = settings
        .provider("two", ISSUER, &discovery, None)
        .expect("fixture account");
    let other = provider
        .client(4444, "app", None, None, |_, _| panic!())
        .expect("fixture account");
    let mut alternate = Account::new(&other);
    alternate.install(sign_in(&other)).expect("fixture account");
    for (status, body) in [
        (400, json!({"code":"invalid_grant"})),
        (400, json!({"error":"invalid_client"})),
        (400, json!({"error":"unauthorized_client"})),
        (401, json!({})),
    ] {
        with_account(|client, selected| {
            assert!(selected.install(sign_in(&other)).is_err());
            assert!(selected.present("https://elsewhere.invalid/mcp").is_none());
            let (_, sent) = selected.present(RESOURCE).expect("fixture account");
            let (_, late) = selected.present(RESOURCE).expect("fixture account");
            let action = selected.unauthorized(sent, ScopeRetry::Never, |_| {
                Ok(Response {
                    status,
                    body: body.clone(),
                })
            });
            assert_eq!(action, Ok(Renewal::NeedsAuth));
            assert!(selected.saved().is_none());
            assert_eq!(selected.principal(), "one");
            assert!(alternate.present(RESOURCE).is_some());
            selected.install(sign_in(client)).expect("fixture account");
            assert_eq!(
                selected.unauthorized(late, ScopeRetry::Never, |_| panic!()),
                Ok(Renewal::Superseded)
            );
            assert!(selected.present(RESOURCE).is_some());
        });
    }
}

#[test]
fn approved_scope_fallback_runs_once_and_retires_old_presentations() {
    with_account(|_, account| {
        let (_, late) = account.present(RESOURCE).expect("fixture account");
        let mut attempts = 0;
        let outcome = account.refresh(ScopeRetry::AllowOriginal, |request| {
            let fields = form(request.form);
            attempts += 1;
            assert_eq!(fields["resource"], RESOURCE);
            assert_eq!(fields["refresh_token"], "refresh-one");
            if attempts == 1 {
                assert_eq!(fields["scope"], "read");
                return Ok(Response {
                    status: 400,
                    body: json!({"code":"invalid_scope"}),
                });
            }
            assert!(!fields.contains_key("scope"));
            Ok(Response {
                status: 200,
                body: json!({
                    "token_type":"Bearer","access_token":"updated","refresh_token":"rotated"
                }),
            })
        });
        assert_eq!(outcome, Ok(Renewal::Replaced));
        assert_eq!(attempts, 2);
        assert_eq!(
            account.unauthorized(late, ScopeRetry::Never, |_| panic!()),
            Ok(Renewal::Superseded)
        );
        assert_eq!(account.saved().expect("fixture account").scope(), "read");
        assert_eq!(
            account.present(RESOURCE).expect("fixture account").0,
            "updated"
        );
        let mut count = 0;
        let result = account.refresh(ScopeRetry::AllowOriginal, |request| {
            assert_eq!(form(request.form)["refresh_token"], "rotated");
            count += 1;
            Ok(Response {
                status: 400,
                body: json!({"error":"invalid_scope"}),
            })
        });
        assert_eq!(count, 2);
        assert_eq!(result, Err(Error::Rejected));
        assert!(account.saved().is_none());
    });
}

#[test]
fn no_second_attempt_for_denied_ambiguous_or_untrusted_replies() {
    with_account(|_, account| {
        let (_, late) = account.present(RESOURCE).expect("presentation");
        let mut calls = 0;
        let lost = account.refresh(ScopeRetry::AllowOriginal, |_| {
            calls += 1;
            Err(Error::Unknown)
        });
        assert_eq!(lost, Err(Error::Unknown));
        assert_eq!(calls, 1);
        assert!(account.saved().is_none());
        assert_eq!(
            account.unauthorized(late, ScopeRetry::Never, |_| panic!()),
            Ok(Renewal::Superseded)
        );
    });
    for (policy, status, body) in [
        (ScopeRetry::Never, 400, json!({"error":"invalid_scope"})),
        (
            ScopeRetry::AllowOriginal,
            429,
            json!({"error":"invalid_scope"}),
        ),
        (
            ScopeRetry::AllowOriginal,
            503,
            json!({"code":"invalid_scope"}),
        ),
        (
            ScopeRetry::AllowOriginal,
            400,
            json!({"error":"other","code":"invalid_scope"}),
        ),
        (
            ScopeRetry::AllowOriginal,
            400,
            json!({"error":"invalid_scope","access_token":"ambiguous"}),
        ),
        (
            ScopeRetry::AllowOriginal,
            200,
            json!({"token_type":"Bearer","access_token":"new","scope":"read write"}),
        ),
    ] {
        with_account(|_, account| {
            let mut sends = 0;
            assert!(
                account
                    .refresh(policy, |_| {
                        sends += 1;
                        Ok(Response {
                            status,
                            body: body.clone(),
                        })
                    })
                    .is_err()
            );
            assert_eq!(sends, 1);
            assert!(account.saved().is_none());
            assert!(account.close(RESOURCE).is_none());
        });
    }
}

#[test]
fn shutdown_never_rotates_and_early_refusal_does_not_delete_the_active_login() {
    with_account(|_, account| {
        let (_, sent) = account.present(RESOURCE).expect("fixture account");
        assert_eq!(
            account.refresh(ScopeRetry::Never, |_| Ok(Response {
                status: 400,
                body: json!({"error":"invalid_grant"})
            })),
            Ok(Renewal::CurrentOnly)
        );
        assert_eq!(
            account.refresh(ScopeRetry::Never, |_| panic!()),
            Ok(Renewal::CurrentOnly)
        );
        assert_eq!(account.close(RESOURCE), Some("session-one"));
        assert!(account.close(RESOURCE).is_none());
        assert!(account.present(RESOURCE).is_none());
        assert!(account.refresh(ScopeRetry::Never, |_| panic!()).is_err());
        assert!(
            account
                .unauthorized(sent, ScopeRetry::Never, |_| panic!())
                .is_err()
        );
    });
    with_account(|_, account| {
        assert!(account.close(RESOURCE).is_none());
        assert!(account.saved().is_some());
    });
    with_account(|_, account| {
        let (_, sent) = account.present(RESOURCE).expect("fixture account");
        assert_eq!(
            account.refresh(ScopeRetry::Never, |_| Ok(Response {
                status: 401,
                body: json!({})
            })),
            Ok(Renewal::CurrentOnly)
        );
        assert_eq!(
            account.unauthorized(sent, ScopeRetry::Never, |_| panic!()),
            Ok(Renewal::NeedsAuth)
        );
        assert!(account.saved().is_none());
    });
}
