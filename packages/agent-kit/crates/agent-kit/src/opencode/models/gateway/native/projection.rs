//! Derive only model metadata and protocol-specific variant IDs. Never
//! inherit another provider's settings, credentials or custom requests.
use super::{Authentication, Invalid, Query, name};
use serde_json::{Value, json};

fn other(kind: Authentication, label: &str) -> bool {
    let label = label.to_ascii_lowercase();
    let extra: &[&str] = if kind == Authentication::Portkey {
        &["transcribe", "image-gen"]
    } else {
        &[
            "transcri",
            "image",
            "audio",
            "realtime",
            "speech",
            "container",
        ]
    };
    ["embed", "rerank", "moderation", "whisper", "tts", "dall-e"]
        .iter()
        .chain(extra)
        .any(|part| label.contains(part))
}

fn modality(row: &Value, direction: &str, mode: &str) -> bool {
    row["architecture"][direction]
        .as_array()
        .is_some_and(|list| list.iter().any(|v| v == mode))
}

pub(super) fn model<'a>(
    kind: Authentication,
    id: &str,
    target: &str,
    row: &Value,
    lookup: &impl Fn(Query<'_>) -> Option<&'a Value>,
) -> Result<Option<Value>, Invalid> {
    let (prefix, bare) = target
        .split_once('/')
        .filter(|(p, _)| !p.is_empty())
        .map_or((None, target), |(head, tail)| (Some(head), tail));
    let portkey = kind == Authentication::Portkey;
    let kong = kind == Authentication::Kong;
    let tenant = prefix.filter(|p| p.starts_with('@'));
    let candidates = match kind {
        Authentication::Portkey => [
            row["slug"].as_str(),
            row["canonical_slug"].as_str(),
            Some(if tenant.is_some() { bare } else { target }),
        ],
        Authentication::Bifrost => [Some(bare), None, None],
        Authentication::Kong => [Some(target), prefix.map(|_| bare), None],
        Authentication::Bearer => return Err(Invalid),
    };
    let mut names = Vec::new();
    for candidate in candidates.into_iter().flatten() {
        if super::super::valid(candidate) && !names.contains(&candidate) {
            names.push(candidate);
        }
    }
    let known = names.iter().find_map(|&key| {
        lookup(Query {
            id: key,
            prefix: if portkey { None } else { prefix },
            gateway: Some(kind),
        })
    });
    if !kong
        && known.map_or_else(
            || {
                names.iter().any(|label| other(kind, label))
                    || (!portkey
                        && row["architecture"]["output_modalities"].is_array()
                        && !modality(row, "output_modalities", "text"))
            },
            |v| v.get("type").is_some_and(|ty| ty != "chat"),
        )
    {
        return Ok(None);
    }
    let claude = !kong
        && names
            .iter()
            .any(|label| label.to_ascii_lowercase().contains("claude"));
    let mut model = json!({
        "name":id,"modelID":target,"type":"chat","cost":[],"variants":[],
        "time":{"released":0},"status":"active","limit":{"context":200_000,"output":32_000},
        "capabilities":{"tools":true,"input":["text"],"output":["text"]}
    });
    if kong || (!portkey && modality(row, "input_modalities", "image")) {
        model["capabilities"]["input"] = json!(["text", "image"]);
    }
    if let Some(known) = known {
        let label = known["name"].as_str().unwrap_or(id);
        model["name"] = match kind {
            Authentication::Kong => label.to_owned(),
            Authentication::Portkey => {
                tenant.map_or_else(|| label.to_owned(), |s| format!("{label} ({s})"))
            }
            _ => prefix.map_or_else(|| id.to_owned(), |s| format!("{label} ({s})")),
        }
        .into();
        inherit(&mut model, known, kind, claude)?;
    }
    if claude {
        model["compatibility"] = json!({"cacheFormat":"anthropic"});
    }
    if kind == Authentication::Bifrost {
        bifrost(&mut model, row);
    }
    Ok(Some(model))
}

fn inherit(
    model: &mut Value,
    known: &Value,
    kind: Authentication,
    claude: bool,
) -> Result<(), Invalid> {
    let kong = kind == Authentication::Kong;
    for key in ["family", "limit", "time", "status", "cost", "type"] {
        if (kong && matches!(key, "cost" | "status")) || (!kong && key == "type") {
            continue;
        }
        if let Some(field) = known.get(key) {
            if key == "limit" && !field.is_object() {
                return Err(Invalid);
            }
            model[key].clone_from(field);
        }
    }
    let caps = &mut model["capabilities"];
    for key in ["input", "output", "tools", "temperature"] {
        if let Some(field) = known["capabilities"].get(key) {
            if kong && key == "input" {
                caps[key] = Value::Array(
                    field
                        .as_array()
                        .ok_or(Invalid)?
                        .iter()
                        .filter(|v| *v == "text" || *v == "image")
                        .cloned()
                        .collect(),
                );
            } else if !kong || key != "output" {
                caps[key].clone_from(field);
            }
        }
    }
    if let Some(variants) = known["variants"].as_array().filter(|v| !v.is_empty())
        && !(claude && kind == Authentication::Portkey)
    {
        let mut ids = Vec::new();
        if kong {
            if variants.len() > 128 {
                return Err(Invalid);
            }
            for variant in variants {
                let id = name(&variant["id"])?;
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        } else {
            ids.extend(["low", "medium", "high"]);
        }
        model["variants"] = Value::Array(
            ids.into_iter()
                .map(|id| json!({"id":id,"settings":{"reasoningEffort":id}}))
                .collect(),
        );
    }
    Ok(())
}

fn bifrost(model: &mut Value, row: &Value) {
    let count = |key: &str| {
        let value = row[key].as_f64()?.floor();
        if !(1.0..=9_007_199_254_740_991.0).contains(&value) {
            return None;
        }
        // Floored and range checked above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Some(value as u64)
    };
    for (field, limit) in [
        (
            "context",
            count("context_length").or_else(|| count("max_input_tokens")),
        ),
        ("input", count("max_input_tokens")),
        ("output", count("max_output_tokens")),
    ] {
        if let Some(n) = limit {
            model["limit"][field] = n.into();
        }
    }
    let rate = |key: &str| {
        let n = row["pricing"][key].as_str()?.trim().parse::<f64>().ok()?;
        let scaled = (n * 1e12).round() / 1e6;
        (n >= 0.0 && scaled.is_finite()).then_some(scaled)
    };
    if let (Some(input), Some(output)) = (rate("prompt"), rate("completion")) {
        model["cost"] = json!([{"input":input,"output":output,"cache":{
            "read":rate("input_cache_read").unwrap_or(input),
            "write":rate("input_cache_write").unwrap_or(input)
        }}]);
    }
}
