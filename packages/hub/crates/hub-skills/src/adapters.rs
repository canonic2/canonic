//! Native skill adapters. Vendor-specific paths, activation and placeholder
//! semantics are admitted here; the renderer never infers vendor behavior.

use super::{File, Skill, invalid, model::ArgumentMode, render::Segment, safe_path};
use crate::{Error, Result};
use serde_json::{Value, json};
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
    pub fn get(host: &str) -> Result<Self> {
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

    #[must_use]
    pub fn label(self) -> &'static str {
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
