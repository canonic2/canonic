//! Reads one Azure Key Vault secret with an Entra service principal.

use super::Result;
use super::{
    Resolver, Settings, agent, append_path, bearer, error, id, keychain, origin, response, string,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Instant;
use url::Url;
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Azure {
    endpoint: String,
    secret: String,
    version: Option<String>,
    tenant_id: String,
    client_id: String,
    client_secret_entry: String,
}

impl Settings for Azure {
    const ID: &'static str = "azure-key-vault";
    const AUTHENTICATION: &'static [&'static str] = &["entra_service_principal"];
}

impl Resolver for Azure {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        let vault = origin(&self.endpoint, "Azure Key Vault")?;
        if !vault
            .host_str()
            .is_some_and(|host| host.ends_with(".vault.azure.net"))
            || vault.port().is_some()
        {
            return Err(error(
                "secret_provider_config",
                "choose an Azure public-cloud vault origin",
            ));
        }
        let mut url = vault.clone();
        let secret = id(&self.secret)?;
        let version = self.version.as_deref().map(id).transpose()?;
        let mut path = vec!["secrets", secret];
        path.extend(version);
        append_path(&mut url, &path)?;
        url.query_pairs_mut()
            .append_pair("api-version", "2025-07-01");

        let tenant = id(&self.tenant_id)?;
        let client = id(&self.client_id)?;
        let secret_material = keychain::token(host, &self.client_secret_entry)?;
        let mut token_url = origin("https://login.microsoftonline.com", "Microsoft Entra")?;
        append_path(&mut token_url, &[tenant, "oauth2", "v2.0", "token"])?;
        let form = Zeroizing::new(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("client_id", client)
                .append_pair("client_secret", &secret_material)
                .append_pair("scope", "https://vault.azure.net/.default")
                .append_pair("grant_type", "client_credentials")
                .finish(),
        );
        let token_data = response(
            agent(deadline)?
                .post(token_url.as_str())
                .header("Content-Type", "application/x-www-form-urlencoded")
                .send(form.as_bytes()),
        )?;
        let token = Zeroizing::new(string(
            &token_data["access_token"],
            "secret_sign_in_required",
        )?);
        let data = bearer(&agent(deadline)?, &url, &token)?;
        exact_value(&data, &vault, secret, version)
    }
}

fn exact_value(data: &Value, vault: &Url, secret: &str, version: Option<&str>) -> Result<String> {
    let found = data["id"]
        .as_str()
        .and_then(|value| Url::parse(value).ok())
        .filter(|url| {
            url.origin() == vault.origin()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
        });
    let segments: Vec<_> = found
        .as_ref()
        .and_then(Url::path_segments)
        .into_iter()
        .flatten()
        .collect();
    if let ["secrets", name, returned] = segments.as_slice()
        && secret.eq_ignore_ascii_case(name)
        && id(returned).is_ok()
        && version.is_none_or(|version| version.eq_ignore_ascii_case(returned))
    {
        return string(&data["value"], "secret_reference");
    }
    Err(error(
        "secret_reference",
        "Azure Key Vault returned a different secret or version",
    ))
}

#[cfg(test)]
#[test]
fn azure_requires_a_matching_vault_name_and_pinned_version() {
    let vault = origin("https://fixture.vault.azure.net", "Azure").expect("fixture");
    let data = serde_json::json!({"id":"https://fixture.vault.azure.net/secrets/api-token/abcdef","value":"fixture"});
    assert_eq!(
        exact_value(&data, &vault, "API-TOKEN", None).expect("fixture"),
        "fixture"
    );
    assert!(exact_value(&data, &vault, "api-token", Some("another")).is_err());
    assert!(exact_value(&data, &vault, "other", None).is_err());
    let other = origin("https://other.vault.azure.net", "Azure").expect("fixture");
    assert!(exact_value(&data, &other, "api-token", None).is_err());
}
