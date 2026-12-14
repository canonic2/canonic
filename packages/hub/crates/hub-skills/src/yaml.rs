//! Strict YAML admission for configuration sources: one document, no
//! duplicate keys, merge keys, aliases, anchors, custom tags or nulls.

use super::{Error, Result};
use serde_json::Value;

/// Largest source file Hub reads.
pub const MAX_FILE: usize = 1024 * 1024;

/// Parse `bytes` as one untyped mapping under the same admission rules.
pub fn value(bytes: &[u8], file: &str) -> Result<Value> {
    if bytes.len() > MAX_FILE {
        return Err(Error::invalid(file, "", "file exceeds 1 MiB"));
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| Error::invalid(file, "", "file is not UTF-8"))?;
    let options = serde_saphyr::options! {
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        strict_booleans: true,
        reject_unsupported_tags: true,
        with_snippet: false,
        budget: serde_saphyr::budget! {
            max_depth: 32, max_documents: 1, max_nodes: 50_000,
            max_events: 100_000, max_aliases: 0, max_anchors: 0,
            max_total_scalar_bytes: MAX_FILE,
        },
    };
    let value: Value = serde_saphyr::from_str_with_options(text, options).map_err(|error| {
        let field = error.location().map_or_else(String::new, |location| {
            format!("line {}, column {}", location.line(), location.column())
        });
        Error::invalid(
            file,
            field,
            "invalid YAML (check syntax, duplicate keys, aliases, tags and limits)",
        )
    })?;
    if !value.is_object() {
        return Err(Error::invalid(file, "", "expected a mapping"));
    }
    reject_null(&value, String::new(), file)?;
    Ok(value)
}

fn reject_null(value: &Value, path: String, file: &str) -> Result<()> {
    match value {
        Value::Null => Err(Error::invalid(
            file,
            path,
            "null is not a value; omit the field or use an explicit reset",
        )),
        Value::Object(map) => map
            .iter()
            .try_for_each(|(key, value)| reject_null(value, format!("{path}.{key}"), file)),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(index, value)| reject_null(value, format!("{path}[{index}]"), file)),
        _ => Ok(()),
    }
}
