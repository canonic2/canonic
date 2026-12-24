//! Normalize private gateway replies before publishing a complete generation.
use super::{Authentication, Endpoint, Format, Invalid, metadata, name};
use crate::{opencode::definitions::merge, storage::LIMIT};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn reference<'a>(id: &str, row: &Value, lookup: &impl Fn(&str) -> Option<&'a Value>) -> &'a Value {
    [Some(id), metadata::upstream(row)]
        .into_iter()
        .flatten()
        .find_map(|key| {
            lookup(key).or_else(|| key.split_once('/').and_then(|(_, tail)| lookup(tail)))
        })
        .unwrap_or(&Value::Null)
}

fn defaults(id: &str, known: &Value, endpoint: &Endpoint) -> Result<Value, Invalid> {
    let tools = endpoint.format != Format::LiteLlm;
    let mut model = json!({"name":id, "type":"chat", "capabilities":{"input":["text"], "output":["text"],"tools":tools}});
    for field in ["name", "family", "releaseDate", "limit", "capabilities"] {
        if let Some(value) = known.get(field) {
            if matches!(field, "limit" | "capabilities") && !value.is_object() {
                return Err(Invalid);
            }
            merge(&mut model[field], value);
        }
    }
    if endpoint.authentication == Authentication::Portkey
        && let Some(price) = known.get("cost")
    {
        model["cost"] = price.clone();
    }
    Ok(model)
}

pub(super) fn normalize<'a>(
    endpoint: &Endpoint,
    format: Format,
    items: &[Value],
    lookup: impl Fn(&str) -> Option<&'a Value>,
) -> Result<Map<String, Value>, Invalid> {
    let mut groups = BTreeMap::<&str, Vec<&Value>>::new();
    let mut order = vec![];
    for row in items {
        if !metadata::chat(row, format)? {
            continue;
        }
        let id = if format == Format::LiteLlm {
            if !row["model_info"].is_object() {
                return Err(Invalid);
            }
            name(&row["model_name"])?
        } else {
            name(&row["id"])?
        };
        let rows = groups.entry(id).or_default();
        if rows.is_empty() {
            order.push(id);
        } else if format != Format::LiteLlm {
            return Err(Invalid);
        }
        rows.push(row);
    }
    let mut models = Map::new();
    let mut remaining = LIMIT;
    for id in order {
        let rows = &groups[id];
        let first = rows[0];
        let known = reference(id, first, &lookup);
        if known.get("type").is_some_and(|v| v != "chat") {
            continue;
        }
        let mut model = defaults(id, known, endpoint)?;
        match format {
            Format::OpenAi if endpoint.format == Format::LiteLlm => {
                metadata::limit(&mut model, "context", &first["max_input_tokens"]);
                metadata::limit(&mut model, "output", &first["max_output_tokens"]);
            }
            Format::OpenAi => {}
            Format::OpenRouter => metadata::router(&mut model, first)?,
            Format::LiteLlm => metadata::lite(&mut model, rows, known)?,
        }
        if (endpoint.format == Format::LiteLlm
            || endpoint.authentication == Authentication::Portkey)
            && [Some(id), metadata::upstream(first)]
                .into_iter()
                .flatten()
                .any(|label| label.to_ascii_lowercase().contains("claude"))
        {
            model["compatibility"]["cacheFormat"] = json!("anthropic");
        }
        let size = serde_json::to_vec(&model).map_err(|_| Invalid)?.len() + id.len();
        remaining = remaining.checked_sub(size as u64).ok_or(Invalid)?;
        models.insert(id.to_owned(), model);
    }
    Ok(models)
}
