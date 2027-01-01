//! Resolves one shared secret using an Infisical Universal Auth identity.

use super::Result;
use super::{
    Resolver, Settings, agent, append_path, bearer, error, id, keychain, origin, path_segments,
    post, string,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Instant;
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Infisical {
    endpoint: String,
    project_id: String,
    environment: String,
    secret_path: String,
    secret: String,
    client_id: String,
    client_secret_entry: String,
}

impl Settings for Infisical {
    const ID: &'static str = "infisical";
    const AUTHENTICATION: &'static [&'static str] = &["infisical_universal_auth"];
}

impl Resolver for Infisical {
    fn resolve(&self, host: &dyn super::Host, deadline: Instant) -> Result<String> {
        let mut url = origin(&self.endpoint, "Infisical")?;
        let mut login = url.clone();
        let secret = id(&self.secret)?;
        let project = id(&self.project_id)?;
        let environment = id(&self.environment)?;
        let folder = self.secret_path.strip_prefix('/').ok_or_else(|| {
            error(
                "secret_provider_config",
                "Infisical secret_path must start with a slash",
            )
        })?;
        if !folder.is_empty() {
            path_segments(folder)?;
        }
        append_path(&mut url, &["api", "v4", "secrets", secret])?;
        url.query_pairs_mut()
            .append_pair("projectId", project)
            .append_pair("environment", environment)
            .append_pair("secretPath", &self.secret_path)
            .append_pair("type", "shared")
            .append_pair("includeImports", "false")
            .append_pair("expandSecretReferences", "false");

        append_path(
            &mut login,
            &["api", "v1", "auth", "universal-auth", "login"],
        )?;
        let client_id = id(&self.client_id)?;
        let client_secret = keychain::token(host, &self.client_secret_entry)?;
        let data = post(
            &agent(deadline)?,
            login.as_str(),
            None,
            &json!({
                "clientId": client_id, "clientSecret": client_secret.as_str()
            }),
        )?;
        let token = Zeroizing::new(string(&data["accessToken"], "secret_sign_in_required")?);
        let data = bearer(&agent(deadline)?, &url, &token)?;
        exact_value(&data, project, environment, &self.secret_path, secret)
    }
}

fn exact_value(
    data: &Value,
    project: &str,
    environment: &str,
    path: &str,
    secret: &str,
) -> Result<String> {
    let raw = &data["secret"];
    if raw["secretKey"].as_str() != Some(secret)
        || raw["workspace"].as_str() != Some(project)
        || raw["environment"].as_str() != Some(environment)
        || raw["secretPath"].as_str() != Some(path)
        || raw["type"].as_str() != Some("shared")
        || raw["secretValueHidden"] == true
        || raw["secretValue"].as_str() == Some("<hidden-by-infisical>")
    {
        return Err(error(
            "secret_reference",
            "Infisical returned a different or unreadable shared secret",
        ));
    }
    string(&raw["secretValue"], "secret_reference")
}

#[cfg(test)]
#[test]
fn infisical_requires_the_exact_project_environment_folder_and_key() {
    let mut data = json!({"secret":{"workspace":"project","environment":"dev","secretPath":"/billing","type":"shared","secretKey":"TOKEN","secretValue":"fixture"}});
    assert_eq!(
        exact_value(&data, "project", "dev", "/billing", "TOKEN").expect("fixture"),
        "fixture"
    );
    assert!(exact_value(&data, "another", "dev", "/billing", "TOKEN").is_err());
    assert!(exact_value(&data, "project", "prod", "/billing", "TOKEN").is_err());
    assert!(exact_value(&data, "project", "dev", "/", "TOKEN").is_err());
    assert!(exact_value(&data, "project", "dev", "/billing", "OTHER").is_err());
    data["secret"]["secretValueHidden"] = json!(true);
    assert!(exact_value(&data, "project", "dev", "/billing", "TOKEN").is_err());
}
