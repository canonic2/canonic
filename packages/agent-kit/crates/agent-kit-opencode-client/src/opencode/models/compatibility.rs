//! Opt-in adaptation of private, already prepared requests. The host chooses
//! a protocol, provider defaults and all new message text.
mod cache;
mod chat;
mod updates;
pub use updates::{Protocol, Updates};

use super::{Invalid, Resolved};
use serde::Deserialize;
use serde_json::Value;

/// In-place changes a model can accept. Intersect these values with
/// the active protocol's supported changes before lowering a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolUpdate {
    Add,
    Remove,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire {
    Chat,
    Responses,
    Mistral,
    Messages,
    Converse,
    Automatic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheFormat {
    Anthropic,
    Alibaba,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaInput {
    Assets,
    State,
    Root,
}

/// Explicit values override package behavior. Missing fields are left
/// available to the host for its own model-specific detection.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Options {
    pub reasoning_field: Option<String>,
    pub require_reasoning: Option<bool>,
    pub max_tokens_field: Option<String>,
    pub require_finish_reason: Option<bool>,
    pub require_assistant_after_tool: Option<bool>,
    pub supports_prompt_cache_key: Option<bool>,
    pub stream_usage: Option<bool>,
    pub cache_format: Option<CacheFormat>,
    pub require_signature: Option<bool>,
    pub supports_thinking_block_binding: Option<bool>,
    pub supports_effort_updates: Option<bool>,
    pub supports_system_updates: Option<bool>,
    pub supports_tool_updates: Option<Vec<ToolUpdate>>,
    pub media_input: Option<MediaInput>,
}

pub struct Adapter {
    options: Options,
    ttl: Option<String>,
}

impl Adapter {
    /// Resolve API baseline, provider and model compatibility in order.
    /// Supply a trusted baseline object, including any package-specific defaults.
    ///
    /// # Errors
    /// Rejects unsupported fields and types, ambiguous names and invalid lifetimes.
    pub fn resolve(model: &Resolved<'_>, baseline: &Value) -> Result<Self, Invalid> {
        let mut fields = baseline.as_object().ok_or(Invalid)?.clone();
        let mut ttl = None;
        for layer in [model.provider, model.model] {
            if let Some(overrides) = layer.get("compatibility") {
                for (key, value) in overrides.as_object().ok_or(Invalid)? {
                    if value.is_null() {
                        return Err(Invalid);
                    }
                    fields.insert(key.to_owned(), value.clone());
                }
            }
            if let Some(value) = layer.pointer("/settings/cache/ttl") {
                let text = value.as_str().ok_or(Invalid)?;
                crate::opencode::warming::lifetime(text).map_err(|_| Invalid)?;
                ttl = Some(text.to_owned());
            }
        }
        let options: Options =
            serde_json::from_value(Value::Object(fields)).map_err(|_| Invalid)?;
        if options
            .max_tokens_field
            .as_deref()
            .is_some_and(|s| !matches!(s, "max_tokens" | "max_completion_tokens"))
            || options.reasoning_field.as_deref().is_some_and(|s| {
                s.trim().is_empty()
                    || s.len() > 128
                    || s.chars().any(char::is_control)
                    || matches!(s, "role" | "content" | "refusal" | "tool_calls")
            })
        {
            return Err(Invalid);
        }
        Ok(Self { options, ttl })
    }

    #[must_use]
    pub fn options(&self) -> &Options {
        &self.options
    }

    #[must_use]
    pub fn ttl(&self) -> Option<&str> {
        self.ttl.as_deref()
    }

    /// Apply only the chosen wire's rules. The optional assistant text
    /// is used solely for explicit tool-to-user separators. No instructions
    /// are generated. Review the new body before sending it.
    ///
    /// # Errors
    /// Refuses invalid message shapes, conflicting fields, missing required
    /// separators and overlarge bodies. The original body is unchanged.
    pub fn prepare(
        &self,
        wire: Wire,
        original: &Value,
        separator: Option<&str>,
    ) -> Result<Value, Invalid> {
        if serde_json::to_vec(original).map_err(|_| Invalid)?.len() as u64 > crate::storage::LIMIT {
            return Err(Invalid);
        }
        let mut body = original.clone();
        let fields = body.as_object_mut().ok_or(Invalid)?;
        if matches!(wire, Wire::Chat | Wire::Responses | Wire::Mistral)
            && !self
                .options
                .supports_prompt_cache_key
                .unwrap_or(wire != Wire::Chat)
        {
            fields.remove("prompt_cache_key");
        }
        match wire {
            Wire::Chat => self.options.chat(&mut body, separator)?,
            Wire::Messages => self.options.thinking(&mut body)?,
            _ => {}
        }
        cache::apply(&mut body, wire, self.options.cache_format, self.ttl())?;
        if serde_json::to_vec(&body).map_err(|_| Invalid)?.len() as u64 > crate::storage::LIMIT {
            return Err(Invalid);
        }
        Ok(body)
    }
}
