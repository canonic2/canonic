//! Static Akeyless secrets, authenticated with a provisioned API token.
use super::{
    Host, Resolver, Result, Settings, agent, append_path, error, keychain, origin, path_segments,
    post, string,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Instant;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Akeyless {
    endpoint: String,
    name: String,
    token_entry: String,
}

impl Settings for Akeyless {
    const ID: &'static str = "akeyless";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_token"];
}

impl Resolver for Akeyless {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let mut url = origin(&self.endpoint, "Akeyless")?;
        append_path(&mut url, &["get-secret-value"])?;
        path_segments(
            self.name
                .strip_prefix('/')
                .ok_or_else(|| error("secret_provider_config", "select an absolute secret name"))?,
        )?;
        let token = keychain::token(host, &self.token_entry)?;
        let reply = post(
            &agent(deadline)?,
            url.as_str(),
            None,
            &json!({"names":[self.name],"token":token.as_str()}),
        )?;
        exact(&reply, &self.name)
    }
}

fn exact(reply: &Value, name: &str) -> Result<String> {
    string(&reply[name], "secret_reference")
}

#[test]
fn requires_the_full_requested_name() {
    let data = json!({"/prod/token":"private","/dev/token":"fixture"});
    assert_eq!(exact(&data, "/dev/token").expect("selected"), "fixture");
    assert!(exact(&data, "token").is_err());
}
