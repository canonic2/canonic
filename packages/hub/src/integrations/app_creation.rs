//! Owns reviewed provider app provisioning and its resumable lifecycle.

mod preparation;
mod slack;
mod state;
mod workflow;

use crate::integrations::mcp_config::Client;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

pub(crate) use crate::integrations::app_creation::workflow::run;
pub(crate) use preparation::preview;

pub(crate) fn render_preview(args: &Request, details: bool, json: bool) -> Result<()> {
    let report = preview(args, details)?;
    if json || details {
        println!("{}", crate::integrations::mcp_options::json_result(report));
    } else {
        println!("{}", preview_text(&report));
    }
    Ok(())
}

pub(crate) fn preview_text(report: &Value) -> String {
    format!(
        "{}\n{}\n{}",
        preparation::human(report),
        report["next"]["instruction"].as_str().unwrap_or_default(),
        report["next"]["command"].as_str().unwrap_or_default()
    )
}

#[derive(Default)]
pub(crate) struct Request {
    pub(crate) project: Option<std::path::PathBuf>,
    pub(crate) server_key: Option<String>,
    pub(crate) agent: Option<Client>,
    pub(crate) name: Option<String>,
    pub(crate) preset: Option<Preset>,
    pub(crate) claude_bin: Option<std::path::PathBuf>,
    /// Create the app and print its configuration; no project and no writes.
    pub(crate) app_only: bool,
    pub(crate) app_id: Option<String>,
    pub(crate) client_id: Option<String>,
    pub(crate) no_browser: bool,
    /// The `--agent-config` marker, absolute.
    pub(crate) agent_config: Option<std::path::PathBuf>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Preset {
    ReadSearch,
    Collaborate,
}

impl Preset {
    fn argument(self) -> &'static str {
        match self {
            Self::ReadSearch => "read-search",
            Self::Collaborate => "collaborate",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::ReadSearch => {
                "Read and search conversations including private channels and DMs, files, canvases, lists, profiles and membership."
            }
            Self::Collaborate => {
                "Read and search including private channels and DMs. Send and schedule messages, create conversations, react, edit and upload."
            }
        }
    }

    fn scopes(self) -> Vec<&'static str> {
        let mut scopes = vec![
            "canvases:read",
            "channels:history",
            "channels:read",
            "emoji:read",
            "files:read",
            "groups:history",
            "groups:read",
            "im:history",
            "im:read",
            "lists:read",
            "mpim:history",
            "mpim:read",
            "reactions:read",
            "search:read.files",
            "search:read.im",
            "search:read.mpim",
            "search:read.private",
            "search:read.public",
            "search:read.users",
            "users:read",
            "users:read.email",
        ];
        if self == Self::Collaborate {
            scopes.extend([
                "canvases:write",
                "channels:write",
                "chat:write",
                "files:write",
                "groups:write",
                "im:write",
                "lists:write",
                "mpim:write",
                "reactions:write",
            ]);
        }
        scopes
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    name: String,
    key: String,
    preset: Preset,
    clients: Vec<Client>,
    callback_url: String,
    callback_port: u16,
}

impl Plan {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty()
                && self.name.chars().count() <= 35
                && !self.name.chars().any(char::is_control),
            "App name must contain 1–35 characters without control characters"
        );
        Self::validate_key(&self.key)?;
        ensure!(
            self.clients == [Client::Claude],
            "This increment supports Claude app provisioning; Codex callback derivation requires separate acceptance before app creation"
        );
        ensure!(
            self.callback_port > 0
                && self.callback_url == format!("http://localhost:{}/callback", self.callback_port),
            "Callback does not match the supported native client contract"
        );
        Ok(())
    }

    fn validate_key(key: &str) -> Result<()> {
        ensure!(
            !key.is_empty()
                && key.len() <= 80
                && key
                    .bytes()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-'),
            "Server key must contain lowercase letters, digits or hyphens (1–80 characters)"
        );
        Ok(())
    }
}

pub(crate) struct Token(Zeroizing<String>);

impl Token {
    fn parse(mut value: Zeroizing<String>) -> Result<Self> {
        ensure!(
            !value.trim().is_empty() && !value.contains(['\r', '\n', '\0']),
            "Configuration token must be a nonempty single line"
        );
        let end = value.trim_end().len();
        value.truncate(end);
        let start = value.len() - value.trim_start().len();
        value.replace_range(..start, "");
        Ok(Self(value))
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProviderError {
    #[error("Slack rejected the request: {code}{fields}")]
    Rejected { code: String, fields: String },
    #[error("Slack rate limit reached; retry after {0} seconds")]
    RateLimited(u64),
    #[error(
        "Slack request result is uncertain; resume with the existing app ID rather than creating another app"
    )]
    Uncertain,
    #[error("Slack returned an invalid or unsupported response")]
    InvalidResponse,
}

impl ProviderError {
    fn invalid_token(&self) -> bool {
        matches!(self, Self::Rejected {code, ..} if matches!(code.as_str(), "invalid_auth" | "token_expired" | "not_authed" | "token_revoked"))
    }
}

pub(crate) struct Created {
    app_id: String,
    client_id: Option<String>,
}

trait Provider {
    fn validate(&mut self, token: &Token, manifest: &Value) -> Result<(), ProviderError>;
    fn create(&mut self, token: &Token, manifest: &Value) -> Result<Created, ProviderError>;
    fn export(&mut self, token: &Token, app_id: &str) -> Result<Value, ProviderError>;
    fn update(
        &mut self,
        token: &Token,
        app_id: &str,
        manifest: &Value,
    ) -> Result<(), ProviderError>;
}

fn suggested_name(project: &str) -> String {
    let project: String = project
        .chars()
        .filter(|ch| !ch.is_control())
        .take(25)
        .collect();
    format!("{project} Slack MCP")
}

#[cfg(test)]
mod tests;
