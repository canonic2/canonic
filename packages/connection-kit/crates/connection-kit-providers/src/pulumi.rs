//! Open a short-lived ESC session and request one property.
use super::{
    Host, Resolver, Result, Settings, agent, append_path, error, get, id, keychain, path_segments,
    response, string,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Instant;
use url::Url;
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Esc {
    environment: String,
    property: String,
    token_entry: String,
}

impl Settings for Esc {
    const ID: &'static str = "pulumi-esc-api";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_token"];
}

impl Esc {
    fn endpoint(&self, session: Option<&str>) -> Result<Url> {
        let path = path_segments(&self.environment)?;
        let [org, project, env] = path.as_slice() else {
            return Err(error(
                "secret_provider_config",
                "expected org/project/environment",
            ));
        };
        for segment in self.property.split('.') {
            id(segment)?;
        }
        let mut url = Url::parse("https://api.pulumi.com").expect("fixed ESC origin");
        let mut segments = vec!["api", "esc", "environments", org, project, env, "open"];
        let (key, value) = if let Some(session) = session {
            segments.push(id(session)?);
            ("property", self.property.as_str())
        } else {
            ("duration", "5m")
        };
        append_path(&mut url, &segments)?;
        url.query_pairs_mut().append_pair(key, value);
        Ok(url)
    }
}

impl Resolver for Esc {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let url = self.endpoint(None)?;
        let token = keychain::token(host, &self.token_entry)?;
        let header = Zeroizing::new(format!("token {}", token.as_str()));
        let reply = response(
            agent(deadline)?
                .post(url.as_str())
                .header("Authorization", header.as_str())
                .header("Accept", "application/vnd.pulumi+8")
                .send_empty(),
        )?;
        let session = string(&reply["id"], "secret_reference")?;
        let value = get(
            &agent(deadline)?,
            &self.endpoint(Some(&session))?,
            "Authorization",
            &header,
            None,
        )?;
        property(&value)
    }
}

fn property(reply: &Value) -> Result<String> {
    if reply["unknown"] == true {
        return Err(error("secret_reference", "ESC property is unresolved"));
    }
    string(&reply["value"], "secret_reference")
}

#[cfg(test)]
#[test]
fn esc_only_opens_a_single_known_string_property() {
    use serde_json::json;
    let esc = Esc {
        environment: "acme/demo/dev".into(),
        property: "values.token".into(),
        token_entry: "esc".into(),
    };
    assert_eq!(
        esc.endpoint(None).expect("open").path(),
        "/api/esc/environments/acme/demo/dev/open"
    );
    assert_eq!(
        esc.endpoint(Some("session")).expect("read").query(),
        Some("property=values.token")
    );
    assert!(esc.endpoint(Some("../other")).is_err());
    assert_eq!(
        property(&json!({"value":"fixture","secret":true})).expect("known"),
        "fixture"
    );
    assert!(property(&json!({"value":"fixture","unknown":true})).is_err());
    assert!(property(&json!({"value":{"nested":"fixture"}})).is_err());
}
