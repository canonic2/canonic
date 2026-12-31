//! Digest-scoped Ollama inspections. Retain only projected capabilities,
//! never templates, licenses or full model metadata.
use super::super::{metadata, name};
use super::{
    Discovery, Status,
    cards::{self, Models},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Cache = BTreeMap<String, (String, Option<Value>)>;

fn inspect(details: &Value, discovery: Discovery) -> Result<Option<Value>, Status> {
    if discovery == Discovery::OpenCode && details.get("capabilities").is_none() {
        return Ok(None);
    }
    let capabilities = metadata::strings(&details["capabilities"]).map_err(|_| Status::Invalid)?;
    if !capabilities.contains(&"completion") {
        return Ok(None);
    }
    let mut model = cards::chat(
        "",
        capabilities.contains(&"vision"),
        capabilities.contains(&"tools"),
    );
    model["capabilities"]["reasoning"] = json!({"supported":capabilities.contains(&"thinking")});
    if let Ok(family) = name(&details["details"]["family"]) {
        model["family"] = family.into();
    }
    let info = &details["model_info"];
    if discovery == Discovery::Complete
        && let Ok(architecture) = name(&info["general.architecture"])
    {
        metadata::limit(
            &mut model,
            "context",
            &info[format!("{architecture}.context_length")],
        );
    }
    if model["limit"]["context"].is_null()
        && let Some(fields) = info.as_object()
    {
        for (key, length) in fields {
            if key.ends_with(".context_length") {
                metadata::limit(&mut model, "context", length);
                if !model["limit"]["context"].is_null() {
                    break;
                }
            }
        }
    }
    Ok(Some(model))
}

pub(super) fn models(
    list: &Value,
    cache: &mut Cache,
    discovery: Discovery,
    mut show: impl FnMut(&str) -> Result<Value, Status>,
) -> Result<Models, Status> {
    let mut names = BTreeSet::new();
    let mut models = Models::new();
    let mut next = Cache::new();
    let mut tags: Vec<_> = cards::rows(&list["models"])?.iter().collect();
    if discovery == Discovery::OpenCode {
        tags.sort_by(|a, b| a["model"].as_str().cmp(&b["model"].as_str()));
    }
    for entry in tags {
        let key = entry.get("model").unwrap_or(&entry["name"]);
        if key == "" {
            continue;
        }
        let id = name(key).map_err(|_| Status::Invalid)?;
        if !names.insert(id) {
            return Err(Status::Invalid);
        }
        let digest = name(&entry["digest"]).ok();
        let saved = cache
            .get(id)
            .filter(|(previous, _)| Some(previous.as_str()) == digest);
        let card = if let Some((_, model)) = saved {
            model.clone()
        } else {
            match show(id) {
                Ok(details) => inspect(&details, discovery)?,
                Err(Status::Unavailable) if discovery == Discovery::OpenCode => continue,
                Err(other) => return Err(other),
            }
        };
        if let Some(hash) = digest {
            next.insert(id.into(), (hash.into(), card.clone()));
        }
        if let Some(mut model) = card {
            model["name"] = name(&entry["name"]).unwrap_or(id).into();
            if model.get("family").is_none()
                && let Ok(family) = name(&entry["details"]["family"])
            {
                model["family"] = family.into();
            }
            models.insert(id.into(), model);
        }
    }
    *cache = next;
    Ok(models)
}
