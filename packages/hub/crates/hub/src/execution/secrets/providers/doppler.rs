//! Resolves a named computed secret in a Doppler project and config.

use super::{Resolver, Settings, agent, bearer, cli, error, id, keychain, origin, post, string};
use crate::workspaces::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};
use zeroize::Zeroizing;

const ORIGIN: &str = "https://api.doppler.com";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Doppler {
    project: String,
    config: String,
    key: String,
    auth: Authentication,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Authentication {
    Keychain {
        entry: String,
    },
    CliLogin {
        executable: PathBuf,
        #[serde(skip_serializing_if = "Option::is_none")]
        scope: Option<PathBuf>,
    },
    WorkloadIdentity {
        identity: String,
        assertion_file: PathBuf,
    },
}

impl Settings for Doppler {
    const ID: &'static str = "doppler";
    const AUTHENTICATION: &'static [&'static str] =
        &["keychain_token", "workload_identity", "cli_login"];
}

impl Resolver for Doppler {
    fn resolve(&self, deadline: Instant) -> Result<String> {
        let mut url = origin(ORIGIN, "doppler")?;
        url.set_path("/v3/configs/config/secret");
        url.query_pairs_mut()
            .append_pair("project", id(&self.project)?)
            .append_pair("config", id(&self.config)?)
            .append_pair("name", id(&self.key)?);
        let token = match &self.auth {
            Authentication::Keychain { entry } => keychain::token(entry)?,
            Authentication::CliLogin { executable, scope } => {
                let home = crate::integrations::mcp_auth::account_home().map_err(|_| {
                    error(
                        "secret_provider_config",
                        "could not locate the host Doppler login",
                    )
                })?;
                login_token(executable, scope.as_deref(), &home, deadline)?
            }
            Authentication::WorkloadIdentity {
                identity,
                assertion_file,
            } => {
                let assertion = super::super::read_assertion(assertion_file)?;
                let client = agent(deadline)?;
                let response = post(
                    &client,
                    "https://api.doppler.com/v3/auth/oidc",
                    None,
                    &json!({"identity":id(identity)?, "token":assertion.as_str()}),
                )?;
                Zeroizing::new(string(&response["token"], "secret_sign_in_required")?)
            }
        };
        let data = bearer(&agent(deadline)?, &url, &token)?;
        secret_value(&data, &self.key)
    }
}

fn login_token(
    executable: &Path,
    scope: Option<&Path>,
    home: &Path,
    deadline: Instant,
) -> Result<Zeroizing<String>> {
    let scope = scope
        .map_or(Some("/"), |scope| {
            scope.to_str().filter(|_| scope.is_absolute())
        })
        .ok_or_else(|| {
            error(
                "secret_provider_config",
                "Doppler login scope must be an absolute UTF-8 path",
            )
        })?;
    let mut data = cli::json(
        executable,
        &[
            "configure",
            "get",
            "token",
            "--json",
            "--no-read-env",
            "--no-check-version",
            "--scope",
            scope,
        ],
        Some(home),
        &[],
        deadline,
    )?;
    if let Some(Value::String(token)) = data.get_mut("token").map(Value::take) {
        let token = Zeroizing::new(token);
        if !token.is_empty()
            && token.len() <= super::VALUE_LIMIT
            && token.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Ok(token);
        }
    }
    Err(error(
        "secret_sign_in_required",
        "sign in with Doppler CLI in the configured scope before running this target",
    ))
}

fn secret_value(data: &Value, key: &str) -> Result<String> {
    if data["name"].as_str() != Some(key) {
        return Err(error(
            "secret_reference",
            "Doppler did not return the exact input",
        ));
    }
    string(&data["value"]["computed"], "secret_reference")
}

#[cfg(test)]
#[test]
fn doppler_delivers_only_the_exact_computed_secret() {
    let data = json!({"name":"TOKEN", "value":{"raw":"${PREFIX}","computed":"fixture"}});
    assert_eq!(secret_value(&data, "TOKEN").unwrap(), "fixture");
    assert_eq!(
        secret_value(&data, "OTHER").unwrap_err().code,
        "secret_reference"
    );
}

#[cfg(all(test, unix))]
#[test]
fn doppler_cli_login_reads_the_selected_host_scope() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let executable = home.join("doppler");
    fs::write(
        &executable,
        r#"#!/bin/sh
set -eu
[ "$PWD" != "$HOME" ]
[ -z "${DOPPLER_TOKEN-}" ]
[ "$*" = "configure get token --json --no-read-env --no-check-version --scope $HOME" ]
if [ -f "$HOME/signed-in" ]; then
    printf '{"token":"fixture-session"}'
else
    printf '{"token":""}'
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let read = || {
        login_token(
            &executable,
            Some(&home),
            &home,
            Instant::now() + Duration::from_secs(2),
        )
    };
    assert_eq!(read().unwrap_err().code, "secret_sign_in_required");
    fs::write(home.join("signed-in"), "").unwrap();
    assert_eq!(read().unwrap().as_str(), "fixture-session");
}
