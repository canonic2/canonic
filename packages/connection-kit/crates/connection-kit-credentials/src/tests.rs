use super::*;
use canonic_connection_kit_providers as providers;
use serde_json::json;
use std::{sync::atomic::AtomicUsize, time::Duration};

#[derive(Default)]
struct Fixture {
    reads: AtomicUsize,
}

impl Host for Fixture {
    fn keychain(&self, name: &str) -> providers::Result<Zeroizing<String>> {
        let n = self.reads.fetch_add(1, Ordering::Relaxed);
        if name == "missing" {
            return Err(providers::Error {
                code: "secret_reference",
                message: "synthetic-private-error".into(),
            });
        }
        Ok(Zeroizing::new(format!("{name}{n}")))
    }
}

fn login(otp: &str) -> Credential {
    serde_json::from_value(json!({"type":"login",
        "username":{"kind":"keychain","entry":"user"},
        "password":{"kind":"keychain","entry":"pass"},
        "otp":{"kind":"keychain","entry":otp}
    }))
    .expect("login references")
}

fn until() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

fn purpose() -> Use {
    Use::SignIn {
        origin: "https://example.com".into(),
    }
}

#[test]
fn denies_before_lookup_and_projects_only_current_login_fields() {
    let host = Arc::new(Fixture::default());
    let mut broker = Broker::new(host.clone());
    broker
        .bind("staff", login("otp"), purpose())
        .expect("binding");
    assert!(broker.bind("staff", login("other"), purpose()).is_err());
    assert!(broker.delegate("staff", "team", Instant::now()).is_err());
    let grant = broker
        .delegate("staff", "team", until())
        .expect("authorized");
    let export = Use::Inject {
        recipient: "app".into(),
        input: "PASSWORD".into(),
    };
    for (principal, target, deadline) in [
        ("other", purpose(), until()),
        (
            "team",
            Use::SignIn {
                origin: "https://other.example.com".into(),
            },
            until(),
        ),
        ("team", export, until()),
        ("team", purpose(), Instant::now()),
    ] {
        assert!(
            grant
                .dispatch(principal, &target, deadline, |_| panic!("unauthorized"))
                .is_err()
        );
    }
    assert_eq!(host.reads.load(Ordering::Relaxed), 0);
    for offset in [0, 3] {
        grant
            .dispatch("team", &purpose(), until(), |delivery| {
                let Delivery::Login {
                    username: Some(username),
                    password,
                    otp: Some(otp),
                } = delivery
                else {
                    panic!("expected login")
                };
                assert_eq!(username, format!("user{offset}"));
                assert_eq!(password, format!("pass{}", offset + 1));
                assert_eq!(otp, format!("otp{}", offset + 2));
            })
            .expect("admitted");
    }
    let peer = broker
        .delegate("staff", "peer", until())
        .expect("second user");
    grant.clone().revoke();
    assert!(grant.check("team", &purpose()).is_err());
    assert!(peer.check("peer", &purpose()).is_ok());
    broker.revoke("staff");
    broker
        .bind("staff", login("otp"), purpose())
        .expect("new binding");
    assert!(peer.check("peer", &purpose()).is_err());
    let next = broker
        .delegate("staff", "team", until())
        .expect("new grant");
    drop(broker);
    assert!(next.check("team", &purpose()).is_err());
}

#[test]
fn partial_logins_and_noncanonical_origins_never_reach_the_driver() {
    let mut broker = Broker::new(Arc::new(Fixture::default()));
    for bad in [
        "http://example.com",
        "https://example.com/login",
        "https://u@example.com",
        "null",
    ] {
        assert!(
            broker
                .bind("admin", login("otp"), Use::SignIn { origin: bad.into() })
                .is_err()
        );
    }
    broker
        .bind("admin", login("missing"), purpose())
        .expect("binding");
    let grant = broker.delegate("admin", "qa", until()).expect("grant");
    let failure = grant
        .dispatch("qa", &purpose(), until(), |_| ())
        .expect_err("no OTP");
    assert!(!format!("{failure:?} {failure}").contains("synthetic-private-error"));
}

#[test]
fn mediated_credentials_never_resolve_to_injectable_values() {
    let mut broker = Broker::new(Arc::new(Fixture::default()));
    let mediated = || Credential::Mediated {
        provider: Mediator::ApplePasswords,
    };
    let inject = Use::Inject {
        recipient: "billing".into(),
        input: "TOKEN".into(),
    };
    assert!(broker.bind("site", mediated(), inject.clone()).is_err());
    broker.bind("site", mediated(), purpose()).expect("site");
    let site = broker.delegate("site", "team", until()).expect("grant");
    site.dispatch("team", &purpose(), until(), |delivery| {
        assert!(matches!(
            delivery,
            Delivery::Mediated(Mediator::ApplePasswords)
        ));
    })
    .expect("platform");
    let source =
        serde_json::from_value(json!({"kind":"keychain","entry":"token"})).expect("source");
    broker
        .bind("api", Credential::Value { source }, inject.clone())
        .expect("api");
    let api = broker.delegate("api", "team", until()).expect("grant");
    api.dispatch("team", &inject, until(), |delivery| {
        assert!(matches!(delivery, Delivery::Value("token0")));
    })
    .expect("injection");
    assert!(
        api.check(
            "team",
            &Use::Inject {
                recipient: "other".into(),
                input: "TOKEN".into()
            }
        )
        .is_err()
    );
}

#[test]
fn revocation_while_resolving_prevents_delivery() {
    struct Revoke(std::sync::Mutex<Option<Grant>>);
    impl Host for Revoke {
        fn keychain(&self, _: &str) -> providers::Result<Zeroizing<String>> {
            self.0
                .lock()
                .expect("lock")
                .take()
                .expect("one lookup")
                .revoke();
            Ok(Zeroizing::new("unused".into()))
        }
    }
    let host = Arc::new(Revoke(std::sync::Mutex::new(None)));
    let mut broker = Broker::new(host.clone());
    broker
        .bind("staff", login("otp"), purpose())
        .expect("binding");
    let grant = broker.delegate("staff", "qa", until()).expect("grant");
    *host.0.lock().expect("lock") = Some(grant.clone());
    assert!(matches!(
        grant.dispatch("qa", &purpose(), until(), |_| panic!("revoked")),
        Err(Error::Denied)
    ));
}
