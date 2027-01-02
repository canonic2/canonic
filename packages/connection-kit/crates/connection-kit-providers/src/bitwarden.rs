//! Reads a Bitwarden Secrets Manager secret using its machine-account CLI.

use super::Result;
use super::{Resolver, Settings, cli, error, id, keychain, origin, string};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, time::Instant};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Bitwarden {
    executable: PathBuf,
    endpoint: String,
    secret_id: String,
    token_entry: String,
}

impl Settings for Bitwarden {
    const ID: &'static str = "bitwarden-secrets-manager";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_machine_account_token"];
}

impl Resolver for Bitwarden {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        let endpoint = origin(&self.endpoint, "Bitwarden")?;
        let secret_id = id(&self.secret_id)?;
        let token = keychain::token(host, &self.token_entry)?;
        let data = cli::json(
            &self.executable,
            &[
                "secret",
                "get",
                secret_id,
                "--server-url",
                endpoint.as_str().trim_end_matches('/'),
            ],
            None,
            &[("BWS_ACCESS_TOKEN", &token)],
            deadline,
        )?;
        exact_value(&data, secret_id)
    }
}

/// The host must place the Vault Management API behind authenticated HTTPS.
/// Never reach an unauthenticated localhost listener from an agent's network.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VaultApi {
    endpoint: String,
    token_entry: String,
    item: String,
    field: LoginField,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum LoginField {
    Username,
    Password,
}

impl Settings for VaultApi {
    const ID: &'static str = "bitwarden-vault-api";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_gateway_token"];
}

impl Resolver for VaultApi {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        let mut url = origin(&self.endpoint, "Bitwarden Vault Management API")?;
        super::append_path(&mut url, &["object", "item", id(&self.item)?])?;
        let token = keychain::token(host, &self.token_entry)?;
        let envelope = super::bearer(&super::agent(deadline)?, &url, &token)?;
        self.value(&envelope)
    }
}

impl VaultApi {
    fn value(&self, envelope: &Value) -> Result<String> {
        let item = &envelope["data"];
        if envelope["success"] != true || item["id"] != self.item || !item["deletedDate"].is_null()
        {
            return Err(error(
                "secret_reference",
                "expected the selected active Bitwarden login",
            ));
        }
        let field = match self.field {
            LoginField::Username => "username",
            LoginField::Password => "password",
        };
        string(&item["login"][field], "secret_reference")
    }
}

#[cfg(test)]
#[test]
fn vault_api_rejects_mismatches_and_never_returns_an_error_payload() {
    let request = VaultApi {
        endpoint: "https://example.com".into(),
        token_entry: "gateway".into(),
        item: "acme".into(),
        field: LoginField::Password,
    };
    let mut response = serde_json::json!({"success":true,"data":{"id":"acme","login":{"password":"fixture","totp":"hidden"}}});
    assert_eq!(request.value(&response).expect("secret"), "fixture");
    response["data"]["id"] = serde_json::json!("other");
    assert!(request.value(&response).is_err());
    response["data"]["id"] = serde_json::json!("acme");
    response["success"] = serde_json::json!(false);
    assert!(
        !request
            .value(&response)
            .expect_err("failure")
            .message
            .contains("fixture")
    );
}

fn exact_value(data: &Value, secret_id: &str) -> Result<String> {
    let data = match data.as_array().map(Vec::as_slice) {
        None => data,
        Some([one]) => one,
        Some(_) => {
            return Err(error(
                "secret_reference",
                "Bitwarden returned multiple or no secrets",
            ));
        }
    };
    if data["id"].as_str() != Some(secret_id) {
        return Err(error(
            "secret_reference",
            "Bitwarden returned a different secret ID",
        ));
    }
    string(&data["value"], "secret_reference")
}

#[cfg(test)]
#[test]
fn bitwarden_reads_only_the_requested_secret_id() {
    let data = serde_json::json!({"id":"fixture-id","value":"fixture"});
    assert_eq!(
        exact_value(&data, "fixture-id").expect("fixture"),
        "fixture"
    );
    assert!(exact_value(&data, "different").is_err());
    assert_eq!(
        exact_value(&serde_json::json!([&data]), "fixture-id").expect("fixture"),
        "fixture"
    );
    assert!(exact_value(&serde_json::json!([&data, &data]), "fixture-id").is_err());
}
