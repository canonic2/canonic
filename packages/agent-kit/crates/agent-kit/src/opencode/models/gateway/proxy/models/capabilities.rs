//! Resolve capabilities across every deployment for one proxy alias.
use super::{Format, Invalid, Value, json, metadata, name};

fn consensus(rows: &[&Value], key: &str) -> Option<bool> {
    let mut values = rows.iter().map(|row| row["model_info"][key].as_bool());
    if values.clone().all(|value| value.is_none()) {
        None
    } else {
        Some(values.all(|value| value == Some(true)))
    }
}

pub(super) fn media(
    rows: &[&Value],
    known: &Value,
    format: Format,
    lite: bool,
) -> Result<Value, Invalid> {
    let first = rows[0];
    let caps = &known["capabilities"];
    let reported = |key| {
        if format == Format::LiteLlm {
            consensus(rows, key)
        } else {
            None
        }
    };
    let mut tools = reported("supports_function_calling");
    let mut image = reported("supports_vision");
    let mut pdf = reported("supports_pdf_input");
    if format == Format::OpenRouter {
        if let Some(inputs) = first["architecture"]
            .get("input_modalities")
            .filter(|v| !v.is_null())
        {
            let list = metadata::strings(inputs)?;
            image = Some(list.contains(&"image"));
            pdf = Some(list.contains(&"pdf") || list.contains(&"file"));
        }
        if let Some(fields) = first.get("supported_parameters").filter(|v| !v.is_null()) {
            tools = Some(metadata::strings(fields)?.contains(&"tools"));
        }
    }
    let mut input = vec!["text"];
    if image.is_none() && pdf.is_none() {
        image = Some(
            caps["input"]
                .as_array()
                .is_some_and(|list| list.iter().any(|v| v == "image")),
        );
    }
    if image == Some(true) {
        input.push("image");
    }
    if pdf == Some(true) {
        input.push("pdf");
    }
    let tools = tools.or_else(|| caps["tools"].as_bool()).unwrap_or(!lite);
    let mut out = json!({"input":input,"output":["text"],"tools":tools});
    if let Some(value) = caps["temperature"].as_bool() {
        out["temperature"] = json!(value);
    }
    Ok(out)
}

fn costs(model: &mut Value, values: [&Value; 4], strings: bool) {
    let [Some(input), Some(output), read, write] = values.map(|v| {
        let price: f64 = if strings {
            v.as_str()?.parse().ok()?
        } else {
            v.as_f64()?
        };
        let rate = (price * 1e12).round() / 1e6;
        (rate.is_finite() && rate >= 0.0).then_some(rate)
    }) else {
        return;
    };
    model["cost"] = json!([{"input":input,"output":output,
        "cache":{"read":read.unwrap_or(input),"write":write.unwrap_or(input)}}]);
}

pub(super) fn deployments(model: &mut Value, rows: &[&Value]) {
    for (key, field) in [
        ("max_input_tokens", "context"),
        ("max_output_tokens", "output"),
    ] {
        if let Some(n) = rows
            .iter()
            .filter_map(|row| row["model_info"][key].as_u64())
            .filter(|n| *n > 0)
            .min()
        {
            metadata::limit(model, field, &json!(n));
        }
    }
    let first = &rows[0]["model_info"];
    costs(
        model,
        [
            &first["input_cost_per_token"],
            &first["output_cost_per_token"],
            &first["cache_read_input_token_cost"],
            &first["cache_creation_input_token_cost"],
        ],
        false,
    );
}

pub(super) fn router(model: &mut Value, row: &Value) {
    metadata::limit(model, "input", &row["max_input_tokens"]);
    metadata::limit(model, "context", &row["max_input_tokens"]);
    metadata::limit(model, "context", &row["context_length"]);
    metadata::limit(
        model,
        "output",
        &row["top_provider"]["max_completion_tokens"],
    );
    metadata::limit(model, "output", &row["max_output_tokens"]);
    let price = &row["pricing"];
    costs(
        model,
        [
            &price["prompt"],
            &price["completion"],
            &price["input_cache_read"],
            &price["input_cache_write"],
        ],
        true,
    );
}

fn declared<'a>(rows: &[&'a Value]) -> Result<Option<Vec<&'a str>>, Invalid> {
    let mut shared = None::<Vec<&str>>;
    let mut missing = false;
    for row in rows {
        let raw = &row["model_info"]["reasoning_effort_levels"];
        if raw.is_null() {
            missing = true;
            continue;
        }
        let levels = metadata::strings(raw)?;
        if levels.len() > 128 {
            return Err(Invalid);
        }
        if let Some(current) = &mut shared {
            current.retain(|level| levels.contains(level));
        } else {
            shared = Some(levels);
        }
    }
    if missing && shared.is_some() {
        return Ok(Some(vec![]));
    }
    Ok(shared)
}

pub(super) fn variants(
    model: &mut Value,
    rows: &[&Value],
    known: &Value,
    format: Format,
    lite: bool,
) -> Result<(), Invalid> {
    let (mut enabled, mut reported) = if format == Format::LiteLlm {
        (consensus(rows, "supports_reasoning"), declared(rows)?)
    } else {
        (None, None)
    };
    if format == Format::OpenRouter {
        if let Some(params) = rows[0]["supported_parameters"].as_array() {
            enabled = Some(
                params
                    .iter()
                    .any(|v| v == "reasoning" || v == "reasoning_effort"),
            );
        }
        if let Some(list) = rows[0]["reasoning"].get("supported_efforts") {
            reported = Some(metadata::strings(list)?);
        }
    }
    if reported.is_none()
        && let Some(variants) = known["variants"].as_array().filter(|v| !v.is_empty())
    {
        reported = Some(
            variants
                .iter()
                .map(|v| name(&v["id"]))
                .collect::<Result<_, _>>()?,
        );
    }
    if !enabled.unwrap_or(reported.is_some()) {
        return Ok(());
    }
    let mut efforts = reported.unwrap_or_else(|| vec!["low", "medium", "high"]);
    if efforts.len() > 128 {
        return Err(Invalid);
    }
    let mut seen = std::collections::BTreeSet::new();
    efforts.retain(|level| *level != "default" && seen.insert(*level));
    if lite
        && format == Format::LiteLlm
        && let Some(default) = rows[0]["model_info"]["default_reasoning_effort"].as_str()
        && efforts.contains(&default)
        && rows
            .iter()
            .all(|r| r["model_info"]["default_reasoning_effort"] == default)
    {
        model["settings"]["reasoningEffort"] = json!(default);
    }
    model["variants"] = efforts
        .into_iter()
        .map(|id| json!({"id":id,"settings":{"reasoningEffort":id}}))
        .collect();
    Ok(())
}
