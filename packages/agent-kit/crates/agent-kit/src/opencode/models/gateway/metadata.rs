//! Keep only known display, capability, pricing and limit fields.
//! Endpoint responses may contain provider credentials or internal deployment settings.
use super::{Format, Invalid, name};
use serde_json::{Value, json};

pub(super) fn strings(value: &Value) -> Result<Vec<&str>, Invalid> {
    value.as_array().ok_or(Invalid)?.iter().map(name).collect()
}

fn price(value: &Value) -> Option<f64> {
    let rate = value.as_f64().or_else(|| value.as_str()?.parse().ok())? * 1_000_000.0;
    (rate.is_finite() && rate >= 0.0).then_some(rate)
}

fn cost(model: &mut Value, rates: [&Value; 4]) {
    let [Some(input), Some(output), read, write] = rates.map(price) else {
        return;
    };
    model["cost"] = json!({"input":input,"output":output,
        "cache":{"read":read.unwrap_or(input),"write":write.unwrap_or(input)}});
}

pub(super) fn limit(model: &mut Value, field: &str, value: &Value) {
    if let Some(n) = value
        .as_u64()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
    {
        model["limit"][field] = n.into();
    }
}

pub(super) fn upstream(row: &Value) -> Option<&str> {
    row["litellm_params"]["model"]
        .as_str()
        .or_else(|| row["model_info"]["base_model"].as_str())
}

pub(super) fn chat(row: &Value, format: Format) -> Result<bool, Invalid> {
    let role = if format == Format::LiteLlm {
        &row["model_info"]["mode"]
    } else {
        &row["type"]
    };
    if role
        .as_str()
        .is_some_and(|kind| !matches!(kind, "chat" | "completion" | "responses" | "model"))
    {
        return Ok(false);
    }
    if format == Format::OpenRouter
        && let Some(output) = row["architecture"].get("output_modalities")
    {
        return Ok(strings(output)?.contains(&"text"));
    }
    Ok(true)
}

pub(super) fn router(model: &mut Value, row: &Value) -> Result<(), Invalid> {
    if let Some(label) = row["name"].as_str().filter(|s| super::valid(s)) {
        model["name"] = label.into();
    }
    let top = &row["top_provider"];
    limit(model, "context", &top["context_length"]);
    limit(model, "context", &row["context_length"]);
    limit(model, "output", &top["max_completion_tokens"]);
    if let Some(modes) = row["architecture"].get("input_modalities") {
        model["capabilities"]["input"] = json!(strings(modes)?);
    }
    if let Some(options) = row.get("supported_parameters") {
        let list = strings(options)?;
        model["capabilities"]["tools"] = list.contains(&"tools").into();
        model["capabilities"]["temperature"] = list.contains(&"temperature").into();
        let reasoning = list
            .iter()
            .any(|s| matches!(*s, "reasoning" | "reasoning_effort" | "include_reasoning"));
        model["capabilities"]["reasoning"] = json!({"supported":reasoning});
    }
    let prices = &row["pricing"];
    cost(
        model,
        [
            &prices["prompt"],
            &prices["completion"],
            &prices["input_cache_read"],
            &prices["input_cache_write"],
        ],
    );
    Ok(())
}

fn levels<'a>(rows: &[&'a Value], known: &'a Value) -> Result<Vec<&'a str>, Invalid> {
    let mut declared = None::<Vec<&str>>;
    let mut missing = false;
    for row in rows {
        if let Some(levels) = row["model_info"]
            .get("reasoning_effort_levels")
            .filter(|v| !v.is_null())
        {
            let next = strings(levels)?;
            if next.len() > 128
                || next.iter().collect::<std::collections::BTreeSet<_>>().len() != next.len()
            {
                return Err(Invalid);
            }
            if let Some(current) = &mut declared {
                current.retain(|s| next.contains(s));
            } else {
                declared = Some(next);
            }
        } else {
            missing = true;
        }
    }
    let list = if let Some(list) = declared {
        if missing { vec![] } else { list }
    } else if let Some(list) = known["capabilities"]["reasoning"].get("effort") {
        strings(list)?
    } else if known.is_object() {
        vec![]
    } else {
        vec!["low", "medium", "high"]
    };
    let mut unique = std::collections::BTreeSet::new();
    if list.len() > 128 || list.iter().any(|s| !unique.insert(*s)) {
        return Err(Invalid);
    }
    Ok(list)
}

pub(super) fn lite(model: &mut Value, rows: &[&Value], known: &Value) -> Result<(), Invalid> {
    let first = &rows[0]["model_info"];
    for (field, target) in [
        ("max_input_tokens", "context"),
        ("max_output_tokens", "output"),
    ] {
        let reported = rows.iter().filter_map(|row| {
            let info = &row["model_info"];
            info[field].as_u64().or_else(|| {
                if target == "context" {
                    info["max_tokens"].as_u64()
                } else {
                    None
                }
            })
        });
        if let Some(n) = reported.filter(|n| *n > 0).min() {
            limit(model, target, &n.into());
        }
    }
    let capability = |key: &str, fallback: bool| {
        rows.iter()
            .all(|r| r["model_info"][key].as_bool().unwrap_or(fallback))
    };
    let caps = &mut model["capabilities"];
    caps["tools"] = capability(
        "supports_function_calling",
        known["capabilities"]["tools"].as_bool().unwrap_or(false),
    )
    .into();
    let mut input = vec!["text"];
    for (format, key) in [("image", "supports_vision"), ("pdf", "supports_pdf_input")] {
        let default = known["capabilities"]["input"]
            .as_array()
            .is_some_and(|v| v.iter().any(|s| s == format));
        if capability(key, default) {
            input.push(format);
        }
    }
    caps["input"] = json!(input);
    let supported = rows
        .iter()
        .any(|row| row["model_info"]["reasoning_effort_levels"].is_array())
        || capability(
            "supports_reasoning",
            known["capabilities"]["reasoning"]["supported"] == true,
        );
    if supported {
        let efforts = levels(rows, known)?;
        caps["reasoning"] = json!({"supported":true,"effort":efforts});
        model["variants"] = Value::Array(
            efforts
                .iter()
                .map(|id| json!({"id":id, "settings":{"reasoningEffort":id}}))
                .collect(),
        );
        if let Some(effort) = first["default_reasoning_effort"].as_str()
            && efforts.contains(&effort)
            && rows
                .iter()
                .all(|r| r["model_info"]["default_reasoning_effort"] == effort)
        {
            model["settings"]["reasoningEffort"] = effort.into();
        }
    } else {
        caps["reasoning"] = json!({"supported":false});
    }
    cost(
        model,
        [
            &first["input_cost_per_token"],
            &first["output_cost_per_token"],
            &first["cache_read_input_token_cost"],
            &first["cache_creation_input_token_cost"],
        ],
    );
    Ok(())
}
