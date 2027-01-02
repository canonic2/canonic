//! Typed secret references. Only a trusted host may bind a provider or resolve a value.
//! Delegate narrower operations with `canonic-connection-kit-credentials`.

mod akeyless;
mod aws;
mod azure;
mod bitwarden;
mod cli;
mod conjur;
pub mod directory;
mod doppler;
mod google;
mod infisical;
#[cfg(feature = "keepass-db")]
mod kdbx;
mod keeper;
mod keychain;
mod local;
#[cfg(feature = "native")]
pub use keychain::system_password;
mod one_password;
mod pulumi;
pub mod search;
mod vault;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use url::Url;
use zeroize::Zeroizing;

pub const VALUE_LIMIT: usize = 64 * 1024;
pub const BIND_ERROR_PREFIX: &str = "invalid provider settings";
const RESPONSE_LIMIT: usize = 1024 * 1024;

/// Host profile for desktop logins. Supply a private, trusted directory and
/// an application-specific native service name. File-based assertions need a
/// host implementing its own private file policy.
pub struct Profile {
    pub home: PathBuf,
    /// Used only with native storage enabled.
    pub service: String,
}

impl Host for Profile {
    fn home(&self, _: &str) -> Option<PathBuf> {
        Some(self.home.clone())
    }

    #[cfg(feature = "native")]
    fn keychain(&self, entry: &str) -> Result<Zeroizing<String>> {
        system_password(&self.service, entry)
    }
}

/// Stable, payload-free failure for dispatch and host diagnostics.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

impl Error {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Local resources selected by the trusted host. Missing capabilities fail closed.
pub trait Host: Send + Sync {
    /// # Errors
    /// Return a safe failure for a locked or absent credential.
    fn keychain(&self, _entry: &str) -> Result<Zeroizing<String>> {
        Err(error(
            "secret_sign_in_required",
            "no credential store configured",
        ))
    }

    /// Supply an absolute trusted account directory for vendor sign-in state.
    fn home(&self, _provider: &str) -> Option<PathBuf> {
        None
    }

    /// Read only a bounded, owner-private regular file, refusing symlinks.
    fn private_file(&self, _path: &Path, _limit: usize) -> Option<Zeroizing<Vec<u8>>> {
        None
    }
}

fn home(host: &dyn Host, provider: &str) -> Result<PathBuf> {
    host.home(provider)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            error(
                "secret_provider_config",
                "configure a trusted vendor profile directory",
            )
        })
}

fn diagnostic_field(path: &str) -> Option<&str> {
    (path.len() <= 160
        && path.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'[' | b']' | b'?')
        }))
    .then_some(path)
}

fn read_assertion(host: &dyn Host, path: &Path) -> Result<Zeroizing<String>> {
    private_token(
        host,
        path,
        "provision the configured private CI workload assertion file",
    )
}

fn private_token(host: &dyn Host, path: &Path, message: &str) -> Result<Zeroizing<String>> {
    let error = || Error::new("secret_sign_in_required", message);
    if !path.is_absolute() {
        return Err(error());
    }
    let bytes = host.private_file(path, VALUE_LIMIT).ok_or_else(error)?;
    let value = std::str::from_utf8(&bytes).map_err(|_| error())?.trim();
    if value.is_empty() || value.contains(char::is_whitespace) {
        return Err(error());
    }
    Ok(Zeroizing::new(value.into()))
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && value.as_bytes()[0].is_ascii_alphanumeric()
}

fn check_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(error(
            "secret_provider_timeout",
            "secret resolution exceeded its deadline",
        ));
    }
    Ok(())
}

trait Resolver: Send + Sync {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String>;
}

/// A new provider supplies typed settings and a resolver, and registers its stable ID.
trait Settings: Resolver + DeserializeOwned + Serialize + 'static {
    const ID: &'static str;
    const AUTHENTICATION: &'static [&'static str];
}

pub struct Adapter {
    id: &'static str,
    authentication: &'static [&'static str],
    bind: fn(Map<String, Value>) -> std::result::Result<Provider, String>,
}

impl Adapter {
    #[must_use]
    pub fn id(&self) -> &'static str {
        self.id
    }

    const fn for_provider<T: Settings>() -> Self {
        Self {
            id: T::ID,
            authentication: T::AUTHENTICATION,
            bind: bind::<T>,
        }
    }

    #[must_use]
    pub fn authentication(&self) -> &'static [&'static str] {
        self.authentication
    }
}

pub static ADAPTERS: &[&Adapter] = &[
    &Adapter::for_provider::<keychain::Keychain>(),
    &Adapter::for_provider::<one_password::Connect>(),
    &Adapter::for_provider::<doppler::Doppler>(),
    &Adapter::for_provider::<vault::Vault>(),
    &Adapter::for_provider::<aws::Aws>(),
    &Adapter::for_provider::<azure::Azure>(),
    &Adapter::for_provider::<google::Google>(),
    &Adapter::for_provider::<bitwarden::Bitwarden>(),
    &Adapter::for_provider::<bitwarden::VaultApi>(),
    &Adapter::for_provider::<infisical::Infisical>(),
    &Adapter::for_provider::<keeper::Keeper>(),
    &Adapter::for_provider::<conjur::Conjur>(),
    &Adapter::for_provider::<vault::OpenBao>(),
    &Adapter::for_provider::<vault::Totp>(),
    &Adapter::for_provider::<local::BitwardenOtp>(),
    &Adapter::for_provider::<akeyless::Akeyless>(),
    &Adapter::for_provider::<local::OnePassword>(),
    &Adapter::for_provider::<local::Bitwarden>(),
    &Adapter::for_provider::<local::LastPass>(),
    &Adapter::for_provider::<local::Dashlane>(),
    &Adapter::for_provider::<local::ProtonPass>(),
    &Adapter::for_provider::<local::NordPass>(),
    &Adapter::for_provider::<local::KeePass>(),
    &Adapter::for_provider::<local::Sops>(),
    &Adapter::for_provider::<local::Pulumi>(),
    &Adapter::for_provider::<pulumi::Esc>(),
    #[cfg(feature = "aws-api")]
    &Adapter::for_provider::<aws::Api>(),
    #[cfg(feature = "keepass-db")]
    &Adapter::for_provider::<kdbx::Reader>(),
    #[cfg(feature = "keeper-sdk")]
    &Adapter::for_provider::<keeper::Sdk>(),
];

#[must_use]
pub fn adapter(id: &str) -> Option<&'static Adapter> {
    ADAPTERS.iter().copied().find(|a| a.id == id)
}

/// A host-approved binding. It contains private source metadata and no resolved value.
pub struct Provider {
    id: &'static str,
    binding: Value,
    resolver: Box<dyn Resolver>,
}

impl Provider {
    #[must_use]
    pub fn source(&self) -> Value {
        let mut source = self.binding.clone();
        if let Some(map) = source.as_object_mut() {
            map.retain(|key, _| key != "auth");
        }
        source
    }

    #[must_use]
    pub fn name(&self) -> &'static str {
        self.id
    }

    /// Resolve one reference on a blocking worker after host authorization.
    /// # Errors
    /// Invalid references, missing credentials, denial, timeout or unavailable provider.
    pub fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<Zeroizing<String>> {
        check_deadline(deadline)?;
        let value = Zeroizing::new(self.resolver.resolve(host, deadline)?);
        check_deadline(deadline)?;
        if value.len() > VALUE_LIMIT || value.contains('\0') {
            return Err(error(
                "secret_input_limit",
                "invalid secret size or content",
            ));
        }
        Ok(value)
    }
}

impl<'de> Deserialize<'de> for Provider {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        use serde::de::Error as _;
        let mut fields = Map::<String, Value>::deserialize(deserializer)?;
        let kind = fields.remove("kind");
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
            .and_then(diagnostic_field);
        let field = diagnostic_field(&path).filter(|path| *path != ".");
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

fn error(code: &'static str, message: &str) -> Error {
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
        .tls_config(canonic_connection_kit_oauth::tls())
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

fn otp(value: &str) -> Result<String> {
    if (6..=8).contains(&value.len()) && value.bytes().all(|c| c.is_ascii_digit()) {
        Ok(value.to_owned())
    } else {
        Err(error(
            "secret_reference",
            "expected a current numeric one-time code",
        ))
    }
}

fn secret_text(value: &[u8]) -> Result<String> {
    let value = std::str::from_utf8(value).ok();
    valid_string(value, "secret_reference")
}

fn string(value: &Value, code: &'static str) -> Result<String> {
    valid_string(value.as_str(), code)
}

fn valid_string(value: Option<&str>, code: &'static str) -> Result<String> {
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
    fn private_files_require_a_single_token() {
        struct File(&'static [u8]);
        impl Host for File {
            fn private_file(&self, path: &Path, _: usize) -> Option<Zeroizing<Vec<u8>>> {
                assert!(path.is_absolute());
                Some(Zeroizing::new(self.0.to_vec()))
            }
        }
        let path = std::env::temp_dir().join("assertion");
        assert!(read_assertion(&File(b"abc"), Path::new("relative")).is_err());
        assert!(read_assertion(&File(b"two tokens"), &path).is_err());
        assert_eq!(
            read_assertion(&File(b"abc\n"), &path)
                .expect("token")
                .as_str(),
            "abc"
        );
    }

    #[test]
    fn provider_access_and_deadline_errors_withhold_response_bodies() {
        for (status, code) in [
            (401, "secret_sign_in_required"),
            (403, "secret_access_denied"),
        ] {
            let reply = ureq::http::Response::builder()
                .status(status)
                .body(ureq::Body::builder().data("fixture-private-body"))
                .expect("fixture");
            let error = response_bytes(Ok(reply)).expect_err("expected refusal");
            assert_eq!(error.code, code);
            assert!(!error.to_string().contains("fixture-private-body"));
        }
        let error = response_bytes(Err(ureq::Error::Timeout(ureq::Timeout::Global)))
            .expect_err("expected refusal");
        assert_eq!(error.code, "secret_provider_timeout");
    }
}
