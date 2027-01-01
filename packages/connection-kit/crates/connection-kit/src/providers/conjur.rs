//! Resolves one Conjur variable with its API key.

use super::Result;
use super::{
    Resolver, Settings, VALUE_LIMIT, agent, append_path, error, id, keychain, origin,
    path_segments, response_bytes, secret_text,
};
use serde::{Deserialize, Serialize};
use std::time::Instant;
use url::Url;
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Conjur {
    endpoint: String,
    api_prefix: Option<String>,
    account: String,
    login: String,
    variable: String,
    api_key_entry: String,
}

impl Settings for Conjur {
    const ID: &'static str = "cyberark-conjur";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_api_key"];
}

impl Resolver for Conjur {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        let (login, secret) = self.urls()?;
        let key = keychain::token(host, &self.api_key_entry)?;
        let encoded = response_bytes(
            agent(deadline)?
                .post(login.as_str())
                .header("Content-Type", "application/x-www-form-urlencoded")
                .header("Accept-Encoding", "base64")
                .send(key.as_bytes()),
        )?;
        let header = token_header(&encoded)?;
        let data = response_bytes(
            agent(deadline)?
                .get(secret.as_str())
                .header("Authorization", header.as_str())
                .call(),
        )?;
        secret_text(&data)
    }
}

impl Conjur {
    fn urls(&self) -> Result<(Url, Url)> {
        let mut login = origin(&self.endpoint, "CyberArk Conjur")?;
        let mut secret = login.clone();
        let account = id(&self.account)?;
        path_segments(&self.login)?;
        path_segments(&self.variable)?;
        let prefix = self
            .api_prefix
            .as_deref()
            .map(path_segments)
            .transpose()?
            .unwrap_or_default();
        let mut login_path = prefix.clone();
        login_path.extend(["authn", account, &self.login, "authenticate"]);
        let mut secret_path = prefix;
        secret_path.extend(["secrets", account, "variable", &self.variable]);
        append_path(&mut login, &login_path)?;
        append_path(&mut secret, &secret_path)?;
        Ok((login, secret))
    }
}

fn token_header(encoded: &[u8]) -> Result<Zeroizing<String>> {
    let token = std::str::from_utf8(encoded)
        .ok()
        .map(str::trim)
        .filter(|token| {
            !token.is_empty()
                && token.len() <= VALUE_LIMIT
                && token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"+/=".contains(&byte))
        })
        .ok_or_else(|| {
            error(
                "secret_sign_in_required",
                "Conjur returned no usable session token",
            )
        })?;
    Ok(Zeroizing::new(format!("Token token=\"{token}\"")))
}

#[cfg(test)]
#[test]
fn conjur_encodes_the_full_login_and_variable_as_single_path_segments() {
    let provider = Conjur {
        endpoint: "https://conjur.example.com".into(),
        api_prefix: Some("api".into()),
        account: "fixture".into(),
        login: "host/billing/controller".into(),
        variable: "billing/dev/TOKEN".into(),
        api_key_entry: "fixture".into(),
    };
    let (login, variable) = provider.urls().expect("fixture");
    assert_eq!(
        login.path(),
        "/api/authn/fixture/host%2Fbilling%2Fcontroller/authenticate"
    );
    assert_eq!(
        variable.path(),
        "/api/secrets/fixture/variable/billing%2Fdev%2FTOKEN"
    );
    assert_eq!(
        token_header(b"YWJj\n").expect("fixture").as_str(),
        "Token token=\"YWJj\""
    );
    assert!(token_header(b"token\"\nfield").is_err());
}
