//! Fetches a single field through 1Password Connect.

use super::{Resolver, Settings, agent, append_path, error, get, id, keychain, origin, string};
use crate::workspaces::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Instant;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Connect {
    endpoint: String,
    reference: String,
    token_entry: String,
}

impl Settings for Connect {
    const ID: &'static str = "1password";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_token"];
}

impl Resolver for Connect {
    fn resolve(&self, deadline: Instant) -> Result<String> {
        let (vault, item, field) = reference(&self.reference)?;
        let mut url = origin(&self.endpoint, "1Password")?;
        append_path(&mut url, &["v1", "vaults", vault, "items", item])?;
        let token = keychain::token(&self.token_entry)?;
        let data = get(
            &agent(deadline)?,
            &url,
            "Authorization",
            &format!("Bearer {}", token.as_str()),
            None,
        )?;
        field_value(&data, vault, item, field)
    }
}

fn reference(reference: &str) -> Result<(&str, &str, &str)> {
    let parts = reference
        .strip_prefix("op://")
        .unwrap_or("")
        .split('/')
        .collect::<Vec<_>>();
    if let [vault, item, field] = parts.as_slice() {
        return Ok((id(vault)?, id(item)?, id(field)?));
    }
    Err(error(
        "secret_provider_config",
        "expected op://VAULT_ID/ITEM_ID/FIELD_ID for 1Password Connect",
    ))
}

fn field_value(data: &Value, vault: &str, item: &str, field: &str) -> Result<String> {
    if data["vault"]["id"].as_str() != Some(vault) || data["id"].as_str() != Some(item) {
        return Err(error(
            "secret_reference",
            "1Password returned a different vault or item",
        ));
    }
    let mut matching = data["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|value| value["id"].as_str() == Some(field));
    let value = matching
        .next()
        .filter(|_| matching.next().is_none())
        .ok_or_else(|| {
            error(
                "secret_reference",
                "1Password field is missing or ambiguous",
            )
        })?;
    string(&value["value"], "secret_reference")
}

#[cfg(test)]
#[test]
fn connect_requires_exact_vault_item_and_unique_field() {
    use serde_json::json;
    let mut item = json!({"id":"item", "vault":{"id":"vault"}, "fields":[{"id":"token","value":"fixture\n$\n"}]});
    let (vault, id, field) = reference("op://vault/item/token").unwrap();
    assert_eq!(
        field_value(&item, vault, id, field).unwrap(),
        "fixture\n$\n"
    );
    assert!(field_value(&item, "another", id, field).is_err());
    item["fields"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"token","value":"ambiguous"}));
    assert!(field_value(&item, vault, id, field).is_err());
}
