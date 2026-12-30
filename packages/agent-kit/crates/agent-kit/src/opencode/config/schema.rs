//! Offline checks against a host-pinned `OpenCode` configuration schema and model list.
use super::{Invalid, Layer};
use crate::document;
use canonic_mcp_kit::schema::{DIALECT, MAX_SCHEMA_BYTES, MAX_VALUE_BYTES, PreparedSchema};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const CONFIG: &str = "https://opencode.ai/config.json";
pub const MODELS: &str = "https://models.dev/model-schema.json";
const KEY: &str = "AgentKitModelCatalog";
const PATH: &str = "/$defs/Config.ProviderEncoded/properties/discovery/properties/path/pattern";

// Both the standalone config and the linked API response use a negative
// lookahead. The linear-time matcher allows the equivalent optional tail.
pub(in crate::opencode) fn normalize_discovery_path(root: &mut Value) {
    if let Some(pattern) = root.pointer_mut(PATH)
        && pattern.as_str() == Some(r"^\/(?![/\\])[^\\\s]*$")
    {
        *pattern = json!(r"^/(?:[^/\\\s][^\\\s]*)?$");
    }
}

/// Keep the complete reviewed model list outside the per-document work budget.
pub struct Schema {
    template: Value,
    empty: PreparedSchema,
    models: BTreeSet<String>,
}

fn document_at(source: &str, limit: usize, id: &str) -> Result<Value, Invalid> {
    if source.len() > limit {
        return Err(Invalid);
    }
    let root = document::parse_json_object(source).map_err(|_| Invalid)?;
    if root["$schema"] != DIALECT || root["$id"] != id || !root["$defs"].is_object() {
        return Err(Invalid);
    }
    Ok(root)
}

fn catalog(source: &str) -> Result<BTreeSet<String>, Invalid> {
    let mut schema = document_at(source, MAX_VALUE_BYTES, MODELS)?;
    let model = schema.pointer_mut("/$defs/Model").ok_or(Invalid)?;
    if model["type"] != "string"
        || model.as_object().is_none_or(|m| {
            m.keys()
                .any(|k| !matches!(k.as_str(), "type" | "description" | "enum"))
        })
        || model.get("description").is_some_and(|v| !v.is_string())
    {
        return Err(Invalid);
    }
    let Value::Array(entries) = model.get_mut("enum").ok_or(Invalid)?.take() else {
        return Err(Invalid);
    };
    let mut ids = BTreeSet::new();
    for item in entries {
        let Value::String(id) = item else {
            return Err(Invalid);
        };
        if !ids.insert(id) {
            return Err(Invalid);
        }
    }
    if ids.is_empty() {
        return Err(Invalid);
    }
    Ok(ids)
}

impl Schema {
    /// Load trusted, strict JSON documents. No request is issued for either
    /// identity or for unresolved references.
    ///
    /// # Errors
    /// Refuses unsupported declarations, malformed documents, duplicate IDs
    /// and schemas beyond the offline validator's resource budgets.
    pub fn parse(config: &str, models: &str) -> Result<Self, Invalid> {
        let mut template = document_at(config, MAX_SCHEMA_BYTES, CONFIG)?;
        let root = template.as_object_mut().ok_or(Invalid)?;
        for name in ["allowComments", "allowTrailingCommas"] {
            if root.remove(name).is_some_and(|v| !v.is_boolean()) {
                return Err(Invalid);
            }
        }
        if template["type"] != "object" || template["$defs"].get(KEY).is_some() {
            return Err(Invalid);
        }
        normalize_discovery_path(&mut template);
        template["$defs"][KEY] = json!({"$id":MODELS,"$defs":{"Model":false}});
        let models = catalog(models)?;
        let empty = PreparedSchema::new(&template).map_err(|_| Invalid)?;
        Ok(Self {
            template,
            empty,
            models,
        })
    }

    /// Validate a private layer before merging or extracting policy.
    /// Includes object keys in case a declaration applies to property names.
    ///
    /// # Errors
    /// Rejects mismatches and resource exhaustion without returning private
    /// data, schema contents or the failing field name.
    pub fn validate(&self, layer: &Layer) -> Result<(), Invalid> {
        let mut matches = BTreeSet::new();
        collect(layer.document(), &self.models, &mut matches);
        if matches.is_empty() {
            return self.empty.validate(layer.document()).map_err(|_| Invalid);
        }
        let mut schema = self.template.clone();
        schema["$defs"][KEY]["$defs"]["Model"] = json!({"type":"string","enum":matches});
        PreparedSchema::new(&schema)
            .map_err(|_| Invalid)?
            .validate(layer.document())
            .map_err(|_| Invalid)
    }
}

// A string enum can only match string literals present in this instance.
// Projecting the intersection preserves every assertion, even under "not"
// and "oneOf", without bundling megabytes of unused names in each validator.
fn collect<'a>(value: &'a Value, ids: &BTreeSet<String>, result: &mut BTreeSet<&'a str>) {
    match value {
        Value::Object(entries) => {
            for (key, item) in entries {
                if ids.contains(key) {
                    result.insert(key);
                }
                collect(item, ids, result);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect(item, ids, result);
            }
        }
        Value::String(text) if ids.contains(text) => {
            result.insert(text);
        }
        _ => {}
    }
}
