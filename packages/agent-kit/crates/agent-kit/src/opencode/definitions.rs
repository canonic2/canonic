//! Resolve host-selected agent and command definitions. Inputs are ordered
//! by increasing precedence. Nothing searches parent directories, executes
//! substitutions, or reads referenced files without application involvement.
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub mod browser;
pub mod markdown;

#[derive(Debug, thiserror::Error)]
#[error("invalid agent definition, command or permission rule")]
pub struct Invalid;

#[derive(Default)]
pub struct Catalog {
    agents: BTreeMap<String, Value>,
    commands: BTreeMap<String, Value>,
    permissions: Vec<Rule>,
    local: BTreeMap<String, Vec<Rule>>,
    base: BTreeMap<String, Vec<Rule>>,
    baseline: Vec<Rule>,
    detached: Vec<Rule>,
    registration: Option<Vec<String>>,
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
    /// A whole shell invocation whose subcommands cannot be established.
    UnparsedCommand(&'a str),
    /// Unknown effects require review of the entire directory boundary.
    AnyDirectory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    Allow,
    Ask,
    Deny,
}

/// One effective permission rule. Home-relative resources retain their
/// original spelling until a host supplies the target home directory.
#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub action: String,
    pub resource: String,
    pub effect: Effect,
}

fn rules(value: &Value) -> Result<Vec<Rule>, Invalid> {
    let Some(array) = value.get("permissions") else {
        return Ok(Vec::new());
    };
    serde_json::from_value(array.clone()).map_err(|_| Invalid)
}

pub(super) fn valid_id(id: &str) -> Result<(), Invalid> {
    if id.contains(['\\', ':'])
        || id.chars().any(char::is_control)
        || id.split('/').any(|p| matches!(p.trim(), "" | "." | ".."))
    {
        return Err(Invalid);
    }
    Ok(())
}

pub(super) fn merge(target: &mut Value, source: &Value) {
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
    pub(super) fn native_order(&mut self) {
        self.registration = Some(Vec::new());
        self.detached = browser::access(Effect::Deny).into();
    }

    pub(super) fn preset(&mut self, config: &mut Value) -> Result<(), Invalid> {
        self.baseline = rules(config)?;
        config.as_object_mut().ok_or(Invalid)?.remove("permissions");
        for (id, info) in config["agents"].as_object_mut().ok_or(Invalid)? {
            self.base.insert(id.clone(), rules(info)?);
            info.as_object_mut().ok_or(Invalid)?.remove("permissions");
        }
        Ok(())
    }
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
                    let mut permissions = Vec::new();
                    if group == "agents" {
                        permissions = rules(definition)?;
                        if definition.get("mode").is_some_and(|v| {
                            !matches!(v.as_str(), Some("primary" | "subagent" | "all"))
                        }) {
                            return Err(Invalid);
                        }
                    }
                    changes.push((group, id, definition, permissions));
                }
            }
        }
        self.permissions.extend(global);
        for (group, id, definition, permissions) in changes {
            if group == "commands" {
                self.commands.insert(id.clone(), definition.clone());
                continue;
            }
            if definition["disabled"] == true {
                self.local.remove(id);
                self.base.remove(id);
                self.agents.remove(id);
                if let Some(ids) = &mut self.registration {
                    ids.retain(|key| key != id);
                }
                continue;
            }
            if let Some(ids) = &mut self.registration
                && !self.agents.contains_key(id)
            {
                ids.push(id.clone());
            }
            self.local
                .entry(id.clone())
                .or_default()
                .extend(permissions);
            let record = self.agents.entry(id.clone()).or_insert_with(|| json!({}));
            if definition.get("model").is_some()
                && let Some(fields) = record.as_object_mut()
            {
                fields.remove("model");
            }
            merge(record, definition);
        }
        Ok(())
    }

    /// Import a Markdown source relative to a reviewed agents or commands
    /// directory. Nested files retain their relative name.
    ///
    /// # Errors
    /// Refuses invalid frontmatter, paths, names and settings.
    pub fn markdown(&mut self, kind: FileKind, path: &str, text: &str) -> Result<String, Invalid> {
        let (id, layer) = Self::parse_markdown(kind, path, text)?;
        self.layer(&layer)?;
        Ok(id)
    }

    pub(super) fn parse_markdown(
        kind: FileKind,
        path: &str,
        text: &str,
    ) -> Result<(String, Value), Invalid> {
        if text.len() as u64 > crate::storage::LIMIT {
            return Err(Invalid);
        }
        let relative = path.strip_suffix(".md").ok_or(Invalid)?;
        valid_id(relative)?;
        let (mut fields, body) = frontmatter(text)?;
        let id = match fields.as_object_mut().ok_or(Invalid)?.remove("name") {
            None => relative.to_owned(),
            Some(Value::String(name)) => name,
            _ => return Err(Invalid),
        };
        let group = match kind {
            FileKind::Agent => {
                if !body.trim().is_empty() {
                    fields["system"] = body.into();
                }
                "agents"
            }
            FileKind::Command => {
                fields["template"] = body.trim().into();
                "commands"
            }
        };
        if let (Some(model), Some(variant)) = (fields["model"].as_str(), fields["variant"].as_str())
            && !model.contains('#')
            && !variant.is_empty()
            && !variant.contains('#')
        {
            fields["model"] = format!("{model}#{variant}").into();
        }
        let mut layer = json!({});
        valid_id(&id)?;
        layer[group][&id] = fields;
        Ok((id, layer))
    }

    pub fn agents(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.agents.iter().map(|(id, agent)| (id.as_str(), agent))
    }

    #[must_use]
    pub fn agent(&self, id: &str) -> Option<&Value> {
        self.agents.get(id)
    }

    pub fn commands(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.commands
            .iter()
            .map(|(id, definition)| (id.as_str(), definition))
    }

    /// Copy the resolved records into the effective configuration. An
    /// earlier layer cannot restore removed options or role permissions.
    pub(super) fn project(&self, settings: &mut Value) {
        if settings.get("agents").is_some() {
            settings["agents"] = json!(self.agents);
        }
        if settings.get("commands").is_some() {
            settings["commands"] = json!(self.commands);
        }
    }

    pub(super) fn template(&self, id: &str) -> Result<(&Value, &str), Invalid> {
        let definition = self.commands.get(id).ok_or(Invalid)?;
        Ok((definition, definition["template"].as_str().ok_or(Invalid)?))
    }

    /// Resolve the configured default for a new session. Existing sessions
    /// keep their own selection. Ties use lexical ID order unless the
    /// native preset selected registration order.
    #[must_use]
    pub fn primary(&self, preferred: Option<&str>) -> Option<&str> {
        let visible = |id: &str| {
            self.agents.get(id).is_some_and(|agent| {
                agent["mode"] != "subagent" && agent["hidden"] != true && agent["disabled"] != true
            })
        };
        if let Some((id, _)) = preferred
            .into_iter()
            .chain(["build"])
            .find(|id| visible(id))
            .and_then(|id| self.agents.get_key_value(id))
        {
            return Some(id);
        }
        self.ids().find(|id| visible(id))
    }

    fn ids(&self) -> impl Iterator<Item = &str> {
        let native = self.registration.iter().flatten();
        let sorted = self.registration.is_none().then(|| self.agents.keys());
        native
            .chain(sorted.into_iter().flatten())
            .map(String::as_str)
    }

    /// Selected primary first, then every other registered role, including
    /// hidden and child-only roles. Filter before exposing to the user.
    pub fn ordered(&self, preferred: Option<&str>) -> impl Iterator<Item = (&str, &Value)> {
        let primary = self.primary(preferred);
        primary
            .into_iter()
            .chain(self.ids().filter(move |id| Some(*id) != primary))
            .map(|id| (id, &self.agents[id]))
    }

    /// Inspect the full permission sequence in increasing precedence.
    /// Evaluate requests with the target resource and host restrictions.
    ///
    /// # Errors
    /// Rejects unavailable roles.
    pub fn rules_for(
        &self,
        agent: &str,
    ) -> Result<impl DoubleEndedIterator<Item = &Rule>, Invalid> {
        Ok(self.configured_rules_for(agent)?.chain(&self.detached))
    }

    /// The role's rules before applying attachment visibility.
    ///
    /// # Errors
    /// Rejects unavailable roles.
    pub fn configured_rules_for(
        &self,
        agent: &str,
    ) -> Result<impl DoubleEndedIterator<Item = &Rule>, Invalid> {
        let local = self.local.get(agent).ok_or(Invalid)?;
        Ok(self
            .baseline
            .iter()
            .chain(self.base.get(agent).into_iter().flatten())
            .chain(&self.permissions)
            .chain(local))
    }

    /// Determine whether the role denies an entire action. Use for tool
    /// discovery only. A narrower exception keeps discovery available
    /// until a later universal denial. Recheck actual inputs separately.
    ///
    /// # Errors
    /// Rejects unavailable roles.
    pub fn action_denied(
        &self,
        agent: &str,
        action: &str,
        fallback: Effect,
    ) -> Result<bool, Invalid> {
        let mut denied = fallback == Effect::Deny;
        for rule in self.rules_for(agent)?.filter(|rule| rule.applies(action)) {
            let pattern = rule.resource.strip_suffix(" *").unwrap_or(&rule.resource);
            if !pattern.is_empty() && pattern.bytes().all(|b| b == b'*') {
                denied = rule.effect == Effect::Deny;
            } else if rule.effect != Effect::Deny {
                denied = false;
            }
        }
        Ok(denied)
    }

    /// # Errors
    /// Fails for unknown commands or missing templates. Returns both the
    /// original routing options and the expanded input.
    pub fn command(&self, id: &str, arguments: &str) -> Result<(&Value, String), Invalid> {
        let (definition, template) = self.template(id)?;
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
        self.evaluate(agent, action, resource, None)
    }

    pub(super) fn evaluate(
        &self,
        agent: &str,
        action: &str,
        resource: Resource<'_>,
        home: Option<&str>,
    ) -> Result<Option<Effect>, Invalid> {
        let mut rules = self
            .rules_for(agent)?
            .rev()
            .filter(|rule| rule.applies(action));
        if let Some(required) = resource.unresolved_action() {
            if action != required {
                return Err(Invalid);
            }
            let denied = rules.any(|rule| rule.effect == Effect::Deny);
            return Ok(Some(if denied { Effect::Deny } else { Effect::Ask }));
        }
        for rule in rules {
            if resource.matches(action, &rule.resource, home) {
                return Ok(Some(rule.effect));
            }
        }
        Ok(None)
    }
}

impl Rule {
    fn applies(&self, action: &str) -> bool {
        if self.effect == Effect::Allow && matches!(action, "artifact_publish" | "handoff") {
            return self.action == action;
        }
        matches_pattern(&self.action, action)
    }
}

impl<'a> Resource<'a> {
    pub(super) fn unresolved_action(self) -> Option<&'static str> {
        match self {
            Self::AnyDirectory => Some("external_directory"),
            Self::UnparsedCommand(_) => Some("shell"),
            _ => None,
        }
    }

    pub(super) fn raw(self) -> &'a str {
        match self {
            Self::Literal(v) | Self::Path(v) | Self::WindowsPath(v) | Self::UnparsedCommand(v) => v,
            Self::AnyDirectory => "*",
        }
    }

    pub(super) fn normalized(self, text: &str) -> String {
        match self {
            Self::Literal(_) | Self::UnparsedCommand(_) | Self::AnyDirectory => text.to_owned(),
            Self::Path(_) => text.replace('\\', "/"),
            Self::WindowsPath(_) => text.replace('\\', "/").to_lowercase(),
        }
    }

    pub(super) fn matches(self, action: &str, pattern: &str, home: Option<&str>) -> bool {
        if self.unresolved_action().is_some() {
            return false;
        }
        let mut pattern = self.normalized(pattern);
        let variable = if matches!(self, Self::WindowsPath(_)) {
            "$home"
        } else {
            "$HOME"
        };
        if matches!(action, "read" | "edit" | "external_directory")
            && let Some(home) = home
            && let Some(suffix) = pattern
                .strip_prefix('~')
                .or_else(|| pattern.strip_prefix(variable))
            && (suffix.is_empty() || suffix.starts_with('/'))
        {
            pattern = format!("{}{suffix}", self.normalized(home).trim_end_matches('/'));
        }
        let input = self.normalized(self.raw());
        matches_pattern(&pattern, &input)
            || (action == "shell"
                && pattern
                    .strip_suffix(" *")
                    .is_some_and(|p| matches_pattern(p, &input)))
    }
}

pub(super) fn frontmatter(text: &str) -> Result<(Value, &str), Invalid> {
    let (source, body) = sections(text)?;
    let fields = if source.trim().is_empty() {
        json!({})
    } else {
        serde_saphyr::from_str(source).map_err(|_| Invalid)?
    };
    Ok((fields, body))
}

fn sections(text: &str) -> Result<(&str, &str), Invalid> {
    let Some(start) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return Ok(("", text));
    };
    let mut offset = 0;
    for line in start.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            let source = &start[..offset];
            return Ok((source, &start[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err(Invalid)
}

// Remember only the last star. No recursive wildcard expansion.
pub(super) fn matches_pattern(pattern: &str, text: &str) -> bool {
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
