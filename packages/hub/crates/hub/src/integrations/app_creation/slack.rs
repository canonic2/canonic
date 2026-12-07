//! Implements Slack's manifest API and pure manifest construction/verification.

use super::{Created, Plan, Provider, ProviderError, Token};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) struct Slack {
    agent: ureq::Agent,
    endpoint: String,
}

impl Slack {
    pub(super) fn new() -> Self {
        Self {
            agent: Self::agent(true),
            endpoint: "https://slack.com/api/".to_owned(),
        }
    }

    fn agent(https: bool) -> ureq::Agent {
        ureq::Agent::config_builder()
            .https_only(https)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(20)))
            .timeout_connect(Some(Duration::from_secs(5)))
            .tls_config(crate::integrations::tls::ureq().build())
            .build()
            .into()
    }

    fn call(&self, token: &Token, method: &str, body: &Value) -> Result<Value, ProviderError> {
        let body = serde_json::to_vec(body).map_err(|_| ProviderError::InvalidResponse)?;
        let mut response = self
            .agent
            .post(format!("{}{method}", self.endpoint))
            .header("Authorization", format!("Bearer {}", token.0.as_str()))
            .header("Content-Type", "application/json; charset=utf-8")
            .send(body.as_slice())
            .map_err(|_| ProviderError::Uncertain)?;
        if response.status() == 429 {
            let delay = response
                .headers()
                .get("Retry-After")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
                .unwrap_or(60);
            return Err(ProviderError::RateLimited(delay));
        }
        if response.status().is_server_error() {
            return Err(ProviderError::Uncertain);
        }
        if response.status() != 200 {
            return Err(ProviderError::InvalidResponse);
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_vec()
            .map_err(|_| ProviderError::Uncertain)?;
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| ProviderError::InvalidResponse)?;
        if value["ok"] != true {
            let raw = value["error"].as_str().unwrap_or("");
            if matches!(raw, "internal_error" | "fatal_error" | "request_timeout") {
                return Err(ProviderError::Uncertain);
            }
            // Never reflect arbitrary API error strings or response credentials.
            let code = match raw {
                "invalid_auth"
                | "token_expired"
                | "not_authed"
                | "token_revoked"
                | "invalid_manifest"
                | "missing_scope"
                | "access_denied"
                | "not_allowed_token_type"
                | "no_permission"
                | "invalid_app_id"
                | "app_not_found"
                | "not_in_team"
                | "feature_not_enabled"
                | "restricted_action" => raw,
                _ => "provider_rejection",
            }
            .to_owned();
            if method == "apps.manifest.create" && code == "provider_rejection" {
                return Err(ProviderError::Uncertain);
            }
            let fields: Vec<_> = value["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|error| error["pointer"].as_str())
                .filter(|path| safe_pointer(path))
                .take(8)
                .collect();
            return Err(ProviderError::Rejected {
                code,
                fields: if fields.is_empty() {
                    String::new()
                } else {
                    format!(" (fields: {})", fields.join(", "))
                },
            });
        }
        Ok(value)
    }

    #[cfg(test)]
    pub(super) fn fixture(endpoint: String) -> Self {
        Self {
            agent: Self::agent(false),
            endpoint,
        }
    }
}

fn safe_pointer(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 160
        && path.split('/').skip(1).all(|part| {
            matches!(
                part,
                "display_information"
                    | "name"
                    | "description"
                    | "oauth_config"
                    | "redirect_urls"
                    | "scopes"
                    | "user"
                    | "bot"
                    | "pkce_enabled"
                    | "settings"
                    | "is_mcp_enabled"
                    | "socket_mode_enabled"
                    | "token_rotation_enabled"
            ) || (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

impl Provider for Slack {
    fn validate(&mut self, token: &Token, manifest: &Value) -> Result<(), ProviderError> {
        let response = self.call(
            token,
            "apps.manifest.validate",
            &json!({"manifest":manifest.to_string()}),
        )?;
        if response["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty())
        {
            return Err(ProviderError::InvalidResponse);
        }
        Ok(())
    }

    fn create(&mut self, token: &Token, manifest: &Value) -> Result<Created, ProviderError> {
        let value = self.call(
            token,
            "apps.manifest.create",
            &json!({"manifest":manifest.to_string()}),
        )?;
        let app_id = value["app_id"]
            .as_str()
            .filter(|id| identifier(id))
            .ok_or(ProviderError::InvalidResponse)?
            .to_owned();
        let client_id = value["credentials"]["client_id"]
            .as_str()
            .filter(|id| identifier(id))
            .map(str::to_owned);
        Ok(Created { app_id, client_id })
    }

    fn export(&mut self, token: &Token, app_id: &str) -> Result<Value, ProviderError> {
        let value = self.call(token, "apps.manifest.export", &json!({"app_id":app_id}))?;
        value
            .get("manifest")
            .filter(|v| v.is_object())
            .cloned()
            .ok_or(ProviderError::InvalidResponse)
    }

    fn update(
        &mut self,
        token: &Token,
        app_id: &str,
        manifest: &Value,
    ) -> Result<(), ProviderError> {
        self.call(
            token,
            "apps.manifest.update",
            &json!({"app_id":app_id,"manifest":manifest.to_string()}),
        )?;
        Ok(())
    }
}

pub(super) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"._-".contains(&ch))
}

/// Callbacks that common AI agents send with a fixed address, so one app can be
/// authorized from any of them. Sources are in `docs/agents/mcp-oauth-callbacks.md`.
const AGENT_CALLBACKS: [&str; 7] = [
    // Claude Desktop and claude.ai.
    "https://claude.ai/api/mcp/auth_callback",
    "https://claude.com/api/mcp/auth_callback",
    // Cursor desktop, then Cursor web and background agents.
    "http://localhost:8787/callback",
    "https://www.cursor.com/agents/mcp/oauth/callback",
    // VS Code desktop, then vscode.dev.
    "http://127.0.0.1:33418/",
    "https://vscode.dev/redirect",
    // Gemini CLI.
    "http://localhost:7777/oauth/callback",
];

/// Redirect URLs registered for an app. Slack requires an exact host and port
/// and accepts any subpath, so the project port is registered under both
/// loopback hosts: Claude Code sends `localhost`, Codex sends `127.0.0.1` with a
/// generated subpath. Hub's passthrough callback is registered too, so Hub can
/// hold the app's login for every agent.
pub(super) fn redirect_urls(plan: &Plan) -> Vec<String> {
    let mut urls = vec![
        plan.callback_url.clone(),
        format!("http://127.0.0.1:{}/callback", plan.callback_port),
        format!(
            "{}/callback",
            crate::integrations::mcp_auth::passthrough::origin(
                crate::integrations::mcp_config::bridge::PORT
            )
        ),
    ];
    urls.extend(AGENT_CALLBACKS.iter().map(|url| (*url).to_owned()));
    urls
}

pub(super) fn manifest(plan: &Plan) -> Value {
    json!({"display_information":{"name":plan.name,"description":"Project Slack connection for AI tools"},
        "oauth_config":{"redirect_urls":redirect_urls(plan),"scopes":{"user":plan.preset.scopes()},"pkce_enabled":true},
        "settings":{"is_mcp_enabled":true,"socket_mode_enabled":false,"token_rotation_enabled":true}})
}

/// Adds the planned redirect URLs to an exported manifest without dropping
/// URLs registered elsewhere.
pub(super) fn keep_registered_redirects(actual: &Value, manifest: &mut Value) {
    let Some(planned) = manifest["oauth_config"]["redirect_urls"].as_array_mut() else {
        return;
    };
    for url in actual["oauth_config"]["redirect_urls"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if url.is_string() && !planned.contains(url) {
            planned.push(url.clone());
        }
    }
}

pub(super) fn verify(plan: &Plan, actual: &Value) -> bool {
    let expected = manifest(plan);
    [
        "/display_information/name",
        "/oauth_config/pkce_enabled",
        "/settings/is_mcp_enabled",
        "/settings/token_rotation_enabled",
        "/settings/socket_mode_enabled",
    ]
    .iter()
    .all(|path| actual.pointer(path) == expected.pointer(path))
        && same_set(
            &actual["oauth_config"]["scopes"]["user"],
            &expected["oauth_config"]["scopes"]["user"],
        )
        && matches!(
            (strings(&actual["oauth_config"]["redirect_urls"]), strings(&expected["oauth_config"]["redirect_urls"])),
            (Some(actual), Some(expected)) if expected.is_subset(&actual)
        )
        && actual["oauth_config"]["scopes"]["bot"]
            .as_array()
            .is_none_or(Vec::is_empty)
}

fn strings(value: &Value) -> Option<std::collections::BTreeSet<String>> {
    value
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn same_set(a: &Value, b: &Value) -> bool {
    matches!((strings(a), strings(b)), (Some(a), Some(b)) if a == b)
}
