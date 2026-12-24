//! Compatible history and stream controls for Chat and Messages APIs.
use super::{Invalid, Options, cache};
use serde_json::{Value, json};

const REASONING: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];

impl Options {
    /// Read a reasoning delta, trying the configured key first.
    #[must_use]
    pub fn reasoning<'a>(&self, delta: &'a Value) -> Option<&'a str> {
        self.reasoning_field
            .as_deref()
            .into_iter()
            .chain(REASONING)
            .find_map(|key| delta.get(key)?.as_str().filter(|text| !text.is_empty()))
    }

    /// Confirm a Chat stream ended with a finish reason, unless the selected
    /// provider explicitly supports streams that end without one.
    ///
    /// # Errors
    /// Rejects an incomplete stream under the selected policy.
    pub fn finish(&self, reason: Option<&str>) -> Result<(), Invalid> {
        if self.require_finish_reason.unwrap_or(true)
            && reason.is_none_or(|text| text.trim().is_empty())
        {
            return Err(Invalid);
        }
        Ok(())
    }

    fn history(&self, message: &mut Value) -> Result<(), Invalid> {
        let configured = self.reasoning_field.as_deref();
        let required = self.require_reasoning.unwrap_or(configured.is_some());
        if configured.is_none() && !required {
            return Ok(());
        }
        let key = configured
            .or_else(|| {
                REASONING
                    .into_iter()
                    .find(|key| message.get(*key).is_some())
            })
            .unwrap_or("reasoning_content");
        let value = self.reasoning(message).map(str::to_owned);
        if value.is_none() && !required {
            return Ok(());
        }
        let fields = message.as_object_mut().ok_or(Invalid)?;
        for source in REASONING.into_iter().chain(configured) {
            if let Some(old) = fields.remove(source)
                && !old.is_null()
                && old != ""
                && (!old.is_string() || old.as_str() != value.as_deref())
            {
                return Err(Invalid);
            }
        }
        fields.insert(key.to_owned(), Value::String(value.unwrap_or_default()));
        Ok(())
    }

    pub(super) fn chat(&self, body: &mut Value, separator: Option<&str>) -> Result<(), Invalid> {
        let target = self
            .max_tokens_field
            .as_deref()
            .unwrap_or("max_completion_tokens");
        let source = if target == "max_tokens" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        if let Some(amount) = body.as_object_mut().ok_or(Invalid)?.remove(source) {
            cache::set(body, target, amount)?;
        }
        if body["stream"] == true {
            let fields = body.as_object_mut().ok_or(Invalid)?;
            if self.stream_usage.unwrap_or(true) {
                let options = fields.entry("stream_options").or_insert_with(|| json!({}));
                options
                    .as_object_mut()
                    .ok_or(Invalid)?
                    .insert("include_usage".into(), true.into());
            } else if let Some(options) = fields.get_mut("stream_options") {
                let options = options.as_object_mut().ok_or(Invalid)?;
                options.remove("include_usage");
                if options.is_empty() {
                    fields.remove("stream_options");
                }
            }
        }
        let Some(messages) = body.get_mut("messages") else {
            return Ok(());
        };
        let items = messages.as_array_mut().ok_or(Invalid)?;
        let mut tool = false;
        let mut allowance = crate::storage::LIMIT;
        for mut message in std::mem::take(items) {
            if tool && message["role"] == "user" && self.require_assistant_after_tool == Some(true)
            {
                let text = separator.ok_or(Invalid)?;
                allowance = allowance
                    .checked_sub(text.len() as u64 + 40)
                    .ok_or(Invalid)?;
                let mut bridge = json!({"role":"assistant","content":text});
                self.history(&mut bridge)?;
                items.push(bridge);
            }
            if message["role"] == "assistant" {
                self.history(&mut message)?;
            }
            tool = message["role"] == "tool";
            items.push(message);
        }
        Ok(())
    }

    pub(super) fn thinking(&self, body: &mut Value) -> Result<(), Invalid> {
        let Some(messages) = body.get_mut("messages") else {
            return Ok(());
        };
        let items = messages.as_array_mut().ok_or(Invalid)?;
        items.retain_mut(|message| {
            if message["role"] != "assistant" {
                return true;
            }
            let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) else {
                return true;
            };
            parts.retain_mut(|part| {
                if part["type"] != "thinking" {
                    return true;
                }
                if part["thinking"].as_str().is_none_or(str::is_empty) {
                    return false;
                }
                if part["signature"].as_str().is_some_and(|s| !s.is_empty()) {
                    return true;
                }
                if self.require_signature.unwrap_or(true) {
                    return false;
                }
                part["signature"] = "".into();
                true
            });
            !parts.is_empty()
        });
        Ok(())
    }
}
