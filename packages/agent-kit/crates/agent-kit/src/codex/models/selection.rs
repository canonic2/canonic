use super::{Result, Value, identifier};
use serde_json::json;

/// Omission preserves thread settings, including on resume.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum ThreadTier {
    #[default]
    Inherit,
    /// Send an explicit null to clear a previously selected service tier.
    Clear,
    Named(String),
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// Reasoning effort for this and subsequent turns.
    pub effort: Option<String>,
    pub service_tier: ThreadTier,
    /// Overrides the thread speed only on this turn. Use "default" for
    /// standard speed. Omission inherits the thread's setting.
    pub service_tier_for_turn: Option<String>,
}

/// An explicit choice of a native model and optional controls. Revalidate
/// availability and account ownership when switching hosts or profiles.
#[derive(Clone, PartialEq, Eq)]
pub struct Selection {
    model: String,
    provider: Option<String>,
    options: Options,
    pub(in crate::codex) thread_effort: bool,
}

impl Selection {
    /// Build a selection from trusted configuration without querying a
    /// provider. Use `Catalog::select` for advertised-option validation.
    ///
    /// # Errors
    /// Refuses empty, oversized or invalid model and option identifiers.
    pub fn new(model: String, provider: Option<String>, options: Options) -> Result<Self> {
        identifier(&model)?;
        for value in [&provider, &options.effort, &options.service_tier_for_turn]
            .into_iter()
            .flatten()
        {
            identifier(value)?;
        }
        if let ThreadTier::Named(tier) = &options.service_tier {
            identifier(tier)?;
        }
        Ok(Self {
            model,
            provider,
            options,
            thread_effort: false,
        })
    }

    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    #[must_use]
    pub fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    #[must_use]
    pub fn options(&self) -> &Options {
        &self.options
    }

    /// Fields for `thread/start` or `thread/resume` on a raw transport.
    #[must_use]
    pub fn thread_params(&self) -> Value {
        let mut params = json!({"model":self.model});
        if let Some(provider) = &self.provider {
            params["modelProvider"] = json!(provider);
        }
        if self.thread_effort
            && let Some(effort) = &self.options.effort
        {
            params["config"] = json!({"model_reasoning_effort":effort});
        }
        match &self.options.service_tier {
            ThreadTier::Inherit => {}
            ThreadTier::Clear => params["serviceTier"] = Value::Null,
            ThreadTier::Named(id) => params["serviceTier"] = json!(id),
        }
        params
    }

    /// Fields for `turn/start`. No text or tool instructions are added.
    #[must_use]
    pub fn turn_params(&self) -> Value {
        let mut params = json!({});
        if let Some(effort) = &self.options.effort {
            params["effort"] = json!(effort);
        }
        if let Some(tier) = &self.options.service_tier_for_turn {
            params["serviceTierForTurn"] = json!(tier);
        }
        params
    }

    /// Carry only persistent controls into a subsequent launch.
    #[must_use]
    pub fn continued(mut self) -> Self {
        self.options.service_tier_for_turn = None;
        self
    }
}
