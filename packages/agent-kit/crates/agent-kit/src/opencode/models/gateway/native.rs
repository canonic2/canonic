//! Optional `OpenCode` conventions for private gateway inventories.
mod database;
mod pages;
mod projection;

use super::{Authentication, Endpoint, Invalid, name};
use crate::storage::LIMIT;
pub use database::{Database, Query};
pub(super) use pages::Pages;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub(super) fn configure(endpoint: &mut Endpoint, config: &mut Value) -> Result<(), Invalid> {
    let mut base = endpoint.url.clone();
    let path = base.path().strip_suffix("/models").ok_or(Invalid)?;
    let (path, provider) = match endpoint.authentication {
        Authentication::Portkey => (path, "portkey"),
        Authentication::Bifrost => (path, "bifrost"),
        Authentication::Kong => {
            let path = path.strip_suffix("/chat/completions").unwrap_or(path);
            if path.ends_with('/') {
                return Err(Invalid);
            }
            endpoint.url.set_path(&format!("{path}/models"));
            if config.get("package").is_some() {
                endpoint.key = Authentication::Bearer;
            }
            if let Some(models) = config["models"].as_object() {
                for model in models.values() {
                    if let Some(target) = model.get("modelID") {
                        name(target)?;
                    }
                }
            }
            (path, "kong")
        }
        Authentication::Bearer => return Err(Invalid),
    };
    let path = path.to_owned();
    base.set_path(&path);
    config["settings"]["baseURL"] = base.as_str().trim_end_matches('/').into();
    if config["settings"].get("provider").is_none() {
        config["settings"]["provider"] = provider.into();
    }
    if config.get("package").is_none() {
        config["package"] = "@opencode/ai/providers/openai-compatible".into();
    }
    endpoint.native = true;
    Ok(())
}

pub(super) fn normalize<'a>(
    kind: Authentication,
    config: &Value,
    items: Vec<Value>,
    lookup: impl Fn(Query<'_>) -> Option<&'a Value>,
) -> Result<Map<String, Value>, Invalid> {
    // Preserve first appearance while taking the last valid row for a deployment.
    let mut indices = BTreeMap::new();
    let mut unique = Vec::new();
    for row in items {
        let id = name(&row["id"])?;
        if let Some(&index) = indices.get(id) {
            unique[index] = row;
        } else {
            indices.insert(id.to_owned(), unique.len());
            unique.push(row);
        }
    }
    let mut models = Map::new();
    let mut budget = LIMIT;
    let mut publish = |id: &str, target: &str, row: &Value| -> Result<(), Invalid> {
        if let Some(model) = projection::model(kind, id, target, row, &lookup)? {
            let size = serde_json::to_vec(&model).map_err(|_| Invalid)?.len() + id.len();
            budget = budget.checked_sub(size as u64).ok_or(Invalid)?;
            models.insert(id.to_owned(), model);
        }
        Ok(())
    };
    for row in &unique {
        let id = name(&row["id"])?;
        let target = if kind == Authentication::Kong {
            config["models"][id]["modelID"].as_str().unwrap_or(id)
        } else {
            id
        };
        publish(id, target, row)?;
    }
    if kind == Authentication::Kong
        && let Some(configured) = config["models"].as_object()
    {
        for (id, model) in configured {
            if !indices.contains_key(id) {
                publish(id, model["modelID"].as_str().unwrap_or(id), &Value::Null)?;
            }
        }
    }
    Ok(models)
}
