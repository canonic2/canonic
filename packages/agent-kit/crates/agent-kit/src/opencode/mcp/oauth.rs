//! Optional browser OAuth for a reviewed remote MCP endpoint. The host
//! discovers and authenticates metadata, chooses the listener and presents
//! consent. Never log requests, callbacks, registrations or responses.
mod discovery;
mod grant;
mod registration;
pub use discovery::{Candidates, Challenge, Discovery, DocumentKind};
pub use grant::account::{Account, Presentation, Renewal, ScopeRetry};
pub use grant::{Attempt, Grant, Post, Response};
pub use registration::{Client, Document, Method, Registered};

use super::{Endpoint, Plan};
use crate::opencode::browser::usable;
use serde_json::Value;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("MCP browser sign-in is disabled")]
    Disabled,
    #[error("invalid MCP OAuth configuration")]
    Settings,
    #[error("invalid provider or unsupported OAuth metadata")]
    Provider,
    #[error("invalid MCP client registration")]
    Registration,
    #[error("MCP login callback rejected")]
    Callback,
    #[error("could not start a private login")]
    Entropy,
    #[error("MCP token request rejected")]
    Rejected,
    #[error("MCP exchange uncertain, sign in again")]
    Unknown,
}

fn address(s: &str) -> Result<Url, Error> {
    let url = Url::parse(s).map_err(|_| Error::Provider)?;
    if !usable(s)
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || loopback(&url))
    {
        return Err(Error::Provider);
    }
    Ok(url)
}

fn loopback(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

fn field<'a>(value: &'a Value, key: &str) -> Result<Option<&'a str>, Error> {
    value
        .get(key)
        .map(|v| v.as_str().filter(|s| usable(s)).ok_or(Error::Settings))
        .transpose()
}

fn scopes(scope: Option<&str>) -> Result<&str, Error> {
    let Some(text) = scope else { return Ok("") };
    if text.split(' ').any(|item| {
        item.is_empty()
            || item
                .bytes()
                .any(|b| !b.is_ascii_graphic() || b == b'"' || b == b'\\')
    }) {
        return Err(Error::Settings);
    }
    Ok(text)
}

pub struct Provider<'a> {
    plan: &'a Plan,
    principal: &'a str,
    name: &'a str,
    oauth: &'a Value,
    resource: &'a str,
    audience: Option<&'a str>,
    issuer: String,
    metadata: &'a Value,
    authorize: Url,
    token: Url,
    scope: String,
    callback: Option<Url>,
    port: Option<u16>,
}

impl Plan {
    /// A configured discovery override. Review and fetch it through a
    /// trusted transport before constructing a provider.
    ///
    /// # Errors
    /// Refuses non-remote plans, disabled OAuth and insecure addresses.
    pub fn metadata_override(&self) -> Result<Option<Url>, Error> {
        let (_, oauth) = self.remote_login()?;
        field(oauth, "auth_server_metadata_url")?
            .map(address)
            .transpose()
    }

    fn remote_login(&self) -> Result<(&str, &Value), Error> {
        let Endpoint::Remote { url, oauth, .. } = &self.endpoint else {
            return Err(Error::Disabled);
        };
        if !self.current() || oauth == false || self.disabled {
            return Err(Error::Disabled);
        }
        Ok((url, oauth))
    }

    /// Bind an approved issuer and its authenticated discovery document to
    /// this exact resource. Supply only a scope from the same resource's
    /// challenge, as parsed by the host's HTTP stack.
    ///
    /// # Errors
    /// Rejects issuer drift, missing S256 support, invalid callbacks and
    /// unsupported client authentication methods.
    pub fn provider<'a>(
        &'a self,
        principal: &'a str,
        issuer: &str,
        metadata: &'a Value,
        challenge_scope: Option<&str>,
    ) -> Result<Provider<'a>, Error> {
        let (resource, oauth) = self.remote_login()?;
        if !usable(principal) {
            return Err(Error::Settings);
        }
        address(resource)?;
        if address(issuer)?.query().is_some()
            || metadata["issuer"] != issuer
            || metadata.get("response_types_supported").is_some_and(|v| {
                !v.as_array()
                    .is_some_and(|items| items.iter().any(|item| item == "code"))
            })
            || !metadata["code_challenge_methods_supported"]
                .as_array()
                .is_some_and(|v| v.iter().any(|m| m == "S256"))
        {
            return Err(Error::Provider);
        }
        let endpoint = |key| address(field(metadata, key)?.ok_or(Error::Provider)?);
        let authorize = endpoint("authorization_endpoint")?;
        let token = endpoint("token_endpoint")?;
        if authorize.query_pairs().any(|(key, _)| {
            matches!(
                key.as_ref(),
                "state"
                    | "scope"
                    | "response_type"
                    | "client_id"
                    | "redirect_uri"
                    | "resource"
                    | "code_challenge"
                    | "code_challenge_method"
            )
        }) {
            return Err(Error::Provider);
        }
        let confidential = field(oauth, "client_secret")?.is_some();
        if confidential && field(oauth, "client_id")?.is_none() {
            return Err(Error::Settings);
        }
        let method = if confidential {
            "client_secret_post"
        } else {
            "none"
        };
        if metadata
            .get("token_endpoint_auth_methods_supported")
            .is_some_and(|methods| {
                !methods
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item == method))
            })
        {
            return Err(Error::Provider);
        }
        let callback = field(oauth, "redirect_uri")?.map(address).transpose()?;
        if callback
            .as_ref()
            .is_some_and(|u| !loopback(u) || u.query().is_some() || u.port() == Some(0))
        {
            return Err(Error::Settings);
        }
        let port = oauth
            .get("callback_port")
            .map(|v| {
                v.as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|&p| p > 0)
                    .ok_or(Error::Settings)
            })
            .transpose()?
            .or_else(|| callback.as_ref().and_then(Url::port));
        let scope = scopes(field(oauth, "scope")?.or(challenge_scope))?.to_owned();
        Ok(Provider {
            plan: self,
            principal,
            name: &self.name,
            oauth,
            resource,
            audience: None,
            issuer: issuer.into(),
            metadata,
            authorize,
            token,
            scope,
            callback,
            port,
        })
    }
}
