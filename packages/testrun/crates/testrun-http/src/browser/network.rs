//! Bounded shared network evidence projection.
use serde_json::{Value, json};
pub fn headers(value: &Value) -> Value {
    let pairs: Vec<(String, String)> = if let Some(map) = value.as_object() {
        map.iter()
            .filter_map(|(name, value)| value.as_str().map(|value| (name.clone(), value.into())))
            .collect()
    } else {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some((
                    entry["name"].as_str()?.into(),
                    entry["value"].as_str()?.into(),
                ))
            })
            .collect()
    };
    let mut budget = 0;
    let mut entries = Vec::new();
    let mut truncated = false;
    for (name, value) in pairs {
        let name = super::diagnostics::text(&name.to_ascii_lowercase()).0;
        let allowed = matches!(
            name.as_str(),
            "content-type"
                | "content-length"
                | "content-encoding"
                | "accept"
                | "accept-language"
                | "cache-control"
                | "date"
                | "vary"
        );
        let (value, cut) = if allowed {
            super::diagnostics::text(&value)
        } else {
            ("[redacted]".into(), false)
        };
        let size = name.len() + value.len() + 64;
        if entries.len() == 64 || budget + size > 8192 {
            truncated = true;
            break;
        }
        entries.push(json!({"name":name,"value":value,"redacted":!allowed,"truncated":cut}));
        budget += size;
    }
    json!({"entries":entries,"truncated":truncated,"policy":"allowlisted-metadata-values"})
}
