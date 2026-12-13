//! Browser option conversions retain wire and native validation contracts.
use super::*;
use crate::browser::http::{
    Options,
    client_certificates::{ClientCertificate, schema},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
fn identity(origin: &str) -> ClientCertificate {
    ClientCertificate {
        origin: origin.into(),
        cert: Some(STANDARD.encode(include_bytes!(
            "../../../../testrun-http/src/browser/http/fixtures/server.pem"
        ))),
        key: Some(STANDARD.encode(include_bytes!(
            "../../../../testrun-http/src/browser/http/fixtures/server-key.pem"
        ))),
        ..Default::default()
    }
}
#[test]
fn client_certificate_context_wire_and_native_creation_options_preserve_boundaries() {
    use crate::browser::contract::{ContextOptions, Engine};
    let input = identity("https://example.com");
    let options = ContextOptions {
        client_certificates: Some(vec![input.clone()]),
        ..Default::default()
    };
    assert!(options.validate_for(Engine::Firefox).is_ok());
    assert!(options.validate_for(Engine::Webkit).is_ok());
    assert!(options.validate_for(Engine::Chrome).is_ok());
    for value in [true, false] {
        let mut accepted = options.clone();
        accepted.ignore_https_errors = Some(value);
        assert!(accepted.validate_for(Engine::Chrome).is_ok());
    }
    let mut accepted = options.clone();
    accepted.user_agent = Some("Acme override".into());
    assert!(accepted.validate_for(Engine::Chrome).is_ok());
    assert_eq!(options.wire()["clientCertificates"], json!([input]));
    for engine in [Engine::Firefox, Engine::Webkit] {
        let capabilities = crate::browser::contract::capabilities(engine, true);
        assert!(
            capabilities["settings"]["creationOptions"]
                .as_array()
                .unwrap()
                .contains(&json!("clientCertificates"))
        );
        assert_eq!(
            capabilities["httpContexts"]["clientCertificates"]["browserInheritance"],
            true
        );
    }
    let native = crate::browser::contract::capabilities(Engine::Chrome, true);
    assert_eq!(
        native["httpContexts"]["clientCertificates"]["browserInheritance"],
        true
    );
    assert!(
        native["creationOptions"]
            .as_array()
            .unwrap()
            .contains(&json!("clientCertificates"))
    );
    assert_eq!(
        native["clientCertificateTunnels"]["upstreamTlsVerificationScope"],
        "configured-origins"
    );
    assert_eq!(native["clientCertificateTunnels"]["fullSdkParity"], false);
    assert_eq!(
        crate::browser::contract::schemas()["launch"]["properties"]["context"]["properties"]["clientCertificates"],
        schema()
    );
}
#[test]
fn credential_wire_conversion_preserves_browser_defaults() {
    let entry = |origin: Value, send: Value| json!({"username":"Acme","password":"pass","origin":origin,"send":send});
    let context:crate::browser::contract::ContextOptions=serde_json::from_value(json!({"viewport":{"width":640,"height":480},"deviceScaleFactor":1,"httpCredentials":entry(Value::Null,Value::Null)})).unwrap();
    assert_eq!(
        context.wire()["httpCredentials"],
        json!([{"username":"Acme","password":"pass"}])
    );
    assert_eq!(
        context.validate_for(crate::browser::contract::Engine::Chrome),
        Ok(())
    );
    let mut inherited = Options::default();
    inherited.inherit(&context.http_options());
    assert_eq!(
        serde_json::to_value(inherited.http_credentials).unwrap(),
        serde_json::to_value(context.http_credentials).unwrap()
    );
}

#[test]
fn http_option_conversion_preserves_omission_and_explicit_overrides() {
    let context = ContextOptions {
        client_certificates: Some(vec![identity("https://example.com")]),
        proxy: Some(serde_json::from_value(json!({"server":"https://example.com:8080","bypass":"localhost","username":"Acme","password":"private"})).unwrap()),
        http_credentials: Some(serde_json::from_value(json!({"username":"Acme","password":"private"})).unwrap()),
        ignore_https_errors: Some(true),
        user_agent: Some("Acme/1".into()),
        base_url: Some("https://example.com".into()),
        ..Default::default()
    };
    let mut inherited = Options::default();
    inherited.inherit(&context.http_options());
    let projected = serde_json::to_value(&inherited).unwrap();
    for (key, expected) in [
        ("ignoreHttpsErrors", json!(true)),
        ("userAgent", json!("Acme/1")),
        ("baseUrl", json!("https://example.com")),
    ] {
        assert_eq!(projected[key], expected);
    }
    assert_eq!(inherited.client_certificates, context.client_certificates);
    assert_eq!(projected["proxy"]["password"], "private");
    assert_eq!(projected["httpCredentials"]["password"], "private");
    let mut explicit = Options {
        client_certificates: Some(vec![]),
        ignore_https_errors: Some(false),
        user_agent: Some("explicit".into()),
        ..Default::default()
    };
    explicit.inherit(&context.http_options());
    assert_eq!(explicit.client_certificates, Some(vec![]));
    assert_eq!(explicit.ignore_https_errors, Some(false));
    assert_eq!(explicit.user_agent.as_deref(), Some("explicit"));
}
