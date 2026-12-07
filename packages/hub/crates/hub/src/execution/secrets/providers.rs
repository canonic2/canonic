//! Compiled secret-provider plugins. Each adapter owns its host-grant settings and resolution.

mod aws;
mod azure;
mod bitwarden;
mod cli;
mod conjur;
mod doppler;
mod google;
mod infisical;
mod keeper;
mod keychain;
mod one_password;
mod vault;

use crate::features::{
    configuration::secrets::identifier,
    plugins::catalog::{Plugin, Registry},
};
use crate::workspaces::model::{Error, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};
use url::Url;
use zeroize::Zeroizing;

pub(super) const VALUE_LIMIT: usize = 64 * 1024;
pub(super) const BIND_ERROR_PREFIX: &str = "invalid provider settings";
const RESPONSE_LIMIT: usize = 1024 * 1024;

trait Resolver: Send + Sync {
    fn resolve(&self, deadline: Instant) -> Result<String>;
}

/// A new provider supplies typed settings and a resolver, and registers its stable ID.
trait Settings: Resolver + DeserializeOwned + Serialize + 'static {
    const ID: &'static str;
    const AUTHENTICATION: &'static [&'static str];
}

pub(crate) struct Adapter {
    id: &'static str,
    authentication: &'static [&'static str],
    bind: fn(Map<String, Value>) -> std::result::Result<Provider, String>,
}

impl Plugin for Adapter {
    fn id(&self) -> &'static str {
        self.id
    }
}

impl Adapter {
    const fn for_provider<T: Settings>() -> Self {
        Self {
            id: T::ID,
            authentication: T::AUTHENTICATION,
            bind: bind::<T>,
        }
    }

    pub(crate) fn inspect(&self) -> Value {
        json!({"plugin":self.id(),"kind":"secret_provider","adapter_version":self.revision(),
            "state":"available","selection":"host_grant",
            "capabilities":{"resolve":true,"authentication":self.authentication}})
    }
}

pub(crate) static ADAPTERS: &[&Adapter] = &[
    &Adapter::for_provider::<keychain::Keychain>(),
    &Adapter::for_provider::<one_password::Connect>(),
    &Adapter::for_provider::<doppler::Doppler>(),
    &Adapter::for_provider::<vault::Vault>(),
    &Adapter::for_provider::<aws::Aws>(),
    &Adapter::for_provider::<azure::Azure>(),
    &Adapter::for_provider::<google::Google>(),
    &Adapter::for_provider::<bitwarden::Bitwarden>(),
    &Adapter::for_provider::<infisical::Infisical>(),
    &Adapter::for_provider::<keeper::Keeper>(),
    &Adapter::for_provider::<conjur::Conjur>(),
];

pub(crate) fn adapter(id: &str) -> Option<&'static Adapter> {
    Registry(ADAPTERS).get(id)
}

pub(super) struct Provider {
    id: &'static str,
    binding: Value,
    resolver: Box<dyn Resolver>,
}

impl Provider {
    pub(super) fn source(&self) -> Value {
        let mut source = self.binding.clone();
        source
            .as_object_mut()
            .expect("provider binding")
            .shift_remove("auth");
        source
    }

    pub(super) fn name(&self) -> &'static str {
        self.id
    }

    pub(super) fn resolve(&self, deadline: Instant) -> Result<String> {
        self.resolver.resolve(deadline)
    }
}

impl<'de> Deserialize<'de> for Provider {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        use serde::de::Error as _;
        let mut fields = Map::<String, Value>::deserialize(deserializer)?;
        let kind = fields.shift_remove("kind");
        let selected = kind
            .as_ref()
            .and_then(Value::as_str)
            .and_then(adapter)
            .ok_or_else(|| {
                D::Error::custom(format_args!(
                    "{BIND_ERROR_PREFIX}: kind must name a supported provider"
                ))
            })?;
        (selected.bind)(fields).map_err(D::Error::custom)
    }
}

impl Serialize for Provider {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.binding.serialize(serializer)
    }
}

fn bind<T: Settings>(fields: Map<String, Value>) -> std::result::Result<Provider, String> {
    // Serialize the typed binding in its original field order so the existing
    // grant fingerprint remains stable across the registry migration.
    #[derive(Serialize)]
    struct Binding<'a, T> {
        kind: &'static str,
        #[serde(flatten)]
        settings: &'a T,
    }
    let settings: T = serde_path_to_error::deserialize(Value::Object(fields)).map_err(|error| {
        let path = error.path().to_string();
        // JSON's missing-field error names a schema field. Other error text can
        // quote host configuration values, so report only its tracked path.
        let detail = error.inner().to_string();
        let missing = detail
            .strip_prefix("missing field `")
            .and_then(|detail| detail.strip_suffix('`'))
            .and_then(super::diagnostic_field);
        let field = super::diagnostic_field(&path).filter(|path| *path != ".");
        match (field, missing) {
            (Some(field), Some(missing)) => {
                format!("{BIND_ERROR_PREFIX}: missing {field}.{missing}")
            }
            (None, Some(missing)) => format!("{BIND_ERROR_PREFIX}: missing {missing}"),
            (Some(field), None) => format!("{BIND_ERROR_PREFIX}: check {field}"),
            (None, None) => BIND_ERROR_PREFIX.into(),
        }
    })?;
    Ok(Provider {
        id: T::ID,
        binding: serde_json::to_value(Binding {
            kind: T::ID,
            settings: &settings,
        })
        .map_err(|_| BIND_ERROR_PREFIX.to_owned())?,
        resolver: Box::new(settings),
    })
}

pub(super) fn error(code: &str, message: &str) -> Error {
    Error::new(code, message)
}

fn id(name: &str) -> Result<&str> {
    if identifier(name) {
        Ok(name)
    } else {
        Err(error(
            "secret_provider_config",
            "invalid provider identifier",
        ))
    }
}

fn path_segments(path: &str) -> Result<Vec<&str>> {
    if path.len() > 1024 {
        return Err(error(
            "secret_provider_config",
            "provider path exceeds its limit",
        ));
    }
    path.split('/').map(id).collect()
}

fn append_path(url: &mut Url, segments: &[&str]) -> Result<()> {
    url.path_segments_mut()
        .map_err(|()| error("secret_provider_config", "invalid provider origin"))?
        .clear()
        .extend(segments);
    Ok(())
}

fn origin(endpoint: &str, provider: &str) -> Result<Url> {
    Url::parse(endpoint)
        .ok()
        .filter(|url| {
            url.scheme() == "https"
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/"
        })
        .ok_or_else(|| {
            Error::new(
                "secret_provider_config",
                format!("{provider} needs an HTTPS origin with no credentials or path"),
            )
        })
}

fn agent(deadline: Instant) -> Result<ureq::Agent> {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .min(Duration::from_secs(8));
    if remaining.is_zero() {
        return Err(error(
            "secret_provider_timeout",
            "provider resolution exceeded its deadline",
        ));
    }
    Ok(ureq::Agent::config_builder()
        .https_only(true)
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(remaining))
        .tls_config(crate::integrations::tls::ureq().build())
        .build()
        .into())
}

fn get(
    client: &ureq::Agent,
    url: &Url,
    header: &str,
    token: &str,
    namespace: Option<&str>,
) -> Result<Value> {
    let mut request = client
        .get(url.as_str())
        .header(header, token)
        .header("Accept", "application/json");
    if let Some(namespace) = namespace {
        request = request.header("X-Vault-Namespace", namespace);
    }
    response(request.call())
}

fn bearer(client: &ureq::Agent, url: &Url, token: &str) -> Result<Value> {
    let header = Zeroizing::new(format!("Bearer {token}"));
    get(client, url, "Authorization", &header, None)
}

fn post(client: &ureq::Agent, url: &str, namespace: Option<&str>, data: &Value) -> Result<Value> {
    let mut request = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    if let Some(namespace) = namespace {
        request = request.header("X-Vault-Namespace", namespace);
    }
    let body = Zeroizing::new(serde_json::to_vec(data).map_err(|_| {
        error(
            "secret_provider_config",
            "could not encode identity exchange",
        )
    })?);
    response(request.send(body.as_slice()))
}

fn response(
    result: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<Value> {
    parse_json(&response_bytes(result)?)
}

fn response_bytes(
    result: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<Zeroizing<Vec<u8>>> {
    let mut reply = result.map_err(|cause| match cause {
        ureq::Error::Timeout(_) => error(
            "secret_provider_timeout",
            "provider did not respond before the deadline",
        ),
        _ => error(
            "secret_provider_unavailable",
            "provider could not be reached",
        ),
    })?;
    match reply.status().as_u16() {
        200 => {}
        401 => {
            return Err(error(
                "secret_sign_in_required",
                "provider authentication is missing or expired",
            ));
        }
        403 => {
            return Err(error(
                "secret_access_denied",
                "provider denied the requested scope",
            ));
        }
        404 => {
            return Err(error(
                "secret_reference",
                "provider reference was not found",
            ));
        }
        _ => {
            return Err(error(
                "secret_provider_unavailable",
                "provider refused the request",
            ));
        }
    }
    Ok(Zeroizing::new(
        reply
            .body_mut()
            .with_config()
            .limit(RESPONSE_LIMIT as u64)
            .read_to_vec()
            .map_err(|_| {
                error(
                    "secret_provider_unavailable",
                    "provider response could not be read within the input budget",
                )
            })?,
    ))
}

fn parse_json(bytes: &[u8]) -> Result<Value> {
    serde_json::from_slice(bytes).map_err(|_| {
        error(
            "secret_provider_unavailable",
            "provider response was invalid",
        )
    })
}

fn secret_text(value: &[u8]) -> Result<String> {
    let value = std::str::from_utf8(value).ok();
    valid_string(value, "secret_reference")
}

fn string(value: &Value, code: &str) -> Result<String> {
    valid_string(value.as_str(), code)
}

fn valid_string(value: Option<&str>, code: &str) -> Result<String> {
    value
        .filter(|value| value.len() <= VALUE_LIMIT && !value.contains('\0'))
        .map(str::to_owned)
        .ok_or_else(|| {
            error(
                code,
                "provider returned no usable string for the requested input",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_access_and_deadline_errors_withhold_response_bodies() {
        for (status, code) in [
            (401, "secret_sign_in_required"),
            (403, "secret_access_denied"),
        ] {
            let reply = ureq::http::Response::builder()
                .status(status)
                .body(ureq::Body::builder().data("fixture-private-body"))
                .unwrap();
            let error = response_bytes(Ok(reply)).unwrap_err();
            assert_eq!(error.code, code);
            assert!(!error.to_string().contains("fixture-private-body"));
        }
        let error = response_bytes(Err(ureq::Error::Timeout(ureq::Timeout::Global))).unwrap_err();
        assert_eq!(error.code, "secret_provider_timeout");
    }

    #[test]
    fn registered_providers_keep_existing_host_binding_encoding() {
        for (yaml, expected) in [
            (
                "entry: fixture\nkind: keychain",
                r#"{"kind":"keychain","entry":"fixture"}"#,
            ),
            (
                "reference: op://vault/item/field\nkind: '1password'\ntoken_entry: fixture\nendpoint: https://connect.example.com",
                r#"{"kind":"1password","endpoint":"https://connect.example.com","reference":"op://vault/item/field","token_entry":"fixture"}"#,
            ),
            (
                "auth: {assertion_file: /path/to/assertion, identity: ci, kind: workload_identity}\nkey: STRIPE\nconfig: dev\nproject: acme\nkind: doppler",
                r#"{"kind":"doppler","project":"acme","config":"dev","key":"STRIPE","auth":{"kind":"workload_identity","identity":"ci","assertion_file":"/path/to/assertion"}}"#,
            ),
            (
                "auth: {kind: cli_login, executable: /path/to/doppler}\nkey: STRIPE\nconfig: dev\nproject: acme\nkind: doppler",
                r#"{"kind":"doppler","project":"acme","config":"dev","key":"STRIPE","auth":{"kind":"cli_login","executable":"/path/to/doppler"}}"#,
            ),
            (
                "field: token\npath: billing/token\nmount: kv\nauth: {entry: fixture, kind: keychain}\nkind: vault\nendpoint: https://vault.example.com",
                r#"{"kind":"vault","endpoint":"https://vault.example.com","namespace":null,"mount":"kv","path":"billing/token","field":"token","auth":{"kind":"keychain","entry":"fixture"}}"#,
            ),
        ] {
            let binding: Provider = serde_saphyr::from_str(yaml).unwrap();
            assert_eq!(serde_json::to_string(&binding).unwrap(), expected);
        }
    }

    #[test]
    fn unknown_plugins_and_provider_settings_refuse() {
        for yaml in [
            "kind: unknown\nentry: fixture",
            "kind: keychain\nentry: fixture\nendpoint: https://example.com",
            "kind: keychain\nentry: fixture\nentry: duplicate",
            "kind: doppler\nproject: acme\nconfig: dev\nkey: TOKEN\nauth: {kind: keychain}",
        ] {
            assert!(serde_saphyr::from_str::<Provider>(yaml).is_err(), "{yaml}");
        }
    }
}
