//! Strict YAML admission for configuration sources: one document, no
//! duplicate keys, merge keys, aliases, anchors, custom tags or nulls.

use super::{Error, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Largest source file Hub reads.
pub(crate) const MAX_FILE: usize = 1024 * 1024;

/// Parse `bytes` as one typed document from `file`, naming the failing field.
pub(crate) fn parse<T: DeserializeOwned>(bytes: &[u8], file: &str) -> Result<T> {
    let value = value(bytes, file)?;
    serde_path_to_error::deserialize(value).map_err(|error| {
        let field = error.path().to_string();
        let message = schema_message(&error.into_inner().to_string());
        Error::invalid(
            file,
            if field == "." { String::new() } else { field },
            message,
        )
    })
}

/// Parse `bytes` as one untyped mapping under the same admission rules.
pub(crate) fn value(bytes: &[u8], file: &str) -> Result<Value> {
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

/// Serde's messages can quote the offending value; keep only its shape.
fn schema_message(message: &str) -> String {
    if let Some(rest) = message.strip_prefix("unknown field `") {
        let name = rest.split('`').next().unwrap_or_default();
        return format!("unknown field `{name}`");
    }
    if message.starts_with("missing field") {
        return message.split(" at ").next().unwrap_or(message).into();
    }
    if message.starts_with("unknown variant") {
        let expected = message
            .split_once("expected ")
            .map_or("", |(_, expected)| expected);
        return format!("unsupported value; expected {expected}");
    }
    if message.starts_with("invalid type") {
        let expected = message
            .split_once("expected ")
            .map_or("", |(_, expected)| expected);
        return format!("wrong type; expected {expected}");
    }
    "invalid value".into()
}
