//! Reads a single AWS Secrets Manager ARN with an explicit AWS CLI profile.

use super::{Resolver, Settings, cli, error, id, string};
use crate::integrations::mcp_auth::{Home, Overrides};
use crate::workspaces::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, time::Instant};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Aws {
    executable: PathBuf,
    profile: String,
    region: String,
    secret_arn: String,
    json_key: Option<String>,
}

impl Settings for Aws {
    const ID: &'static str = "aws-secrets-manager";
    const AUTHENTICATION: &'static [&'static str] = &["aws_cli_profile"];
}

impl Resolver for Aws {
    fn resolve(&self, deadline: Instant) -> Result<String> {
        arn(&self.secret_arn, id(&self.region)?)?;
        let profile = id(&self.profile)?;
        let home = Home::locate(&Overrides::from_environment()).map_err(|_| {
            error(
                "secret_provider_config",
                "could not resolve the host AWS profile directory",
            )
        })?;
        let data = cli::json(
            &self.executable,
            &[
                "secretsmanager",
                "get-secret-value",
                "--secret-id",
                &self.secret_arn,
                "--region",
                &self.region,
                "--profile",
                profile,
                "--output",
                "json",
                "--no-cli-pager",
                "--no-cli-auto-prompt",
            ],
            home.dir().parent(),
            &[
                ("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS", "true"),
                ("AWS_EC2_METADATA_DISABLED", "true"),
            ],
            deadline,
        )?;
        exact_value(&data, &self.secret_arn, self.json_key.as_deref())
    }
}

fn arn(value: &str, region: &str) -> Result<()> {
    let parts: Vec<_> = value.split(':').collect();
    if let [
        "arn",
        partition,
        "secretsmanager",
        selected,
        account,
        "secret",
        name,
    ] = parts.as_slice()
        && id(partition).is_ok()
        && *selected == region
        && account.len() == 12
        && account.bytes().all(|byte| byte.is_ascii_digit())
        && !name.is_empty()
        && name.len() <= 512
        && name.rsplit_once('-').is_some_and(|(name, suffix)| {
            !name.is_empty()
                && suffix.len() == 6
                && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/_+=.@-".contains(&byte))
    {
        return Ok(());
    }
    Err(error(
        "secret_provider_config",
        "AWS Secrets Manager requires a full ARN in the configured region",
    ))
}

fn exact_value(data: &Value, arn: &str, key: Option<&str>) -> Result<String> {
    if data["ARN"].as_str() != Some(arn) {
        return Err(error(
            "secret_reference",
            "AWS returned a different secret ARN",
        ));
    }
    let value = string(&data["SecretString"], "secret_reference")?;
    let Some(key) = key else {
        return Ok(value);
    };
    let value = zeroize::Zeroizing::new(value);
    let fields: Value = serde_json::from_str(&value)
        .map_err(|_| error("secret_reference", "AWS secret is not a JSON object"))?;
    string(&fields[key], "secret_reference")
}

#[cfg(test)]
#[test]
fn aws_requires_the_exact_arn_and_reads_one_optional_json_key() {
    let requested = "arn:aws:secretsmanager:us-west-2:123456789012:secret:app/demo-123abc";
    assert!(arn(requested, "us-west-2").is_ok());
    assert!(arn(requested, "us-east-1").is_err());
    let data = serde_json::json!({"ARN": requested, "SecretString":"{\"TOKEN\":\"fixture\",\"OTHER\":\"different\"}"});
    assert_eq!(
        exact_value(&data, requested, Some("TOKEN")).unwrap(),
        "fixture"
    );
    assert!(exact_value(&data, "another", None).is_err());
    assert!(exact_value(&data, requested, Some("MISSING")).is_err());
}
