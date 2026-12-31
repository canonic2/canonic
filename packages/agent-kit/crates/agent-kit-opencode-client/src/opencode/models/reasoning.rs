//! Optional portable reasoning for the `OpenCode` AI request format.
//! Keep the host's model selection and explicit request options separate.
use super::{Invalid, Value, json};
use serde::Deserialize;

/// Ordered portable values. Other nonempty effort names pass through.
pub const LEVELS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Suggested budgets for the six positive portable levels, in order.
/// Pass a different table to [`resolve`] to choose your own budgets.
pub const OPENCODE: [u64; 6] = [1024, 2048, 8192, 16384, 16384, 16384];

/// Optional display projection over approved Chat Completions deltas.
/// Use a fresh instance per choice and attempt. No content, signatures
/// or encrypted replay data are stored in the projection.
#[derive(Default)]
pub struct ChatReasoning {
    preferred: Option<String>,
    scalar_seen: bool,
}

impl ChatReasoning {
    /// Prefer a provider-specific scalar key. The default instance
    /// follows the first standard scalar key it observes.
    ///
    /// # Errors
    /// Rejects empty keys and reserved chat fields.
    pub fn with_field(key: &str) -> Result<Self, Invalid> {
        if key.trim().is_empty() || matches!(key, "role" | "content" | "refusal" | "tool_calls") {
            return Err(Invalid);
        }
        Ok(Self {
            preferred: Some(key.to_owned()),
            scalar_seen: false,
        })
    }

    /// Read one raw `choices[i].delta`. Scalar text takes precedence.
    /// Only display detail text until the first nonempty scalar. Keep
    /// original metadata separately if the caller approves replay.
    pub fn push(&mut self, delta: &Value) -> Option<String> {
        let fields = ["reasoning_content", "reasoning", "reasoning_text"];
        let text = |key: &str| delta.get(key)?.as_str().filter(|s| !s.is_empty());
        if let Some(value) = self.preferred.as_deref().and_then(text) {
            self.scalar_seen = true;
            return Some(value.to_owned());
        }
        for key in fields {
            if let Some(value) = text(key) {
                self.preferred.get_or_insert_with(|| key.to_owned());
                self.scalar_seen = true;
                return Some(value.to_owned());
            }
        }
        if self.scalar_seen {
            return None;
        }
        let pieces = delta.get("reasoning_details")?.as_array()?;
        let display: String = pieces
            .iter()
            .filter_map(|part| match part.get("type")?.as_str()? {
                "reasoning.text" => part.get("text")?.as_str(),
                "reasoning.summary" | "summary" => part.get("summary")?.as_str(),
                _ => None,
            })
            .collect();
        (!display.is_empty()).then_some(display)
    }
}

#[derive(Default, Deserialize)]
struct Limits {
    min: Option<u64>,
    max: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Capabilities {
    supported: Option<bool>,
    toggle: bool,
    effort: Vec<String>,
    budget: Option<Limits>,
}

/// Requested control after applying model capabilities. A missing
/// setting leaves the model defaults in effect.
#[derive(PartialEq, Eq)]
pub enum Setting {
    Disabled,
    Enabled,
    Effort(String),
    Budget(u64),
}

fn level(value: &str) -> Setting {
    if value == "none" {
        Setting::Disabled
    } else {
        Setting::Effort(value.into())
    }
}

/// Resolve an explicit user request against `capabilities.reasoning`.
/// Use JSON null for unavailable capability data. A disabled model
/// returns `None`. Inspect the result before accepting a higher level.
///
/// # Errors
/// Rejects invalid names, malformed capabilities and reversed bounds.
pub fn resolve(
    requested: &str,
    info: &Value,
    budgets: &[u64; 6],
) -> Result<Option<Setting>, Invalid> {
    if requested.trim().is_empty() || requested.chars().any(char::is_control) {
        return Err(Invalid);
    }
    let caps: Capabilities = if info.is_null() {
        Capabilities::default()
    } else {
        if !info.is_object() {
            return Err(Invalid);
        }
        serde_json::from_value(info.clone()).map_err(|_| Invalid)?
    };
    if caps.supported == Some(false) {
        return Ok(None);
    }
    let Some(index) = LEVELS.iter().position(|s| *s == requested) else {
        return Ok(Some(level(requested)));
    };
    if !caps.effort.is_empty() {
        let available =
            |i: &usize| (*i == 0 && caps.toggle) || caps.effort.iter().any(|s| s == LEVELS[*i]);
        let choice = (index..LEVELS.len())
            .chain((0..index).rev())
            .find(available)
            .unwrap_or(index);
        return Ok(Some(level(LEVELS[choice])));
    }
    if let Some(bounds) = caps.budget {
        let min = bounds.min.unwrap_or(0);
        let max = bounds.max.unwrap_or(u64::MAX);
        if min > max {
            return Err(Invalid);
        }
        if index == 0 && (caps.toggle || bounds.min == Some(0)) {
            return Ok(Some(Setting::Disabled));
        }
        let desired = if index == 0 {
            bounds.min.unwrap_or(budgets[0])
        } else {
            budgets[index - 1]
        };
        return Ok(Some(Setting::Budget(desired.clamp(min, max))));
    }
    Ok(Some(if caps.toggle && index != 0 {
        Setting::Enabled
    } else {
        level(requested)
    }))
}

impl Setting {
    /// Explicit Converse request overlay for a selected model family.
    /// Supply the host's Claude adaptive-thinking capability. Apply
    /// `body` to HTTP options and `settings` to typed native options,
    /// before any final application overrides. Do not send a duplicate
    /// protocol-wide effort alongside the model-specific fields.
    #[must_use]
    pub fn bedrock(&self, model: &str, adaptive: bool) -> Value {
        let claude = model.contains("anthropic");
        let nova = model.contains("amazon.nova");
        let nested = model.contains("amazon.ergo")
            || model.contains("xai.")
            || (model.contains("openai.") && !model.contains("openai.gpt-oss"));
        let thinking = json!({"type":"adaptive","display":"summarized"});
        let extra = match self {
            Self::Budget(tokens) if claude => {
                return json!({"settings":{"thinking":{"type":"enabled","budgetTokens":tokens}}});
            }
            Self::Budget(tokens) => {
                json!({"reasoningConfig":{"type":"enabled","budgetTokens":tokens}})
            }
            Self::Effort(level) if claude => {
                let mut fields = json!({"output_config":{"effort":level}});
                if adaptive {
                    fields["thinking"] = thinking;
                }
                fields
            }
            Self::Effort(level) if nova => {
                json!({"reasoningConfig":{"type":"enabled","maxReasoningEffort":level}})
            }
            Self::Effort(level) if nested => json!({"reasoning":{"effort":level}}),
            Self::Effort(level) => json!({"reasoning_effort":level}),
            Self::Disabled | Self::Enabled => {
                let on = self == &Self::Enabled;
                if claude {
                    json!({"thinking":if on{thinking}else{json!({"type":"disabled"})}})
                } else if nova {
                    json!({"reasoningConfig":{"type":if on{"enabled"}else{"disabled"}}})
                } else {
                    json!({"reasoning_effort":if on{"high"}else{"none"}})
                }
            }
        };
        json!({"body":{"additionalModelRequestFields":extra}})
    }

    /// Return the native options overlay for the selected protocol.
    /// Merge over model defaults, then apply explicit request overrides.
    /// `None` means there is no encoding for that control.
    #[must_use]
    pub fn native(&self, protocol: &str) -> Option<Value> {
        match self {
            Self::Effort(value) => effort(protocol, value),
            Self::Budget(tokens) => budget(protocol, *tokens),
            Self::Disabled | Self::Enabled => toggle(protocol, *self == Self::Enabled),
        }
    }
}

fn effort(protocol: &str, value: &str) -> Option<Value> {
    Some(match protocol {
        "anthropic-messages" | "bedrock-converse" | "meta-messages" | "alibaba-messages"
        | "zai-messages" => json!({"effort":value}),
        "gemini" => json!({"thinkingConfig":{"thinkingLevel":value}}),
        "google-interactions" => json!({"thinkingLevel":value}),
        "openrouter-chat" => json!({"reasoning":{"effort":value}}),
        "cohere-chat" => return None,
        _ => json!({"reasoningEffort":value}),
    })
}

fn budget(protocol: &str, tokens: u64) -> Option<Value> {
    Some(match protocol {
        "anthropic-messages"
        | "bedrock-converse"
        | "meta-messages"
        | "alibaba-messages"
        | "vercel-ai-gateway-chat"
        | "vercel-ai-gateway-messages" => {
            json!({"thinking":{"type":"enabled","budgetTokens":tokens}})
        }
        "cohere-chat" => json!({"thinking":{"type":"enabled","tokenBudget":tokens}}),
        "alibaba-chat" => json!({"enableThinking":true,"thinkingBudget":tokens}),
        "gemini" => json!({"thinkingConfig":{"thinkingBudget":tokens}}),
        "openrouter-chat" => json!({"reasoning":{"max_tokens":tokens}}),
        _ => return None,
    })
}

fn toggle(protocol: &str, on: bool) -> Option<Value> {
    let thinking = |enabled: &str| json!({"thinking":{"type":if on{enabled}else{"disabled"}}});
    Some(match protocol {
        "meta-messages" if !on => return None,
        "anthropic-messages"
        | "bedrock-converse"
        | "meta-messages"
        | "minimax-chat"
        | "vercel-ai-gateway-chat"
        | "vercel-ai-gateway-messages" => thinking("adaptive"),
        "zai-messages" | "alibaba-messages" | "zai-chat" | "moonshot-chat" | "cohere-chat" => {
            thinking("enabled")
        }
        "gemini" if on => json!({"thinkingConfig":{"thinkingBudget":-1}}),
        "gemini" => json!({"thinkingConfig":{"thinkingBudget":0,"includeThoughts":false}}),
        "google-interactions" => json!({"thinkingLevel":if on{"high"}else{"minimal"}}),
        "openrouter-chat" | "venice-chat" => json!({"reasoning":{"enabled":on}}),
        "alibaba-chat" | "alibaba-responses" => json!({"enableThinking":on}),
        _ if !on => json!({"reasoningEffort":"none"}),
        _ => return None,
    })
}
