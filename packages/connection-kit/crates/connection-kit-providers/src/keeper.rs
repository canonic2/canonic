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
        validate(&self.record_uid, &self.field)?;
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

pub(super) fn validate(uid: &str, selected: &str) -> Result<()> {
    if uid.len() != 22
        || !uid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        || selected.is_empty()
        || selected.len() > 128
        || selected.chars().any(char::is_control)
    {
        return Err(error(
            "secret_provider_config",
            "Keeper requires a record UID and a field type or label",
        ));
    }
    Ok(())
}

#[cfg(feature = "keeper-sdk")]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Sdk {
    record_uid: String,
    field: String,
    config_entry: String,
}

#[cfg(feature = "keeper-sdk")]
impl Settings for Sdk {
    const ID: &'static str = "keeper-secrets-manager-sdk";
    const AUTHENTICATION: &'static [&'static str] = Keeper::AUTHENTICATION;
}

#[cfg(feature = "keeper-sdk")]
mod sdk;

fn field(data: &Value, uid: &str, selected: &str) -> Result<String> {
    if data["uid"].as_str() != Some(uid) {
        return Err(error(
            "secret_reference",
            "Keeper returned a different record UID",
        ));
    }
    selected_field(data, selected)
}

fn selected_field(data: &Value, selected: &str) -> Result<String> {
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
