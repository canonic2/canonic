//! Resolve compact settings files or nested server transport records.
//! Keep credential markers, variable references and unknown fields untouched.
use super::{Error, Result, T3Settings, Value, t3_name};

mod variables;
use serde_json::Map;
use std::collections::{BTreeMap, BTreeSet};
pub use variables::{Field, Previous, Variable};

type Fields = Map<String, Value>;

fn invalid() -> Error {
    Error::invalid("Invalid T3 Code tool settings")
}

fn name(value: &str) -> Result<&str> {
    if value.trim() != value || value.is_empty() || value.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(value)
}

fn flag(fields: &Fields, key: &str) -> Result<Option<bool>> {
    fields
        .get(key)
        .map(|v| v.as_bool().ok_or_else(invalid))
        .transpose()
}

fn items<'a>(
    fields: &'a Fields,
    key: &str,
) -> Result<impl Iterator<Item = (&'a String, &'a Value)>> {
    Ok(fields
        .get(key)
        .map(|v| v.as_object().ok_or_else(invalid))
        .transpose()?
        .into_iter()
        .flatten())
}

fn names<'a>(fields: &'a Fields, key: &str) -> Result<BTreeSet<&'a str>> {
    fields
        .get(key)
        .map(|v| v.as_array().ok_or_else(invalid))
        .transpose()?
        .into_iter()
        .flatten()
        .map(|v| name(v.as_str().ok_or_else(invalid)?))
        .collect()
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Source {
    Environment,
    Project,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum Transport {
    Stdio,
    Http,
}

/// Native definition and switches for one server. Actual authority to
/// launch a command or connect to an endpoint belongs to the host.
pub struct Server<'a> {
    pub source: Source,
    pub transport: Transport,
    pub settings_enabled: bool,
    pub enabled: bool,
    pub eager: bool,
    raw: &'a Value,
}

impl Server<'_> {
    /// May contain private values and unresolved references.
    #[must_use]
    pub fn definition(&self) -> &Value {
        self.raw
    }
}

fn transport(fields: &Fields) -> Result<Transport> {
    let (config, nested) = if let Some(value) = fields.get("transport") {
        if ["command", "args", "env", "url", "headers", "oauth", "type"]
            .iter()
            .any(|k| fields.contains_key(*k))
        {
            return Err(invalid());
        }
        (value.as_object().ok_or_else(invalid)?, true)
    } else {
        (fields, false)
    };
    let (kind, tag, address) = match (config.get("command"), config.get("url")) {
        (Some(cmd), None) if !config.contains_key("headers") && !config.contains_key("oauth") => {
            (Transport::Stdio, "stdio", cmd)
        }
        (None, Some(url)) if !config.contains_key("env") && !config.contains_key("args") => {
            (Transport::Http, "http", url)
        }
        _ => return Err(invalid()),
    };
    name(address.as_str().ok_or_else(invalid)?)?;
    if (nested || config.contains_key("type"))
        && config.get("type").and_then(Value::as_str) != Some(tag)
    {
        return Err(invalid());
    }
    Ok(kind)
}

/// Return disabled provider-local names. Managed registrations in the
/// environment or any project have separate switches. This optional
/// inspection walks project definitions once, outside session resolution.
///
/// # Errors
/// Rejects malformed lists and invalid server maps.
pub fn disabled_native_servers(settings: &Value) -> Result<BTreeSet<&str>> {
    let fields = settings.as_object().ok_or_else(invalid)?;
    let mut disabled = names(fields, "disabledAgentMcpServers")?;
    if disabled.is_empty() {
        return Ok(disabled);
    }
    for (key, _) in items(fields, "mcpServers")? {
        disabled.remove(key.as_str());
    }
    for (_, project) in items(fields, "projectSettingsOverrides")? {
        for (key, server) in items(project.as_object().ok_or_else(invalid)?, "mcpServers")? {
            let record = server.as_object().ok_or_else(invalid)?;
            if ["transport", "command", "url"]
                .iter()
                .any(|field| record.contains_key(*field))
            {
                transport(record)?;
                disabled.remove(key.as_str());
            }
        }
    }
    Ok(disabled)
}

/// A borrowed view for one environment, project and thread. Disabled
/// registrations remain visible for inspection. This never runs a server.
pub struct Tools<'a> {
    pub servers: BTreeMap<&'a str, Server<'a>>,
    disabled: BTreeMap<String, &'a str>,
}

impl<'a> Tools<'a> {
    /// Resolve project settings and optional thread switches. Unknown
    /// switches cannot create registrations. A full replacement borrows
    /// only the project definition, including all credential metadata.
    ///
    /// # Errors
    /// Rejects invalid layers, server names, transports and switches.
    pub fn resolve(
        settings: &'a Value,
        project: Option<&str>,
        thread: Option<&'a Value>,
    ) -> Result<Self> {
        Self::layers(settings, project, thread, false)
    }

    /// Compare names without regard to case, including thread overrides.
    #[must_use]
    pub fn skill_disabled(&self, skill: &str) -> bool {
        self.disabled.contains_key(&skill.to_lowercase())
    }

    pub fn disabled_skills(&self) -> impl Iterator<Item = &str> {
        self.disabled.values().copied()
    }

    fn layers(
        settings: &'a Value,
        project: Option<&str>,
        thread: Option<&'a Value>,
        strict: bool,
    ) -> Result<Self> {
        let environment = settings.as_object().ok_or_else(invalid)?;
        let eager = names(environment, "eagerMcpServers")?;
        let disabled = names(environment, "disabledSkills")?
            .into_iter()
            .map(|s| (s.to_lowercase(), s))
            .collect();
        let mut view = Self {
            servers: BTreeMap::new(),
            disabled,
        };
        view.apply(environment, Source::Environment, &eager, strict)?;
        if let (Some(id), Some(projects)) = (project, environment.get("projectSettingsOverrides"))
            && let Some(overrides) = projects.as_object().ok_or_else(invalid)?.get(id)
        {
            let fields = overrides.as_object().ok_or_else(invalid)?;
            view.apply(fields, Source::Project, &eager, strict)?;
            view.skills(fields, "disabledSkills", true)?;
        }
        if let Some(value) = thread {
            let fields = value.as_object().ok_or_else(invalid)?;
            for (key, switch) in items(fields, "mcpServers")? {
                let on = switch.as_bool().ok_or_else(invalid)?;
                if let Some(server) = view.servers.get_mut(name(key)?) {
                    server.enabled = on;
                }
            }
            view.skills(fields, "skills", false)?;
        }
        Ok(view)
    }

    fn apply(
        &mut self,
        layer: &'a Fields,
        source: Source,
        eager: &BTreeSet<&str>,
        strict: bool,
    ) -> Result<()> {
        for (key, entry) in items(layer, "mcpServers")? {
            t3_name(key)?;
            let fields = entry.as_object().ok_or_else(invalid)?;
            let enabled = flag(fields, "enabled")?;
            let immediate = flag(fields, "eager")?.filter(|_| source == Source::Project);
            if source == Source::Project
                && let Some(enabled) = enabled
                && fields
                    .keys()
                    .all(|k| matches!(k.as_str(), "enabled" | "eager"))
            {
                if let Some(server) = self.servers.get_mut(key.as_str()) {
                    server.settings_enabled = enabled;
                    server.enabled = enabled;
                } else if strict {
                    return Err(invalid());
                }
                continue;
            }
            let transport = transport(fields)?;
            let on = enabled.unwrap_or(true);
            self.servers.insert(
                key,
                Server {
                    source,
                    transport,
                    enabled: on,
                    settings_enabled: on,
                    eager: transport == Transport::Stdio
                        && immediate.unwrap_or_else(|| eager.contains(key.as_str())),
                    raw: entry,
                },
            );
        }
        Ok(())
    }

    fn skills(&mut self, fields: &'a Fields, key: &str, disable: bool) -> Result<()> {
        let mut seen = BTreeSet::new();
        for (skill, switch) in items(fields, key)? {
            let folded = name(skill)?.to_lowercase();
            if !seen.insert(folded.clone()) {
                return Err(invalid());
            }
            if switch.as_bool().ok_or_else(invalid)? == disable {
                self.disabled.entry(folded).or_insert(skill);
            } else {
                self.disabled.remove(&folded);
            }
        }
        Ok(())
    }
}

impl T3Settings {
    /// Resolve one project's overrides on a copy of the environment. A full
    /// replacement never inherits another endpoint's headers or credentials.
    /// Use [`Tools::resolve`] to inspect disabled entries and thread settings.
    ///
    /// # Errors
    /// Refuses unknown project toggles, conflicting transports and malformed settings.
    pub fn resolve(settings: &Value, project: Option<&str>) -> Result<Self> {
        let tools = Tools::layers(settings, project, None, true)?;
        let mut view = Self::default();
        for (key, server) in tools.servers {
            if server.enabled {
                let mut value = server.raw.clone();
                if value["enabled"] == false {
                    value["enabled"] = Value::Bool(true);
                }
                view.enabled_servers.insert(key.into(), value);
            }
        }
        view.disabled_skills = tools.disabled.into_values().map(String::from).collect();
        Ok(view)
    }
}
