//! Only project known fields. Replies can contain prompts, paths and runtime settings.
use super::super::{Status, metadata, name};
use super::Discovery;
use serde_json::{Map, Value, json};

pub(super) type Models = Map<String, Value>;

pub(super) fn rows(value: &Value) -> Result<&[Value], Status> {
    value
        .as_array()
        .filter(|items| items.len() <= 1024)
        .map(Vec::as_slice)
        .ok_or(Status::Invalid)
}

pub(super) fn chat(label: &str, vision: bool, tools: bool) -> Value {
    let input: &[&str] = if vision {
        &["text", "image"]
    } else {
        &["text"]
    };
    json!({"type":"chat","name":label,"capabilities":{"input":input,"output":["text"],"tools":tools}})
}

fn insert(models: &mut Models, id: &str, model: Value) -> Result<(), Status> {
    if models.insert(id.to_owned(), model).is_some() {
        return Err(Status::Invalid);
    }
    Ok(())
}

pub(super) fn studio(list: &Value, discovery: Discovery) -> Result<Models, Status> {
    let mut models = Models::new();
    for row in rows(&list["models"])? {
        let kind = name(&row["type"]).map_err(|_| Status::Invalid)?;
        if !matches!(kind, "llm" | "decision") || row["key"] == "" {
            continue;
        }
        let id = name(&row["key"]).map_err(|_| Status::Invalid)?;
        let label = name(&row["display_name"]).unwrap_or(id);
        let capabilities = &row["capabilities"];
        let mut model = chat(
            label,
            capabilities["vision"]
                .as_bool()
                .unwrap_or(row["has_vision_adapter"] == true),
            capabilities["trained_for_tool_use"] == true,
        );
        if let Ok(family) = name(&row["architecture"]) {
            model["family"] = family.into();
        }
        if kind == "decision" {
            model["type"] = "decision".into();
            model["package"] = "@opencode/ai/providers/openai-compatible/decisions".into();
            model["capabilities"]["output"] = json!(["decision"]);
        }
        if let Some(options) = capabilities["reasoning"]["allowed_options"].as_array() {
            model["capabilities"]["reasoning"] =
                json!({"supported":options.iter().any(|option|option=="on")});
        }
        if discovery == Discovery::Complete
            || row["loaded_instances"].as_array().is_none_or(Vec::is_empty)
        {
            metadata::limit(&mut model, "context", &row["max_context_length"]);
        }
        if let Some(loaded) = row.get("loaded_instances") {
            for instance in rows(loaded)? {
                let context = &instance["config"]["context_length"];
                if let Some(n) = context.as_u64()
                    && model["limit"]["context"].as_u64().is_none_or(|max| n < max)
                {
                    metadata::limit(&mut model, "context", context);
                }
            }
        }
        insert(&mut models, id, model)?;
    }
    Ok(models)
}

pub(super) fn vllm(list: &Value) -> Result<Models, Status> {
    let mut models = Models::new();
    for row in rows(&list["data"])? {
        if row["owned_by"] != "vllm" || row["id"] == "" {
            continue;
        }
        let id = name(&row["id"]).map_err(|_| Status::Invalid)?;
        let mut model = chat(id, false, false);
        metadata::limit(&mut model, "context", &row["max_model_len"]);
        insert(&mut models, id, model)?;
    }
    Ok(models)
}
