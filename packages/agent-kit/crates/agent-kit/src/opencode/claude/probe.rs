//! Validate Claude Code initialization and discover model limits on an
//! application-owned, non-persistent probe session.
use super::Model;
use crate::claude::models;
use semver::Version;
use serde_json::Value;

/// Largest integer that survives a JavaScript SDK round trip.
pub(super) fn window(value: u64) -> bool {
    (1..=9_007_199_254_740_991).contains(&value)
}

/// Failure categories contain neither provider replies nor account details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("Claude Code did not report a compatible version")]
    Version,
    #[error("Claude Code needs a login")]
    Login,
    #[error("invalid Claude Code initialization")]
    Invalid,
}

/// Verified metadata only. No profile settings or credentials are retained.
pub struct Probe {
    pub(super) models: Vec<Model>,
    pub(super) price_source: Option<String>,
    supports_context: bool,
}

fn pricing(account: &Value, custom_endpoint: bool) -> Option<String> {
    if custom_endpoint {
        return None;
    }
    Some(
        match account["apiProvider"].as_str()? {
            "firstParty" if !account["apiKeySource"].is_string() => return None,
            "firstParty" | "anthropicAws" | "anthropicGoogleCloud" | "mantle" => "anthropic",
            "bedrock" => "amazon-bedrock",
            "vertex" => "google-vertex",
            "foundry" => "azure",
            _ => return None,
        }
        .into(),
    )
}

impl Probe {
    /// Read the result of initialization on the bound session. Specify
    /// whether the host or connection overrides the API base URL.
    ///
    /// # Errors
    /// Rejects an incompatible CLI, missing login or malformed model data.
    pub fn read(init: &Value, custom_endpoint: bool) -> Result<Self, Failure> {
        let version = init["claude_code_version"]
            .as_str()
            .filter(|v| v.len() <= 256)
            .and_then(|v| v.split(['-', '+']).next())
            .and_then(|v| Version::parse(v).ok())
            .ok_or(Failure::Version)?;
        if version < Version::new(2, 1, 248) {
            return Err(Failure::Version);
        }
        let account = &init["account"];
        let logged_in = |v: &Value| {
            v.as_str()
                .is_some_and(|s| !s.trim().is_empty() && s != "none")
        };
        if !logged_in(&account["tokenSource"]) && !logged_in(&account["apiKeySource"]) {
            return Err(Failure::Login);
        }
        let data = &init["models"];
        let catalog = models::Catalog::read(data).map_err(|_| Failure::Invalid)?;
        let mut rows = Vec::new();
        for (i, row) in catalog.models().iter().enumerate() {
            if row.value == "default" {
                continue;
            }
            let context_window = data[i]
                .get("contextWindow")
                .map(|v| v.as_u64().filter(|n| window(*n)).ok_or(Failure::Invalid))
                .transpose()?;
            let model = Model {
                id: row.value.clone(),
                name: row.display_name.clone(),
                efforts: row.supported_effort_levels.clone(),
                resolved_model: row.resolved_model.clone(),
                context_window,
                hidden: false,
            };
            model.validate().map_err(|_| Failure::Invalid)?;
            rows.push(model);
        }
        Ok(Self {
            models: rows,
            price_source: pricing(account, custom_endpoint),
            supports_context: version >= Version::new(2, 1, 257),
        })
    }

    #[must_use]
    pub fn supports_context(&self) -> bool {
        self.supports_context
    }

    /// Select each model on the probe session and ask for summary usage.
    /// Return its raw token limit, or `None` on an individual failure.
    /// Return `Break` to stop on cancellation or a host deadline. The host
    /// closes the session on every exit. Retain earlier successful results.
    pub fn measure(
        &mut self,
        mut query: impl FnMut(&str) -> std::ops::ControlFlow<(), Option<u64>>,
    ) {
        if !self.supports_context {
            return;
        }
        for model in &mut self.models {
            let std::ops::ControlFlow::Continue(result) = query(&model.id) else {
                break;
            };
            if let Some(limit) = result.filter(|n| window(*n)) {
                model.context_window = Some(limit);
            }
        }
    }

    #[must_use]
    pub fn models(&self) -> &[Model] {
        &self.models
    }
}
