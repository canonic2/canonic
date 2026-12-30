//! Match the installed 2.7 MCP tool presentation without changing the
//! invocation contract or the definition shown during approval.
use serde_json::{Map, Value, json};
use std::cmp::Ordering;

// JavaScript enumerates array-index keys before other object members.
fn index(key: &str) -> u32 {
    key.parse::<u32>()
        .ok()
        .filter(|n| n.to_string() == key)
        .unwrap_or(u32::MAX)
}

fn key_order(a: &str, b: &str) -> Ordering {
    index(a)
        .cmp(&index(b))
        .then_with(|| a.encode_utf16().cmp(b.encode_utf16()))
}

fn names(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|v| v.iter().all(Value::is_string))
}

fn canonical(value: &Value, literal: bool) -> Value {
    match value {
        Value::Object(fields) => {
            let mut pairs: Vec<_> = fields.iter().collect();
            pairs.sort_unstable_by(|(a, _), (b, _)| key_order(a, b));
            let mut result = Map::new();
            for (key, field) in pairs {
                let data = matches!(
                    key.as_str(),
                    "const" | "default" | "example" | "examples" | "enum"
                );
                let mut entry = canonical(field, literal || data);
                if !literal
                    && key == "required"
                    && names(field)
                    && let Some(list) = entry.as_array_mut()
                {
                    list.sort_unstable_by(|a, b| {
                        a.as_str()
                            .unwrap_or_default()
                            .encode_utf16()
                            .cmp(b.as_str().unwrap_or_default().encode_utf16())
                    });
                }
                result.insert(key.clone(), entry);
            }
            Value::Object(result)
        }
        Value::Array(items) => items.iter().map(|item| canonical(item, literal)).collect(),
        _ => value.clone(),
    }
}

fn input(raw: &Value) -> Option<Value> {
    if !raw.is_object() || raw.get("type").is_some_and(|kind| kind != "object") {
        return None;
    }
    let Value::Object(mut fields) = canonical(raw, false) else {
        return None;
    };
    fields.shift_remove("type");
    let (mut schema, mut rest): (Map<_, _>, _) = fields
        .into_iter()
        .partition(|(key, _)| index(key) < u32::MAX);
    schema.insert("type".into(), json!("object"));
    if let Some(properties) = rest.shift_remove("properties").filter(Value::is_object) {
        schema.insert("properties".into(), properties);
    }
    if let Some(required) = rest.shift_remove("required").filter(names) {
        schema.insert("required".into(), required);
    }
    schema.extend(rest);
    Some(Value::Object(schema))
}

/// Project a bounded tool from a private listing for the `OpenCode` 2.7
/// model and app surfaces. Pass the server's negotiated resource capability.
/// Returns `None` for an unusable name or input schema. Preserve the
/// original definition for authorization and argument validation.
#[must_use]
pub fn project_tool(definition: &Value, resources: bool) -> Option<Value> {
    let name = definition["name"].as_str().filter(|s| !s.is_empty())?;
    let mut out = json!({"name":name});
    for key in ["title", "description"] {
        if let Some(text) = definition[key].as_str() {
            out[key] = json!(text);
        }
    }
    out["inputSchema"] = input(&definition["inputSchema"])?;
    for key in ["outputSchema", "annotations", "execution", "_meta"] {
        if definition[key].is_object() {
            out[key] = definition[key].clone();
        }
    }
    if !resources && let Some(meta) = out.get_mut("_meta").and_then(Value::as_object_mut) {
        meta.shift_remove("ui/resourceUri");
        if let Some(ui) = meta.get_mut("ui").and_then(Value::as_object_mut) {
            ui.shift_remove("resourceUri");
        }
    }
    Some(out)
}
