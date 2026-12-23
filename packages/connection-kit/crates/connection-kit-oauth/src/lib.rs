//! OAuth 2.1 client for MCP servers: discovery, PKCE, dynamic registration,
//! code exchange, refresh and revocation.
//!
//! Every token, code and secret stays in a zeroizing buffer, and no error
//! message carries one: errors name only the OAuth error code or the failure.

mod challenge;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
pub use challenge::parse_challenge;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::Duration;
use zeroize::Zeroizing;

/// Largest metadata or token response read from a server.
const BODY_LIMIT: u64 = 256 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    pub resource_metadata: Option<String>,
    pub scope: Option<String>,
    pub error: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Authorization {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub revocation_endpoint: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discovery {
    pub authorization: Authorization,
    pub registration_endpoint: Option<String>,
    pub userinfo_endpoint: Option<String>,
    pub scopes: Vec<String>,
}
#[derive(Clone, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Client {
    pub client_id: String,
    pub client_secret: Option<Zeroizing<String>>,
    pub redirect_uri: String,
}
#[derive(Clone, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pkce {
    pub verifier: Zeroizing<String>,
    pub challenge: String,
}

/// A token response.
pub struct Tokens {
    pub access_token: Zeroizing<String>,
    pub refresh_token: Option<Zeroizing<String>>,
    pub expires_in: Option<u64>,
    pub scope: Option<String>,
    pub account: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    /// A token exchange may have completed remotely without a usable response.
    /// The presented code or rotating refresh token must never be replayed.
    #[error("token exchange outcome is unknown; authenticate again")]
    OutcomeUnknown,
    /// The grant or client was rejected: the user must log in again.
    #[error("the authorization server rejected the login ({0})")]
    Grant(String),
    /// A network failure, timeout, 5xx or 429: retry later.
    #[error("temporary authorization server failure: {0}")]
    Temporary(String),
    /// Any other error response from the authorization server.
    #[error("authorization server error: {0}")]
    Provider(String),
    /// Metadata could not be discovered or is unusable.
    #[error("authorization discovery failed: {0}")]
    Discovery(String),
}

/// HTTP settings for every authorization request.
pub struct Http {
    agent: ureq::Agent,
    client_name: &'static str,
}

/// TLS settings shared by authorization requests and bound account requests.
#[doc(hidden)]
#[must_use]
pub fn tls() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .unversioned_rustls_crypto_provider(std::sync::Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .build()
}

impl Http {
    /// Reuse the bounded, redirect-disabled transport for host-specific
    /// requests with the same TLS and proxy configuration.
    #[must_use]
    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// An agent that reports HTTP error statuses as responses, follows no
    /// redirects and bounds each whole request by `timeout`.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        Self::with_tls(timeout, "Connection Kit", "connection-kit", tls(), true)
    }

    /// Select the registration name, user agent, TLS roots and proxy policy
    /// while retaining bounded requests and disabled redirects.
    #[must_use]
    pub fn with_tls(
        timeout: Duration,
        client_name: &'static str,
        user_agent: &'static str,
        tls: ureq::tls::TlsConfig,
        use_system_proxy: bool,
    ) -> Self {
        let mut config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(timeout))
            .user_agent(user_agent)
            .tls_config(tls);
        if !use_system_proxy {
            config = config.proxy(None);
        }
        Self {
            agent: config.build().new_agent(),
            client_name,
        }
    }
}

/// A response read in full, within [`BODY_LIMIT`].
struct Reply {
    status: u16,
    body: Zeroizing<Vec<u8>>,
}

impl Reply {
    fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.body).ok()
    }

    /// The OAuth `error` code of an error response, if it has one.
    fn error_code(&self) -> Option<String> {
        self.json()?
            .get("error")?
            .as_str()
            .filter(|code| code.len() <= 128 && code.bytes().all(|b| b.is_ascii_graphic()))
            .map(ToOwned::to_owned)
    }
}

fn transport(error: &ureq::Error) -> OAuthError {
    // ureq's messages name the failure (timeout, refused, DNS); they carry
    // no request body, so no token or code appears in them.
    OAuthError::Temporary(error.to_string())
}

fn read(response: ureq::http::Response<ureq::Body>) -> Result<Reply, OAuthError> {
    let status = response.status().as_u16();
    let mut response = response;
    let body = response
        .body_mut()
        .with_config()
        .limit(BODY_LIMIT)
        .read_to_vec()
        .map_err(|error| transport(&error))?;
    Ok(Reply {
        status,
        body: Zeroizing::new(body),
    })
}

fn get_json(http: &Http, url: &str) -> Result<Reply, OAuthError> {
    let response = http
        .agent
        .get(url)
        .header("Accept", "application/json")
        .call()
        .map_err(|error| transport(&error))?;
    read(response)
}

fn post(
    http: &Http,
    url: &str,
    content_type: &str,
    body: &[u8],
    authorization: Option<&str>,
) -> Result<Reply, OAuthError> {
    read(
        send_post(http, url, content_type, body, authorization)
            .map_err(|error| transport(&error))?,
    )
}

fn send_post(
    http: &Http,
    url: &str,
    content_type: &str,
    body: &[u8],
    authorization: Option<&str>,
) -> Result<ureq::http::Response<ureq::Body>, ureq::Error> {
    let mut request = http
        .agent
        .post(url)
        .header("Accept", "application/json")
        .header("Content-Type", content_type);
    if let Some(value) = authorization {
        request = request.header("Authorization", value);
    }
    request.send(body)
}

/// True only when the error establishes that a connection could not be made.
#[doc(hidden)]
#[must_use]
pub fn unavailable(error: &ureq::Error) -> bool {
    matches!(
        error,
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed
    ) || matches!(error, ureq::Error::Io(error) if error.kind() == std::io::ErrorKind::ConnectionRefused)
}

fn token_transport(error: &ureq::Error) -> OAuthError {
    let before_connection = unavailable(error)
        || matches!(
            error,
            ureq::Error::InvalidProxyUrl | ureq::Error::BadUri(_) | ureq::Error::Http(_)
        );
    if before_connection {
        transport(error)
    } else {
        OAuthError::OutcomeUnknown
    }
}

/// Classify a failed token, registration or revocation response.
fn classify(reply: &Reply) -> OAuthError {
    if reply.status >= 500 || reply.status == 429 {
        return OAuthError::Temporary(format!("HTTP {}", reply.status));
    }
    match reply.error_code() {
        Some(code)
            if matches!(
                code.as_str(),
                "invalid_grant" | "invalid_client" | "unauthorized_client"
            ) =>
        {
            OAuthError::Grant(code)
        }
        Some(code) if code == "temporarily_unavailable" => OAuthError::Temporary(code),
        Some(code) => OAuthError::Provider(code),
        None => OAuthError::Provider(format!("HTTP {}", reply.status)),
    }
}

/// Endpoints use https, or plain http only on loopback hosts.
fn secure(raw: &str) -> Result<url::Url, OAuthError> {
    let parsed = url::Url::parse(raw)
        .map_err(|_| OAuthError::Discovery(format!("invalid endpoint {raw}")))?;
    let loopback = parsed.host_str().is_some_and(is_loopback);
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if loopback => Ok(parsed),
        _ => Err(OAuthError::Discovery(format!(
            "endpoint must use https: {raw}"
        ))),
    }
}

/// A URL named by discovered metadata or a challenge. A remote resource's
/// metadata may not name this machine, so a server cannot direct the
/// authorization code, verifier, tokens or client ID to local services.
fn discovered(raw: &str, local: bool) -> Result<url::Url, OAuthError> {
    let parsed = secure(raw)?;
    if !local && names_this_machine(&parsed) {
        return Err(OAuthError::Discovery(format!(
            "a remote server's metadata names a local address: {raw}"
        )));
    }
    Ok(parsed)
}

/// Whether the URL's host is loopback or unspecified (which reaches loopback).
fn names_this_machine(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}

fn origin(url: &url::Url) -> String {
    url.origin().ascii_serialization()
}

/// The URL's path without a trailing slash; empty for the root.
fn trimmed_path(url: &url::Url) -> String {
    url.path().trim_end_matches('/').to_owned()
}

/// Loopback authorities accepted by the OAuth client for local development.
#[must_use]
pub fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

/// Discover the resource's authorization server (RFC 9728, then RFC 8414).
///
/// # Errors
/// Fails if discovery cannot find usable metadata for this resource or
/// an endpoint, response or issuer fails validation.
pub fn discover(
    http: &Http,
    resource: &str,
    challenge: Option<&Challenge>,
) -> Result<Discovery, OAuthError> {
    let resource_url = secure(resource)?;
    let local = names_this_machine(&resource_url);
    let candidates = if let Some(url) = challenge.and_then(|c| c.resource_metadata.as_deref()) {
        vec![discovered(url, local)?.to_string()]
    } else {
        let base = format!(
            "{}/.well-known/oauth-protected-resource",
            origin(&resource_url)
        );
        // RFC 9728 `3.1: the well-known string goes between the host and the
        // resource's path and query, so a query is part of the address.
        let mut specific = format!("{base}{}", trimmed_path(&resource_url));
        if let Some(query) = resource_url.query() {
            specific.push('?');
            specific.push_str(query);
        }
        if specific == base {
            vec![base]
        } else {
            vec![specific, base]
        }
    };
    let metadata = first_document(http, &candidates, "protected resource metadata")?;
    let declared = metadata
        .get("resource")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            OAuthError::Discovery("protected resource metadata lacks resource".into())
        })?;
    if !covers(&secure(declared)?, &resource_url) {
        return Err(OAuthError::Discovery(format!(
            "protected resource metadata describes {declared}, not {resource}"
        )));
    }
    let issuer = metadata
        .get("authorization_servers")
        .and_then(Value::as_array)
        .and_then(|servers| servers.first())
        .and_then(Value::as_str)
        .ok_or_else(|| OAuthError::Discovery("no authorization server is listed".into()))?
        .to_owned();
    let supported = strings(metadata.get("scopes_supported"));
    let server = authorization_server(http, &issuer, local)?;
    let scopes = match challenge.and_then(|c| c.scope.as_deref()) {
        Some(scope) => scope.split_whitespace().map(ToOwned::to_owned).collect(),
        None => supported,
    };
    Ok(Discovery { scopes, ..server })
}

/// Whether metadata declaring `declared` describes `resource` (RFC 9728): the
/// same resource, or the root of its host, which covers every path on it. A
/// host serving several resources cannot answer with another path's metadata.
fn covers(declared: &url::Url, resource: &url::Url) -> bool {
    declared == resource
        || (origin(declared) == origin(resource)
            && declared.path() == "/"
            && declared.query().is_none())
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map_or_default(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect()
    })
}

/// Fetch the first candidate that exists. A 404 tries the next candidate.
fn first_document(http: &Http, candidates: &[String], what: &str) -> Result<Value, OAuthError> {
    for url in candidates {
        let reply = get_json(http, url)?;
        match reply.status {
            200 => {
                return reply
                    .json()
                    .filter(Value::is_object)
                    .ok_or_else(|| OAuthError::Discovery(format!("invalid {what} at {url}")));
            }
            404 | 405 | 410 => {}
            status if status >= 500 || status == 429 => {
                return Err(OAuthError::Temporary(format!("HTTP {status} from {url}")));
            }
            status => {
                return Err(OAuthError::Discovery(format!("HTTP {status} from {url}")));
            }
        }
    }
    Err(OAuthError::Discovery(format!("no {what} found")))
}

fn authorization_server(http: &Http, issuer: &str, local: bool) -> Result<Discovery, OAuthError> {
    let issuer_url = discovered(issuer, local)?;
    let base = origin(&issuer_url);
    let path = trimmed_path(&issuer_url);
    let candidates = if path.is_empty() {
        vec![
            format!("{base}/.well-known/oauth-authorization-server"),
            format!("{base}/.well-known/openid-configuration"),
        ]
    } else {
        vec![
            format!("{base}/.well-known/oauth-authorization-server{path}"),
            format!("{base}/.well-known/openid-configuration{path}"),
            format!(
                "{}/.well-known/openid-configuration",
                issuer.trim_end_matches('/')
            ),
        ]
    };
    let metadata = first_document(http, &candidates, "authorization server metadata")?;
    // RFC 8414 section 3.3: the issuer is required and identical to the one
    // the metadata address was built from.
    if metadata.get("issuer").and_then(Value::as_str) != Some(issuer) {
        return Err(OAuthError::Discovery(format!(
            "authorization server metadata does not name the issuer {issuer}"
        )));
    }
    // MCP authorization: metadata that does not list S256 means no PKCE, for
    // OAuth and OpenID Connect metadata alike.
    if !strings(metadata.get("code_challenge_methods_supported"))
        .iter()
        .any(|method| method == "S256")
    {
        return Err(OAuthError::Discovery(
            "the authorization server does not support PKCE S256".into(),
        ));
    }
    let endpoint = |name: &str| -> Result<Option<String>, OAuthError> {
        metadata
            .get(name)
            .and_then(Value::as_str)
            .map(|url| discovered(url, local).map(|_| url.to_owned()))
            .transpose()
    };
    let required = |name: &str| -> Result<String, OAuthError> {
        endpoint(name)?.ok_or_else(|| OAuthError::Discovery(format!("metadata lacks {name}")))
    };
    Ok(Discovery {
        authorization: Authorization {
            issuer: issuer.to_owned(),
            authorization_endpoint: required("authorization_endpoint")?,
            token_endpoint: required("token_endpoint")?,
            revocation_endpoint: endpoint("revocation_endpoint")?,
        },
        registration_endpoint: endpoint("registration_endpoint")?,
        userinfo_endpoint: endpoint("userinfo_endpoint").ok().flatten(),
        scopes: Vec::new(),
    })
}

/// Register a public client dynamically (RFC 7591).
///
/// # Errors
/// Fails if the endpoint is invalid, registration is refused or the
/// reply cannot identify a usable client.
pub fn register(http: &Http, endpoint: &str, redirect_uri: &str) -> Result<Client, OAuthError> {
    secure(endpoint)?;
    let body = serde_json::json!({
        "client_name": http.client_name,
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let reply = post(
        http,
        endpoint,
        "application/json",
        body.to_string().as_bytes(),
        None,
    )?;
    if !matches!(reply.status, 200 | 201) {
        return Err(classify(&reply));
    }
    let json = reply
        .json()
        .ok_or_else(|| OAuthError::Provider("invalid registration response".into()))?;
    let client_id = json
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| OAuthError::Provider("registration returned no client_id".into()))?
        .to_owned();
    let client_secret = json
        .get("client_secret")
        .and_then(Value::as_str)
        .filter(|secret| !secret.is_empty())
        .map(|secret| Zeroizing::new(secret.to_owned()));
    Ok(Client {
        client_id,
        client_secret,
        redirect_uri: redirect_uri.to_owned(),
    })
}

fn random(bytes: usize) -> Result<Zeroizing<String>, OAuthError> {
    let mut buffer = Zeroizing::new(vec![0u8; bytes]);
    getrandom::fill(&mut buffer)
        .map_err(|_| OAuthError::Temporary("system randomness unavailable".into()))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(buffer.as_slice())))
}

/// The S256 code challenge for a verifier (RFC 7636).
fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

impl Pkce {
    /// # Errors
    /// Fails if the system cannot supply randomness for the verifier.
    pub fn new() -> Result<Self, OAuthError> {
        let verifier = random(32)?;
        let challenge = s256(&verifier);
        Ok(Self {
            verifier,
            challenge,
        })
    }
}

/// A random URL-safe value for the `state` parameter.
///
/// # Errors
/// Fails if the system cannot supply randomness for the state value.
pub fn random_state() -> Result<String, OAuthError> {
    Ok(random(32)?.as_str().to_owned())
}

/// # Errors
/// Rejects an invalid or insecure authorization endpoint.
pub fn authorization_url(
    authorization: &Authorization,
    client: &Client,
    pkce: &Pkce,
    state: &str,
    resource: &str,
    scopes: &[String],
) -> Result<String, OAuthError> {
    let mut url = secure(&authorization.authorization_endpoint)?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &client.client_id)
            .append_pair("redirect_uri", &client.redirect_uri)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state)
            .append_pair("resource", resource);
        if !scopes.is_empty() {
            query.append_pair("scope", &scopes.join(" "));
        }
    }
    Ok(url.into())
}

/// Encode a form body in a zeroizing buffer.
fn form(pairs: &[(&str, &str)]) -> Zeroizing<String> {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        serializer.append_pair(name, value);
    }
    Zeroizing::new(serializer.finish())
}

/// The `client_secret_basic` header (RFC 6749 section 2.3.1), when the client has a secret.
fn basic(client: &Client) -> Option<Zeroizing<String>> {
    let secret = client.client_secret.as_ref()?;
    let encode = |value: &str| -> Zeroizing<String> {
        Zeroizing::new(url::form_urlencoded::byte_serialize(value.as_bytes()).collect())
    };
    let joined = Zeroizing::new(format!(
        "{}:{}",
        encode(&client.client_id).as_str(),
        encode(secret).as_str()
    ));
    Some(Zeroizing::new(format!(
        "Basic {}",
        STANDARD.encode(joined.as_bytes())
    )))
}

fn token_request(
    http: &Http,
    authorization: &Authorization,
    client: &Client,
    pairs: &[(&str, &str)],
) -> Result<Tokens, OAuthError> {
    secure(&authorization.token_endpoint)?;
    let header = basic(client);
    let mut pairs = pairs.to_vec();
    if header.is_none() {
        pairs.push(("client_id", &client.client_id));
    }
    let body = form(&pairs);
    let response = send_post(
        http,
        &authorization.token_endpoint,
        "application/x-www-form-urlencoded",
        body.as_bytes(),
        header.as_deref().map(String::as_str),
    )
    .map_err(|error| token_transport(&error))?;
    let reply = read(response).map_err(|_| OAuthError::OutcomeUnknown)?;
    if reply.status != 200 {
        return Err(classify(&reply));
    }
    parse_tokens(&reply).map_err(|_| OAuthError::OutcomeUnknown)
}

fn parse_tokens(reply: &Reply) -> Result<Tokens, OAuthError> {
    let invalid = || OAuthError::Provider("invalid token response".into());
    let json = Scrub(reply.json().ok_or_else(invalid)?);
    let json = &json.0;
    if let Some(kind) = json.get("token_type").and_then(Value::as_str)
        && !kind.eq_ignore_ascii_case("bearer")
    {
        return Err(OAuthError::Provider(format!(
            "unsupported token type {kind}"
        )));
    }
    let access_token = json
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(invalid)?;
    let refresh_token = json
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty());
    let expires_in = match json.get("expires_in") {
        Some(Value::Number(number)) => number.as_u64(),
        Some(Value::String(text)) => text.parse().ok(),
        _ => None,
    };
    let scope = json
        .get("scope")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok(Tokens {
        access_token: Zeroizing::new(access_token.to_owned()),
        refresh_token: refresh_token.map(|token| Zeroizing::new(token.to_owned())),
        expires_in,
        scope,
        account: account_label(json),
    })
}

/// Display-only identity returned by the provider. Never used for admission,
/// session selection or authorization. Refuse terminal controls, invisible
/// Unicode format controls (including bidi overrides/isolates) and long labels.
fn account_label(json: &Value) -> Option<String> {
    ["name", "preferred_username", "email", "sub"]
        .iter()
        .find_map(|key| {
            json.get(key)
                .and_then(Value::as_str)
                .and_then(display_account_label)
                .map(str::to_owned)
        })
}

/// Apply the same display boundary to labels retained by earlier versions.
pub fn display_account_label(label: &str) -> Option<&str> {
    static FORMAT_CONTROLS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[\p{Cf}\p{Zl}\p{Zp}]")
            .expect("static Unicode display-category expression")
    });
    let label = label.trim();
    (!label.is_empty()
        && label.len() <= 256
        && !label.chars().any(char::is_control)
        && !FORMAT_CONTROLS.is_match(label))
    .then_some(label)
}

/// Identity lookup is optional: providers need not supply profile information,
/// and its absence or failure must not prevent an otherwise valid login.
#[must_use]
pub fn account(http: &Http, discovery: &Discovery, tokens: &Tokens) -> Option<String> {
    let profile = || {
        let endpoint = discovery.userinfo_endpoint.as_deref()?;
        let bearer = Zeroizing::new(format!("Bearer {}", tokens.access_token.as_str()));
        let response = http
            .agent
            .get(endpoint)
            .header("Accept", "application/json")
            .header("Authorization", bearer.as_str())
            .call()
            .ok()?;
        let reply = read(response).ok()?;
        if reply.status != 200 {
            return None;
        }
        let json = Scrub(reply.json()?);
        account_label(&json.0)
    };
    tokens.account.clone().or_else(profile)
}

/// A parsed token response whose strings are cleared when it drops.
struct Scrub(Value);

impl Drop for Scrub {
    fn drop(&mut self) {
        zeroize_json(&mut self.0);
    }
}

fn zeroize_json(value: &mut Value) {
    use zeroize::Zeroize;
    match value {
        Value::String(text) => text.zeroize(),
        Value::Array(items) => items.iter_mut().for_each(zeroize_json),
        Value::Object(map) => map.values_mut().for_each(zeroize_json),
        _ => {}
    }
}

/// # Errors
/// Returns a protocol, provider or transport error if the code exchange
/// does not produce a usable token response.
pub fn exchange(
    http: &Http,
    authorization: &Authorization,
    client: &Client,
    code: &str,
    pkce: &Pkce,
    resource: &str,
) -> Result<Tokens, OAuthError> {
    let pairs = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", client.redirect_uri.as_str()),
        ("code_verifier", pkce.verifier.as_str()),
        ("resource", resource),
    ];
    token_request(http, authorization, client, &pairs)
}

/// # Errors
/// Returns a protocol, provider or transport error if the refresh request
/// does not produce a usable token response.
pub fn refresh(
    http: &Http,
    authorization: &Authorization,
    client: &Client,
    refresh_token: &str,
    resource: &str,
) -> Result<Tokens, OAuthError> {
    let pairs = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("resource", resource),
    ];
    token_request(http, authorization, client, &pairs)
}

/// The device flow's bounded display values and private polling credential.
pub struct Device {
    pub code: Zeroizing<String>,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// # Errors
/// Fails if the device endpoint is invalid, refuses the request or returns
/// an unusable device challenge.
pub fn request_device(
    http: &Http,
    endpoint: &str,
    client_id: &str,
    scopes: &str,
    resource: &str,
) -> Result<Device, OAuthError> {
    secure(endpoint)?;
    let body = form(&[
        ("client_id", client_id),
        ("scope", scopes),
        ("resource", resource),
    ]);
    let reply = post(
        http,
        endpoint,
        "application/x-www-form-urlencoded",
        body.as_bytes(),
        None,
    )?;
    if reply.status != 200 {
        return Err(classify(&reply));
    }
    let invalid = || OAuthError::Provider("invalid device authorization response".into());
    let json = Scrub(reply.json().ok_or_else(invalid)?);
    let field = |key: &str| {
        json.0[key]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= 2048)
            .ok_or_else(invalid)
    };
    Ok(Device {
        code: Zeroizing::new(field("device_code")?.to_owned()),
        user_code: field("user_code")?.to_owned(),
        verification_uri: field("verification_uri")?.to_owned(),
        expires_in: json.0["expires_in"]
            .as_u64()
            .filter(|&value| value > 0 && value <= 900)
            .ok_or_else(invalid)?,
        interval: json
            .0
            .get("interval")
            .map_or(Some(5), Value::as_u64)
            .filter(|&value| value > 0 && value <= 60)
            .ok_or_else(invalid)?,
    })
}

pub enum DevicePoll {
    Pending,
    SlowDown,
    Approved(Tokens),
}

/// # Errors
/// Returns provider, protocol or transport failures other than pending,
/// slow-down and known temporary outcomes. An uncertain request may
/// have consumed the device grant.
pub fn poll_device(
    http: &Http,
    authorization: &Authorization,
    client: &Client,
    device: &Device,
) -> Result<DevicePoll, OAuthError> {
    let response = token_request(
        http,
        authorization,
        client,
        &[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", device.code.as_str()),
        ],
    );
    match response {
        Ok(tokens) => Ok(DevicePoll::Approved(tokens)),
        Err(OAuthError::Provider(code)) if code == "authorization_pending" => {
            Ok(DevicePoll::Pending)
        }
        // A known temporary failure leaves the device grant pollable. An
        // unknown outcome may have consumed the grant while issuing tokens.
        Err(OAuthError::Temporary(_)) => Ok(DevicePoll::Pending),
        Err(OAuthError::Provider(code)) if code == "slow_down" => Ok(DevicePoll::SlowDown),
        Err(error) => Err(error),
    }
}

/// Revoke a token where the server supports revocation; without an endpoint
/// this does nothing.
///
/// # Errors
/// Fails if the endpoint is invalid or the revocation request fails.
/// An unsupported token type is treated as complete.
pub fn revoke(
    http: &Http,
    authorization: &Authorization,
    client: &Client,
    token: &str,
    hint: &str,
) -> Result<(), OAuthError> {
    let Some(endpoint) = authorization.revocation_endpoint.as_deref() else {
        return Ok(());
    };
    secure(endpoint)?;
    let header = basic(client);
    let mut pairs = vec![("token", token), ("token_type_hint", hint)];
    if header.is_none() {
        pairs.push(("client_id", &client.client_id));
    }
    let body = form(&pairs);
    let reply = post(
        http,
        endpoint,
        "application/x-www-form-urlencoded",
        body.as_bytes(),
        header.as_deref().map(String::as_str),
    )?;
    if reply.status == 200
        || (reply.status == 400 && reply.error_code().as_deref() == Some("unsupported_token_type"))
    {
        return Ok(());
    }
    Err(classify(&reply))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    #[test]
    fn account_labels_are_optional_bounded_display_text() {
        use serde_json::json;
        assert_eq!(
            account_label(&json!({"name":" Acme Developer ","email":"dev@example.com"})).as_deref(),
            Some("Acme Developer")
        );
        assert_eq!(
            account_label(&json!({"name":"", "preferred_username":"acme"})).as_deref(),
            Some("acme")
        );
        assert_eq!(
            account_label(&json!({"email":"dev@example.com"})).as_deref(),
            Some("dev@example.com")
        );
        assert_eq!(
            account_label(&json!({"name":"ليلى"})).as_deref(),
            Some("ليلى")
        );
        for format in [
            '\u{061c}', '\u{200b}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}',
            '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{feff}',
            '\u{2028}', '\u{2029}',
        ] {
            let name = format!("Acme{format}Developer");
            assert_eq!(account_label(&json!({"name":name})), None);
            assert_eq!(
                account_label(&json!({"name":name,"email":"dev@example.com"})).as_deref(),
                Some("dev@example.com")
            );
        }
        for json in [
            json!({}),
            json!({"name":"\u{1b}[31mspoof"}),
            json!({"name":"x".repeat(257)}),
            json!({"name":42}),
        ] {
            assert_eq!(account_label(&json), None);
        }
    }

    #[test]
    fn userinfo_is_optional_and_does_not_follow_redirects() {
        let stub = stub(vec![
            ("/token", 200, r#"{"access_token":"acme-access"}"#.into()),
            ("/userinfo", 200, r#"{"name":"Acme Profile"}"#.into()),
            ("/denied", 403, "{}".into()),
            ("/redirect", 302, "{}".into()),
        ]);
        let tokens = refresh(
            &http(),
            &authorization(&stub.url),
            &public_client(),
            "refresh",
            "resource",
        )
        .unwrap();
        let mut discovery = Discovery {
            authorization: authorization(&stub.url),
            registration_endpoint: None,
            userinfo_endpoint: None,
            scopes: vec![],
        };
        assert_eq!(account(&http(), &discovery, &tokens), None);
        discovery.userinfo_endpoint = Some(format!("{}/userinfo", stub.url));
        assert_eq!(
            account(&http(), &discovery, &tokens).as_deref(),
            Some("Acme Profile")
        );
        for path in ["denied", "redirect"] {
            discovery.userinfo_endpoint = Some(format!("{}/{path}", stub.url));
            assert_eq!(account(&http(), &discovery, &tokens), None);
        }
        let requests = stub.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            4,
            "a redirect caused an extra profile request"
        );
        assert!(
            requests[1]
                .1
                .to_ascii_lowercase()
                .contains("authorization: bearer acme-access")
        );
    }

    /// A canned-response HTTP stub: each path maps to (status, body). Requests
    /// are recorded as (request line, body).
    struct Stub {
        url: String,
        requests: Arc<Mutex<Vec<(String, String, String)>>>,
    }

    fn stub(routes: Vec<(&'static str, u16, String)>) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        serve(listener, url, routes)
    }

    fn serve(listener: TcpListener, url: String, routes: Vec<(&'static str, u16, String)>) -> Stub {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut data = Vec::new();
                let mut buffer = [0u8; 4096];
                let (head, body) = loop {
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    if read == 0 {
                        break (String::from_utf8_lossy(&data).into_owned(), String::new());
                    }
                    data.extend_from_slice(&buffer[..read]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&data[..end]).into_owned();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        while data.len() < end + 4 + length {
                            let read = stream.read(&mut buffer).unwrap_or(0);
                            if read == 0 {
                                break;
                            }
                            data.extend_from_slice(&buffer[..read]);
                        }
                        let body = String::from_utf8_lossy(&data[end + 4..]).into_owned();
                        break (head, body);
                    }
                };
                let line = head.lines().next().unwrap_or_default().to_owned();
                let path = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let path_only = path.split('?').next().unwrap_or_default().to_owned();
                recorded.lock().unwrap().push((line, head.clone(), body));
                let (status, reply) = routes
                    .iter()
                    .find(|(route, _, _)| *route == path_only)
                    .map_or((404, String::new()), |(_, status, body)| {
                        (*status, body.clone())
                    });
                let location = if status == 302 {
                    "Location: /userinfo\r\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 {status} X\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Stub { url, requests }
    }

    fn http() -> Http {
        Http::new(Duration::from_secs(5))
    }

    fn authorization(base: &str) -> Authorization {
        Authorization {
            issuer: base.to_owned(),
            authorization_endpoint: format!("{base}/authorize"),
            token_endpoint: format!("{base}/token"),
            revocation_endpoint: Some(format!("{base}/revoke")),
        }
    }

    fn public_client() -> Client {
        Client {
            client_id: "1234.5678".into(),
            client_secret: None,
            redirect_uri: "http://localhost:3118/callback".into(),
        }
    }

    #[test]
    fn device_authorization_defaults_an_omitted_poll_interval() {
        let grant = serde_json::json!({
            "device_code": "acme-device", "user_code": "ABCD-EFGH",
            "verification_uri": "https://controller.example.com/device", "expires_in": 60
        });
        let mut explicit = grant.clone();
        explicit["interval"] = serde_json::json!(8);
        let mut invalid = grant.clone();
        invalid["interval"] = Value::Null;
        let stub = stub(vec![
            ("/default", 200, grant.to_string()),
            ("/explicit", 200, explicit.to_string()),
            ("/invalid", 200, invalid.to_string()),
        ]);
        let request = |path| {
            request_device(
                &http(),
                &format!("{}{path}", stub.url),
                "acme",
                "read",
                "acme",
            )
        };
        assert_eq!(request("/default").unwrap().interval, 5);
        assert_eq!(request("/explicit").unwrap().interval, 8);
        assert!(matches!(request("/invalid"), Err(OAuthError::Provider(_))));
    }

    #[test]
    fn device_polling_retries_known_temporary_responses_and_stops_at_expiry() {
        let stub = stub(vec![
            (
                "/pending",
                400,
                r#"{"error":"authorization_pending"}"#.into(),
            ),
            ("/slow", 400, r#"{"error":"slow_down"}"#.into()),
            ("/expired", 400, r#"{"error":"expired_token"}"#.into()),
            ("/busy", 429, "{}".into()),
            ("/unavailable", 503, "{}".into()),
            (
                "/temporary",
                400,
                r#"{"error":"temporarily_unavailable"}"#.into(),
            ),
            ("/malformed", 200, "{}".into()),
        ]);
        let device = Device {
            code: Zeroizing::new("acme-device".into()),
            user_code: "ABCD-EFGH".into(),
            verification_uri: "https://controller.example.com/device".into(),
            expires_in: 60,
            interval: 5,
        };
        let poll = |path| {
            let mut authorization = authorization(&stub.url);
            authorization.token_endpoint = format!("{}{path}", stub.url);
            poll_device(&http(), &authorization, &public_client(), &device)
        };
        for path in ["/pending", "/busy", "/unavailable", "/temporary"] {
            assert!(matches!(poll(path), Ok(DevicePoll::Pending)), "{path}");
        }
        assert!(matches!(poll("/slow"), Ok(DevicePoll::SlowDown)));
        assert!(
            matches!(poll("/expired"), Err(OAuthError::Provider(code)) if code == "expired_token")
        );
        assert!(matches!(
            poll("/malformed"),
            Err(OAuthError::OutcomeUnknown)
        ));
    }

    #[test]
    fn challenges_parse_quoted_and_token_values_across_schemes() {
        let header = r#"Basic realm="acme", Bearer error="insufficient_scope", scope="read write", resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource""#;
        assert_eq!(
            parse_challenge(header),
            Challenge {
                resource_metadata: Some(
                    "https://mcp.example.com/.well-known/oauth-protected-resource".into()
                ),
                scope: Some("read write".into()),
                error: Some("insufficient_scope".into()),
            }
        );
        let lower = parse_challenge("bearer error=invalid_token, realm=acme");
        assert_eq!(lower.error.as_deref(), Some("invalid_token"));
        let other = parse_challenge(r#"Basic scope="ignored""#);
        assert_eq!(other, Challenge::default());
        let escaped = parse_challenge(r#"Bearer scope="a\"b""#);
        assert_eq!(escaped.scope.as_deref(), Some("a\"b"));
    }

    #[test]
    fn pkce_uses_s256_and_url_safe_verifiers() {
        // Computed independently: base64url(sha256(verifier)) without padding.
        assert_eq!(
            s256("dBjftJeZ4CVP-mB92K1uhbF0eozpOXOrjXPhyfHyO2t8"),
            "rWxUGVNQhW5Q2_fxs7qfF_EvfcFxyfgZvA_hxmcnWgk"
        );
        let pkce = Pkce::new().unwrap();
        assert_eq!(pkce.verifier.len(), 43);
        assert!(
            pkce.verifier
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_eq!(pkce.challenge, s256(&pkce.verifier));
        assert_ne!(random_state().unwrap(), random_state().unwrap());
    }

    #[test]
    fn authorization_urls_carry_pkce_resource_and_scopes() {
        let pkce = Pkce::new().unwrap();
        let url = authorization_url(
            &authorization("https://auth.example.com"),
            &public_client(),
            &pkce,
            "acme-state",
            "https://mcp.example.com/mcp",
            &["read".into(), "write".into()],
        )
        .unwrap();
        let parsed = url::Url::parse(&url).unwrap();
        let pairs: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(pairs["response_type"], "code");
        assert_eq!(pairs["client_id"], "1234.5678");
        assert_eq!(pairs["redirect_uri"], "http://localhost:3118/callback");
        assert_eq!(pairs["code_challenge"], pkce.challenge);
        assert_eq!(pairs["code_challenge_method"], "S256");
        assert_eq!(pairs["state"], "acme-state");
        assert_eq!(pairs["resource"], "https://mcp.example.com/mcp");
        assert_eq!(pairs["scope"], "read write");
        let without = authorization_url(
            &authorization("https://auth.example.com"),
            &public_client(),
            &pkce,
            "s",
            "https://mcp.example.com/mcp",
            &[],
        )
        .unwrap();
        assert!(!without.contains("scope="));
    }

    #[test]
    fn token_errors_are_classified_without_secrets() {
        let stub = stub(vec![
            ("/grant", 400, r#"{"error":"invalid_grant"}"#.into()),
            ("/client", 401, r#"{"error":"invalid_client"}"#.into()),
            ("/busy", 503, String::new()),
            ("/limited", 429, String::new()),
            ("/scope", 400, r#"{"error":"invalid_scope"}"#.into()),
            ("/plain", 403, "nope".into()),
        ]);
        let classify_at = |path: &str| {
            let mut endpoints = authorization(&stub.url);
            endpoints.token_endpoint = format!("{}{path}", stub.url);
            refresh(
                &http(),
                &endpoints,
                &public_client(),
                "acme-secret-refresh",
                "https://mcp.example.com/mcp",
            )
            .err()
            .unwrap()
        };
        assert!(
            matches!(classify_at("/grant"), OAuthError::Grant(code) if code == "invalid_grant")
        );
        assert!(matches!(classify_at("/client"), OAuthError::Grant(_)));
        assert!(matches!(classify_at("/busy"), OAuthError::Temporary(_)));
        assert!(matches!(classify_at("/limited"), OAuthError::Temporary(_)));
        let provider = classify_at("/scope");
        assert!(matches!(&provider, OAuthError::Provider(code) if code == "invalid_scope"));
        assert!(matches!(classify_at("/plain"), OAuthError::Provider(_)));
        assert!(!provider.to_string().contains("acme-secret"));
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let mut endpoints = authorization(&stub.url);
        endpoints.token_endpoint = format!("http://127.0.0.1:{port}/token");
        let refused = refresh(
            &http(),
            &endpoints,
            &public_client(),
            "acme-secret-refresh",
            "r",
        )
        .err()
        .unwrap();
        assert!(matches!(refused, OAuthError::Temporary(_)));
        assert!(!refused.to_string().contains("acme-secret"));
    }

    #[test]
    fn exchange_sends_pkce_and_parses_tokens_and_secret_clients_use_basic() {
        let stub = stub(vec![(
            "/token",
            200,
            r#"{"access_token":"acme-access","refresh_token":"acme-refresh","expires_in":"3600","token_type":"Bearer","scope":"read"}"#.into(),
        )]);
        let pkce = Pkce::new().unwrap();
        let tokens = exchange(
            &http(),
            &authorization(&stub.url),
            &public_client(),
            "acme-code",
            &pkce,
            "https://mcp.example.com/mcp",
        )
        .unwrap();
        assert_eq!(tokens.access_token.as_str(), "acme-access");
        assert_eq!(
            tokens.refresh_token.as_deref().map(String::as_str),
            Some("acme-refresh")
        );
        assert_eq!(tokens.expires_in, Some(3600));
        assert_eq!(tokens.scope.as_deref(), Some("read"));
        let secret = Client {
            client_secret: Some(Zeroizing::new("s3cr:et".into())),
            ..public_client()
        };
        refresh(
            &http(),
            &authorization(&stub.url),
            &secret,
            "acme-refresh",
            "https://mcp.example.com/mcp",
        )
        .unwrap();
        let requests = stub.requests.lock().unwrap();
        let (_, _, body) = &requests[0];
        let pairs: std::collections::HashMap<_, _> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        assert_eq!(pairs["grant_type"], "authorization_code");
        assert_eq!(pairs["code_verifier"], pkce.verifier.as_str());
        assert_eq!(pairs["client_id"], "1234.5678");
        assert_eq!(pairs["resource"], "https://mcp.example.com/mcp");
        let (_, head, body) = &requests[1];
        assert!(!body.contains("client_id"));
        let expected = format!("Basic {}", STANDARD.encode("1234.5678:s3cr%3Aet"));
        assert!(
            head.lines()
                .any(|line| line.eq_ignore_ascii_case(&format!("authorization: {expected}"))),
            "{head}"
        );
    }

    #[test]
    fn non_bearer_tokens_are_refused() {
        let stub = stub(vec![(
            "/token",
            200,
            r#"{"access_token":"a","token_type":"mac"}"#.into(),
        )]);
        let error = refresh(
            &http(),
            &authorization(&stub.url),
            &public_client(),
            "r",
            "x",
        )
        .err()
        .unwrap();
        // A successful token exchange already happened. Its unusable result
        // does not authorize replay of the presented rotating token.
        assert!(matches!(error, OAuthError::OutcomeUnknown));
    }

    #[test]
    fn discovery_falls_back_to_the_root_document_and_uses_the_challenge_scope() {
        // The path-specific resource document is missing; the root one exists.
        let server = discovery_stub();
        let discovery = discover(&http(), &format!("{}/mcp", server.url), None).unwrap();
        assert_eq!(discovery.authorization.issuer, server.url);
        assert_eq!(
            discovery.authorization.token_endpoint,
            format!("{}/token", server.url)
        );
        assert_eq!(
            discovery.registration_endpoint,
            Some(format!("{}/register", server.url))
        );
        assert_eq!(discovery.scopes, ["read", "write"]);
        let requests: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|(line, _, _)| line.clone())
            .collect();
        assert!(requests[0].contains("/.well-known/oauth-protected-resource/mcp"));
        assert!(requests[1].contains("/.well-known/oauth-protected-resource "));
        let challenge = Challenge {
            scope: Some("admin".into()),
            ..Challenge::default()
        };
        let scoped = discover(&http(), &format!("{}/mcp", server.url), Some(&challenge)).unwrap();
        assert_eq!(scoped.scopes, ["admin"]);
    }

    /// Serves resource metadata at the root and authorization server metadata,
    /// both naming the stub's own address.
    fn discovery_stub() -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let resource = serde_json::json!({
            "resource": format!("{url}/mcp"),
            "authorization_servers": [url],
            "scopes_supported": ["read", "write"],
        })
        .to_string();
        let server = serde_json::json!({
            "issuer": url,
            "authorization_endpoint": format!("{url}/authorize"),
            "token_endpoint": format!("{url}/token"),
            "registration_endpoint": format!("{url}/register"),
            "code_challenge_methods_supported": ["S256"],
        })
        .to_string();
        serve(
            listener,
            url,
            vec![
                ("/.well-known/oauth-protected-resource", 200, resource),
                ("/.well-known/oauth-authorization-server", 200, server),
            ],
        )
    }

    /// Discover `<stub>/mcp` from root resource metadata and authorization
    /// server metadata that `change` alters from valid documents.
    fn discover_altered(
        change: impl Fn(&str, &mut Value, &mut Value),
    ) -> Result<Discovery, OAuthError> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let mut resource = serde_json::json!({
            "resource": format!("{url}/mcp"),
            "authorization_servers": [url],
        });
        let mut server = serde_json::json!({
            "issuer": url,
            "authorization_endpoint": format!("{url}/authorize"),
            "token_endpoint": format!("{url}/token"),
            "code_challenge_methods_supported": ["S256"],
        });
        change(&url, &mut resource, &mut server);
        let stub = serve(
            listener,
            url,
            vec![
                (
                    "/.well-known/oauth-protected-resource",
                    200,
                    resource.to_string(),
                ),
                (
                    "/.well-known/oauth-authorization-server",
                    200,
                    server.to_string(),
                ),
            ],
        );
        discover(&http(), &format!("{}/mcp", stub.url), None)
    }

    #[test]
    fn discovery_refuses_metadata_the_mcp_and_oauth_rules_reject() {
        assert!(matches!(
            discover(&http(), "http://mcp.example.com/mcp", None),
            Err(OAuthError::Discovery(_))
        ));
        let refused =
            |what: &str, expected: &str, change: &dyn Fn(&str, &mut Value, &mut Value)| {
                match discover_altered(change) {
                    Err(OAuthError::Discovery(message)) => {
                        assert!(message.contains(expected), "{what}: {message}");
                    }
                    other => panic!("{what}: {:?}", other.map(|_| ())),
                }
            };
        refused("S256 not listed", "S256", &|_, _, server| {
            server["code_challenge_methods_supported"] = serde_json::json!(["plain"]);
        });
        refused("PKCE methods absent", "S256", &|_, _, server| {
            server
                .as_object_mut()
                .unwrap()
                .remove("code_challenge_methods_supported");
        });
        refused("issuer absent", "issuer", &|_, _, server| {
            server.as_object_mut().unwrap().remove("issuer");
        });
        refused("issuer differs by a slash", "issuer", &|url, _, server| {
            server["issuer"] = serde_json::json!(format!("{url}/"));
        });
        refused("resource absent", "lacks resource", &|_, resource, _| {
            resource.as_object_mut().unwrap().remove("resource");
        });
        refused(
            "another path's resource",
            "describes",
            &|url, resource, _| {
                resource["resource"] = serde_json::json!(format!("{url}/other"));
            },
        );
        refused("plain http issuer", "https", &|_, resource, _| {
            resource["authorization_servers"] = serde_json::json!(["http://auth.example.com"]);
        });
        // The root of the host covers every path on it.
        assert!(
            discover_altered(|url, resource, _| {
                resource["resource"] = serde_json::json!(url);
            })
            .is_ok()
        );
        assert!(discover_altered(|_, _, _| {}).is_ok());
        let ignored_profile = discover_altered(|_, _, server| {
            server["userinfo_endpoint"] = serde_json::json!("http://auth.example.com/profile");
        })
        .unwrap();
        assert!(ignored_profile.userinfo_endpoint.is_none());
    }

    #[test]
    fn a_remote_server_cannot_point_discovery_at_this_machine() {
        // A full discovery stub on loopback: followed, it would yield loopback
        // authorize, token and registration endpoints.
        let local = discovery_stub();
        let challenge = Challenge {
            resource_metadata: Some(format!(
                "{}/.well-known/oauth-protected-resource",
                local.url
            )),
            ..Challenge::default()
        };
        assert!(matches!(
            discover(&http(), "https://mcp.example.com/mcp", Some(&challenge)),
            Err(OAuthError::Discovery(message)) if message.contains("local address")
        ));
        assert!(local.requests.lock().unwrap().is_empty());
        for address in [
            "http://127.0.0.1:9/token",
            "https://127.0.0.1/token",
            "https://127.0.0.2/token",
            "https://localhost/token",
            "https://Auth.LOCALHOST./token",
            "https://[::1]/token",
            "https://[::ffff:127.0.0.1]/token",
            "https://0.0.0.0/token",
        ] {
            assert!(discovered(address, false).is_err(), "{address}");
        }
        assert!(discovered("https://auth.example.com/token", false).is_ok());
        assert!(discovered("http://127.0.0.1:9/token", true).is_ok());
        // A local resource may still use a local authorization server.
        let server = discovery_stub();
        assert!(discover(&http(), &format!("{}/mcp", server.url), None).is_ok());
    }

    #[test]
    fn registration_and_revocation_follow_their_rfcs() {
        let stub = stub(vec![
            (
                "/register",
                201,
                r#"{"client_id":"acme-dynamic","client_secret":"acme-secret"}"#.into(),
            ),
            ("/revoke", 200, String::new()),
            (
                "/revoke-unsupported",
                400,
                r#"{"error":"unsupported_token_type"}"#.into(),
            ),
        ]);
        let client = register(
            &http(),
            &format!("{}/register", stub.url),
            "http://127.0.0.1:4000/callback",
        )
        .unwrap();
        assert_eq!(client.client_id, "acme-dynamic");
        assert_eq!(
            client.client_secret.as_deref().map(String::as_str),
            Some("acme-secret")
        );
        assert_eq!(client.redirect_uri, "http://127.0.0.1:4000/callback");
        revoke(
            &http(),
            &authorization(&stub.url),
            &public_client(),
            "acme-token",
            "refresh_token",
        )
        .unwrap();
        let mut unsupported = authorization(&stub.url);
        unsupported.revocation_endpoint = Some(format!("{}/revoke-unsupported", stub.url));
        revoke(
            &http(),
            &unsupported,
            &public_client(),
            "acme-token",
            "access_token",
        )
        .unwrap();
        let mut none = authorization(&stub.url);
        none.revocation_endpoint = None;
        revoke(
            &http(),
            &none,
            &public_client(),
            "acme-token",
            "access_token",
        )
        .unwrap();
        let requests = stub.requests.lock().unwrap();
        let registration: Value = serde_json::from_str(&requests[0].2).unwrap();
        assert_eq!(registration["token_endpoint_auth_method"], "none");
        assert_eq!(
            registration["redirect_uris"][0],
            "http://127.0.0.1:4000/callback"
        );
        let revocation: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(requests[1].2.as_bytes())
                .into_owned()
                .collect();
        assert_eq!(revocation["token"], "acme-token");
        assert_eq!(revocation["token_type_hint"], "refresh_token");
        assert_eq!(requests.len(), 3);
    }
}
