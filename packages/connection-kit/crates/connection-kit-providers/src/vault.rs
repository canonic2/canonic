//! Resolves one Vault KV v2 field with token or JWT authentication.

use super::Result;
use super::{
    Resolver, Settings, agent, append_path, error, get, id, keychain, origin, path_segments, post,
    string,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Instant};
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Vault {
    endpoint: String,
    namespace: Option<String>,
    mount: String,
    path: String,
    field: String,
    auth: Authentication,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Authentication {
    Keychain {
        entry: String,
    },
    WorkloadIdentity {
        mount: String,
        role: String,
        assertion_file: PathBuf,
    },
}

impl Settings for Vault {
    const ID: &'static str = "vault";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_token", "workload_identity"];
}

/// `OpenBao` accepts Vault KV v2 paths and headers.
#[derive(Deserialize, Serialize)]
#[serde(transparent)]
pub(super) struct OpenBao(Vault);

impl Settings for OpenBao {
    const ID: &'static str = "openbao";
    const AUTHENTICATION: &'static [&'static str] = Vault::AUTHENTICATION;
}

impl Resolver for OpenBao {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        self.0.resolve(host, deadline)
    }
}

impl Resolver for Vault {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        let namespace = self.namespace.as_deref();
        let mut segments = vec!["v1", id(&self.mount)?, "data"];
        segments.extend(path_segments(&self.path)?);
        let url = vault_url(&self.endpoint, namespace, &segments)?;
        let token = match &self.auth {
            Authentication::Keychain { entry } => keychain::token(host, entry)?,
            Authentication::WorkloadIdentity {
                mount,
                role,
                assertion_file,
            } => {
                let assertion = super::read_assertion(host, assertion_file)?;
                let mut login = url.clone();
                append_path(&mut login, &["v1", "auth", id(mount)?, "login"])?;
                let data = post(
                    &agent(deadline)?,
                    login.as_str(),
                    namespace,
                    &json!({"role":id(role)?, "jwt":assertion.as_str()}),
                )?;
                Zeroizing::new(string(
                    &data["auth"]["client_token"],
                    "secret_sign_in_required",
                )?)
            }
        };
        let response = get(&agent(deadline)?, &url, "X-Vault-Token", &token, namespace)?;
        field_value(&response, &self.field)
    }
}

pub(super) fn vault_url(
    endpoint: &str,
    namespace: Option<&str>,
    segments: &[&str],
) -> Result<url::Url> {
    let mut url = origin(endpoint, "Vault")?;
    if let Some(namespace) = namespace {
        path_segments(namespace)?;
    }
    append_path(&mut url, segments)?;
    Ok(url)
}

pub(super) fn lookup_token(
    host: &dyn super::Host,
    endpoint: &str,
    entry: &str,
    namespace: Option<&str>,
    deadline: Instant,
) -> Result<()> {
    let url = vault_url(endpoint, namespace, &["v1", "auth", "token", "lookup-self"])?;
    let token = keychain::token(host, entry)?;
    let reply = get(&agent(deadline)?, &url, "X-Vault-Token", &token, namespace)?;
    confirm_token(reply["data"]["id"].as_str() == Some(token.as_str()))
}

pub(super) fn renew_token(
    host: &dyn super::Host,
    endpoint: &str,
    entry: &str,
    namespace: Option<&str>,
    deadline: Instant,
) -> Result<()> {
    let url = vault_url(endpoint, namespace, &["v1", "auth", "token", "renew-self"])?;
    let token = keychain::token(host, entry)?;
    let mut req = agent(deadline)?
        .post(url.as_str())
        .header("X-Vault-Token", token.as_str())
        .header("Content-Type", "application/json");
    if let Some(namespace) = namespace {
        req = req.header("X-Vault-Namespace", namespace);
    }
    let reply = super::response(req.send("{}"))?;
    confirm_renewal(&reply, &token)
}

fn confirm_renewal(reply: &Value, token: &str) -> Result<()> {
    confirm_token(
        reply["auth"]["client_token"].as_str() == Some(token)
            && reply["auth"]["lease_duration"]
                .as_u64()
                .is_some_and(|n| n > 0),
    )
}

#[cfg(test)]
#[test]
fn renewal_requires_the_same_token_and_a_positive_lease() {
    let reply = json!({"auth":{"client_token":"current","lease_duration":3600}});
    assert!(confirm_renewal(&reply, "current").is_ok());
    assert!(confirm_renewal(&reply, "other").is_err());
    assert!(
        confirm_renewal(
            &json!({"auth":{"client_token":"current","lease_duration":0}}),
            "current"
        )
        .is_err()
    );
    assert!(confirm_renewal(&json!({"data":{"id":"current"}}), "current").is_err());
}

fn confirm_token(success: bool) -> Result<()> {
    if success {
        Ok(())
    } else {
        Err(error(
            "secret_sign_in_required",
            "Vault did not confirm the active token",
        ))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Totp {
    endpoint: String,
    namespace: Option<String>,
    mount: String,
    name: String,
    token_entry: String,
}

impl Settings for Totp {
    const ID: &'static str = "vault-totp";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_token"];
}

impl Resolver for Totp {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        let namespace = self.namespace.as_deref();
        let url = vault_url(
            &self.endpoint,
            namespace,
            &["v1", id(&self.mount)?, "code", id(&self.name)?],
        )?;
        let token = keychain::token(host, &self.token_entry)?;
        let data = get(&agent(deadline)?, &url, "X-Vault-Token", &token, namespace)?;
        super::otp(data["data"]["code"].as_str().unwrap_or_default())
    }
}

fn field_value(response: &Value, field: &str) -> Result<String> {
    if response["lease_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty())
    {
        return Err(error(
            "secret_reference",
            "this Vault provider supports KV v2 values",
        ));
    }
    string(&response["data"]["data"][field], "secret_reference")
}

#[cfg(test)]
#[test]
fn vault_reads_the_exact_kv_field_and_rejects_dynamic_lease_payloads() {
    let mut response =
        json!({"lease_id":"", "data":{"data":{"token":"fixture"},"metadata":{"version":1}}});
    assert_eq!(field_value(&response, "token").expect("fixture"), "fixture");
    assert!(field_value(&response, "other").is_err());
    response["lease_id"] = json!("fixture-lease");
    assert!(field_value(&response, "token").is_err());
    assert!(origin("https://example.com@elsewhere.example", "Vault").is_err());
    assert!(path_segments("team/../other").is_err());
}
