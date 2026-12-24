//! Native wire cache markers. Existing conflicting controls fail closed.
use super::{CacheFormat, Invalid, Wire};
use serde_json::{Value, json};

pub(super) fn set(target: &mut Value, key: &str, value: Value) -> Result<(), Invalid> {
    let fields = target.as_object_mut().ok_or(Invalid)?;
    if fields.get(key).is_some_and(|previous| previous != &value) {
        return Err(Invalid);
    }
    fields.insert(key.into(), value);
    Ok(())
}

fn block(content: &mut Value, marker: &Value) -> Result<(), Invalid> {
    if let Some(text) = content.as_str() {
        if text.is_empty() {
            return Ok(());
        }
        *content = json!([{"type":"text","text":text}]);
    }
    if let Some(last) = content.as_array_mut().ok_or(Invalid)?.last_mut()
        && !matches!(
            last["type"].as_str(),
            Some("thinking" | "redacted_thinking")
        )
    {
        set(last, "cache_control", marker.clone())?;
    }
    Ok(())
}

fn point(items: &mut Value, marker: &Value) -> Result<(), Invalid> {
    let list = items.as_array_mut().ok_or(Invalid)?;
    if let Some(last) = list.last() {
        if last.get("cachePoint").is_some() {
            if last != marker {
                return Err(Invalid);
            }
        } else {
            list.push(marker.clone());
        }
    }
    Ok(())
}

fn bedrock(body: &mut Value, tools: bool, marker: &Value) -> Result<(), Invalid> {
    let marker = json!({"cachePoint":marker});
    if tools && let Some(list) = body.pointer_mut("/toolConfig/tools") {
        point(list, &marker)?;
    }
    if let Some(system) = body.get_mut("system") {
        point(system, &marker)?;
    }
    if let Some(messages) = body.get_mut("messages")
        && let Some(last) = messages.as_array_mut().ok_or(Invalid)?.last_mut()
    {
        point(last.get_mut("content").ok_or(Invalid)?, &marker)?;
    }
    Ok(())
}

fn messages(body: &mut Value, tools: bool, marker: &Value) -> Result<(), Invalid> {
    if tools
        && let Some(list) = body.get_mut("tools")
        && let Some(last) = list.as_array_mut().ok_or(Invalid)?.last_mut()
    {
        set(last, "cache_control", marker.clone())?;
    }
    if let Some(system) = body.get_mut("system") {
        block(system, marker)?;
    }
    let Some(messages) = body.get_mut("messages") else {
        return Ok(());
    };
    let list = messages.as_array_mut().ok_or(Invalid)?;
    if let Some(system) = list
        .iter_mut()
        .rev()
        .find(|item| matches!(item["role"].as_str(), Some("system" | "developer")))
    {
        block(system.get_mut("content").ok_or(Invalid)?, marker)?;
    }
    if let Some(last) = list.last_mut()
        && let Some(content) = last.get_mut("content").filter(|v| !v.is_null())
    {
        block(content, marker)?;
    }
    Ok(())
}

pub(super) fn apply(
    body: &mut Value,
    wire: Wire,
    format: Option<CacheFormat>,
    ttl: Option<&str>,
) -> Result<(), Invalid> {
    if matches!(wire, Wire::Responses | Wire::Chat)
        && let Some(ttl) = ttl
    {
        if ttl == "24h" {
            if body.pointer("/prompt_cache_options/ttl").is_some() {
                return Err(Invalid);
            }
            set(body, "prompt_cache_retention", json!(ttl))?;
        } else {
            if body.get("prompt_cache_retention").is_some() {
                return Err(Invalid);
            }
            let options = body
                .as_object_mut()
                .ok_or(Invalid)?
                .entry("prompt_cache_options")
                .or_insert_with(|| json!({}));
            set(options, "ttl", json!(ttl))?;
        }
    }
    let tools = format != Some(CacheFormat::Alibaba);
    if wire == Wire::Converse {
        let mut marker = json!({"type":"default"});
        if let Some(ttl) = ttl {
            marker["ttl"] = ttl.into();
        }
        return bedrock(body, tools, &marker);
    }
    if wire == Wire::Messages || (wire == Wire::Chat && format.is_some()) {
        let mut marker = json!({"type":"ephemeral"});
        if wire == Wire::Messages
            && let Some(ttl) = ttl
        {
            marker["ttl"] = ttl.into();
        }
        messages(body, tools, &marker)?;
    }
    Ok(())
}
