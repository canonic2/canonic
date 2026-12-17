//! The local OAuth authorization server agents log in to: metadata, client
//! registration, authorization, token and revocation endpoints, and Hub's own
//! callback for the remote login an agent's login starts.

use super::{Address, After, Passthrough, Request, form, lock, respond, respond_text};
use crate::integrations::mcp_auth::key::{SessionKey, is_loopback};
use crate::integrations::mcp_auth::sessions::{GrantError, Issued, Remote};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io,
    net::TcpStream,
    sync::Mutex,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

/// How long a local authorization code stays valid.
const CODE_LIFETIME: Duration = Duration::from_mins(10);
/// Remote logins waiting for their browser at once. Each holds the manager;
/// a new login past this bound ends the one that has waited longest.
const PENDING_LIMIT: usize = 16;

/// What an agent's authorization request asked for.
struct AgentRequest {
    client_id: String,
    redirect_uri: String,
    state: Option<String>,
    challenge: String,
}

struct Code {
    key: SessionKey,
    request: AgentRequest,
    issued: Instant,
}

struct Pending {
    remote: Remote,
    request: AgentRequest,
}

/// Codes and remote logins waiting for their next step.
#[derive(Default)]
pub(crate) struct State {
    codes: Mutex<HashMap<String, Code>>,
    pending: Mutex<HashMap<String, Pending>>,
}

impl State {
    /// Drop authorization codes past their lifetime at `now`. Remote logins
    /// have no deadline: they wait until their browser returns, the listener
    /// stops, or `admit` evicts them.
    pub(crate) fn expire(&self, now: Instant) {
        lock(&self.codes).retain(|_, code| code.issued + CODE_LIFETIME > now);
    }

    /// Keep `pending` waiting for its browser, ending the login that has waited
    /// longest when `PENDING_LIMIT` are already waiting.
    fn admit(&self, pending: Pending) {
        let mut waiting = lock(&self.pending);
        if waiting.len() >= PENDING_LIMIT
            && let Some(oldest) = waiting
                .iter()
                .min_by_key(|(_, waiting)| waiting.remote.started)
                .map(|(state, _)| state.clone())
        {
            waiting.remove(&oldest);
        }
        waiting.insert(pending.remote.state.clone(), pending);
    }

    /// Abandon every remote login, releasing its hold: once the listener
    /// stops, no browser can return to finish one.
    pub(crate) fn cancel(&self) {
        lock(&self.pending).clear();
    }

    /// Remote logins waiting for the browser.
    pub(crate) fn waiting(&self) -> usize {
        lock(&self.pending).len()
    }

    /// Keep `remote` waiting as `/authorize` does, for an agent request that
    /// tests never complete.
    #[cfg(test)]
    pub(crate) fn wait(&self, remote: Remote) {
        let request = AgentRequest {
            client_id: "hub-test".into(),
            redirect_uri: "http://127.0.0.1:9/callback".into(),
            state: None,
            challenge: String::new(),
        };
        self.admit(Pending { remote, request });
    }

    /// Whether the login started with `state` is still waiting.
    #[cfg(test)]
    pub(crate) fn is_waiting(&self, state: &str) -> bool {
        lock(&self.pending).contains_key(state)
    }
}

pub(super) fn handle(
    passthrough: &Passthrough,
    request: &Request,
    out: &mut TcpStream,
    peer: &super::peer::Connection,
) -> io::Result<After> {
    let path = request.path();
    let method = request.method.as_str();
    // Codes and tokens go only to this user's processes: loopback TCP is
    // reachable by every account on the host. Metadata is public.
    if !path.starts_with("/.well-known/") && !peer.same_user(out) {
        respond_text(
            out,
            403,
            "Hub serves logins only to its own user's programs",
        )?;
        return Ok(After::Close);
    }
    match (method, path) {
        (
            "GET",
            "/.well-known/oauth-authorization-server" | "/.well-known/openid-configuration",
        ) => json_response(out, 200, &metadata(&passthrough.origin())),
        ("GET", _) if path.starts_with("/.well-known/oauth-protected-resource/") => {
            let tail = &request.target["/.well-known/oauth-protected-resource".len()..];
            match Address::parse(tail) {
                Some(address) => json_response(
                    out,
                    200,
                    &json!({
                        "resource": address.url(passthrough.port()),
                        "authorization_servers": [passthrough.origin()],
                        "bearer_methods_supported": ["header"],
                    }),
                ),
                None => not_found(out),
            }
        }
        ("POST", "/register") => register(request, out),
        ("GET", "/authorize") => authorize(passthrough, request, out),
        ("GET", "/callback") => callback(passthrough, request, out),
        ("POST", "/token") => token(passthrough, request, out),
        ("POST", "/revoke") => {
            if let Some(token) = form(&request.body).get("token")
                && passthrough.sessions().revoke_grant(token).is_err()
            {
                return oauth_error(
                    out,
                    503,
                    "temporarily_unavailable",
                    "The revocation could not be committed",
                );
            }
            respond(out, 200, &[], b"")?;
            Ok(After::KeepAlive)
        }
        _ => not_found(out),
    }
}

fn metadata(origin: &str) -> Value {
    json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/authorize"),
        "token_endpoint": format!("{origin}/token"),
        "registration_endpoint": format!("{origin}/register"),
        "revocation_endpoint": format!("{origin}/revoke"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true,
    })
}

fn json_response(out: &mut TcpStream, status: u16, body: &Value) -> io::Result<After> {
    respond(
        out,
        status,
        &[("Content-Type", "application/json")],
        body.to_string().as_bytes(),
    )?;
    Ok(After::KeepAlive)
}

fn not_found(out: &mut TcpStream) -> io::Result<After> {
    respond_text(out, 404, "Not found")?;
    Ok(After::KeepAlive)
}

fn oauth_error(
    out: &mut TcpStream,
    status: u16,
    error: &str,
    description: &str,
) -> io::Result<After> {
    json_response(
        out,
        status,
        &json!({"error": error, "error_description": description}),
    )
}

/// A loopback `http` redirect address, the only kind native agents use.
fn loopback_redirect(uri: &str) -> bool {
    url::Url::parse(uri).is_ok_and(|url| {
        url.scheme() == "http"
            && url.host_str().is_some_and(is_loopback)
            && url.fragment().is_none()
    })
}

fn register(request: &Request, out: &mut TcpStream) -> io::Result<After> {
    let Ok(metadata) = serde_json::from_slice::<Value>(&request.body) else {
        return oauth_error(out, 400, "invalid_client_metadata", "The body is not JSON");
    };
    let redirects: Vec<String> = metadata["redirect_uris"].as_array().map_or_default(|uris| {
        uris.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    });
    if redirects.is_empty() || !redirects.iter().all(|uri| loopback_redirect(uri)) {
        return oauth_error(
            out,
            400,
            "invalid_redirect_uri",
            "Hub accepts only loopback http redirect addresses",
        );
    }
    let Ok(id) = crate::integrations::mcp_auth::sessions::grants_token() else {
        return oauth_error(
            out,
            503,
            "temporarily_unavailable",
            "No randomness available",
        );
    };
    let mut body = json!({
        "client_id": format!("hub-{}", &id[..16]),
        "client_id_issued_at": crate::integrations::mcp_auth::record::now(),
        "redirect_uris": redirects,
        "token_endpoint_auth_method": "none",
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
    });
    if let Some(name) = metadata["client_name"].as_str() {
        body["client_name"] = json!(name);
    }
    json_response(out, 201, &body)
}

/// Send the browser back to the agent with `params`, plus Hub's issuer.
fn redirect(
    passthrough: &Passthrough,
    out: &mut TcpStream,
    request: &AgentRequest,
    params: &[(&str, &str)],
) -> io::Result<After> {
    let Ok(mut url) = url::Url::parse(&request.redirect_uri) else {
        return page(out, 400, "The agent's redirect address is invalid.");
    };
    {
        let mut query = url.query_pairs_mut();
        for (name, value) in params {
            query.append_pair(name, value);
        }
        if let Some(state) = &request.state {
            query.append_pair("state", state);
        }
        query.append_pair("iss", &passthrough.origin());
    }
    respond(out, 302, &[("Location", url.as_str())], b"")?;
    Ok(After::KeepAlive)
}

fn page(out: &mut TcpStream, status: u16, message: &str) -> io::Result<After> {
    let body = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Box</title><p style=\"font:16px system-ui;margin:3em\">{}</p>",
        html_escape(message)
    );
    respond(
        out,
        status,
        &[("Content-Type", "text/html; charset=utf-8")],
        body.as_bytes(),
    )?;
    Ok(After::KeepAlive)
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn authorize(
    passthrough: &Passthrough,
    request: &Request,
    out: &mut TcpStream,
) -> io::Result<After> {
    let query = request.query();
    let (Some(client_id), Some(redirect_uri)) = (query.get("client_id"), query.get("redirect_uri"))
    else {
        return page(
            out,
            400,
            "The login request has no client or redirect address.",
        );
    };
    if client_id.is_empty() || !loopback_redirect(redirect_uri) {
        return page(
            out,
            400,
            "The login request's redirect address is not a loopback address.",
        );
    }
    let agent = AgentRequest {
        client_id: client_id.clone(),
        redirect_uri: redirect_uri.clone(),
        state: query.get("state").cloned(),
        challenge: query.get("code_challenge").cloned().unwrap_or_default(),
    };
    let fail = |out: &mut TcpStream, error: &str, description: &str| {
        redirect(
            passthrough,
            out,
            &agent,
            &[("error", error), ("error_description", description)],
        )
    };
    if query.get("response_type").map(String::as_str) != Some("code") {
        return fail(
            out,
            "unsupported_response_type",
            "Only the code flow is supported",
        );
    }
    if agent.challenge.is_empty()
        || query.get("code_challenge_method").map(String::as_str) != Some("S256")
    {
        return fail(out, "invalid_request", "PKCE with S256 is required");
    }
    let address = query
        .get("resource")
        .and_then(|resource| resource.strip_prefix(&passthrough.origin()))
        .and_then(Address::parse);
    let Some(address) = address else {
        return fail(
            out,
            "invalid_target",
            "The resource must be a Hub passthrough address",
        );
    };
    if !agent.client_id.starts_with("hub-") {
        return fail(
            out,
            "unauthorized_client",
            "Hub serves this login with its own client; remove the OAuth client settings from this agent's entry",
        );
    }
    let key = address.key();
    let sessions = passthrough.sessions();
    // An existing login serves this agent at once, without another consent
    // page, unless the server asked for more scopes than it holds.
    let Ok(reusable) = sessions.reusable(&key) else {
        return oauth_error(
            out,
            503,
            "temporarily_unavailable",
            "Credential authority is changing",
        );
    };
    if reusable {
        return issue_code(passthrough, out, key, agent);
    }
    let callback = format!("{}/callback", passthrough.origin());
    match sessions.begin_remote(&key, &callback) {
        Ok(remote) => {
            let url = remote.url.clone();
            passthrough.authorization().admit(Pending {
                remote,
                request: agent,
            });
            respond(out, 302, &[("Location", url.as_str())], b"")?;
            Ok(After::KeepAlive)
        }
        Err(error) => fail(out, "server_error", &error),
    }
}

fn issue_code(
    passthrough: &Passthrough,
    out: &mut TcpStream,
    key: SessionKey,
    agent: AgentRequest,
) -> io::Result<After> {
    let Ok(code) = crate::integrations::mcp_auth::sessions::grants_token() else {
        return redirect(
            passthrough,
            out,
            &agent,
            &[
                ("error", "server_error"),
                ("error_description", "No randomness available"),
            ],
        );
    };
    let params_code = code.to_string();
    let redirect_to = AgentRequest {
        client_id: agent.client_id.clone(),
        redirect_uri: agent.redirect_uri.clone(),
        state: agent.state.clone(),
        challenge: String::new(),
    };
    let mut codes = lock(&passthrough.authorization().codes);
    codes.retain(|_, waiting| waiting.issued.elapsed() < CODE_LIFETIME);
    codes.insert(
        code.to_string(),
        Code {
            key,
            request: agent,
            issued: Instant::now(),
        },
    );
    drop(codes);
    redirect(passthrough, out, &redirect_to, &[("code", &params_code)])
}

fn callback(
    passthrough: &Passthrough,
    request: &Request,
    out: &mut TcpStream,
) -> io::Result<After> {
    let query = request.query();
    let Some(pending) = query
        .get("state")
        .and_then(|state| lock(&passthrough.authorization().pending).remove(state))
    else {
        return page(
            out,
            400,
            "This login is unknown, already finished or was replaced by newer logins; start it again from your agent.",
        );
    };
    if let Some(error) = query.get("error") {
        let description = query
            .get("error_description")
            .cloned()
            .unwrap_or_else(|| "The login was not approved".into());
        return redirect(
            passthrough,
            out,
            &pending.request,
            &[
                ("error", error.as_str()),
                ("error_description", &description),
            ],
        );
    }
    let Some(code) = query.get("code") else {
        return page(out, 400, "The login returned no authorization code.");
    };
    match passthrough.sessions().finish_remote(&pending.remote, code) {
        Ok(()) => {
            let key = pending.remote.key.clone();
            issue_code(passthrough, out, key, pending.request)
        }
        Err(error) => redirect(
            passthrough,
            out,
            &pending.request,
            &[("error", "server_error"), ("error_description", &error)],
        ),
    }
}

fn token(passthrough: &Passthrough, request: &Request, out: &mut TcpStream) -> io::Result<After> {
    let params = form(&request.body);
    let client_id = params.get("client_id").cloned().unwrap_or_default();
    let sessions = passthrough.sessions();
    let issued = match params.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let Some(code) = params
                .get("code")
                .and_then(|code| lock(&passthrough.authorization().codes).remove(code))
            else {
                return oauth_error(
                    out,
                    400,
                    "invalid_grant",
                    "Unknown or used authorization code",
                );
            };
            let verifier = params.get("code_verifier").cloned().unwrap_or_default();
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            let valid = code.issued.elapsed() < CODE_LIFETIME
                && code.request.client_id == client_id
                && params.get("redirect_uri") == Some(&code.request.redirect_uri)
                && challenge == code.request.challenge;
            if !valid {
                return oauth_error(
                    out,
                    400,
                    "invalid_grant",
                    "The authorization code does not match",
                );
            }
            sessions.issue(&code.key, &client_id)
        }
        Some("refresh_token") => {
            let Some(refresh) = params.get("refresh_token") else {
                return oauth_error(out, 400, "invalid_request", "No refresh token");
            };
            sessions.refresh_grant(refresh, &client_id)
        }
        _ => {
            return oauth_error(
                out,
                400,
                "unsupported_grant_type",
                "Use a code or a refresh token",
            );
        }
    };
    match issued {
        Ok(issued) => token_response(out, &issued),
        Err(GrantError::InvalidGrant) => oauth_error(
            out,
            400,
            "invalid_grant",
            "This login ended; log in to the server again",
        ),
        Err(GrantError::Unavailable(reason)) => {
            oauth_error(out, 503, "temporarily_unavailable", &reason)
        }
    }
}

fn token_response(out: &mut TcpStream, issued: &Issued) -> io::Result<After> {
    let mut body = json!({
        "access_token": issued.access_token.as_str(),
        "token_type": "Bearer",
        "expires_in": issued.expires_in,
        "refresh_token": issued.refresh_token.as_str(),
    });
    if let Some(scope) = &issued.scope {
        body["scope"] = json!(scope);
    }
    let text = Zeroizing::new(body.to_string());
    respond(
        out,
        200,
        &[("Content-Type", "application/json")],
        text.as_bytes(),
    )?;
    Ok(After::KeepAlive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_http_redirects_are_accepted() {
        assert!(loopback_redirect("http://127.0.0.1:60835/callback"));
        assert!(loopback_redirect("http://localhost:3118/callback"));
        assert!(!loopback_redirect("https://example.com/callback"));
        assert!(!loopback_redirect("http://example.com/callback"));
        assert!(!loopback_redirect("http://127.0.0.1/callback#x"));
    }

    #[test]
    fn metadata_names_the_local_endpoints_and_requires_s256() {
        let metadata = metadata("http://127.0.0.1:4850");
        assert_eq!(metadata["issuer"], "http://127.0.0.1:4850");
        assert_eq!(metadata["token_endpoint"], "http://127.0.0.1:4850/token");
        assert_eq!(
            metadata["code_challenge_methods_supported"],
            json!(["S256"])
        );
    }
}
