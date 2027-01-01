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
