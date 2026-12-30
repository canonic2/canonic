//! Only display and model metadata cross from discovery to the catalog.
mod capabilities;

use super::{Authentication, Discovery, Format, Invalid, Query, name};
use crate::{opencode::models::gateway::metadata, storage::LIMIT};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn reference<'a>(
    source: &Discovery,
    alias: &str,
    rows: &[&Value],
    lookup: &impl Fn(Query<'_>) -> Option<&'a Value>,
) -> Option<&'a Value> {
    let resolve = |id: &str| {
        let split = id.split_once('/').filter(|(prefix, _)| !prefix.is_empty());
        let prefix = split.map(|(p, _)| p).filter(|p| !p.starts_with('@'));
        [Some(id), split.map(|(_, tail)| tail)]
            .into_iter()
            .flatten()
            .find_map(|id| {
                lookup(Query {
                    id,
                    prefix,
                    gateway: Some(Authentication::Bearer),
                })
                .filter(|m| m["providerID"] != source.id && m["enabled"] != false)
            })
    };
    if !source.explicit {
        let targets = rows.iter().flat_map(|row| {
            [
                &row["model"],
                &row["base_model"],
                &row["litellm_params"]["model"],
                &row["litellm_params"]["base_model"],
                &row["model_info"]["base_model"],
            ]
        });
        if let Some(record) = std::iter::once(&rows[0]["litellm_params"]["model"])
            .chain(targets)
            .filter_map(|v| name(v).ok())
            .find_map(resolve)
        {
            return Some(record);
        }
    }
    resolve(alias)
}

fn group(rows: &[Value], deployments: bool) -> Vec<(&str, Vec<&Value>)> {
    let mut indices = BTreeMap::new();
    let mut groups = Vec::<(&str, Vec<&Value>)>::new();
    let field = if deployments { "model_name" } else { "id" };
    for row in rows {
        let Ok(id) = name(&row[field]) else { continue };
        let index = *indices.entry(id).or_insert_with(|| {
            groups.push((id, Vec::new()));
            groups.len() - 1
        });
        let list = &mut groups[index].1;
        if deployments || list.is_empty() {
            list.push(row);
        }
    }
    groups
}

fn chat(format: Format, rows: &[&Value], plain: bool) -> Result<bool, Invalid> {
    match format {
        Format::LiteLlm => Ok(rows.iter().all(|row| {
            let info = if plain { *row } else { &row["model_info"] };
            matches!(
                info["mode"].as_str(),
                None | Some("" | "chat" | "responses")
            )
        })),
        Format::OpenRouter => metadata::chat(rows[0], format),
        Format::OpenAi => Ok(true),
    }
}

fn base(id: &str, known: &Value, lite: bool) -> Value {
    let mut model = json!({"type":"chat","modelID":id,"cost":[],"variants":[]});
    let label = known["name"].as_str().unwrap_or(id);
    let prefix = known["providerID"].as_str().unwrap_or_default();
    let bare = known["id"].as_str().unwrap_or(id);
    model["name"] = if lite && id != bare && id != format!("{prefix}/{bare}") {
        json!(format!("{label} ({id})"))
    } else {
        json!(label)
    };
    for field in ["family", "limit", "time", "status"] {
        if let Some(value) = known.get(field) {
            model[field] = value.clone();
        }
    }
    model
}

pub(super) fn normalize<'a>(
    source: &Discovery,
    format: Format,
    config: &Value,
    items: &[Value],
    plain: bool,
    lookup: impl Fn(Query<'_>) -> Option<&'a Value>,
) -> Result<Map<String, Value>, Invalid> {
    let mut models = Map::new();
    let mut remaining = LIMIT;
    let lite = !source.explicit;
    let mut configured = std::collections::BTreeSet::new();
    if let Some(entries) = config["models"].as_object() {
        for (alias, entry) in entries {
            configured.insert(alias.as_str());
            if let Some(target) = entry.get("modelID") {
                configured.insert(name(target)?);
            }
        }
    }
    for (id, rows) in group(items, format == Format::LiteLlm && !plain) {
        if !chat(format, &rows, plain)? {
            continue;
        }
        let known = reference(source, id, &rows, &lookup).unwrap_or(&Value::Null);
        let local = lite && configured.contains(id);
        if !local && known.get("type").is_some_and(|kind| kind != "chat") {
            continue;
        }
        if known.get("limit").is_some_and(|v| !v.is_object()) {
            return Err(Invalid);
        }
        let mut model = base(id, known, lite);
        let reported = if plain { Format::OpenAi } else { format };
        let first = rows[0];
        if !plain || !local {
            model["capabilities"] = capabilities::media(&rows, known, reported, lite)?;
        }
        match format {
            Format::LiteLlm if plain => {
                metadata::limit(&mut model, "context", &first["max_input_tokens"]);
                metadata::limit(&mut model, "output", &first["max_output_tokens"]);
            }
            Format::LiteLlm => capabilities::deployments(&mut model, &rows),
            Format::OpenRouter => capabilities::router(&mut model, first),
            Format::OpenAi => {}
        }
        capabilities::variants(&mut model, &rows, known, reported, lite)?;
        let upstream = if plain {
            id
        } else {
            first["litellm_params"]["model"].as_str().unwrap_or(id)
        };
        if lite && upstream.to_ascii_lowercase().contains("claude") {
            model["compatibility"]["cacheFormat"] = json!("anthropic");
        }
        let bytes = serde_json::to_vec(&model).map_err(|_| Invalid)?.len() + id.len();
        remaining = remaining.checked_sub(bytes as u64).ok_or(Invalid)?;
        models.insert(id.to_owned(), model);
    }
    Ok(models)
}
