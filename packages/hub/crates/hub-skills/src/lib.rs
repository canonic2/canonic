//! Skill source resolution and native bundle preparation. Publication and
//! durable ownership remain with the shared agent-configuration publisher.

mod adapters;
mod error;
pub mod model;
mod plan;
mod render;
mod yaml;

pub use adapters::Adapter;
pub use error::{Error, Result};
pub use render::Budget;
pub use yaml::{MAX_FILE as MAX_SOURCE_BYTES, value as yaml_value};

/// Largest native file one compilation returns.
const FILE_LIMIT: usize = 16 * 1024 * 1024;

use crate::model::{Manifest, Settings, Values};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path},
};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub bytes: Vec<u8>,
    pub execute_bits: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    pub id: String,
    pub files: BTreeMap<String, File>,
    pub local: bool,
}

#[derive(Clone, Debug)]
pub struct Skill {
    manifest: Manifest,
    bundle: Bundle,
    body: String,
    templated: bool,
    explicit_files: bool,
    values: BTreeMap<String, Value>,
    private: bool,
}

impl Skill {
    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    #[must_use]
    pub fn values(&self) -> &BTreeMap<String, Value> {
        &self.values
    }

    #[must_use]
    pub fn private(&self) -> bool {
        self.private
    }
}

#[must_use]
pub fn invalid(id: &str, field: &str, message: &str) -> Error {
    Error::invalid(format!("skill {id}"), field, message)
}

#[must_use]
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn identifier(name: &str) -> bool {
    name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub fn safe_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.contains('\\')
        || path.contains(':')
        || path.contains(['<', '>', '"', '|', '?', '*'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|p| p.is_empty() || p.ends_with('.') || p.ends_with(' '))
        || !Path::new(path)
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
    {
        return Err(invalid(
            "bundle",
            "path",
            "expected a normalized bundle-relative path",
        ));
    }
    for part in path.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        {
            return Err(invalid("bundle", "path", "reserved native path"));
        }
    }
    Ok(())
}

pub fn path_key(path: &str) -> String {
    path.nfc()
        .flat_map(char::to_uppercase)
        .collect::<String>()
        .nfc()
        .collect()
}

fn frontmatter<'a>(text: &'a str, id: &str) -> Result<(Option<Value>, &'a str)> {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Ok((None, text));
    };
    let end = rest
        .split_inclusive('\n')
        .scan(0, |offset, line| {
            let start = *offset;
            *offset += line.len();
            Some((start, line.trim_end_matches(['\r', '\n'])))
        })
        .find(|(_, line)| *line == "---")
        .map(|(offset, _)| offset)
        .ok_or_else(|| invalid(id, "frontmatter", "missing closing delimiter"))?;
    let header = yaml::value(&rest.as_bytes()[..end], &format!("skill {id}"))?;
    let body = rest[end..].split_once('\n').map_or("", |(_, body)| body);
    Ok((Some(header), body))
}

fn parse(bundle: &Bundle) -> Result<Skill> {
    let id = &bundle.id;
    let plain = bundle.files.get("SKILL.md");
    let template = bundle.files.get("SKILL.md.tftpl");
    let templated = template.is_some();
    if plain.is_some() == templated {
        return Err(invalid(
            id,
            "entry",
            "provide exactly one SKILL.md or SKILL.md.tftpl",
        ));
    }
    let text = std::str::from_utf8(&plain.or(template).expect("one entry").bytes)
        .map_err(|_| invalid(id, "entry", "entry must be UTF-8"))?;
    let (header, body) = frontmatter(text, id)?;
    if templated && header.is_some() {
        return Err(invalid(
            id,
            "entry",
            "template entry contains a body only; put metadata in skill.yml",
        ));
    }
    let mut raw = if let Some(file) = bundle.files.get("skill.yml") {
        yaml::value(&file.bytes, &format!("skill {id}/skill.yml"))?
    } else {
        if templated {
            return Err(invalid(id, "manifest", "templates require skill.yml"));
        }
        if bundle.files.keys().any(|p| {
            p.starts_with("custom/") || p.rsplit_once('.').is_some_and(|(_, ext)| ext == "tftpl")
        }) {
            return Err(invalid(
                id,
                "files",
                "custom/ and .tftpl require an explicit manifest",
            ));
        }
        json!({"schema_version":1})
    };
    merge_frontmatter(&mut raw, header, id)?;
    let manifest: Manifest = serde_json::from_value(raw).map_err(|_| {
        invalid(
            id,
            "manifest",
            "invalid skill schema; check required fields, types and unknown fields",
        )
    })?;
    if manifest.schema_version != 1 || manifest.name != *id {
        return Err(invalid(
            id,
            "name",
            "schema must be 1 and name must match the source directory",
        ));
    }
    Ok(Skill {
        manifest,
        bundle: bundle.clone(),
        body: body.to_owned(),
        templated,
        explicit_files: bundle.files.contains_key("skill.yml"),
        values: BTreeMap::new(),
        private: bundle.local,
    })
}

fn merge_frontmatter(raw: &mut Value, header: Option<Value>, id: &str) -> Result<()> {
    if let Some(header) = header {
        let fields = header.as_object().expect("YAML mapping");
        for (key, value) in fields {
            let (key, value) = match key.as_str() {
                "name" | "description" | "license" | "compatibility" | "metadata" => {
                    (key.as_str(), value.clone())
                }
                "disable-model-invocation" | "user-invocable" => {
                    let v = value
                        .as_bool()
                        .ok_or_else(|| invalid(id, key, "expected a boolean"))?;
                    let field = if key == "user-invocable" {
                        "user"
                    } else {
                        "automatic"
                    };
                    let v = if key == "user-invocable" { v } else { !v };
                    if raw.get("invocation").is_some_and(|v| !v.is_object()) {
                        return Err(invalid(id, "invocation", "expected a mapping"));
                    }
                    if let Some(existing) = raw.get("invocation").and_then(|v| v.get(field))
                        && existing != &json!(v)
                    {
                        return Err(invalid(id, key, "conflicting source declarations"));
                    }
                    if raw.get("invocation").is_none() {
                        raw["invocation"] = json!({});
                    }
                    raw["invocation"][field] = json!(v);
                    continue;
                }
                _ => {
                    return Err(invalid(
                        id,
                        key,
                        "unknown Hub frontmatter; use a source adapter or a typed host extension",
                    ));
                }
            };
            if raw.get(key).is_some_and(|v| v != &value) {
                return Err(invalid(id, key, "conflicting source declarations"));
            }
            raw[key] = value;
        }
    }
    Ok(())
}

fn inactive(
    bundle: &Bundle,
    settings: Option<&Settings>,
    agents: &[String],
) -> Result<Option<Skill>> {
    let Some(file) = bundle.files.get("skill.yml") else {
        return Ok(None);
    };
    let raw = yaml::value(&file.bytes, &format!("skill {}/skill.yml", bundle.id))?;
    // A plain entry can supply missing common metadata. That source still
    // needs its header read, even if it will not be rendered.
    let Ok(mut manifest) = serde_json::from_value::<Manifest>(raw) else {
        return Ok(None);
    };
    if let Some(settings) = settings {
        manifest.apply(settings);
    }
    if manifest.enabled
        && manifest.packages.as_ref().is_none_or(|v| !v.is_empty())
        && agents
            .iter()
            .any(|host| manifest.agents.as_ref().is_none_or(|v| v.contains(host)))
    {
        return Ok(None);
    }
    if manifest.schema_version != 1 || manifest.name != bundle.id {
        return Err(invalid(
            &bundle.id,
            "name",
            "schema must be 1 and name must match the source directory",
        ));
    }
    Ok(Some(Skill {
        manifest,
        bundle: bundle.clone(),
        body: String::new(),
        templated: bundle.files.contains_key("SKILL.md.tftpl"),
        explicit_files: true,
        values: BTreeMap::new(),
        private: bundle.local,
    }))
}

fn validate(skill: &Skill, packages: &[String], known_hosts: &[String]) -> Result<()> {
    let m = &skill.manifest;
    let id = &m.name;
    if m.description.trim().is_empty() || m.description.len() > 1024 {
        return Err(invalid(
            id,
            "description",
            "description must contain 1–1024 bytes",
        ));
    }
    adapters::validate_extensions(skill)?;
    let extension_hosts: Vec<_> = m.extensions.keys().cloned().collect();
    for hosts in m.agents.iter().chain(std::iter::once(&extension_hosts)) {
        let mut seen = BTreeSet::new();
        for host in hosts {
            if !known_hosts.contains(host) || !seen.insert(host) {
                return Err(invalid(id, "agents", "unknown or duplicate host ID"));
            }
        }
    }
    if let Some(bindings) = &m.packages {
        let mut seen = BTreeSet::new();
        for name in bindings {
            if !packages.contains(name) || !seen.insert(name) {
                return Err(invalid(id, "packages", "unknown or duplicate package"));
            }
        }
    }
    if m.enabled && !m.invocation.user && !m.invocation.automatic {
        return Err(invalid(
            id,
            "invocation",
            "disable the skill with enabled: false",
        ));
    }
    if m.variables.len() > 128 || m.arguments.items.len() > 64 {
        return Err(invalid(id, "manifest", "too many variables or arguments"));
    }
    let mut names = BTreeSet::new();
    let mut optional = false;
    for arg in &m.arguments.items {
        if !identifier(&arg.name)
            || arg.name == "all"
            || !names.insert(&arg.name)
            || (optional && arg.required)
        {
            return Err(invalid(
                id,
                "arguments",
                "arguments need unique names and required items before optional items",
            ));
        }
        optional |= !arg.required;
    }
    validate_values(skill)
}

fn validate_values(skill: &Skill) -> Result<()> {
    let m = &skill.manifest;
    let id = &m.name;
    for (name, variable) in &m.variables {
        if !identifier(name)
            || !matches!(
                variable.kind.as_str(),
                "string"
                    | "boolean"
                    | "number"
                    | "list(string)"
                    | "list(boolean)"
                    | "list(number)"
                    | "map(string)"
            )
            || variable
                .default
                .as_ref()
                .is_some_and(|v| !variable.accepts(v))
        {
            return Err(invalid(
                id,
                &format!("variables.{name}"),
                "invalid declaration or default type",
            ));
        }
        if let Some(value) = skill.values.get(name)
            && !variable.accepts(value)
        {
            return Err(invalid(
                id,
                &format!("values.{name}"),
                "value does not match its declared type",
            ));
        }
    }
    for name in skill.values.keys() {
        if !m.variables.contains_key(name) {
            return Err(invalid(
                id,
                &format!("values.{name}"),
                "undeclared variable",
            ));
        }
    }
    if serde_json::to_vec(&skill.values)
        .map_err(|_| invalid(id, "values", "invalid values"))?
        .len()
        > yaml::MAX_FILE
    {
        return Err(invalid(id, "values", "effective values exceed 1 MiB"));
    }
    Ok(())
}

pub fn resolve(
    shared: &BTreeMap<String, Bundle>,
    local: &BTreeMap<String, Bundle>,
    values: &BTreeMap<String, Values>,
    settings: &BTreeMap<String, Settings>,
    packages: &[String],
    agents: &[String],
    known_hosts: &[String],
) -> Result<BTreeMap<String, Skill>> {
    let mut bundles: BTreeMap<&str, &Bundle> =
        shared.iter().map(|(id, b)| (id.as_str(), b)).collect();
    bundles.extend(local.iter().map(|(id, b)| (id.as_str(), b)));
    if bundles.len() > 2048 {
        return Err(invalid(
            "source set",
            "capacity",
            "effective skill count exceeds 2048",
        ));
    }
    for id in values.keys().chain(settings.keys()) {
        if !bundles.contains_key(id.as_str()) {
            return Err(invalid(id, "settings", "names no shared or private skill"));
        }
    }
    let mut skills = BTreeMap::new();
    for (id, bundle) in bundles {
        let mut skill = match inactive(bundle, settings.get(id), agents)? {
            Some(skill) => skill,
            None => parse(bundle)?,
        };
        if let Some(settings) = settings.get(id) {
            skill.manifest.apply(settings);
            skill.private = true;
        }
        skill.values = skill
            .manifest
            .variables
            .iter()
            .filter_map(|(k, v)| v.default.clone().map(|v| (k.clone(), v)))
            .collect();
        if let Some(v) = values.get(id) {
            skill.values.extend(v.values.clone());
        }
        if let Some(v) = settings.get(id) {
            skill.values.extend(v.values.clone());
        }
        validate(&skill, packages, known_hosts)?;
        skills.insert(id.to_owned(), skill);
    }
    Ok(skills)
}

#[must_use]
pub fn inventory(skills: &BTreeMap<String, Skill>) -> Value {
    skills.iter().map(|(id,s)| json!({"id":id,"private":s.private,"enabled":s.manifest.enabled,
        "agents":s.manifest.agents,"packages":s.manifest.packages,"values":if s.private {json!("<private>")} else {json!(s.values)},
        "source":if s.bundle.local {"local"} else {"shared"},"templated":s.templated})).collect()
}

/// One admitted bundle relative to the host-selected destination.
pub struct Compilation {
    pub files: BTreeMap<String, File>,
    pub notes: Vec<String>,
}

/// Compile one package instance. Reuse the budget for all instances of a skill/host.
/// Variables are explicit JSON data; templates have no ambient file or environment access.
pub fn compile(
    skill: &Skill,
    host: &str,
    variables: &BTreeMap<String, Value>,
    budget: &mut Budget<'_>,
) -> Result<Compilation> {
    let adapter = Adapter::get(host)?;
    let variables = variables
        .iter()
        .map(|(key, value)| (key.clone(), render::value(value)))
        .collect();
    let (files, notes) = plan::bundle(skill, adapter, host, &variables, budget)?;
    Ok(Compilation { files, notes })
}

#[cfg(test)]
mod tests;
