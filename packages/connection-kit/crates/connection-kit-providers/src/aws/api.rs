//! AWS Signature V4 over the same HTTPS transport as the other cloud readers.
use crate::{Host, Resolver, Result, Settings, agent, error, keychain, response};
use aws_credential_types::Credentials;
use aws_sigv4::{
    http_request::{SignableBody, SignableRequest, SigningParams, sign},
    sign::v4,
};
use serde::{Deserialize, Serialize};
use std::time::{Instant, SystemTime};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Api {
    region: String,
    secret_arn: String,
    json_key: Option<String>,
    credentials_entry: String,
}

impl Settings for Api {
    const ID: &'static str = "aws-secrets-manager-api";
    const AUTHENTICATION: &'static [&'static str] = &["keychain_aws_credentials"];
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AccessKeys {
    access_key_id: String,
    secret_access_key: String,
    session_token: Option<String>,
}

fn authentication() -> crate::Error {
    error(
        "secret_sign_in_required",
        "configure AWS access keys and any required session token",
    )
}

impl Api {
    fn endpoint(&self) -> Result<String> {
        let partition = super::arn(&self.secret_arn, crate::id(&self.region)?)?;
        let region = self.region.as_str();
        let domain = match partition {
            "aws-cn" if region.starts_with("cn-") => "amazonaws.com.cn",
            "aws-us-gov" if region.starts_with("us-gov-") => "amazonaws.com",
            "aws" if !region.starts_with("cn-") && !region.starts_with("us-gov-") => {
                "amazonaws.com"
            }
            _ => {
                return Err(error(
                    "secret_provider_config",
                    "unsupported AWS partition or region",
                ));
            }
        };
        if region.len() > 63
            || !region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(error("secret_provider_config", "invalid AWS region"));
        }
        Ok(format!("https://secretsmanager.{region}.{domain}/"))
    }
}

impl Resolver for Api {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let url = self.endpoint()?;
        let raw = keychain::token(host, &self.credentials_entry)?;
        let session: AccessKeys = serde_json::from_str(&raw).map_err(|_| authentication())?;
        if session.access_key_id.is_empty()
            || session.secret_access_key.is_empty()
            || session.session_token.as_deref().is_some_and(str::is_empty)
        {
            return Err(authentication());
        }
        let identity = Credentials::new(
            session.access_key_id,
            session.secret_access_key,
            session.session_token,
            None,
            "connection-kit",
        )
        .into();
        let params: SigningParams<'_> = v4::SigningParams::builder()
            .identity(&identity)
            .region(&self.region)
            .name("secretsmanager")
            .time(SystemTime::now())
            .settings(aws_sigv4::http_request::SigningSettings::default())
            .build()
            .map_err(|_| authentication())?
            .into();
        let body = serde_json::json!({"SecretId":self.secret_arn}).to_string();
        let headers = [
            ("content-type", "application/x-amz-json-1.1"),
            ("x-amz-target", "secretsmanager.GetSecretValue"),
        ];
        let request = SignableRequest::new(
            "POST",
            url.as_str(),
            headers.into_iter(),
            SignableBody::Bytes(body.as_bytes()),
        )
        .map_err(|_| authentication())?;
        let (signature, _) = sign(request, &params)
            .map_err(|_| authentication())?
            .into_parts();
        let mut request = agent(deadline)?.post(url.as_str());
        for (key, value) in headers.into_iter().chain(signature.headers()) {
            request = request.header(key, value);
        }
        let data = response(request.send(body.as_bytes()))?;
        super::exact_value(&data, &self.secret_arn, self.json_key.as_deref())
    }
}

#[cfg(test)]
#[test]
fn aws_endpoints_are_bound_to_the_arn_partition_and_region() {
    let mut api = Api {
        region: "us-east-1".into(),
        secret_arn: "arn:aws:secretsmanager:us-east-1:123456789012:secret:app-abc123".into(),
        json_key: None,
        credentials_entry: "fixture".into(),
    };
    assert_eq!(
        api.endpoint().expect("endpoint"),
        "https://secretsmanager.us-east-1.amazonaws.com/"
    );
    api.secret_arn = api.secret_arn.replace("arn:aws:", "arn:aws-cn:");
    assert!(api.endpoint().is_err());
    api.region = "us-east-1.other".into();
    api.secret_arn = api
        .secret_arn
        .replace("arn:aws-cn:", "arn:aws:")
        .replace("us-east-1:", "us-east-1.other:");
    assert!(api.endpoint().is_err());
}
