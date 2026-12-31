//! Optional configuration from a connected HTTPS origin. The host owns
//! trust, transport, process execution, credentials and private caching.
use super::{Invalid, LIMIT, Layer, Policies, Reference, Source, Value};
use crate::opencode::policy::Action;
use std::{collections::BTreeMap, time::Duration};
use url::Url;

/// Default interval for checking a connected endpoint. Schedule in the host.
pub const REFRESH: Duration = Duration::from_secs(600);
/// Maximum duration for the login command under the endpoint convention.
pub const LOGIN_LIMIT: Duration = Duration::from_secs(600);

fn https(text: &str) -> Result<Url, Invalid> {
    let url = Url::parse(text).map_err(|_| Invalid)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || text.trim() != text
        || text.chars().any(char::is_control)
    {
        return Err(Invalid);
    }
    Ok(url)
}

/// An integration ID, separate from the URL serving its manifest.
#[derive(Clone, Eq, PartialEq)]
pub struct Endpoint(String);

impl Endpoint {
    /// # Errors
    /// Requires an HTTPS origin without a path, credentials, query or fragment.
    pub fn new(origin: &str) -> Result<Self, Invalid> {
        let url = https(origin)?;
        if url.path() != "/" || url.query().is_some() {
            return Err(Invalid);
        }
        Ok(Self(url.origin().ascii_serialization()))
    }
    #[must_use]
    pub fn id(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn manifest_url(&self) -> String {
        format!("{}/.well-known/opencode", self.id())
    }

    /// Parse the transport's bounded response or restore the same private
    /// manifest from a host-authenticated cache keyed by origin and account.
    ///
    /// # Errors
    /// Refuses a failed response, invalid login protocol or remote request.
    pub fn manifest(&self, status: u16, body: &str) -> Result<Manifest, Invalid> {
        self.manifest_with(status, body, |_| Err(Invalid))
    }

    /// Resolve environment placeholders in the remote URL before review.
    /// Provide only approved values for this origin. There is no automatic
    /// access to the process environment or the login credential. Treat
    /// the final URL as private and check it again before transport.
    ///
    /// # Errors
    /// Same as [`Self::manifest`]. Rejects refused references, file reads
    /// and destinations which do not resolve to HTTPS.
    pub fn manifest_with(
        &self,
        status: u16,
        body: &str,
        mut resolve: impl FnMut(&str) -> Result<String, Invalid>,
    ) -> Result<Manifest, Invalid> {
        if status != 200 {
            return Err(Invalid);
        }
        let document = Layer::parse(Source::Origin, body)?.settings;
        let auth = &document["auth"];
        let command: Vec<String> =
            serde_json::from_value(auth["command"].clone()).map_err(|_| Invalid)?;
        let variable = auth["env"].as_str().ok_or(Invalid)?;
        if command.first().is_none_or(|v| v.trim().is_empty())
            || command.iter().any(|arg| arg.contains('\0'))
            || !variable
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            || !variable
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || document
                .get("config")
                .is_some_and(|v| !v.is_object() && !v.is_null())
        {
            return Err(Invalid);
        }
        let remote = document
            .get("remote_config")
            .map(|value| remote(value, &mut resolve))
            .transpose()?;
        Ok(Manifest {
            endpoint: self.clone(),
            command,
            variable: variable.into(),
            local: document
                .get("config")
                .filter(|value| !value.is_null())
                .cloned(),
            remote,
            source: body.to_owned(),
        })
    }
}

/// Private request. Review its final destination and every header before
/// transport. Never forward credentials to an unapproved redirect.
pub struct Request {
    pub url: Url,
    pub headers: BTreeMap<String, String>,
}

fn remote(
    value: &Value,
    resolve: &mut impl FnMut(&str) -> Result<String, Invalid>,
) -> Result<Request, Invalid> {
    let mut address = Value::String(value["url"].as_str().ok_or(Invalid)?.to_owned());
    super::variables::expand(&mut address, false, |reference| match reference {
        Reference::Environment(name) => resolve(name).map(Some),
        Reference::File(_) => Err(Invalid),
    })?;
    let url = https(address.as_str().ok_or(Invalid)?)?;
    let mut headers = BTreeMap::new();
    if let Some(fields) = value.get("headers") {
        for (key, value) in fields.as_object().ok_or(Invalid)? {
            let name = key.to_ascii_lowercase();
            let v = value.as_str().ok_or(Invalid)?;
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                || matches!(
                    name.as_str(),
                    "host" | "connection" | "content-length" | "transfer-encoding"
                )
                || v.chars().any(char::is_control)
                || headers.insert(name, v.to_owned()).is_some()
            {
                return Err(Invalid);
            }
        }
    }
    Ok(Request { url, headers })
}

pub struct Manifest {
    endpoint: Endpoint,
    command: Vec<String>,
    variable: String,
    local: Option<Value>,
    remote: Option<Request>,
    source: String,
}

impl Manifest {
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Original configuration including header templates. Cache privately
    /// under the exact authenticated origin. Contains no substitutions.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Review the login command and destination before acquiring a key.
    /// Use direct argv with closed stdin, no shell or terminal, a reviewed
    /// executable, a private environment and bounded private output.
    ///
    /// # Errors
    /// Rejects blocked integrations and refused proposals.
    pub fn login(
        &self,
        policies: &Policies,
        allow: impl FnOnce(&[String], &str, Option<&Request>) -> bool,
    ) -> Result<&[String], Invalid> {
        if policies.blocked(Action::Connect, self.endpoint.id())
            || !allow(&self.command, &self.variable, self.remote.as_ref())
        {
            return Err(Invalid);
        }
        Ok(&self.command)
    }

    fn layer(
        &self,
        settings: Value,
        credential: &str,
        resolve: &mut impl FnMut(&str) -> Result<String, Invalid>,
    ) -> Result<Layer, Invalid> {
        let layer = Layer {
            source: Source::Origin,
            settings,
            delivery: Some(self.endpoint.id().to_owned()),
        };
        layer.expand(|reference| match reference {
            Reference::Environment(name) if name == self.variable => Ok(Some(credential.into())),
            Reference::Environment(name) => resolve(name).map(Some),
            Reference::File(_) => Err(Invalid),
        })
    }

    fn load(
        &self,
        credential: &str,
        mut resolve: impl FnMut(&str) -> Result<String, Invalid>,
        send: impl FnOnce(Request) -> Result<(u16, String), Invalid>,
    ) -> Result<Vec<Layer>, Invalid> {
        if credential.trim().is_empty()
            || credential.chars().any(char::is_control)
            || credential.len() as u64 > LIMIT
        {
            return Err(Invalid);
        }
        let mut layers = Vec::new();
        if let Some(local) = &self.local {
            layers.push(self.layer(local.clone(), credential, &mut resolve)?);
        }
        if let Some(request) = &self.remote {
            let fields = serde_json::to_value(&request.headers).map_err(|_| Invalid)?;
            let expanded = self.layer(fields, credential, &mut resolve)?;
            let headers: BTreeMap<String, String> =
                serde_json::from_value(expanded.settings).map_err(|_| Invalid)?;
            if headers
                .values()
                .any(|value| value.chars().any(char::is_control))
            {
                return Err(Invalid);
            }
            let (status, body) = send(Request {
                url: request.url.clone(),
                headers,
            })?;
            if status != 200 {
                return Err(Invalid);
            }
            let mut remote = Layer::parse(Source::Origin, &body)?.settings;
            if let Some(inner) = remote.get_mut("config") {
                remote = inner.take();
            }
            layers.push(self.layer(remote, credential, &mut resolve)?);
        }
        super::Settings::resolve(layers.clone())?;
        Ok(layers)
    }
}

/// Extract a login result from a reviewed host process. Bound and time out
/// the process itself independently. Never display its standard output.
///
/// # Errors
/// Rejects nonzero exit, timeout, oversized, empty or multiline output.
pub fn credential(success: bool, elapsed: Duration, stdout: &[u8]) -> Result<&str, Invalid> {
    if !success || elapsed > LOGIN_LIMIT || stdout.len() as u64 > LIMIT {
        return Err(Invalid);
    }
    let token = std::str::from_utf8(stdout).map_err(|_| Invalid)?.trim();
    if token.is_empty() || token.chars().any(char::is_control) {
        return Err(Invalid);
    }
    Ok(token)
}

/// One logged-in identity. Drop on logout and rebuild the combined settings
/// without these layers. Keep the login credential separately in host storage.
pub struct Connected {
    manifest: Manifest,
    layers: Vec<Layer>,
}

impl Connected {
    #[must_use]
    pub const fn new(manifest: Manifest) -> Self {
        Self {
            manifest,
            layers: Vec::new(),
        }
    }

    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Use `None` only for an unavailable manifest. A changed login command
    /// or credential binding requires a new login decision. The transport
    /// must approve every request, including access to its expanded headers.
    /// Reapply the host's schema and content checks before publication.
    ///
    /// # Errors
    /// Preserves the last good settings on failure. Rejects a different
    /// origin, failed transport, invalid settings or host refusal.
    pub fn refresh(
        &mut self,
        manifest: Option<Manifest>,
        credential: &str,
        send: impl FnOnce(Request) -> Result<(u16, String), Invalid>,
        approve: impl FnOnce(&[Layer]) -> bool,
    ) -> Result<(), Invalid> {
        self.refresh_with(manifest, credential, |_| Err(Invalid), send, approve)
    }

    /// As [`Self::refresh`], with explicit resolution of extra environment
    /// references in headers and settings. The login variable always uses
    /// this connection's credential. Replacements are literal.
    ///
    /// # Errors
    /// Also rejects file references, refused substitutions and invalid headers.
    pub fn refresh_with(
        &mut self,
        manifest: Option<Manifest>,
        credential: &str,
        resolve: impl FnMut(&str) -> Result<String, Invalid>,
        send: impl FnOnce(Request) -> Result<(u16, String), Invalid>,
        approve: impl FnOnce(&[Layer]) -> bool,
    ) -> Result<(), Invalid> {
        let next = manifest.as_ref().unwrap_or(&self.manifest);
        if next.endpoint != self.manifest.endpoint
            || next.command != self.manifest.command
            || next.variable != self.manifest.variable
        {
            return Err(Invalid);
        }
        let layers = next.load(credential, resolve, send)?;
        if !approve(&layers) {
            return Err(Invalid);
        }
        if let Some(manifest) = manifest {
            self.manifest = manifest;
        }
        self.layers = layers;
        Ok(())
    }

    /// The current private settings include expanded credential values.
    pub fn layers(&self) -> impl Iterator<Item = Layer> + '_ {
        self.layers.iter().cloned()
    }
}
