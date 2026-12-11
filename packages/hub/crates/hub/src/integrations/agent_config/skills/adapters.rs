//! Native skill adapters. Vendor-specific paths, activation and placeholder
//! semantics are admitted here; the renderer never infers vendor behavior.

use super::{File, Skill, invalid, model::ArgumentMode, render::Segment, safe_path};
use crate::integrations::agent_config::layout::{Root, Scope};
use crate::integrations::agent_config::{Error, Result};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
#[derive(Clone, Copy)]
pub(super) enum Adapter {
    Claude,
    Codex,
    Gemini,
    Agy,
    CopilotCli,
    Opencode,
    Cursor,
}

const CLAUDE_PROJECT_READERS: &[&str] = &[
    "claude",
    "cursor",
    "opencode",
    "amp",
    "augment-cli",
    "kilo",
    "goose",
    "copilot-cli",
];

const CLAUDE_USER_READERS: &[&str] = &[
    "claude",
    "cursor",
    "opencode",
    "amp",
    "augment-cli",
    "kilo",
    "goose",
];

const AGENTS_PROJECT_READERS: &[&str] = &[
    "codex",
    "agy",
    "cursor",
    "gemini",
    "kimi",
    "opencode",
    "amp",
    "droid",
    "windsurf",
    "augment-cli",
    "kilo",
    "goose",
    "copilot-cli",
];

const AGENTS_USER_READERS: &[&str] = &[
    "codex",
    "cursor",
    "gemini",
    "kimi",
    "opencode",
    "amp",
    "droid",
    "windsurf",
    "augment-cli",
    "kilo",
    "goose",
    "copilot-cli",
];

const COPILOT_READERS: &[&str] = &["copilot-cli", "copilot-vscode"];

fn non_empty_text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|v| !v.trim().is_empty() && v.len() <= 1024)
}

fn absolute_override<'a>(
    homes: &'a BTreeMap<String, PathBuf>,
    key: &str,
    label: &str,
) -> Result<Option<&'a PathBuf>> {
    let Some(dir) = homes.get(key) else {
        return Ok(None);
    };
    if !dir.is_absolute() {
        return Err(Error::invalid(
            "skill destination",
            label,
            "must be an absolute path",
        ));
    }
    Ok(Some(dir))
}

fn same_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        super::path_key(&left.to_string_lossy()) == super::path_key(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn validated_override<'a>(
    homes: &'a BTreeMap<String, PathBuf>,
    key: &str,
    label: &str,
    default: &Path,
) -> Result<Option<&'a PathBuf>> {
    let Some(dir) = absolute_override(homes, key, label)? else {
        return Ok(None);
    };
    Ok((!same_path(dir, default)).then_some(dir))
}

pub(super) fn validate_extensions(skill: &Skill) -> Result<()> {
    for (host, extension) in &skill.manifest.extensions {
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
                    &skill.manifest.name,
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
                &skill.manifest.name,
                "extensions.claude.agent",
                "agent requires context: fork",
            ));
        }
    }
    Ok(())
}

impl Adapter {
    pub(super) fn get(host: &str) -> Result<Self> {
        match host {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "gemini" => Ok(Self::Gemini),
            "agy" => Ok(Self::Agy),
            "copilot-cli" => Ok(Self::CopilotCli),
            "opencode" => Ok(Self::Opencode),
            "cursor" => Ok(Self::Cursor),
            _ => Err(Error::CapabilityUnavailable(format!(
                "{host}: Hub has no skill adapter for this host"
            ))),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Gemini => "Gemini CLI",
            Self::Agy => "Antigravity CLI",
            Self::CopilotCli => "GitHub Copilot CLI",
            Self::Opencode => "OpenCode",
            Self::Cursor => "Cursor",
        }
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

    fn supports_package_scope(self) -> bool {
        matches!(
            self,
            Self::Claude | Self::Codex | Self::Opencode | Self::Cursor
        )
    }

    pub(super) fn capabilities(self) -> Value {
        json!({
            "automatic_invocation": self.supports_automatic_invocation(),
            "user_invocation": self.supports_user_invocation(),
            "argument_substitution": matches!(self, Self::Claude),
            "supporting_file_arguments": false,
            "package_scope": self.supports_package_scope(),
        })
    }

    pub(super) fn readers(
        self,
        root: &Root,
        homes: &BTreeMap<String, PathBuf>,
    ) -> Result<Vec<String>> {
        let mut readers: Vec<String> = match (self, root.scope) {
            (Self::Claude, Scope::Project) => CLAUDE_PROJECT_READERS
                .iter()
                .map(|v| (*v).to_owned())
                .collect(),
            (Self::Claude, Scope::User) => {
                let default = root.path.join(".claude");
                let overridden = homes
                    .get("claude")
                    .filter(|dir| dir.is_absolute())
                    .is_some_and(|dir| !same_path(dir, &default));
                if overridden {
                    vec!["claude".into()]
                } else {
                    CLAUDE_USER_READERS
                        .iter()
                        .map(|v| (*v).to_owned())
                        .collect()
                }
            }
            (Self::Codex | Self::Gemini | Self::Agy, Scope::Project) => AGENTS_PROJECT_READERS
                .iter()
                .map(|v| (*v).to_owned())
                .collect(),
            (Self::Codex, Scope::User) => {
                let gemini_overridden =
                    validated_override(homes, "gemini", "GEMINI_CLI_HOME", &root.path)?.is_some();
                AGENTS_USER_READERS
                    .iter()
                    .filter(|host| !gemini_overridden || **host != "gemini")
                    .map(|v| (*v).to_owned())
                    .collect()
            }
            (Self::Gemini, Scope::User) => {
                if validated_override(homes, "gemini", "GEMINI_CLI_HOME", &root.path)?.is_some() {
                    vec!["gemini".into()]
                } else {
                    AGENTS_USER_READERS
                        .iter()
                        .map(|v| (*v).to_owned())
                        .collect()
                }
            }
            (Self::Agy, Scope::User) => vec!["agy".into()],
            (Self::CopilotCli, Scope::Project) => {
                COPILOT_READERS.iter().map(|v| (*v).to_owned()).collect()
            }
            (Self::CopilotCli, Scope::User) => {
                let default = root.path.join(".copilot");
                if validated_override(homes, "copilot-cli", "COPILOT_HOME", &default)?.is_some() {
                    vec!["copilot-cli".into()]
                } else {
                    COPILOT_READERS.iter().map(|v| (*v).to_owned()).collect()
                }
            }
            (Self::Opencode, Scope::Project | Scope::User) => vec!["opencode".into()],
            (Self::Cursor, Scope::Project | Scope::User) => vec!["cursor".into()],
        };
        readers.sort();
        Ok(readers)
    }

    pub(super) fn destination(
        self,
        root: &Root,
        host: &str,
        homes: &BTreeMap<String, PathBuf>,
        binding: Option<&crate::integrations::agent_config::model::Package>,
    ) -> Result<PathBuf> {
        let binding = binding
            .map(|p| {
                crate::integrations::agent_config::model::relative_path(&p.path)
                    .ok_or_else(|| invalid("package", "path", "invalid package path"))
            })
            .transpose()?;
        if let Some(path) = &binding {
            safe_path(path)?;
            if !self.supports_package_scope() {
                return Err(Error::CapabilityUnavailable(format!(
                    "{host}: {} has no verified package-scoped skill directory",
                    self.label()
                )));
            }
        }
        let base = || root.path.join(binding.as_deref().unwrap_or(""));
        Ok(match (root.scope, self) {
            (Scope::Project, Self::Claude) => base().join(".claude/skills"),
            (Scope::Project, Self::Codex | Self::Gemini | Self::Agy) => {
                base().join(".agents/skills")
            }
            (Scope::Project, Self::CopilotCli) => base().join(".github/skills"),
            (Scope::Project, Self::Opencode) => base().join(".opencode/skills"),
            (Scope::Project, Self::Cursor) => base().join(".cursor/skills"),
            (Scope::User, Self::Claude) => homes
                .get(host)
                .filter(|dir| dir.is_absolute())
                .cloned()
                .unwrap_or_else(|| root.path.join(".claude"))
                .join("skills"),
            (Scope::User, Self::Codex) => root.path.join(".agents/skills"),
            (Scope::User, Self::Gemini) => {
                validated_override(homes, host, "GEMINI_CLI_HOME", &root.path)?
                    .cloned()
                    .unwrap_or_else(|| root.path.clone())
                    .join(".agents/skills")
            }
            (Scope::User, Self::Agy) => root.path.join(".gemini/antigravity-cli/skills"),
            (Scope::User, Self::CopilotCli) => {
                let default = root.path.join(".copilot");
                validated_override(homes, host, "COPILOT_HOME", &default)?
                    .cloned()
                    .unwrap_or(default)
                    .join("skills")
            }
            (Scope::User, Self::Opencode) => homes
                .get("xdg")
                .filter(|dir| dir.is_absolute())
                .map_or_else(
                    || root.path.join(".config/opencode"),
                    |dir| dir.join("opencode"),
                )
                .join("skills"),
            (Scope::User, Self::Cursor) => root.path.join(".cursor/skills"),
        })
    }

    pub(super) fn literal(
        self,
        text: &str,
        skill: &Skill,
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
                    &skill.manifest.name,
                    file,
                    "native session/directory substitution has no verified literal escape",
                ));
            }
            if token == "ARGUMENTS"
                || token.starts_with(|c: char| c.is_ascii_digit())
                || skill
                    .manifest
                    .arguments
                    .items
                    .iter()
                    .any(|a| a.name == token)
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
                &skill.manifest.name,
                file,
                "native dynamic command syntax needs a source adapter and explicit authority admission",
            ));
        }
        Ok(escaped)
    }

    pub(super) fn segments(
        self,
        skill: &Skill,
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
                    if skill.manifest.arguments.mode == ArgumentMode::Context {
                        return Err(invalid(
                            &skill.manifest.name,
                            file,
                            "context mode cannot contain argument references",
                        ));
                    }
                    if !entry || !matches!(self, Self::Claude) {
                        return Err(Error::CapabilityUnavailable(format!(
                            "{}: {file} requires unsupported native argument substitution",
                            skill.manifest.name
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
                            &skill.manifest.name,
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

    pub(super) fn metadata(
        self,
        skill: &Skill,
        host: &str,
        files: &mut super::plan::Output,
        notes: &mut Vec<String>,
    ) -> Result<Value> {
        let m = &skill.manifest;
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
                if matches!(m.name.as_str(), "synced" | "anthropic-skills") {
                    return Err(invalid(&m.name, "name", "reserved Claude skill name"));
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
                    super::plan::insert(
                        files,
                        "agents/openai.yaml",
                        File {
                            bytes: b"policy:\n  allow_implicit_invocation: false\n".to_vec(),
                            execute_bits: 0,
                        },
                        &m.name,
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
        skill: &Skill,
        host: &str,
        files: &mut super::plan::Output,
        notes: &mut Vec<String>,
        header: &mut Value,
    ) -> Result<()> {
        let m = &skill.manifest;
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
                                        &m.name,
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
                    .map_err(|_| invalid(&m.name, "extensions", "cannot serialize Codex sidecar"))?
                    .into_bytes(),
                execute_bits: 0,
            };
            files.remove("agents/openai.yaml");
            super::plan::insert(files, "agents/openai.yaml", sidecar, &m.name)?;
        }
        Ok(())
    }
}
