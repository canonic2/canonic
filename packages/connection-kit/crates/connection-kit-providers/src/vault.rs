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
        let endpoint = origin(&self.endpoint, "Vault")?;
        let namespace = self.namespace.as_deref();
        if let Some(namespace) = namespace {
            path_segments(namespace)?;
        }
        let mut url = endpoint.clone();
        let mut segments = vec!["v1", id(&self.mount)?, "data"];
        segments.extend(path_segments(&self.path)?);
        append_path(&mut url, &segments)?;
        let token = match &self.auth {
            Authentication::Keychain { entry } => keychain::token(host, entry)?,
            Authentication::WorkloadIdentity {
                mount,
                role,
                assertion_file,
            } => {
                let assertion = super::read_assertion(host, assertion_file)?;
                let mut login = endpoint;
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
