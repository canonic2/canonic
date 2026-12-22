//! Host-specific skill rendering and portable bundle admission.
mod destinations;
pub use canonic_agent_kit_core::{HostIdentity, Scope};
pub use destinations::{destination, readers};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path},
};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{file}{}: {message}", if field.is_empty() { String::new() } else { format!(" at {field}") })]
    Invalid {
        file: String,
        field: String,
        message: String,
    },
    #[error("{0}")]
    CapabilityUnavailable(String),
}
impl Error {
    pub fn invalid(
        file: impl Into<String>,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Invalid {
            file: file.into(),
            field: field.into(),
            message: message.into(),
        }
    }
}
pub type Result<T> = std::result::Result<T, Error>;

#[must_use]
pub fn invalid(id: &str, field: &str, message: &str) -> Error {
    Error::invalid(format!("skill {id}"), field, message)
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Invocation {
    #[serde(default = "yes")]
    pub automatic: bool,
    #[serde(default = "yes")]
    pub user: bool,
}

impl Default for Invocation {
    fn default() -> Self {
        Self {
            automatic: true,
            user: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ArgumentMode {
    #[default]
    Native,
    Context,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Arguments {
    #[serde(default)]
    pub mode: ArgumentMode,
    #[serde(default)]
    pub items: Vec<Argument>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Argument {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    #[serde(default = "yes")]
    pub required: bool,
    pub metadata: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Argument(String),
}

/// Resolved fields required to encode a skill. Source resolution belongs to the caller.
pub struct Metadata<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub license: Option<&'a str>,
    pub compatibility: Option<&'a str>,
    pub metadata: &'a BTreeMap<String, String>,
    pub invocation: &'a Invocation,
    pub arguments: &'a Arguments,
    pub extensions: &'a BTreeMap<String, Extension>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub bytes: Vec<u8>,
    pub execute_bits: u32,
}

/// Validate a relative skill file path.
///
/// # Errors
/// Returns an error for an empty, nonportable or escaping path.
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

#[derive(Default)]
pub struct Output {
    pub files: BTreeMap<String, File>,
    paths: BTreeSet<String>,
}

impl Output {
    fn remove(&mut self, path: &str) {
        self.files.remove(path);
        self.paths.remove(&path_key(path));
    }
}

/// Add a file to the rendered skill.
///
/// # Errors
/// Returns an error on an unsafe path or a collision with another file.
pub fn insert(output: &mut Output, path: &str, file: File, id: &str) -> Result<()> {
    safe_path(path)?;
    let normalized = path_key(path);
    if normalized
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext == "TFTPL")
        || normalized == "SKILL.YML"
        || normalized.starts_with("CUSTOM/")
        || normalized
            .split('/')
            .any(|p| p.starts_with('.') || p == "AGENTS.MD" || p == "CLAUDE.MD")
    {
        return Err(invalid(id, path, "reserved native output path"));
    }
    let prefix = format!("{normalized}/");
    let mut parent = normalized.as_str();
    let mut ancestor = false;
    while let Some((path, _)) = parent.rsplit_once('/') {
        ancestor |= output.paths.contains(path);
        parent = path;
    }
    if ancestor
        || output.paths.contains(&normalized)
        || output
            .paths
            .range(prefix.clone()..)
            .next()
            .is_some_and(|path| path.starts_with(&prefix))
    {
        return Err(invalid(
            id,
            path,
            "duplicate, nonportable or overlapping native output path",
        ));
    }
    output.paths.insert(normalized);
    output.files.insert(path.to_owned(), file);
    Ok(())
}

#[derive(Clone, Copy)]
pub enum Adapter {
    Claude,
    Codex,
    Gemini,
    Agy,
    CopilotCli,
    Opencode,
    Cursor,
}

fn non_empty_text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|v| !v.trim().is_empty() && v.len() <= 1024)
}

/// Check native extension keys and values before rendering.
///
/// # Errors
/// Returns an error for unknown or malformed extension metadata.
pub fn validate_extensions(skill: &Metadata<'_>) -> Result<()> {
    for (host, extension) in skill.extensions {
        for (key, value) in &extension.metadata {
            let valid = match (host.as_str(), key.as_str()) {
                ("claude", "argument-hint" | "model" | "agent")
                | ("copilot-cli", "argument-hint") => non_empty_text(value),
                ("claude", "context") => value.as_str() == Some("fork"),
                ("claude", "effort") => value
                    .as_str()
                    .is_some_and(|v| matches!(v, "low" | "medium" | "high" | "xhigh" | "max")),
                ("claude", "allowed-tools" | "disallowed-tools")
                | ("copilot-cli", "allowed-tools") => value
                    .as_array()
                    .is_some_and(|v| v.iter().all(Value::is_string)),
                ("codex", "interface") => value.as_object().is_some_and(|v| {
                    v.iter().all(|(k, v)| {
                        matches!(
                            k.as_str(),
                            "display_name"
                                | "short_description"
                                | "default_prompt"
                                | "brand_color"
                                | "icon_small"
                                | "icon_large"
                        ) && v.is_string()
                    })
                }),
                ("cursor", "paths") => {
                    non_empty_text(value)
                        || value
                            .as_array()
                            .is_some_and(|v| !v.is_empty() && v.iter().all(non_empty_text))
                }
                _ => false,
            };
            if !valid {
                return Err(invalid(
                    skill.name,
                    &format!("extensions.{host}.{key}"),
                    "unknown native field or invalid field type",
                ));
            }
        }
        if host == "claude"
            && extension.metadata.contains_key("agent")
            && extension.metadata.get("context").and_then(Value::as_str) != Some("fork")
        {
            return Err(invalid(
                skill.name,
                "extensions.claude.agent",
                "agent requires context: fork",
            ));
        }
    }
    Ok(())
}

impl Adapter {
    /// Look up the skill adapter for a host.
    ///
    /// # Errors
    /// Returns an error if the host has no supported skill format.
    pub fn get(host: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|adapter| adapter.id() == host)
            .ok_or_else(|| {
                Error::CapabilityUnavailable(format!("{host}: no skill adapter for this host"))
            })
    }

    /// The hosts with reviewed skill rendering.
    pub const ALL: [Self; 7] = [
        Self::Claude,
        Self::Codex,
        Self::Gemini,
        Self::Agy,
        Self::CopilotCli,
        Self::Opencode,
        Self::Cursor,
    ];

    /// Shared identity of the host that reads this skill format.
    #[must_use]
    pub const fn host(self) -> &'static HostIdentity {
        match self {
            Self::Claude => &HostIdentity::CLAUDE,
            Self::Codex => &HostIdentity::CODEX,
            Self::Gemini => &HostIdentity::GEMINI,
            Self::Agy => &HostIdentity::AGY,
            Self::CopilotCli => &HostIdentity::COPILOT_CLI,
            Self::Opencode => &HostIdentity::OPENCODE,
            Self::Cursor => &HostIdentity::CURSOR,
        }
    }

    /// The canonical host ID for registration and discovery.
    #[must_use]
    pub const fn id(self) -> &'static str {
        self.host().id
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        self.host().name
    }

    fn supports_automatic_invocation(self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::CopilotCli | Self::Cursor
        )
    }

    fn supports_user_invocation(self) -> bool {
        matches!(self, Self::Claude | Self::CopilotCli)
    }

    #[must_use]
    pub fn supports_package_scope(self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::Opencode | Self::Cursor
        )
    }

    #[must_use]
    pub fn capabilities(self) -> Value {
        json!({
            "automatic_invocation": self.supports_automatic_invocation(),
            "user_invocation": self.supports_user_invocation(),
            "argument_substitution": matches!(self, Self::Claude),
            "supporting_file_arguments": false,
            "package_scope": self.supports_package_scope(),
        })
    }

    /// Escape literal text for a native skill entry.
    ///
    /// # Errors
    /// Returns an error for a substitution that cannot be emitted literally.
    pub fn literal(
        self,
        text: &str,
        skill: &Metadata<'_>,
        entry: bool,
        file: &str,
    ) -> Result<String> {
        if !entry || !matches!(self, Self::Claude) {
            return Ok(text.to_owned());
        }
        // Vendor-documented backslash escaping preserves literal argument tokens.
        // Session/directory substitutions have no verified equivalent escape.
        let mut rest = text;
        let mut escaped = String::new();
        while let Some((prefix, tail)) = rest.split_once('$') {
            escaped.push_str(prefix);
            let token = tail
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or_default();
            if tail.starts_with("{CLAUDE_") || tail.starts_with("{PLUGIN_") {
                return Err(invalid(
                    skill.name,
                    file,
                    "native session/directory substitution has no verified literal escape",
                ));
            }
            if token == "ARGUMENTS"
                || token.starts_with(|c: char| c.is_ascii_digit())
                || skill.arguments.items.iter().any(|a| a.name == token)
            {
                escaped.push('\\');
            }
            escaped.push('$');
            rest = tail;
        }
        escaped.push_str(rest);
        if text.contains("!`")
            || text.lines().any(|line| {
                line.trim_start().starts_with("```!") || line.trim_start().starts_with("~~~!")
            })
        {
            return Err(invalid(
                skill.name,
                file,
                "native dynamic command syntax needs a source adapter and explicit authority admission",
            ));
        }
        Ok(escaped)
    }

    /// Render text and argument substitutions for a skill file.
    ///
    /// # Errors
    /// Returns an error if a substitution is ambiguous or unsupported.
    pub fn segments(
        self,
        skill: &Metadata<'_>,
        segments: Vec<Segment>,
        entry: bool,
        file: &str,
    ) -> Result<String> {
        let mut merged = Vec::new();
        for segment in segments {
            match (merged.last_mut(), segment) {
                (Some(Segment::Text(previous)), Segment::Text(next)) => previous.push_str(&next),
                (_, segment) => merged.push(segment),
            }
        }
        let mut text = String::new();
        for (index, segment) in merged.iter().enumerate() {
            match segment {
                Segment::Text(v) => {
                    text.push_str(&self.literal(v, skill, entry, file)?);
                }
                Segment::Argument(name) => {
                    if skill.arguments.mode == ArgumentMode::Context {
                        return Err(invalid(
                            skill.name,
                            file,
                            "context mode cannot contain argument references",
                        ));
                    }
                    if !entry || !matches!(self, Self::Claude) {
                        return Err(Error::CapabilityUnavailable(format!(
                            "{}: {file} requires unsupported native argument substitution",
                            skill.name
                        )));
                    }
                    if text.ends_with('$')
                        || merged.get(index + 1).is_some_and(|s| match s {
                            Segment::Text(v) => v.starts_with(|c: char| {
                                c.is_ascii_alphanumeric() || c == '_' || (name == "all" && c == '[')
                            }),
                            Segment::Argument(_) => false,
                        })
                    {
                        return Err(invalid(
                            skill.name,
                            file,
                            "argument reference touches native token syntax; separate it with punctuation or whitespace",
                        ));
                    }
                    text.push('$');
                    text.push_str(if name == "all" { "ARGUMENTS" } else { name });
                }
            }
        }
        Ok(text)
    }

    /// Build the native header, companion files and review notes.
    ///
    /// # Errors
    /// Returns an error for unsupported invocation settings, invalid extensions or file conflicts.
    pub fn metadata(
        self,
        skill: &Metadata<'_>,
        host: &str,
        files: &mut Output,
        notes: &mut Vec<String>,
    ) -> Result<Value> {
        let m = skill;
        let mut header = json!({"name":m.name,"description":m.description});
        if let Some(v) = &m.license {
            header["license"] = json!(v);
        }
        if let Some(v) = &m.compatibility {
            header["compatibility"] = json!(v);
        }
        if !m.metadata.is_empty() {
            header["metadata"] = json!(m.metadata);
        }
        if !m.invocation.automatic && !self.supports_automatic_invocation() {
            return Err(Error::CapabilityUnavailable(format!(
                "{}: {} cannot enforce automatic invocation disabled",
                m.name,
                self.label()
            )));
        }
        if !m.invocation.user && !self.supports_user_invocation() {
            return Err(Error::CapabilityUnavailable(format!(
                "{}: {} cannot enforce user invocation disabled",
                m.name,
                self.label()
            )));
        }
        if !matches!(self, Self::Claude)
            && m.arguments.mode == ArgumentMode::Native
            && !m.arguments.items.is_empty()
        {
            return Err(Error::CapabilityUnavailable(format!(
                "{}: {} has no verified native argument mapping; explicitly select context mode",
                m.name,
                self.label()
            )));
        }
        match self {
            Self::Claude => {
                if matches!(m.name, "synced" | "anthropic-skills") {
                    return Err(invalid(m.name, "name", "reserved Claude skill name"));
                }
                header["disable-model-invocation"] = json!(!m.invocation.automatic);
                header["user-invocable"] = json!(m.invocation.user);
                if m.arguments.mode == ArgumentMode::Native && !m.arguments.items.is_empty() {
                    header["arguments"] = json!(
                        m.arguments
                            .items
                            .iter()
                            .map(|a| &a.name)
                            .collect::<Vec<_>>()
                    );
                }
            }
            Self::Codex => {
                if !m.invocation.automatic {
                    insert(
                        files,
                        "agents/openai.yaml",
                        File {
                            bytes: b"policy:\n  allow_implicit_invocation: false\n".to_vec(),
                            execute_bits: 0,
                        },
                        m.name,
                    )?;
                }
            }
            Self::CopilotCli => {
                header["disable-model-invocation"] = json!(!m.invocation.automatic);
                header["user-invocable"] = json!(m.invocation.user);
            }
            Self::Cursor => {
                if !m.invocation.automatic {
                    header["disable-model-invocation"] = json!(true);
                }
            }
            Self::Gemini | Self::Agy | Self::Opencode => {}
        }
        self.extensions(skill, host, files, notes, &mut header)?;
        Ok(header)
    }

    fn extensions(
        self,
        skill: &Metadata<'_>,
        host: &str,
        files: &mut Output,
        notes: &mut Vec<String>,
        header: &mut Value,
    ) -> Result<()> {
        let m = skill;
        let mut openai = json!({});
        if let Some(extension) = m.extensions.get(host) {
            for (key, value) in &extension.metadata {
                match (self, key.as_str()) {
                    (Self::Claude | Self::CopilotCli, "argument-hint") if value.is_string() => {
                        header[key] = value.clone();
                    }
                    (Self::Claude, "model" | "context" | "agent" | "effort")
                    | (Self::Cursor, "paths") => {
                        header[key] = value.clone();
                    }
                    (Self::Codex, "interface") => {
                        for icon in ["icon_small", "icon_large"] {
                            if let Some(path) = value.get(icon).and_then(Value::as_str) {
                                safe_path(path)?;
                                if !files.files.contains_key(path) {
                                    return Err(invalid(
                                        m.name,
                                        icon,
                                        "native icon is absent from selected files",
                                    ));
                                }
                            }
                        }
                        openai["interface"] = value.clone();
                    }
                    _ if !extension.required => notes.push(format!(
                        "{host}: omitted unsupported optional skill extension {key}"
                    )),
                    _ => {
                        return Err(Error::CapabilityUnavailable(format!(
                            "{} on {host}: unsupported skill extension {key}",
                            m.name
                        )));
                    }
                }
            }
        }
        if matches!(self, Self::Codex) && openai.get("interface").is_some() {
            if !m.invocation.automatic {
                openai["policy"] = json!({"allow_implicit_invocation":false});
            }
            let sidecar = File {
                bytes: serde_saphyr::to_string(&openai)
                    .map_err(|_| invalid(m.name, "extensions", "cannot serialize Codex sidecar"))?
                    .into_bytes(),
                execute_bits: 0,
            };
            files.remove("agents/openai.yaml");
            insert(files, "agents/openai.yaml", sidecar, m.name)?;
        }
        Ok(())
    }
}
