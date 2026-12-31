//! Optional browser sign-in for a caller-approved `LiteLLM` proxy.
//! No ambient credentials, listener, browser launch, storage or HTTP client.
mod grant;
pub use grant::Grant;

use super::{Endpoint, Reply, name, valid};
use crate::{document, opencode::browser, storage::LIMIT};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{num::NonZeroU16, time::Duration};
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid gateway settings or sign-in scope")]
    Settings,
    #[error("unsupported gateway sign-in metadata")]
    Unsupported,
    #[error("private login entropy unavailable")]
    Entropy,
    #[error("invalid gateway callback")]
    Callback,
    #[error("gateway request refused")]
    Refused,
    #[error("sign in to the gateway again")]
    SignInRequired,
    #[error("gateway exchange outcome unknown")]
    Uncertain,
}

/// All request contents are private. Use GET for discovery and team
/// lookup, JSON POST for registration and form POST for the other calls.
pub enum Action<'a> {
    Discover,
    Register(&'a Value),
    Exchange(&'a str),
    Renew(&'a str),
    Revoke(&'a str),
    /// Bearer access token scoped to this team lookup.
    Team(&'a str),
}

/// Authorize each exact destination and method, enforce transport
/// limits, disable redirects and never retry an uncertain exchange.
pub struct Request<'a> {
    pub url: &'a Url,
    pub action: Action<'a>,
    pub timeout: Duration,
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Scope {
    principal: String,
    integration: String,
    root: String,
    resource: String,
    issuer: String,
    token: String,
    revoke: String,
}

pub struct Contract {
    scope: Scope,
    authorization: Url,
    registration: Url,
}

pub struct Attempt<'a> {
    contract: &'a Contract,
    url: Url,
    client: String,
    redirect: String,
    state: String,
    verifier: String,
}

fn address(value: &str) -> Result<Url> {
    let url =
        Endpoint::base(&json!({"settings":{"baseURL":value}})).map_err(|_| Error::Unsupported)?;
    if url.scheme() != "https"
        && !matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
    {
        return Err(Error::Unsupported);
    }
    Ok(url)
}

fn root(url: &Url) -> &str {
    let base = url.as_str().trim_end_matches('/');
    base.strip_suffix("/v1").unwrap_or(base)
}

fn object(reply: &Reply) -> Result<Value> {
    if reply.body.len() as u64 > LIMIT {
        return Err(Error::Uncertain);
    }
    document::parse_json_object(&reply.body).map_err(|_| Error::Uncertain)
}

fn success(reply: &Reply) -> Result<Value> {
    if !(200..=299).contains(&reply.status) {
        return Err(Error::Refused);
    }
    object(reply)
}

const NORMAL: Duration = Duration::from_secs(15);
const SHORT: Duration = Duration::from_secs(5);

impl Contract {
    /// Discover version 1 metadata for an authorized provider and user.
    /// Use the same approved base as the model gateway. Recheck the
    /// binding on restore and whenever settings or principals change.
    ///
    /// # Errors
    /// Refuses untrusted routes, another issuer, missing S256 support
    /// and any endpoint outside the selected origin.
    pub fn discover(
        principal: &str,
        integration: &str,
        base: &str,
        send: impl FnOnce(Request<'_>) -> Result<Reply>,
    ) -> Result<Self> {
        if !valid(principal) || !valid(integration) || integration.contains(['/', '#']) {
            return Err(Error::Settings);
        }
        let base = address(base).map_err(|_| Error::Settings)?;
        let gateway = root(&base);
        let url = address(&format!("{gateway}/.well-known/litellm-cli-auth"))?;
        let reply = send(Request {
            url: &url,
            action: Action::Discover,
            timeout: NORMAL,
        })?;
        let value = success(&reply).map_err(|_| Error::Unsupported)?;
        if value["contract_version"] != 1
            || !value["code_challenge_methods_supported"]
                .as_array()
                .is_some_and(|v| v.iter().any(|m| m == "S256"))
        {
            return Err(Error::Unsupported);
        }
        let endpoint = |key: &str| -> Result<Url> {
            let url = address(name(&value[key]).map_err(|_| Error::Unsupported)?)?;
            if url.origin() != base.origin() {
                return Err(Error::Unsupported);
            }
            Ok(url)
        };
        if root(&endpoint("issuer")?) != gateway {
            return Err(Error::Unsupported);
        }
        endpoint("resource")?;
        Ok(Self {
            scope: Scope {
                principal: principal.to_owned(),
                integration: integration.to_owned(),
                root: gateway.to_owned(),
                resource: name(&value["resource"])
                    .map_err(|_| Error::Unsupported)?
                    .into(),
                issuer: name(&value["issuer"])
                    .map_err(|_| Error::Unsupported)?
                    .into(),
                token: endpoint("token_endpoint")?.into(),
                revoke: endpoint("revocation_endpoint")?.into(),
            },
            authorization: endpoint("authorization_endpoint")?,
            registration: endpoint("registration_endpoint")?,
        })
    }

    /// Register a public client against the host's bound IPv4 loopback
    /// listener. Start a fresh state and S256 attempt. The caller decides
    /// whether to open the returned URL and when to expire the attempt.
    ///
    /// # Errors
    /// Rejects invalid application names, failed registration and missing randomness.
    pub fn begin(
        &self,
        application: &str,
        port: NonZeroU16,
        send: impl FnOnce(Request<'_>) -> Result<Reply>,
    ) -> Result<Attempt<'_>> {
        if !valid(application) {
            return Err(Error::Settings);
        }
        let state = browser::random().ok_or(Error::Entropy)?;
        let verifier = browser::random().ok_or(Error::Entropy)?;
        let redirect = format!("http://127.0.0.1:{port}/callback");
        let body = json!({"client_name":application,"redirect_uris":[redirect],
            "grant_types":["authorization_code","refresh_token"],"response_types":["code"],
            "token_endpoint_auth_method":"none"});
        let reply = send(Request {
            url: &self.registration,
            action: Action::Register(&body),
            timeout: NORMAL,
        })?;
        let registration = success(&reply)?;
        if registration.get("client_secret").is_some() || registration.get("error").is_some() {
            return Err(Error::Refused);
        }
        let client = name(&registration["client_id"]).map_err(|_| Error::Uncertain)?;
        let mut url = self.authorization.clone();
        url.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", client),
            ("redirect_uri", &redirect),
            ("state", &state),
            ("code_challenge", &browser::challenge(&verifier)),
            ("code_challenge_method", "S256"),
            ("resource", &self.scope.resource),
        ]);
        Ok(Attempt {
            contract: self,
            url,
            client: client.into(),
            redirect,
            state,
            verifier,
        })
    }
}

impl Attempt<'_> {
    /// Private authorization URL. Keep it out of logs and error messages.
    #[must_use]
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Consume a callback from the exact listener or a pasted redirect.
    /// Supply Unix milliseconds at dispatch. Never repeat an exchange.
    ///
    /// # Errors
    /// Refuses foreign, ambiguous or denied callbacks before sending.
    pub fn complete(
        self,
        callback: &str,
        now_ms: u64,
        send: impl FnOnce(Request<'_>) -> Result<Reply>,
    ) -> Result<Grant> {
        self.complete_with_denial(callback, now_ms, |_| {}, send)
    }

    /// As [`Self::complete`], with a private handler for a provider
    /// denial bound to this attempt. Treat its contents as untrusted.
    ///
    /// # Errors
    /// Denials return [`Error::Callback`] without an exchange. Foreign or
    /// ambiguous callbacks never reach either handler.
    pub fn complete_with_denial(
        self,
        callback: &str,
        now_ms: u64,
        denied: impl FnOnce(crate::opencode::BrowserDenial<'_>),
        send: impl FnOnce(Request<'_>) -> Result<Reply>,
    ) -> Result<Grant> {
        let code = browser::code(
            callback,
            &self.redirect,
            &self.state,
            &self.contract.scope.issuer,
            false,
            denied,
        )
        .ok_or(Error::Callback)?;
        self.contract.issue(
            &self.client,
            now_ms,
            None,
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", &self.verifier),
                ("redirect_uri", &self.redirect),
            ],
            send,
        )
    }
}
