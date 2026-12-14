//! Strict YAML admission for configuration sources: one document, no
//! duplicate keys, merge keys, aliases, anchors, custom tags or nulls.

use super::{Error, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Largest source file Hub reads.
pub(crate) const MAX_FILE: usize = canonic_hub_skills::MAX_SOURCE_BYTES;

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

/// Parse an untyped source under the shared skill/configuration admission rules.
pub(crate) fn value(bytes: &[u8], file: &str) -> Result<Value> {
    canonic_hub_skills::yaml_value(bytes, file).map_err(Into::into)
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
        return "unsupported value".into();
    }
    if message.starts_with("invalid type") {
        return "wrong type".into();
    }
    "invalid value".into()
}
