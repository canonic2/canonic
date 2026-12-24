//! Claude Code model discovery and exact per-launch effort selection.
use crate::relay::{Result, error};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn invalid() -> crate::relay::Error {
    error(
        "claude_models",
        "Invalid or unsupported Claude model selection",
    )
}

fn valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.starts_with('-')
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The catalog belongs to the provider connection that answered this query.
pub struct Query(String);

impl Query {
    /// # Errors
    /// Rejects invalid request IDs.
    pub fn new(request: &str) -> Result<Self> {
        if !valid(request) {
            return Err(invalid());
        }
        Ok(Self(request.into()))
    }

    #[must_use]
    pub fn frame(&self) -> Value {
        json!({"type":"control_request","request_id":self.0,"request":{"subtype":"list_models"}})
    }

    /// Read the matching private control reply.
    ///
    /// # Errors
    /// Rejects unrelated, failed, malformed or ambiguous replies.
    pub fn finish(self, frame: &Value) -> Result<Catalog> {
        let reply = &frame["response"];
        if frame["type"] != "control_response"
            || reply["request_id"] != self.0
            || reply["subtype"] != "success"
        {
            return Err(invalid());
        }
        Catalog::read(&reply["response"]["models"])
    }
}

/// Advertised capabilities. A missing flag is unknown.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub value: String,
    pub resolved_model: Option<String>,
    pub display_name: String,
    pub description: String,
    pub supports_effort: Option<bool>,
    #[serde(default)]
    pub supported_effort_levels: Vec<String>,
    pub supports_fast_mode: Option<bool>,
    pub supports_auto_mode: Option<bool>,
    pub supports_adaptive_thinking: Option<bool>,
}

pub struct Catalog(Vec<Model>);

impl Catalog {
    /// Parse the models array from a verified initialization or discovery reply.
    ///
    /// # Errors
    /// Refuses malformed or oversized lists and duplicate native selections.
    pub fn read(models: &Value) -> Result<Self> {
        let rows = models
            .as_array()
            .filter(|rows| rows.len() <= 4096)
            .ok_or_else(invalid)?;
        let mut catalog = Vec::with_capacity(rows.len());
        let mut names = BTreeSet::new();
        for item in rows {
            let row = Model::deserialize(item).map_err(|_| invalid())?;
            if !valid(&row.value)
                || !names.insert(row.value.clone())
                || row.resolved_model.as_deref().is_some_and(|id| !valid(id))
                || row.display_name.len() > 4096
                || row.description.len() > 16384
                || row.supported_effort_levels.len() > 64
                || row
                    .supported_effort_levels
                    .iter()
                    .any(|level| !valid(level))
            {
                return Err(invalid());
            }
            catalog.push(row);
        }
        Ok(Self(catalog))
    }

    #[must_use]
    pub fn models(&self) -> &[Model] {
        &self.0
    }

    /// Prefer an exact menu value. A unique alias can advertise
    /// capabilities for an explicit wire ID. Keep the requested ID.
    ///
    /// # Errors
    /// Fails on an unknown or ambiguous model or unadvertised effort.
    pub fn select(&self, model: &str, effort: Option<&str>) -> Result<Selection> {
        let row = self
            .0
            .iter()
            .find(|row| row.value == model)
            .or_else(|| {
                let mut aliases = self
                    .0
                    .iter()
                    .filter(|row| row.resolved_model.as_deref() == Some(model));
                let first = aliases.next()?;
                aliases.next().is_none().then_some(first)
            })
            .ok_or_else(invalid)?;
        if effort.is_some_and(|level| {
            row.supports_effort == Some(false)
                || !row.supported_effort_levels.iter().any(|v| v == level)
        }) {
            return Err(invalid());
        }
        Selection::explicit(model, effort)
    }
}

/// An exact selection. Absence leaves the effort with the application and CLI.
pub struct Selection {
    model: String,
    effort: Option<String>,
}

impl Selection {
    /// Use host-supplied capabilities when the provider does not list a model.
    /// The host verifies support for the requested effort and model together.
    ///
    /// # Errors
    /// Rejects empty, option-like or malformed arguments.
    pub fn explicit(model: &str, effort: Option<&str>) -> Result<Self> {
        if !valid(model) || effort.is_some_and(|v| !valid(v)) {
            return Err(invalid());
        }
        Ok(Self {
            model: model.into(),
            effort: effort.map(str::to_owned),
        })
    }

    /// Append to a host command without converting an effort to another level.
    #[must_use]
    pub fn arguments(&self) -> Vec<&str> {
        let mut args = vec!["--model", self.model.as_str()];
        if let Some(level) = self.effort.as_deref() {
            args.extend(["--effort", level]);
        }
        args
    }

    /// Set model and effort on an editable launch without changing other options.
    ///
    /// # Errors
    /// Refuses an existing model or conflicting native arguments.
    #[cfg(feature = "sessions")]
    pub fn apply(&self, options: &mut crate::sessions::ClaudeOptions) -> Result<()> {
        if options.model.is_some()
            || options.arguments.iter().any(|arg| {
                let value = arg.to_string_lossy();
                matches!(value.as_ref(), "--model" | "--effort" | "--")
                    || value.starts_with("--model=")
                    || value.starts_with("--effort=")
            })
        {
            return Err(invalid());
        }
        options.model = Some(self.model.clone());
        if let Some(level) = &self.effort {
            options.arguments.push("--effort".into());
            options.arguments.push(level.into());
        }
        Ok(())
    }
}
