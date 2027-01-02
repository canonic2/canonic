//! Reads one string field from a Keeper Secrets Manager record.

use super::Result;
use super::{Resolver, Settings, cli, error, keychain, string};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, time::Instant};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Keeper {
    executable: PathBuf,
    record_uid: String,
    field: String,
    config_entry: String,
}

impl Settings for Keeper {
    const ID: &'static str = "keeper-secrets-manager";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_client_config"];
}

impl Resolver for Keeper {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        if self.record_uid.len() != 22
            || !self
                .record_uid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || self.field.is_empty()
            || self.field.len() > 128
            || self.field.chars().any(char::is_control)
        {
            return Err(error(
                "secret_provider_config",
                "Keeper requires a record UID and a field type or label",
            ));
        }
        let config = keychain::token(host, &self.config_entry)?;
        let data = cli::json(
            &self.executable,
            &[
                "--no-cache",
                "secret",
                "get",
                "--json",
                "--deflate",
                "--",
                &self.record_uid,
            ],
            None,
            &[("KSM_CONFIG", &config)],
            deadline,
        )?;
        field(&data, &self.record_uid, &self.field)
    }
}

fn field(data: &Value, uid: &str, selected: &str) -> Result<String> {
    if data["uid"].as_str() != Some(uid) {
        return Err(error(
            "secret_reference",
            "Keeper returned a different record UID",
        ));
    }
    let mut fields = ["fields", "custom"]
        .into_iter()
        .flat_map(|section| data[section].as_array().into_iter().flatten())
        .filter(|entry| {
            entry["type"].as_str() == Some(selected) || entry["label"].as_str() == Some(selected)
        });
    let values = fields
        .next()
        .filter(|_| fields.next().is_none())
        .and_then(|entry| entry["value"].as_array());
    if let Some([value]) = values.map(Vec::as_slice) {
        return string(value, "secret_reference");
    }
    Err(error(
        "secret_reference",
        "Keeper field is missing, ambiguous, or has multiple values",
    ))
}

#[cfg(test)]
#[test]
fn keeper_requires_a_unique_scalar_field_in_the_exact_record() {
    let mut data = serde_json::json!({"uid":"fixture","fields":[{"type":"password","value":["value"]}],"custom":[{"type":"text","label":"API Key","value":["key"]}]});
    assert_eq!(
        field(&data, "fixture", "password").expect("fixture"),
        "value"
    );
    assert_eq!(field(&data, "fixture", "API Key").expect("fixture"), "key");
    assert!(field(&data, "different", "password").is_err());
    data["custom"][0]["label"] = serde_json::json!("password");
    assert!(field(&data, "fixture", "password").is_err());
}
