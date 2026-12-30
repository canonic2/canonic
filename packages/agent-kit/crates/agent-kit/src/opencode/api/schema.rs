//! Offline admission of JSON bodies against a selected `OpenAPI` schema.
//! Use [`Contract`] for path, query, JSON and success status checks.
//! The application owns authentication, server identity, media type and byte limits.
mod contract;
pub mod router;
use super::{Api, Error};
use canonic_mcp_kit::schema::{MAX_SCHEMA_BYTES, PreparedSchema};
pub use contract::Contract;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone)]
pub struct Body(PreparedSchema);

impl Body {
    /// Validate private JSON without returning schema values in errors.
    ///
    /// # Errors
    /// Refuse values outside the declared shape or the validation budget.
    pub fn check(&self, value: &Value) -> Result<(), Error> {
        self.0.validate(value).map_err(|_| Error::Parameters)
    }
}

impl Api<'_> {
    /// Compile just the local JSON Schema dependencies of one named definition.
    /// Do not fetch references.
    ///
    /// # Errors
    /// Refuses unknown names, unsupported keywords or references, and excessive schemas.
    pub fn component(&self, name: &str) -> Result<Body, Error> {
        self.compile(&json!({"$ref":format!("#/components/schemas/{name}")}))
    }

    /// Compile the JSON request body declared for an operation.
    ///
    /// # Errors
    /// Returns an error for missing JSON schemas and unavailable references.
    pub fn input(&self, operation: &str) -> Result<Body, Error> {
        let op = self.operations.get(operation).ok_or(Error::Operation)?;
        self.compile(&op.definition["requestBody"]["content"]["application/json"]["schema"])
    }

    /// Compile an explicitly declared JSON response for an operation and status.
    /// Empty, binary and event-stream responses have separate framing.
    ///
    /// # Errors
    /// Returns an error for unsupported or missing JSON schemas.
    pub fn output(&self, operation: &str, status: u16) -> Result<Body, Error> {
        let op = self.operations.get(operation).ok_or(Error::Operation)?;
        self.compile(&op.definition["responses"][status.to_string()]["content"]["application/json"]["schema"])
    }

    fn compile(&self, source: &Value) -> Result<Body, Error> {
        let mut pending = BTreeSet::new();
        let mut remaining = MAX_SCHEMA_BYTES;
        let mut root = linked(source, &mut pending, &mut remaining)?;
        let mut definitions = json!({});
        while let Some(name) = pending.pop_first() {
            if definitions.get(&name).is_some() {
                continue;
            }
            let schema = &self.components[&name];
            definitions[&name] = linked(schema, &mut pending, &mut remaining)?;
        }
        if definitions.as_object().is_some_and(|d| !d.is_empty()) {
            root["$defs"] = definitions;
            crate::opencode::config::schema::normalize_discovery_path(&mut root);
        }
        PreparedSchema::new(&root)
            .map(Body)
            .map_err(|_| Error::Catalog)
    }
}

fn linked(
    value: &Value,
    pending: &mut BTreeSet<String>,
    remaining: &mut usize,
) -> Result<Value, Error> {
    if !value.is_object() && !value.is_boolean() {
        return Err(Error::Catalog);
    }
    let bytes = serde_json::to_vec(value).map_err(|_| Error::Catalog)?;
    *remaining = remaining.checked_sub(bytes.len()).ok_or(Error::Catalog)?;
    let mut schema = value.clone();
    rewrite(&mut schema, pending)?;
    Ok(schema)
}

fn rewrite(schema: &mut Value, pending: &mut BTreeSet<String>) -> Result<(), Error> {
    if schema.is_boolean() {
        return Ok(());
    }
    let fields = schema.as_object_mut().ok_or(Error::Catalog)?;
    if [
        "$defs",
        "definitions",
        "$id",
        "$anchor",
        "$dynamicRef",
        "$dynamicAnchor",
    ]
    .iter()
    .any(|key| fields.contains_key(*key))
    {
        return Err(Error::Catalog);
    }
    for (key, value) in fields {
        match key.as_str() {
            "$ref" => {
                let name = value
                    .as_str()
                    .and_then(|s| s.strip_prefix("#/components/schemas/"))
                    .filter(|s| super::segment(s))
                    .ok_or(Error::Catalog)?;
                pending.insert(name.to_string());
                *value = Value::String(format!("#/$defs/{name}"));
            }
            "properties" | "patternProperties" | "dependentSchemas" => {
                for item in value.as_object_mut().ok_or(Error::Catalog)?.values_mut() {
                    rewrite(item, pending)?;
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
                for item in value.as_array_mut().ok_or(Error::Catalog)? {
                    rewrite(item, pending)?;
                }
            }
            "items"
            | "contains"
            | "if"
            | "then"
            | "else"
            | "not"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "propertyNames"
            | "contentSchema" => rewrite(value, pending)?,
            _ => {}
        }
    }
    Ok(())
}
