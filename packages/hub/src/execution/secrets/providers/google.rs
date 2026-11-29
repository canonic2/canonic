//! Reads one version from Google Cloud Secret Manager.

use super::{
    Resolver, Settings, VALUE_LIMIT, agent, append_path, bearer, error, id, keychain, origin,
    secret_text,
};
use crate::workspaces::Result;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, time::Instant};
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Google {
    project_number: String,
    secret: String,
    version: Option<String>,
    auth: Authentication,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Authentication {
    Keychain { entry: String },
    AccessTokenFile { path: PathBuf },
}

impl Settings for Google {
    const ID: &'static str = "google-secret-manager";
    const AUTHENTICATION: &'static [&'static str] =
        &["keychain_access_token", "private_access_token_file"];
}

impl Resolver for Google {
    fn resolve(&self, deadline: Instant) -> Result<String> {
        let project = id(&self.project_number)?;
        if !numeric(project) {
            return Err(error(
                "secret_provider_config",
                "Google Secret Manager requires the project number",
            ));
        }
        let secret = id(&self.secret)?;
        let version = id(self.version.as_deref().unwrap_or("latest"))?;
        let parent = format!("projects/{project}/secrets/{secret}/versions/");
        let mut url = origin(
            "https://secretmanager.googleapis.com",
            "Google Secret Manager",
        )?;
        append_path(
            &mut url,
            &[
                "v1",
                "projects",
                project,
                "secrets",
                secret,
                "versions",
                &format!("{version}:access"),
            ],
        )?;
        let token = match &self.auth {
            Authentication::Keychain { entry } => keychain::token(entry)?,
            Authentication::AccessTokenFile { path } => {
                let failure = || {
                    error(
                        "secret_sign_in_required",
                        "provision the configured private Google OAuth access token file",
                    )
                };
                if !path.is_absolute() {
                    return Err(failure());
                }
                let bytes =
                    super::super::private_bytes(path, VALUE_LIMIT).map_err(|_| failure())?;
                let value = std::str::from_utf8(&bytes).map_err(|_| failure())?.trim();
                if value.is_empty() || value.contains(char::is_whitespace) {
                    return Err(failure());
                }
                Zeroizing::new(value.to_owned())
            }
        };
        let data = bearer(&agent(deadline)?, &url, &token)?;
        exact_value(&data, &parent, version)
    }
}

fn numeric(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn exact_value(data: &Value, parent: &str, selected: &str) -> Result<String> {
    let version = data["name"]
        .as_str()
        .and_then(|name| name.strip_prefix(parent))
        .filter(|version| numeric(version));
    if version.is_none() || (numeric(selected) && version != Some(selected)) {
        return Err(error(
            "secret_reference",
            "Google returned a different secret or version",
        ));
    }
    let encoded = data["payload"]["data"]
        .as_str()
        .filter(|encoded| encoded.len() <= VALUE_LIMIT.div_ceil(3) * 4)
        .ok_or_else(|| {
            error(
                "secret_reference",
                "Google returned no bounded secret payload",
            )
        })?;
    let raw = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .into_iter()
        .find_map(|engine| engine.decode(encoded).ok())
        .ok_or_else(|| {
            error(
                "secret_reference",
                "Google returned an invalid base64 payload",
            )
        })?;
    secret_text(&Zeroizing::new(raw))
}

#[cfg(test)]
#[test]
fn google_rejects_cross_secret_or_version_responses_and_decodes_text() {
    let parent = "projects/123/secrets/api-key/versions/";
    let data = serde_json::json!({"name":format!("{parent}7"),"payload":{"data":STANDARD.encode("fixture\n")}});
    assert_eq!(exact_value(&data, parent, "latest").unwrap(), "fixture\n");
    assert_eq!(exact_value(&data, parent, "7").unwrap(), "fixture\n");
    assert!(exact_value(&data, parent, "8").is_err());
    assert!(exact_value(&data, "projects/234/secrets/api-key/versions/", "latest").is_err());
}
