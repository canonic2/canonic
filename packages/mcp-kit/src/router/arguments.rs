//! Project a flat argument contract and reconstruct the original after admission.

use super::{Route, failure};
use crate::{CatalogError, json, schema, tool::preview};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// An edit to one declared, top-level argument. The first name is always
/// the original field name. Apply related edits together in a single call.
pub enum Argument<'a> {
    /// Change the public spelling to an unused name.
    Rename(&'a str, &'a str),
    /// Omit an optional field from both the listing and the internal call.
    Hide(&'a str),
    /// Supply a constant from the server, keeping the field out of discovery.
    Bind(&'a str, Value),
}

#[derive(Default)]
struct Projection {
    private: HashSet<String>,
    aliases: HashMap<String, String>,
    bound: Map<String, Value>,
}

impl Route {
    /// Publishes a closed set of arguments and validates the reconstructed
    /// call against the original schema before invoking the callback.
    ///
    /// Use simple object roots with named properties and no schema references.
    /// Root examples and defaults are dropped. Supply sensitive dependencies
    /// through a closure so they stay outside argument data entirely.
    ///
    /// # Errors
    /// Refuses unsupported schemas, collisions, undeclared or repeated edits,
    /// hidden required fields, and constants that fail their property schema
    /// or exceed the combined argument byte limit.
    pub fn arguments<'a>(
        mut self,
        edits: impl IntoIterator<Item = Argument<'a>>,
    ) -> Result<Self, CatalogError> {
        let invalid = |problem: &str| CatalogError::Schema {
            tool: self.tool.name.clone(),
            field: "inputSchema",
            problem: problem.to_owned(),
        };
        let input = &mut self.tool.input_schema;

        if input["type"] != "object" || !preview::simple_object(input) {
            return Err(invalid(
                "argument edits need a simple object without references",
            ));
        }
        let contract =
            schema::PreparedSchema::new(input).map_err(|error| invalid(&error.to_string()))?;
        let mut required = input
            .get("required")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let properties = input
            .get_mut("properties")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| invalid("argument edits require declared properties"))?;
        if required
            .iter()
            .any(|name| !properties.contains_key(name.as_str().unwrap_or_default()))
        {
            return Err(invalid(
                "every required argument must have a property schema",
            ));
        }
        let mut projection = Projection::default();
        for edit in edits {
            projection
                .apply(edit, properties, &mut required)
                .map_err(invalid)?;
        }
        json::measure(&projection.bound, schema::MAX_VALUE_BYTES, &|| Ok(()))
            .map_err(|_| invalid("bound arguments exceed the value limit"))?;
        input["required"] = Value::Array(required);
        input["additionalProperties"] = Value::Bool(false);
        if let Some(root) = input.as_object_mut() {
            root.remove("default");
            root.remove("examples");
        }
        let callback = self.invoke;
        self.invoke = Box::new(move |mut call, context| {
            if !projection.restore(&mut call.arguments)
                || contract
                    .validate_checked(&call.arguments, "arguments", &|| context.check())
                    .is_err()
            {
                return failure("Cannot apply the server's argument mapping.");
            }
            callback(call, context)
        });
        Ok(self)
    }
}

impl Projection {
    fn apply(
        &mut self,
        edit: Argument<'_>,
        properties: &mut Map<String, Value>,
        required: &mut Vec<Value>,
    ) -> Result<(), &'static str> {
        let &name = match &edit {
            Argument::Rename(name, _) | Argument::Hide(name) | Argument::Bind(name, _) => name,
        };
        if self.aliases.contains_key(name) || !self.private.insert(name.to_owned()) {
            return Err("each original property can be edited only once");
        }
        let property = properties.remove(name).ok_or("unknown argument")?;
        let position = required.iter().position(|field| field == name);
        match edit {
            Argument::Rename(_, alias) => {
                if alias.is_empty()
                    || properties.contains_key(alias)
                    || self.private.contains(alias)
                {
                    return Err("argument alias must be nonempty and unused");
                }
                self.aliases.insert(alias.to_owned(), name.to_owned());
                properties.insert(alias.to_owned(), property);
                if let Some(index) = position {
                    required[index] = Value::String(alias.to_owned());
                }
            }
            Argument::Hide(_) if position.is_some() => {
                return Err("bind or retain required arguments");
            }
            Argument::Hide(_) => {}
            Argument::Bind(_, value) => {
                schema::validate(&property, &value)
                    .map_err(|_| "bound argument does not match its property")?;
                self.bound.insert(name.to_owned(), value);
                if let Some(index) = position {
                    required.remove(index);
                }
            }
        }
        Ok(())
    }

    fn restore(&self, value: &mut Value) -> bool {
        let Some(args) = value.as_object_mut() else {
            return false;
        };
        if args.keys().any(|name| self.private.contains(name)) {
            return false;
        }
        for (alias, source) in &self.aliases {
            if let Some(value) = args.remove(alias) {
                args.insert(source.clone(), value);
            }
        }
        args.extend(self.bound.clone());
        true
    }
}
