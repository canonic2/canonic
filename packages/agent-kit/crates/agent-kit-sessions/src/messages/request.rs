//! Validate protocol envelopes while preserving explicit model content.
use super::Prepared;
use serde_json::{Map, Value};

const FIELDS: &[&str] = &[
    "model",
    "messages",
    "max_tokens",
    "stream",
    "system",
    "temperature",
    "top_p",
    "top_k",
    "stop_sequences",
    "tools",
    "tool_choice",
    "thinking",
    "output_config",
    "cache_control",
];

// These are protocol envelopes, not open-ended JSON content. In particular an
// allowed scalar option must not become a vehicle for nested identity metadata.
fn keys(value: &Value, allowed: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        object.keys().all(|key| allowed.contains(&key.as_str()))
            && optional(object, "cache_control", cache)
    })
}

fn optional(object: &Map<String, Value>, name: &str, check: impl FnOnce(&Value) -> bool) -> bool {
    object.get(name).is_none_or(check)
}

fn cache(value: &Value) -> bool {
    keys(value, &["type", "ttl"])
        && value["type"] == "ephemeral"
        && value
            .get("ttl")
            .is_none_or(|v| matches!(v.as_str(), Some("5m" | "1h")))
}

fn strings(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn identifier(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 256
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    })
}

fn text(value: &Value) -> bool {
    keys(value, &["type", "text", "cache_control"])
        && value["type"] == "text"
        && value["text"].is_string()
}

fn media(value: &Value) -> bool {
    let source = &value["source"];
    keys(
        value,
        &[
            "type",
            "source",
            "title",
            "context",
            "citations",
            "cache_control",
        ],
    ) && keys(source, &["type", "media_type", "data"])
        && source["data"].is_string()
        && match (value["type"].as_str(), source["type"].as_str()) {
            (Some("image"), Some("base64")) => matches!(
                source["media_type"].as_str(),
                Some("image/jpeg" | "image/png" | "image/gif" | "image/webp")
            ),
            (Some("document"), Some("base64")) => source["media_type"] == "application/pdf",
            (Some("document"), Some("text")) => source["media_type"] == "text/plain",
            _ => false,
        }
        && ["title", "context"]
            .iter()
            .all(|name| value.get(name).is_none_or(Value::is_string))
        && value
            .get("citations")
            .is_none_or(|v| keys(v, &["enabled"]) && v["enabled"].is_boolean())
}

// Strings, tool input, JSON schemas and inline media are caller-chosen model
// content. This validation does not inspect or anonymize their PII/PHI.
fn content(value: &Value, nested: bool) -> bool {
    if let Some(s) = value.as_str() {
        return !s.is_empty();
    }
    value.as_array().is_some_and(|blocks| {
        !blocks.is_empty()
            && blocks.iter().all(|block| match block["type"].as_str() {
                Some("text") => text(block),
                Some("image" | "document") => media(block),
                Some("tool_use") if !nested => {
                    keys(block, &["type", "id", "name", "input", "cache_control"])
                        && identifier(&block["id"])
                        && identifier(&block["name"])
                        && block["input"].is_object()
                }
                Some("tool_result") if !nested => {
                    keys(
                        block,
                        &[
                            "type",
                            "tool_use_id",
                            "content",
                            "is_error",
                            "cache_control",
                        ],
                    ) && identifier(&block["tool_use_id"])
                        && block.get("is_error").is_none_or(Value::is_boolean)
                        && block.get("content").is_none_or(|v| {
                            content(v, true) || v == "" || v.as_array().is_some_and(Vec::is_empty)
                        })
                }
                Some("thinking") if !nested => {
                    keys(block, &["type", "thinking", "signature"])
                        && block["thinking"].is_string()
                        && block["signature"].is_string()
                }
                Some("redacted_thinking") if !nested => {
                    keys(block, &["type", "data"]) && block["data"].is_string()
                }
                _ => false,
            })
    })
}

fn tool(value: &Value) -> bool {
    keys(
        value,
        &[
            "type",
            "name",
            "description",
            "input_schema",
            "cache_control",
            "strict",
            "defer_loading",
        ],
    ) && value.get("type").is_none_or(|v| v == "custom")
        && identifier(&value["name"])
        && value["input_schema"].is_object()
        && value.get("description").is_none_or(Value::is_string)
        && ["strict", "defer_loading"]
            .iter()
            .all(|name| value.get(name).is_none_or(Value::is_boolean))
}

fn choice(value: &Value) -> bool {
    keys(value, &["type", "name", "disable_parallel_tool_use"])
        && matches!(
            value["type"].as_str(),
            Some("auto" | "any" | "tool" | "none")
        )
        && if value["type"] == "tool" {
            identifier(&value["name"])
        } else {
            value.get("name").is_none()
        }
        && value
            .get("disable_parallel_tool_use")
            .is_none_or(Value::is_boolean)
}

fn thinking(value: &Value) -> bool {
    keys(
        value,
        &["type", "budget_tokens", "display", "block_binding"],
    ) && matches!(
        value["type"].as_str(),
        Some("enabled" | "disabled" | "adaptive")
    ) && value.get("block_binding").is_none_or(|binding| {
        value["type"] != "disabled"
            && keys(binding, &["prefix_mismatch_behavior"])
            && matches!(
                binding["prefix_mismatch_behavior"].as_str(),
                Some("drop_block" | "error")
            )
    }) && if value["type"] == "enabled" {
        value["budget_tokens"].as_u64().is_some_and(|n| n >= 1024)
    } else {
        value.get("budget_tokens").is_none()
    } && value
        .get("display")
        .is_none_or(|v| matches!(v.as_str(), Some("summarized" | "omitted")))
}

fn output(value: &Value) -> bool {
    keys(value, &["effort", "format"])
        && value.get("effort").is_none_or(|v| {
            matches!(
                v.as_str(),
                Some("low" | "medium" | "high" | "xhigh" | "max")
            )
        })
        && value.get("format").is_none_or(|v| {
            keys(v, &["type", "schema"]) && v["type"] == "json_schema" && v["schema"].is_object()
        })
}

fn options(fields: &Map<String, Value>) -> bool {
    ["temperature", "top_p"].iter().all(|name| {
        optional(fields, name, |v| {
            v.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n))
        })
    }) && optional(fields, "top_k", Value::is_u64)
        && optional(fields, "stop_sequences", strings)
        && optional(fields, "tool_choice", choice)
        && optional(fields, "thinking", thinking)
        && optional(fields, "output_config", output)
        && optional(fields, "cache_control", cache)
}

/// Validate the full Messages envelope against a server-selected model and ceiling.
#[must_use]
pub fn prepare_model(model: &str, max_output_tokens: u32, bytes: &[u8]) -> Option<Prepared> {
    let request: Value = serde_json::from_slice(bytes).ok()?;
    prepare_value(model, max_output_tokens, &request)
}

/// Validate an already decoded request after applying a managed model mapping.
#[must_use]
pub fn prepare_value(model: &str, max_output_tokens: u32, request: &Value) -> Option<Prepared> {
    let fields = request.as_object()?;
    let max_tokens = u32::try_from(fields.get("max_tokens")?.as_u64()?).ok()?;
    if fields.keys().any(|key| !FIELDS.contains(&key.as_str()))
        || fields.get("model")?.as_str()? != model
        || fields.get("messages")?.as_array()?.is_empty()
        || !(1..=max_output_tokens).contains(&max_tokens)
        || !options(fields)
    {
        return None;
    }
    for message in fields.get("messages")?.as_array()? {
        if !keys(message, &["role", "content"])
            || !matches!(message["role"].as_str(), Some("user" | "assistant"))
            || !content(&message["content"], false)
        {
            return None;
        }
    }
    if !optional(fields, "system", |v| {
        v.is_string() || v.as_array().is_some_and(|items| items.iter().all(text))
    }) || !optional(fields, "tools", |v| {
        v.as_array().is_some_and(|items| items.iter().all(tool))
    }) {
        return None;
    }
    Some(Prepared {
        max_tokens,
        json: serde_json::to_vec(request).ok()?,
        thinking_block_binding: request["thinking"].get("block_binding").is_some(),
        streaming: fields
            .get("stream")
            .unwrap_or(&Value::Bool(false))
            .as_bool()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request() -> Value {
        json!({"model":"claude-sonnet-4-6","max_tokens":100,"messages":[{"role":"user","content":"chosen content"}]})
    }

    #[test]
    fn thinking_binding_has_a_closed_shape_and_requires_thinking() {
        let mut body = request();
        for behavior in ["error", "drop_block"] {
            body["thinking"] =
                json!({"type":"adaptive","block_binding":{"prefix_mismatch_behavior":behavior}});
            let ready = prepare_value("claude-sonnet-4-6", 100, &body).unwrap();
            assert!(ready.thinking_block_binding);
            assert_eq!(serde_json::from_slice::<Value>(&ready.json).unwrap(), body);
        }
        for invalid in [
            json!({"type":"disabled","block_binding":{"prefix_mismatch_behavior":"drop_block"}}),
            json!({"type":"adaptive","block_binding":{}}),
            json!({"type":"adaptive","block_binding":{"prefix_mismatch_behavior":"unknown"}}),
            json!({"type":"adaptive","block_binding":{"prefix_mismatch_behavior":{"user_id":"private"}}}),
            json!({"type":"adaptive","block_binding":{"prefix_mismatch_behavior":"error","user_id":"private"}}),
            json!({"type":"adaptive","block_binding":{"prefix_mismatch_behavior":"error"},"client":"private"}),
        ] {
            body["thinking"] = invalid;
            assert!(prepare_value("claude-sonnet-4-6", 100, &body).is_none());
        }
    }

    #[test]
    fn identity_cannot_hide_inside_scalar_protocol_options() {
        for patch in [
            json!({"temperature":{"user_id":"private"}}),
            json!({"top_p":{"session_id":"private"}}),
            json!({"top_k":"private@example.invalid"}),
            json!({"stop_sequences":[{"user_id":"private"}]}),
            json!({"thinking":{"type":"enabled","budget_tokens":{"session_id":"private"}}}),
            json!({"thinking":{"type":"adaptive","display":{"user_id":"private"}}}),
            json!({"output_config":{"effort":{"user_id":"private"}}}),
            json!({"cache_control":{"type":"ephemeral","ttl":{"user_id":"private"}}}),
            json!({"tools":[{"name":"read","input_schema":{},"strict":{"user_id":"private"}}]}),
            json!({"tools":[{"name":"read","input_schema":{},"description":{"user_id":"private"}}]}),
            json!({"tool_choice":{"type":"auto","disable_parallel_tool_use":{"user_id":"private"}}}),
            json!({"messages":[{"role":"user","content":[{"type":"document","source":{"type":"text","media_type":"text/plain","data":"ok"},"title":{"user_id":"private"}}]}]}),
        ] {
            let mut body = request();
            body.as_object_mut()
                .expect("object")
                .extend(patch.as_object().expect("patch").clone());
            assert!(
                prepare_model(
                    "claude-sonnet-4-6",
                    16384,
                    &serde_json::to_vec(&body).expect("json")
                )
                .is_none()
            );
        }
    }

    #[test]
    fn chosen_content_and_valid_options_are_preserved() {
        let mut body = request();
        body["system"] = json!([{"type":"text","text":"selected system","cache_control":{"type":"ephemeral","ttl":"5m"}}]);
        body["temperature"] = json!(0.4);
        body["top_p"] = json!(0.9);
        body["top_k"] = json!(20);
        body["stop_sequences"] = json!(["END"]);
        body["thinking"] = json!({"type":"enabled","budget_tokens":1024});
        body["output_config"] = json!({"effort":"high","format":{"type":"json_schema","schema":{"type":"object","properties":{"user_id":{"type":"string"}}}}});
        body["tools"] = json!([{"name":"read","description":"chosen tool","input_schema":{"type":"object"},"strict":true}]);
        body["messages"] = json!([
            {"role":"user","content":[{"type":"document","source":{"type":"text","media_type":"text/plain","data":"chosen acme@example.invalid"},"title":"chosen document"}]},
            {"role":"assistant","content":[{"type":"tool_use","id":"toolu_example","name":"read","input":{"user_id":"explicit model content"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_example","content":"chosen tool output","is_error":false}]}
        ]);
        let prepared = prepare_model(
            "claude-sonnet-4-6",
            16384,
            &serde_json::to_vec(&body).expect("json"),
        )
        .expect("valid");
        assert_eq!(
            serde_json::from_slice::<Value>(&prepared.json).expect("json"),
            body
        );
    }
}
