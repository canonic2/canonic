//! Provider identity, endpoints and accepted account and model formats.
use serde::{Deserialize, Serialize};

/// A billing and authentication choice. Region is explicit even where the
/// upstream protocols match. Never retry a failed request on another account.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Connection {
    #[default]
    Anthropic,
    Claude,
    Bedrock,
    Foundry,
    Vertex,
    KimiCodeCom,
    KimiCodeAi,
    KimiPlatformCom,
    KimiPlatformAi,
}

/// A provider-controlled HTTPS destination for the Messages protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    pub host: &'static str,
    pub path: &'static str,
    pub auth: Auth,
}

/// How the server's key is sent on the fixed HTTPS connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    ApiKey,
    Bearer,
}

impl Connection {
    /// Built-in billing routes, in stable display order.
    pub const ALL: [Self; 9] = [
        Self::Claude,
        Self::Anthropic,
        Self::Bedrock,
        Self::Foundry,
        Self::Vertex,
        Self::KimiCodeAi,
        Self::KimiCodeCom,
        Self::KimiPlatformAi,
        Self::KimiPlatformCom,
    ];

    /// Stable configuration and reporting name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Claude => "claude",
            Self::Bedrock => "bedrock",
            Self::Foundry => "foundry",
            Self::Vertex => "vertex",
            Self::KimiCodeCom => "kimi-code-com",
            Self::KimiCodeAi => "kimi-code-ai",
            Self::KimiPlatformCom => "kimi-platform-com",
            Self::KimiPlatformAi => "kimi-platform-ai",
        }
    }

    /// Direct Messages API connections. Other connections use [`crate::ClaudeCode`].
    #[must_use]
    pub const fn endpoint(self) -> Option<Endpoint> {
        let (host, path, auth) = match self {
            Self::Anthropic => ("api.anthropic.com", "/v1/messages", Auth::ApiKey),
            Self::KimiCodeCom => ("api.kimi.com", "/coding/v1/messages", Auth::ApiKey),
            Self::KimiCodeAi => ("api.kimi.ai", "/coding/v1/messages", Auth::ApiKey),
            Self::KimiPlatformCom => ("api.moonshot.cn", "/anthropic/v1/messages", Auth::Bearer),
            Self::KimiPlatformAi => ("api.moonshot.ai", "/anthropic/v1/messages", Auth::Bearer),
            Self::Claude | Self::Bedrock | Self::Foundry | Self::Vertex => return None,
        };
        Some(Endpoint { host, path, auth })
    }

    /// Check model syntax and family. Entitlements are decided by the provider.
    #[must_use]
    pub fn accepts_model(self, model: &str) -> bool {
        if model.is_empty()
            || model.len() > 128
            || !model.as_bytes()[0].is_ascii_alphanumeric()
            || !model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._:@".contains(&b))
        {
            return false;
        }
        match self {
            Self::Claude | Self::Anthropic => model.starts_with("claude-") && model.len() > 7,
            Self::Bedrock => model.contains("anthropic.claude-"),
            Self::Foundry => true, // Azure deployment names are chosen by the operator.
            Self::Vertex => model.starts_with("claude-"),
            Self::KimiPlatformAi | Self::KimiPlatformCom => {
                model.starts_with("kimi-") || model.starts_with("moonshot-")
            }
            Self::KimiCodeCom | Self::KimiCodeAi => {
                model.starts_with("kimi-")
                    || model.starts_with('k')
                        && model.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
            }
        }
    }

    /// Check local key format before sending. Only the endpoint can authenticate it.
    #[must_use]
    pub fn accepts_key(self, key: &str) -> bool {
        if !(16..=4096).contains(&key.len()) || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return false;
        }
        match self {
            Self::Anthropic => key.starts_with("sk-ant-api") && key.len() >= 32,
            Self::KimiCodeAi | Self::KimiCodeCom | Self::KimiPlatformAi | Self::KimiPlatformCom => {
                key.starts_with("sk-") && !key.starts_with("sk-ant-")
            }
            _ => false,
        }
    }

    /// Discovery URI relative to the connection's own HTTPS host.
    #[must_use]
    pub const fn models_path(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("/v1/models?limit=128"),
            Self::KimiCodeAi | Self::KimiCodeCom => Some("/coding/v1/models"),
            Self::KimiPlatformAi | Self::KimiPlatformCom => Some("/v1/models"),
            _ => None,
        }
    }
}
