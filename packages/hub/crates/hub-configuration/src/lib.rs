//! Owns the project configuration (`hub.yml` and `hub.local.yml`): models,
//! static validation, overlays, version conversion and tokens. Hub owns file writes.

pub mod copy_patterns;
pub mod environment;
pub mod graph;
mod hash;
pub mod hooks;
pub mod location;
mod migration;
pub mod model;
mod schema;
pub mod secrets;
mod shorthand;
pub mod tags;
pub mod tokens;
mod validation;
pub use validation::{
    docker_label, reserved as reserved_environment, validate_compose_argv,
    validate_compose_command, validate_compose_service, variable as variable_name,
};

use std::collections::BTreeMap;

use canonic_agent_kit::document::{GIT_CONFLICT_MESSAGE, git_conflict_line};
use serde::Serialize;
use serde_json::Value;

pub use crate::model::Recipe;

/// The shared or local editor schema for the project configuration language.
#[must_use]
pub fn schema(local: bool) -> Value {
    schema::document(local)
}

pub const MAX_BYTES: usize = 1024 * 1024;
const MAX_COMPOSE_PROJECT_PREFIX: usize = 64;
/// Command, job and Compose startup timeouts have no upper bound: the author
/// chooses how long their work may run.
const MAX_OPERATION_TIMEOUT_MS: u64 = u64::MAX;
const MAX_READINESS_TIMEOUT_MS: u64 = 86_400_000;

#[must_use]
pub fn member_route_name(target: &str, member: &str) -> String {
    format!("{target}-{member}")
}

/// A diagnostic never includes source snippets or resolved environment values.
#[derive(Debug, thiserror::Error, Serialize)]
#[error("{source_file}: {field}: {message}")]
pub struct Error {
    pub source_file: String,
    pub field: String,
    pub message: String,
}

impl Error {
    pub fn new(file: &str, field: &str, message: impl Into<String>) -> Self {
        Self {
            source_file: file.into(),
            field: field.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Input {
    pub file: String,
    pub sha256: String,
}

pub struct Configuration {
    pub recipe: ValidatedRecipe,
    pub inputs: Vec<Input>,
    pub provenance: BTreeMap<String, String>,
    /// The files it was read from; `None` for parsed text.
    pub location: Option<location::Location>,
}

/// Immutable parsed content and the graph validated with that exact content.
/// Deref permits reads; edits require a plain clone and fresh validation.
#[derive(Debug)]
pub struct ValidatedRecipe {
    recipe: Recipe,
    graph: Option<graph::Graph>,
}

impl std::ops::Deref for ValidatedRecipe {
    type Target = Recipe;
    fn deref(&self) -> &Recipe {
        &self.recipe
    }
}

impl serde::Serialize for ValidatedRecipe {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.recipe.serialize(serializer)
    }
}

impl ValidatedRecipe {
    pub fn select(&self, roots: &[String], detach: bool) -> Result<graph::Selection, graph::Error> {
        self.graph()?.select(roots, detach)
    }

    pub fn graph(&self) -> Result<&graph::Graph, graph::Error> {
        self.graph.as_ref().ok_or_else(|| graph::Error {
            field: "/version".into(),
            message: "explicit target graphs require configuration version 2".into(),
        })
    }

    #[must_use]
    pub fn into_recipe(self) -> Recipe {
        self.recipe
    }
}

impl Configuration {
    /// Identity of a target and the exact project configuration inputs it will use.
    pub fn target_fingerprint(&self, target: &str) -> serde_json::Result<String> {
        let inputs: Vec<_> = self.inputs.iter().map(|input| &input.sha256).collect();
        serde_json::to_vec(&(target, inputs)).map(|bytes| hash::digest(&bytes))
    }

    /// Parse, merge and validate the project configuration. Version 1 files
    /// are converted to version 2 in memory; the files are never rewritten.
    ///
    /// # Panics
    /// Panics if a recipe's typed serialization violates its infallible JSON contract.
    pub fn parse(
        base: &str,
        local: Option<&str>,
        overrides: &BTreeMap<String, String>,
    ) -> Result<Self, Error> {
        let mut value = parse_yaml(base, "hub.yml", false)?;
        if value["hooks"].get("allow_commands").is_some() {
            return Err(Error::new(
                "hub.yml",
                "/hooks/allow_commands",
                "command hook approval belongs in hub.local.yml",
            ));
        }
        let legacy = value.get("version") == Some(&Value::from(1));
        if !legacy && value.get("version") != Some(&Value::from(2)) {
            return Err(Error::new("hub.yml", "/version", "version must be 2"));
        }
        let normalize = if legacy {
            migration::upgrade
        } else {
            shorthand::normalize
        };
        let mut provenance = BTreeMap::new();
        provenance_of(&value, "", "hub.yml", &mut provenance);
        // With no overlay/invocation edits, the final validation is the same
        // input. Edited configurations still validate their base independently.
        if local.is_some() || !overrides.is_empty() {
            let (mut base, mut provenance) = (value.clone(), provenance.clone());
            normalize(&mut base, &mut provenance)?;
            typed(&base, &provenance)?;
        }
        let mut inputs = vec![input("hub.yml", base)];
        if let Some(text) = local {
            let overlay = parse_yaml(text, "hub.local.yml", true)?;
            if overlay.get("version") != value.get("version") {
                return Err(Error::new(
                    "hub.local.yml",
                    "/version",
                    "version must match hub.yml",
                ));
            }
            check_kinds(&value, &overlay)?;
            secrets::check_overlay(&value, &overlay)?;
            merge(&mut value, overlay, "", &mut provenance);
            inputs.push(input("hub.local.yml", text));
        }
        normalize(&mut value, &mut provenance)?;
        for (key, text) in overrides {
            value
                .as_object_mut()
                .ok_or_else(|| Error::new("hub.yml", "/", "expected a mapping"))?
                .entry("env")
                .or_insert_with(|| Value::Object(serde_json::Map::default()))
                .as_object_mut()
                .ok_or_else(|| Error::new("hub.local.yml", "/env", "expected a mapping"))?
                .insert(key.clone(), Value::String(text.clone()));
            provenance.insert(format!("/env/{}", pointer(key)), "invocation".into());
        }
        if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > MAX_BYTES) {
            return Err(Error::new(
                "effective configuration",
                "/",
                "effective configuration exceeds 1 MiB",
            ));
        }
        let recipe = typed(&value, &provenance)?;
        let mut defaults = BTreeMap::new();
        provenance_of(
            &serde_json::to_value(&recipe).expect("recipe serialization is infallible"),
            "",
            "default",
            &mut defaults,
        );
        for (field, source) in defaults {
            provenance.entry(field).or_insert(source);
        }
        Ok(Self {
            recipe,
            inputs,
            provenance,
            location: None,
        })
    }

    /// Return redacted configuration and input provenance.
    ///
    /// # Panics
    /// Panics if typed recipe serialization violates its JSON object contract.
    #[must_use]
    pub fn inspection(&self) -> Value {
        let mut value =
            serde_json::to_value(&self.recipe).expect("recipe serialization is infallible");
        for command in value["commands"]
            .as_object_mut()
            .into_iter()
            .flatten()
            .map(|(_, command)| command)
        {
            command
                .as_object_mut()
                .expect("command object")
                .remove("requires");
        }
        redact(&mut value);
        serde_json::json!({"configuration":value,"inputs":self.inputs,"provenance":self.provenance,"runtime_resolved":false})
    }
}

fn input(file: &str, text: &str) -> Input {
    Input {
        file: file.into(),
        sha256: hash::digest(text.as_bytes()),
    }
}

fn parse_yaml(text: &str, file: &str, local: bool) -> Result<Value, Error> {
    if text.len() > MAX_BYTES {
        return Err(Error::new(file, "/", "file exceeds 1 MiB"));
    }
    let options = serde_saphyr::options! {
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        strict_booleans: true,
        reject_unsupported_tags: true,
        with_snippet: false,
        budget: serde_saphyr::budget! {
            max_depth: 32, max_documents: 1, max_nodes: 50_000,
            max_events: 100_000, max_aliases: 0, max_anchors: 0,
            max_total_scalar_bytes: MAX_BYTES,
        },
    };
    let value: Value = serde_saphyr::from_str_with_options(text, options).map_err(|error| {
        if let Some(line) = git_conflict_line(text) {
            return Error::new(file, &format!("line {line}"), GIT_CONFLICT_MESSAGE);
        }
        let field = error.location().map_or_else(
            || "/".into(),
            |location| format!("line {}, column {}", location.line(), location.column()),
        );
        Error::new(
            file,
            &field,
            "invalid YAML (check syntax, duplicate keys, aliases, tags and limits)",
        )
    })?;
    if !value.is_object() {
        return Err(Error::new(file, "/", "expected a mapping"));
    }
    reject_null(&value, "", local, file)?;
    Ok(value)
}

fn reject_null(value: &Value, path: &str, local: bool, file: &str) -> Result<(), Error> {
    match value {
        Value::Null => {
            return Err(Error::new(
                file,
                path,
                "null is only allowed for local environment removal",
            ));
        }
        Value::Object(map) => {
            for (key, value) in map {
                if !(local && environment_path(path) && value.is_null()) {
                    reject_null(value, &format!("{path}/{}", pointer(key)), local, file)?;
                }
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                reject_null(value, &format!("{path}/{index}"), local, file)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn typed(value: &Value, provenance: &BTreeMap<String, String>) -> Result<ValidatedRecipe, Error> {
    if value.get("version") == Some(&Value::from(2)) {
        for (section, fields) in [
            ("services", &["lifecycle", "timeout_ms"][..]),
            ("commands", &["requires"][..]),
        ] {
            for (name, entry) in value
                .get(section)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                for field in fields {
                    if entry.get(*field).is_some() {
                        let path = format!("/{section}/{}/{field}", pointer(name));
                        return Err(Error::new(
                            source_of(provenance, &path),
                            &path,
                            "field is not part of configuration version 2; use services, finite commands and explicit depends_on conditions",
                        ));
                    }
                }
            }
        }
    }
    let mut recipe: Recipe = serde_path_to_error::deserialize(value.clone()).map_err(|error| {
        let field = format!(
            "/{}",
            error
                .path()
                .iter()
                .map(|segment| match segment {
                    serde_path_to_error::Segment::Seq { index } => index.to_string(),
                    serde_path_to_error::Segment::Map { key } => pointer(key),
                    serde_path_to_error::Segment::Enum { variant } => pointer(variant),
                    serde_path_to_error::Segment::Unknown => "?".into(),
                })
                .collect::<Vec<_>>()
                .join("/")
        );
        let source = source_of(provenance, &field);
        let diagnostic = error.inner().to_string();
        let message = if diagnostic.starts_with("unknown field ")
            || diagnostic.starts_with("missing field ")
        {
            diagnostic
        } else if let Some((_, expected)) = diagnostic.rsplit_once(", expected ") {
            format!("invalid field or value; expected {expected}")
        } else {
            "invalid field, type or required key; see `hub config schema`".into()
        };
        Error::new(source, &field, message)
    })?;
    for service in recipe.services.values_mut() {
        if service.kind == model::Kind::Process {
            service.cwd.get_or_insert_with(|| ".".into());
            if recipe.version == 1 {
                service
                    .lifecycle
                    .get_or_insert(model::Lifecycle::LongRunning);
            }
        }
    }
    let graph = validation::validate(&recipe)
        .map_err(|(field, message)| Error::new(source_of(provenance, &field), &field, message))?;
    Ok(ValidatedRecipe { recipe, graph })
}

fn source_of<'a>(provenance: &'a BTreeMap<String, String>, path: &str) -> &'a str {
    let mut current = path;
    loop {
        if let Some(file) = provenance.get(current) {
            return file;
        }
        if let Some((parent, _)) = current.rsplit_once('/') {
            current = parent;
        } else {
            return "hub.yml";
        }
    }
}

fn pointer(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn environment_path(path: &str) -> bool {
    let parts: Vec<_> = path.split('/').skip(1).collect();
    matches!(
        parts.as_slice(),
        ["env"] | ["services" | "commands", _, "env"]
    )
}

fn provenance_of(value: &Value, path: &str, file: &str, output: &mut BTreeMap<String, String>) {
    output.insert(path.into(), file.into());
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                provenance_of(value, &format!("{path}/{}", pointer(key)), file, output);
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                provenance_of(value, &format!("{path}/{index}"), file, output);
            }
        }
        _ => {}
    }
}

fn check_kinds(base: &Value, overlay: &Value) -> Result<(), Error> {
    if let Some(services) = overlay.get("services").and_then(Value::as_object) {
        for (name, service) in services {
            let old = base["services"][name].as_object().and_then(|service| {
                service
                    .get("kind")
                    .and_then(Value::as_str)
                    .or_else(|| shorthand::process_kind(service))
            });
            if let (Some(old), Some(new)) = (old, service["kind"].as_str())
                && old != new
            {
                return Err(Error::new(
                    "hub.local.yml",
                    &format!("/services/{}/kind", pointer(name)),
                    "local overlays cannot change service kind",
                ));
            }
        }
    }
    Ok(())
}

fn clear_provenance(provenance: &mut BTreeMap<String, String>, path: &str) {
    let prefix = format!("{path}/");
    provenance.retain(|entry, _| entry != path && !entry.starts_with(&prefix));
}

fn merge(base: &mut Value, overlay: Value, path: &str, provenance: &mut BTreeMap<String, String>) {
    // Changing a readiness discriminator replaces only the old check, retaining
    // independent options such as timeout_ms. Timeout-only overlays still merge.
    if path.starts_with("/services/")
        && path.ends_with("/ready")
        && path.split('/').count() == 4
        && let (Some(base), Some(overlay)) = (base.as_object_mut(), overlay.as_object())
        && ["http", "tcp", "exec", "compose"]
            .iter()
            .any(|key| overlay.contains_key(*key))
    {
        for key in ["http", "tcp", "exec", "compose"] {
            if !overlay.contains_key(key) {
                base.remove(key);
                clear_provenance(provenance, &format!("{path}/{key}"));
            }
        }
    }
    if let (Some(base), Some(overlay)) = (base.as_object_mut(), overlay.as_object()) {
        provenance.insert(path.into(), "hub.local.yml".into());
        for (key, value) in overlay {
            let child = format!("{path}/{}", pointer(key));
            if environment_path(path) && value.is_null() {
                base.remove(key);
                clear_provenance(provenance, &child);
            } else if let Some(existing) = base.get_mut(key) {
                merge(existing, value.clone(), &child, provenance);
            } else {
                let mut created = if value.is_object() {
                    Value::Object(serde_json::Map::new())
                } else {
                    Value::Null
                };
                merge(&mut created, value.clone(), &child, provenance);
                base.insert(key.clone(), created);
            }
        }
    } else {
        clear_provenance(provenance, path);
        *base = overlay;
        provenance_of(base, path, "hub.local.yml", provenance);
    }
}

fn redact(value: &mut Value) {
    redact_fields(value);
    for section in ["services", "commands"] {
        if let Some(entities) = value.get_mut(section).and_then(Value::as_object_mut) {
            for entity in entities.values_mut() {
                redact_fields(entity);
            }
        }
    }
}

fn redact_fields(entity: &mut Value) {
    for step in entity
        .pointer_mut("/compose/steps")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(argv) = step.get_mut("exec").and_then(Value::as_array_mut) {
            for arg in argv {
                *arg = Value::String("<redacted>".into());
            }
        }
    }
    for field in ["/env", "/command", "/ready/http/url", "/ready/exec/command"] {
        if let Some(value) = entity.pointer_mut(field) {
            match value {
                Value::Object(map) => {
                    for value in map.values_mut() {
                        *value = Value::String("<redacted>".into());
                    }
                }
                Value::Array(values) => {
                    for value in values {
                        *value = Value::String("<redacted>".into());
                    }
                }
                _ => *value = Value::String("<redacted>".into()),
            }
        }
    }
}

#[cfg(test)]
mod tests;
