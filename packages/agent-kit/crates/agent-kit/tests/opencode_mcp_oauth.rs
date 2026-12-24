#![cfg(all(feature = "opencode", feature = "relay"))]
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use canonic_agent_kit::opencode::mcp::{
    Plan,
    oauth::{Attempt, Document, Error, Method, Response},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use url::{Url, form_urlencoded};

#[path = "opencode_mcp_oauth/account.rs"]
mod account;
#[path = "opencode_mcp_oauth/discovery.rs"]
mod discovery;
#[path = "opencode_mcp/live.rs"]
mod live;

const ISSUER: &str = "https://auth.example.com";
const RESOURCE: &str = "https://example.com/mcp";
const DOCUMENT: &str = "https://app.example.com/oauth/client.json";

fn metadata() -> Value {
    json!({
        "issuer":ISSUER, "authorization_endpoint":"https://auth.example.com/authorize",
        "token_endpoint":"https://auth.example.com/token",
        "registration_endpoint":"https://auth.example.com/register",
        "client_id_metadata_document_supported":true,
        "code_challenge_methods_supported":["S256"],
        "token_endpoint_auth_methods_supported":["none","client_secret_post"]
    })
}

fn plan(oauth: &Value) -> Plan {
    Plan::parse(
        &json!({"servers":{"docs":{"type":"remote","url":RESOURCE,"oauth":oauth}}}),
        "docs",
        |_| panic!("remote server"),
    )
    .expect("remote plan")
}

fn form(value: &str) -> BTreeMap<String, String> {
    form_urlencoded::parse(value.as_bytes())
        .into_owned()
        .collect()
}

fn redirect(login: &Attempt<'_>) -> String {
    let args = form(login.url().query().expect("authorization request"));
    let mut callback = Url::parse(&args["redirect_uri"]).expect("loopback");
    callback
        .query_pairs_mut()
        .append_pair("state", &args["state"])
        .append_pair("code", "code+with spaces")
        .append_pair("iss", ISSUER);
    callback.into()
}

fn issued() -> Response {
    Response {
        status: 200,
        body: json!({"access_token":"session-one","token_type":"Bearer",
            "refresh_token":"refresh-one","expires_in":300,"scope":"read"}),
    }
}

#[test]
fn configured_client_uses_the_bound_redirect_private_form_and_s256() {
    let settings = plan(&json!({
        "client_id":"app", "client_secret":"private&test", "scope":"read write",
        "redirect_uri":"http://127.0.0.1:4000/custom/callback","callback_port":4222,
        "auth_server_metadata_url":"https://auth.example.com/discovery"
    }));
    let discovery = metadata();
    let provider = settings
        .provider("one", ISSUER, &discovery, Some("other"))
        .unwrap();
    assert_eq!(
        settings.metadata_override().unwrap().unwrap().path(),
        "/discovery"
    );
    assert_eq!(provider.preferred_port(None), Some(4222));
    assert!(
        provider
            .client(4000, "app", None, None, |_, _| panic!())
            .is_err()
    );
    let client = provider
        .client(4222, "app", None, None, |_, _| panic!())
        .unwrap();
    assert_eq!(client.method(), Method::Configured);
    let login = client.begin().unwrap();
    let args = form(login.url().query().unwrap());
    assert_eq!(args["client_id"], "app");
    assert_eq!(
        args["redirect_uri"],
        "http://127.0.0.1:4222/custom/callback"
    );
    assert_eq!(args["resource"], RESOURCE);
    assert_eq!(args["scope"], "read write");
    assert_eq!(args["code_challenge_method"], "S256");
    assert!(!login.url().as_str().contains("private"));
    assert!(!args.contains_key("code_verifier"));
    let callback = redirect(&login);
    let grant = login
        .complete(&callback, |post| {
            assert_eq!(post.endpoint.as_str(), "https://auth.example.com/token");
            let body = form(post.form);
            assert_eq!(body["client_secret"], "private&test");
            assert_eq!(body["redirect_uri"], args["redirect_uri"]);
            assert_eq!(body["code"], "code+with spaces");
            assert_eq!(body["resource"], RESOURCE);
            let challenge =
                URL_SAFE_NO_PAD.encode(Sha256::digest(body["code_verifier"].as_bytes()));
            assert_eq!(challenge, args["code_challenge"]);
            Ok(issued())
        })
        .unwrap();
    assert_eq!(grant.expires_in(), Some(300));
    assert_eq!(grant.access("one", "docs", RESOURCE), Some("session-one"));
    assert_eq!(grant.access("two", "docs", RESOURCE), None);
    assert_eq!(grant.access("one", "other", RESOURCE), None);
    assert_eq!(
        grant.access("one", "docs", "https://example.com/other"),
        None
    );
}

#[test]
fn reviewed_document_is_bound_to_the_application_and_loopback_path() {
    let discovery = metadata();
    let settings = plan(&json!({}));
    let provider = settings
        .provider("one", ISSUER, &discovery, Some("read"))
        .unwrap();
    let mut contents = json!({
        "client_id":DOCUMENT,"token_endpoint_auth_method":"none",
        "redirect_uris":["http://127.0.0.1/callback"]
    });
    let document = Document {
        url: DOCUMENT,
        contents: &contents,
    };
    let client = provider
        .client(4321, "app", Some(&document), None, |_, _| panic!())
        .unwrap();
    assert_eq!(client.method(), Method::Document);
    let login = client.begin().unwrap();
    let args = form(login.url().query().unwrap());
    assert_eq!(args["client_id"], DOCUMENT);
    assert_eq!(args["scope"], "read");
    assert_eq!(args["redirect_uri"], "http://127.0.0.1:4321/callback");
    for (key, value) in [
        ("redirect_uris", json!(["http://127.0.0.1/other"])),
        ("client_id", json!("https://other.example.com/client.json")),
    ] {
        let previous = contents[key].take();
        contents[key] = value;
        let bad = Document {
            url: DOCUMENT,
            contents: &contents,
        };
        assert!(
            provider
                .client(4321, "app", Some(&bad), None, |_, _| panic!())
                .is_err()
        );
        contents[key] = previous;
    }
}

#[test]
fn registration_reuse_requires_the_same_bound_port_and_account() {
    let discovery = metadata();
    let settings = plan(&json!({"redirect_uri":"http://127.0.0.1/callback"}));
    let provider = settings.provider("one", ISSUER, &discovery, None).unwrap();
    let register = |url: &Url, body: &Value| {
        assert_eq!(url.path(), "/register");
        assert_eq!(body["token_endpoint_auth_method"], "none");
        assert_eq!(body["redirect_uris"][0], "http://127.0.0.1:5050/callback");
        Ok(json!({"client_id":"dynamic"}))
    };
    let document = Document {
        url: DOCUMENT,
        contents: &Value::Null,
    };
    let client = provider
        .client(5050, "app", Some(&document), None, register)
        .unwrap();
    assert_eq!(client.method(), Method::Dynamic);
    let cached = client.registration().unwrap();
    assert_eq!(provider.preferred_port(Some(&cached)), Some(5050));
    let cached_client = provider
        .client(5050, "app", None, Some(&cached), |_, _| panic!())
        .unwrap();
    assert_eq!(cached_client.method(), Method::Reused);
    let other_port = provider
        .client(5051, "app", None, Some(&cached), |_, body| {
            assert_eq!(body["redirect_uris"][0], "http://127.0.0.1:5051/callback");
            Ok(json!({"client_id":"new"}))
        })
        .unwrap();
    assert_eq!(other_port.method(), Method::Dynamic);
    let other = settings.provider("two", ISSUER, &discovery, None).unwrap();
    assert_eq!(other.preferred_port(Some(&cached)), None);
    assert_eq!(
        other
            .client(5050, "app", None, Some(&cached), register)
            .unwrap()
            .method(),
        Method::Dynamic
    );
}

#[test]
fn private_denials_require_the_matching_state_issuer_and_callback() {
    let mut discovery = metadata();
    discovery["authorization_response_iss_parameter_supported"] = json!(true);
    let settings = plan(&json!({"client_id":"app"}));
    let provider = settings.provider("one", ISSUER, &discovery, None).unwrap();
    let client = provider
        .client(4321, "app", None, None, |_, _| panic!())
        .unwrap();
    for (suffix, expected) in [
        ("", Some("access_denied")),
        ("&error_description=", Some("access_denied")),
        ("&error_description=private+reason", Some("private reason")),
        ("&code=unexpected", None),
        ("&state=another", None),
        ("&error_description=&error_description=hidden", None),
        ("&error_description=private%0Areason", None),
        ("&error=other", None),
        ("#fragment", None),
    ] {
        let login = client.begin().unwrap();
        let args = form(login.url().query().unwrap());
        let callback = format!(
            "{}?state={}&iss={ISSUER}&error=access_denied{suffix}",
            args["redirect_uri"], args["state"]
        );
        let mut message = None;
        let result = login.complete_with_denial(
            &callback,
            |reason| {
                assert_eq!(reason.code, "access_denied");
                message = Some(reason.message().to_owned());
            },
            |_| panic!("denial must not exchange"),
        );
        assert!(matches!(result, Err(Error::Callback)));
        assert_eq!(message.as_deref(), expected);
    }
    for field in ["iss", "state", "path"] {
        let login = client.begin().unwrap();
        let args = form(login.url().query().unwrap());
        let callback = format!(
            "{}?state={}&iss={ISSUER}&error=access_denied",
            args["redirect_uri"], args["state"]
        );
        let wrong = match field {
            "path" => callback.replace("/callback", "/different"),
            "iss" => callback.replace("auth.example.com", "other.example.com"),
            _ => callback.replace("state=", "state=other"),
        };
        assert!(matches!(
            login.complete_with_denial(
                &wrong,
                |_| panic!("foreign denial"),
                |_| panic!("unexpected exchange")
            ),
            Err(Error::Callback)
        ));
    }
}

#[test]
fn callbacks_reject_ambiguous_or_mismatched_values_before_delivery() {
    let mut discovery = metadata();
    discovery["authorization_response_iss_parameter_supported"] = json!(true);
    let settings = plan(&json!({"client_id":"app"}));
    let provider = settings.provider("one", ISSUER, &discovery, None).unwrap();
    let client = provider
        .client(4321, "app", None, None, |_, _| panic!())
        .unwrap();
    for case in [
        "port",
        "path",
        "state",
        "duplicate",
        "issuer",
        "missing",
        "fragment",
        "rejection",
    ] {
        let login = client.begin().unwrap();
        let good = redirect(&login);
        let invalid = match case {
            "port" => good.replace(":4321/", ":4322/"),
            "path" => good.replace("/callback?", "/other/../callback?"),
            "state" => good.replace("state=", "state=extra"),
            "duplicate" => format!("{good}&code=other"),
            "issuer" => good.replace("auth.example.com", "other.example.com"),
            "missing" => good.replace("&iss=", "&other="),
            "fragment" => format!("{good}#extra"),
            _ => format!("{good}&error=access_denied"),
        };
        assert!(
            matches!(
                login.complete(&invalid, |_| panic!("unexpected token exchange")),
                Err(Error::Callback)
            ),
            "{case}"
        );
    }
}

#[test]
fn refresh_repeats_only_granted_scopes_and_replaces_rotating_credentials() {
    let discovery = metadata();
    let settings = plan(&json!({"client_id":"app","scope":"read write"}));
    let provider = settings.provider("one", ISSUER, &discovery, None).unwrap();
    let client = provider
        .client(4444, "app", None, None, |_, _| panic!())
        .unwrap();
    let login = client.begin().unwrap();
    let callback = redirect(&login);
    let grant = login.complete(&callback, |_| Ok(issued())).unwrap();
    assert_eq!(grant.scope(), "read");
    let next = grant.refresh(&client,|post| {
        let args = form(post.form);
        assert_eq!(args["refresh_token"],"refresh-one");
        assert_eq!(args["scope"],"read");
        assert_eq!(args["resource"],RESOURCE);
        assert!(!args.contains_key("client_secret"));
        Ok(Response {status:200,body:json!({"token_type":"bearer","access_token":"two","refresh_token":"refresh-two"})})
    }).unwrap();
    let updated = next
        .refresh(&client, |post| {
            let args = form(post.form);
            assert_eq!(args["refresh_token"], "refresh-two");
            assert_eq!(args["scope"], "read");
            Ok(Response {
                status: 200,
                body: json!({"token_type":"bearer","access_token":"three"}),
            })
        })
        .unwrap();
    let result = updated.refresh(&client, |post| {
        assert_eq!(form(post.form)["refresh_token"], "refresh-two");
        Err(Error::Unknown)
    });
    assert!(matches!(result, Err(Error::Unknown)));
    let other = settings.provider("two", ISSUER, &discovery, None).unwrap();
    let foreign = other
        .client(4444, "app", None, None, |_, _| panic!())
        .unwrap();
    let login = client.begin().unwrap();
    let callback = redirect(&login);
    let grant = login.complete(&callback, |_| Ok(issued())).unwrap();
    assert!(matches!(
        grant.refresh(&foreign, |_| panic!("foreign account")),
        Err(Error::Settings)
    ));
}

#[test]
fn disabled_authentication_and_invalid_metadata_cannot_start_a_flow() {
    let discovery = metadata();
    let settings = plan(&json!({"client_id":"app"}));
    assert!(matches!(
        plan(&json!(false)).provider("one", ISSUER, &discovery, None),
        Err(Error::Disabled)
    ));
    for (key, invalid) in [
        ("issuer", json!("https://other.example.com")),
        ("code_challenge_methods_supported", json!(["plain"])),
        (
            "authorization_endpoint",
            json!("https://auth.example.com/authorize?state=other"),
        ),
        ("token_endpoint", json!("http://auth.example.com/token")),
        (
            "token_endpoint_auth_methods_supported",
            json!(["client_secret_basic"]),
        ),
    ] {
        let mut bad = discovery.clone();
        bad[key] = invalid;
        assert!(
            settings.provider("one", ISSUER, &bad, None).is_err(),
            "{key}"
        );
    }
    for invalid in [
        json!({"client_secret":"no-id"}),
        json!({"callback_port":0}),
        json!({"redirect_uri":"http://example.com/callback"}),
        json!({"scope":"x\ny"}),
    ] {
        assert!(
            plan(&invalid)
                .provider("one", ISSUER, &discovery, None)
                .is_err()
        );
    }
}
