//! `OpenCode` model providers using the Messages protocol. Choose provider IDs,
//! endpoints, model visibility and credential sources in the host application.
#[cfg(feature = "relay")]
pub mod acp;
#[cfg(feature = "opencode-ai")]
pub mod ai;
#[cfg(feature = "relay")]
pub mod claude;
pub mod cli;
#[cfg(feature = "sessions")]
pub mod credentials;
#[cfg(feature = "relay")]
pub mod mcp;
pub mod responses;
#[cfg(feature = "sessions")]
pub mod sdk;
#[cfg(feature = "opencode-search")]
pub mod search;
#[cfg(unix)]
mod update;
#[cfg(feature = "relay")]
use canonic_agent_kit_opencode_client::opencode::browser;
#[cfg(feature = "sessions")]
pub use canonic_agent_kit_opencode_client::opencode::execution;
#[cfg(feature = "relay")]
pub use canonic_agent_kit_opencode_client::opencode::{BrowserDenial, workers};
pub use canonic_agent_kit_opencode_client::opencode::{
    api, approval, attachments, commands, compaction, config, decision, definitions, instructions,
    media, mentions, models, plugins, policy, references, roles, skills, tools, warming,
};
use serde_json::{Value, json};
#[cfg(unix)]
pub use update::Update;

/// Session hint headers in preference order. Treat hints as untrusted aliases.
pub const SESSION_HEADERS: [&str; 3] = [
    "x-opencode-session-id",
    "x-opencode-session",
    "x-session-affinity",
];

/// Global configuration directory from an explicit XDG root or user home.
#[must_use]
pub fn directory(
    xdg: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    xdg.filter(|p| p.is_absolute())
        .map(std::path::Path::to_owned)
        .or_else(|| home.filter(|p| p.is_absolute()).map(|p| p.join(".config")))
        .map(|p| p.join("opencode"))
}

/// Render a standalone profile or stage a command identity in an existing profile.
/// Supply trusted settings only. Credentials are referenced, never resolved here.
pub struct Provider<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub base_url: &'a str,
}

impl Provider<'_> {
    /// Build a standalone profile for a fixed set of model IDs.
    /// The first supplied ID is the default. Returns none for an empty list or invalid context and output limits.
    #[must_use]
    pub fn fixed<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a str>,
        context: u32,
        output: u32,
        key_env: &str,
    ) -> Option<Value> {
        if context <= output || output == 0 {
            return None;
        }
        let mut ids = ids.into_iter().peekable();
        let model = format!("{}/{}", self.id, ids.peek()?);
        let mut models = serde_json::Map::new();
        for id in ids {
            if id.is_empty() {
                return None;
            }
            models.insert(
                id.into(),
                json!({"name":id,"limit":{"context":context,"output":output}}),
            );
        }
        Some(json!({
            "$schema":"https://opencode.ai/config.json",
            "enabled_providers":[self.id],"model":model,"small_model":model,
            "provider":{(self.id):{"npm":"@ai-sdk/anthropic","name":self.name,
                "options":{"baseURL":self.base_url,"apiKey":format!("{{env:{key_env}}}")},
                "models":models}}
        }))
    }

    /// Render the provider entry used with dynamic model discovery.
    #[must_use]
    pub fn discovery_provider(&self) -> Value {
        json!({"name":self.name,"package":"@opencode/ai/providers/anthropic",
            "settings":{"baseURL":self.base_url},"discovery":{"format":"openrouter"}})
    }

    /// Standalone discovery profile restricted to this provider.
    #[must_use]
    pub fn discovery(&self, key_env: &str) -> Value {
        let mut provider = self.discovery_provider();
        provider["settings"]["apiKey"] = format!("{{env:{key_env}}}").into();
        json!({"$schema":"https://opencode.ai/config.json",
        "policies":[{"action":"provider.use","resource":"*","effect":"deny"},
                    {"action":"provider.use","resource":self.id,"effect":"allow"}],
        "providers":{(self.id):provider}})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standalone_profiles_refer_to_the_selected_provider() {
        let p = Provider {
            id: "acme",
            name: "Acme",
            base_url: "https://example.com/v1",
        };
        let fixed = p
            .fixed(["main", "alternate"], 4096, 512, "ACME_TOKEN")
            .unwrap();
        assert_eq!(fixed["model"], "acme/main");
        assert_eq!(
            fixed["provider"]["acme"]["options"]["apiKey"],
            "{env:ACME_TOKEN}"
        );
        assert_eq!(
            p.discovery("ACME_TOKEN")["providers"]["acme"]["discovery"]["format"],
            "openrouter"
        );
    }
}
