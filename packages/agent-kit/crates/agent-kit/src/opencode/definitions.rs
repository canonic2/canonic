//! Resolve host-selected agent and command definitions. Inputs are ordered
//! by increasing precedence. Nothing searches parent directories, executes
//! substitutions, or reads referenced files without application involvement.
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
#[error("invalid agent definition, command or permission rule")]
pub struct Invalid;

#[derive(Default)]
pub struct Catalog {
    agents: BTreeMap<String, Value>,
    commands: BTreeMap<String, Value>,
    permissions: Vec<Rule>,
}

#[derive(Clone, Copy)]
pub enum FileKind {
    Agent,
    Command,
}

/// Match permission resources according to their meaning on the target host.
/// The application must resolve actual resource identity before matching.
#[derive(Clone, Copy)]
pub enum Resource<'a> {
    Literal(&'a str),
    Path(&'a str),
    WindowsPath(&'a str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Allow,
    Ask,
    Deny,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    action: String,
    resource: String,
    effect: Effect,
}

fn rules(value: &Value) -> Result<Vec<Rule>, Invalid> {
    let Some(array) = value.get("permissions") else {
        return Ok(Vec::new());
    };
    serde_json::from_value(array.clone()).map_err(|_| Invalid)
}

fn valid_id(id: &str) -> Result<(), Invalid> {
    if id.contains(['\\', ':'])
        || id.chars().any(char::is_control)
        || id.split('/').any(|p| matches!(p.trim(), "" | "." | ".."))
    {
        return Err(Invalid);
    }
    Ok(())
}

fn merge(target: &mut Value, source: &Value) {
    if let (Some(fields), Some(_)) = (source.as_object(), target.as_object()) {
        for (k, v) in fields {
            if k == "permissions"
                && let (Some(old), Some(new)) = (target[k].as_array_mut(), v.as_array())
            {
                old.extend_from_slice(new);
            } else {
                merge(&mut target[k], v);
            }
        }
    } else {
        target.clone_from(source);
    }
}

impl Catalog {
    /// Fold a parsed JSON or JSONC layer into the selected definitions.
    /// Preserve unknown settings. Global permissions precede agent rules.
    ///
    /// # Errors
    /// Rejects malformed layers before publishing any part of the update.
    pub fn layer(&mut self, config: &Value) -> Result<(), Invalid> {
        if !config.is_object() {
            return Err(Invalid);
        }
        let global = rules(config)?;
        let mut changes = Vec::new();
        for group in ["agents", "commands"] {
            if let Some(values) = config.get(group) {
                for (id, definition) in values.as_object().ok_or(Invalid)? {
                    valid_id(id)?;
                    if !definition.is_object() {
                        return Err(Invalid);
                    }
                    if group == "agents" {
                        rules(definition)?;
                        if definition.get("mode").is_some_and(|v| {
                            !matches!(v.as_str(), Some("primary" | "subagent" | "all"))
                        }) {
                            return Err(Invalid);
                        }
                    }
                    changes.push((group, id, definition));
                }
            }
        }
        self.permissions.extend(global);
        for (group, id, definition) in changes {
            let entries = if group == "agents" {
                &mut self.agents
            } else {
                &mut self.commands
            };
            merge(
                entries.entry(id.clone()).or_insert_with(|| json!({})),
                definition,
            );
        }
        Ok(())
    }

    /// Import a Markdown source relative to a reviewed agents or commands
    /// directory. Nested files retain their relative name.
    ///
    /// # Errors
    /// Refuses invalid frontmatter, paths, names and settings.
    pub fn markdown(&mut self, kind: FileKind, path: &str, text: &str) -> Result<String, Invalid> {
        let relative = path.strip_suffix(".md").ok_or(Invalid)?;
        valid_id(relative)?;
        let (mut fields, body) = frontmatter(text)?;
        let (group, key) = match kind {
            FileKind::Agent => ("agents", "system"),
            FileKind::Command => ("commands", "template"),
        };
        let id = match fields.as_object_mut().ok_or(Invalid)?.remove("name") {
            None => relative.to_owned(),
            Some(Value::String(name)) => name,
            _ => return Err(Invalid),
        };
        fields[key] = json!(body);
        let mut layer = json!({});
        layer[group][&id] = fields;
        self.layer(&layer)?;
        Ok(id)
    }

    pub fn agents(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.agents.iter().map(|(id, agent)| (id.as_str(), agent))
    }

    /// # Errors
    /// Fails for unknown commands or missing templates. Returns both the
    /// original routing options and the expanded input.
    pub fn command(&self, id: &str, arguments: &str) -> Result<(&Value, String), Invalid> {
        let definition = self.commands.get(id).ok_or(Invalid)?;
        let template = definition["template"].as_str().ok_or(Invalid)?;
        Ok((definition, super::commands::expand(template, arguments)?))
    }

    /// Evaluate the ordered rules. No match has no implied default. The host
    /// still applies its own restrictions to every invocation and nested call.
    ///
    /// # Errors
    /// Rejects an unknown agent or malformed rule set.
    pub fn decision(
        &self,
        agent: &str,
        action: &str,
        resource: Resource<'_>,
    ) -> Result<Option<Effect>, Invalid> {
        let local = rules(self.agents.get(agent).ok_or(Invalid)?)?;
        let normalize = |text: &str| match resource {
            Resource::Literal(_) => text.to_owned(),
            Resource::Path(_) => text.replace('\\', "/"),
            Resource::WindowsPath(_) => text.replace('\\', "/").to_lowercase(),
        };
        let input = normalize(match resource {
            Resource::Literal(v) | Resource::Path(v) | Resource::WindowsPath(v) => v,
        });
        for rule in self.permissions.iter().chain(&local).rev() {
            if !matches_pattern(&rule.action, action) {
                continue;
            }
            let pattern = normalize(&rule.resource);
            if matches_pattern(&pattern, &input)
                || (action == "shell"
                    && pattern
                        .strip_suffix(" *")
                        .is_some_and(|p| matches_pattern(p, &input)))
            {
                return Ok(Some(rule.effect));
            }
        }
        Ok(None)
    }
}

fn frontmatter(text: &str) -> Result<(Value, &str), Invalid> {
    let Some(start) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Ok((json!({}), text));
    };
    let mut offset = 0;
    for line in start.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            let source = &start[..offset];
            let fields = if source.trim().is_empty() {
                json!({})
            } else {
                serde_saphyr::from_str(source).map_err(|_| Invalid)?
            };
            return Ok((fields, &start[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err(Invalid)
}

// Remember only the last star. No recursive wildcard expansion.
fn matches_pattern(pattern: &str, text: &str) -> bool {
    let mut pattern = pattern.chars().peekable();
    let mut text = text.chars();
    let mut star = None;
    while let Some(ch) = text.clone().next() {
        match pattern.peek().copied() {
            Some('*') => {
                pattern.next();
                star = Some((pattern.clone(), text.clone()));
            }
            Some(p) if p == '?' || p == ch => {
                pattern.next();
                text.next();
            }
            _ => {
                let Some((restart, rest)) = &mut star else {
                    return false;
                };
                if rest.next().is_none() {
                    return false;
                }
                pattern = restart.clone();
                text = rest.clone();
            }
        }
    }
    pattern.all(|ch| ch == '*')
}
