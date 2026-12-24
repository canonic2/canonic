#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::cli::{Error, Registration};
use serde_json::json;
const FILE: &[u8] = include_bytes!("../../../tests/opencode/registration.json");

#[test]
fn a_checked_service_identity_can_be_reused_without_a_launch() {
    let mut reads = 0;
    let service = Registration::discover(
        || {
            reads += 1;
            Ok(Some(FILE.to_vec()))
        },
        |record| {
            record.id.as_deref() == Some("fixture")
                && record.pid == 701
                && record.authenticated()
                && record.url.port() == Some(32000)
        },
        |url, password| {
            assert_eq!(url.as_str(), "http://127.0.0.1:32000/");
            assert!(password.is_some());
            Ok(json!({"version":"2.6.7","pid":701}))
        },
        |info| info["version"] == "2.6.7",
    )
    .unwrap()
    .unwrap();
    assert_eq!(reads, 2);
    assert!(service.password().is_some());
    assert_eq!(service.info["pid"], service.registration.pid);
    assert!(
        Registration::discover(|| Ok(None), |_| panic!(), |_, _| panic!(), |_| panic!())
            .unwrap()
            .is_none()
    );
}

#[test]
fn changed_registration_or_stale_pid_or_version_cannot_transfer_authority() {
    assert!(matches!(
        Registration::discover(
            || Ok(Some(FILE.to_vec())),
            |_| false,
            |_, _| panic!(),
            |_| panic!()
        ),
        Err(Error::Endpoint)
    ));
    for info in [
        json!({"version":"2.6.7","pid":702}),
        json!({"version":"2.6.6","pid":701}),
    ] {
        assert!(
            Registration::discover(
                || Ok(Some(FILE.to_vec())),
                |_| true,
                |_, _| Ok(info),
                |_| true
            )
            .is_err()
        );
    }
    let mut records = [Some(FILE.to_vec()), None].into_iter();
    assert!(
        Registration::discover(
            || Ok(records.next().unwrap()),
            |_| true,
            |_, _| Ok(json!({"version":"2.6.7","pid":701})),
            |_| true
        )
        .is_err()
    );
}

#[test]
fn unauthenticated_registrations_need_explicit_admission_and_an_exact_origin() {
    for url in [
        "http://example.com",
        "http://127.0.0.1:0",
        "http://127.0.0.1/project",
        "http://name@127.0.0.1",
        "https://127.0.0.1?token=private",
    ] {
        let bytes = serde_json::to_vec(&json!({"url":url,"pid":17})).unwrap();
        assert!(Registration::parse(&bytes).is_err());
    }
    let bytes = br#"{"pid":17,"url":"http://[::1]:4400"}"#;
    let verified = Registration::discover(
        || Ok(Some(bytes.to_vec())),
        |record| !record.authenticated(),
        |_, password| {
            assert!(password.is_none());
            Ok(json!({"pid":17,"version":"local"}))
        },
        |_| true,
    )
    .unwrap()
    .unwrap();
    assert!(verified.password().is_none());
    assert!(Registration::parse(br#"{"pid":17,"pid":18,"url":"https://127.0.0.1"}"#).is_err());
    assert!(matches!(
        Registration::parse(&vec![b' '; 65_537]),
        Err(Error::Limit)
    ));
}
