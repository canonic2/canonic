//! Declarative project MCP connections and explicit pack associations.
//! No declaration starts a process, writes host settings or grants permission.
use crate::policy::{self, Error};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub type Connections = BTreeMap<String, Connection>;

fn enabled() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    pub transport: Transport,
    /// Agent ID to server alias. This binds a connection independently of packs.
    #[serde(default)]
    pub agents: BTreeMap<String, String>,
    /// Exact selected pack identity to its declared integration name.
    #[serde(default)]
    pub packs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) command_fields: BTreeMap<String, CommandField>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) effective_fields: BTreeMap<String, EffectiveField>,
}

impl Connection {
    /// Describe an observed host connection without assigning pack mappings.
    #[must_use]
    pub fn observed(agent: &str, alias: &str, transport: Transport) -> Self {
        Self {
            enabled: true,
            local: false,
            transport,
            agents: BTreeMap::from([(agent.into(), alias.into())]),
            packs: BTreeMap::new(),
            command_fields: BTreeMap::new(),
            effective_fields: BTreeMap::new(),
        }
    }

    /// Add an argv field to a test connection to exercise binding changes.
    #[cfg(feature = "test-support")]
    pub fn add_argv_mapping_for_test(&mut self, tool: &str, executable: &str, pointer: &str) {
        self.command_fields.insert(
            tool.into(),
            CommandField {
                executable: executable.into(),
                pointer: pointer.into(),
                encoding: "argv-v1".into(),
            },
        );
    }

    pub(crate) fn facts(&self, arguments: &Value) -> Value {
        let transport = serde_json::to_value(&self.transport).expect("transport serialization");
        let mut facts = serde_json::json!({"transport":transport,"source":if self.local {"local"}else{"project"},"effective":{},"evidence_sources":{}});
        for (name, mapping) in &self.effective_fields {
            let (value, source, pointer) = match arguments.pointer(&mapping.argument) {
                Some(value) => (Some(value), "request", &mapping.argument),
                None => (
                    transport.pointer(&mapping.default),
                    "reviewed-connection",
                    &mapping.default,
                ),
            };
            if let Some(value) = value {
                facts["effective"][name] = value.clone();
            }
            facts["evidence_sources"][name] =
                serde_json::json!({"source":source,"pointer":pointer,"available":value.is_some()});
        }
        facts
    }
    ///
    /// # Errors
    /// Returns an error if a private connection lacks a valid launcher binding.
    pub fn projected(
        &self,
        binary: &std::path::Path,
        root: &std::path::Path,
        token: Option<&str>,
    ) -> Result<Transport, Error> {
        if !self.local {
            return Ok(self.transport.clone());
        }
        if !matches!(self.transport, Transport::Stdio { .. }) {
            return Err(Error::Contract(
                "private MCP projection currently requires stdio; no host files were changed",
            ));
        }
        let token = token
            .filter(|token| valid_token(token))
            .ok_or(Error::Contract(
                "private MCP launcher requires a reviewed random token",
            ))?;
        let command = binary
            .to_str()
            .ok_or(Error::Contract("MCP launcher path must be UTF-8"))?
            .to_owned();
        // The launcher reloads policy to find its connection, so it selects
        // the same configuration as the setup that wrote it.
        let config = crate::layout::launch_args(root).map_err(|_| {
            Error::Contract("MCP launchers can name only a --config file inside the project")
        })?;
        let root = root
            .to_str()
            .ok_or(Error::Contract("MCP project path must be UTF-8"))?;
        let mut args: Vec<String> = vec![
            "__internal".into(),
            "mcp-connect".into(),
            "--project".into(),
            root.into(),
            "--token".into(),
            token.into(),
        ];
        args.extend(config);
        Ok(Transport::Stdio {
            command,
            args,
            env: BTreeMap::new(),
        })
    }
    ///
    /// # Panics
    /// Panics if a typed transport cannot be serialized.
    #[must_use]
    pub fn launch_digest(&self) -> String {
        policy::fingerprint(
            serde_json::to_string(&self.transport)
                .expect("transport serialization")
                .as_bytes(),
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Transport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
    },
    /// Resolve one selected pack's declarative defaults during capture.
    Defaults {
        pack: String,
        integration: String,
    },
}

/// Pack-side connection matching and optional setup defaults. Match predicates
/// use the ordinary typed JSON field map over the reviewed transport object.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Integration {
    #[serde(skip)]
    pub(crate) default_settings: std::collections::BTreeSet<String>,
    pub(crate) transport: String,
    pub(crate) fields: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) defaults: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) command_fields: BTreeMap<String, CommandField>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) effective_fields: BTreeMap<String, EffectiveField>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "policy::rules::present"
    )]
    pub(crate) agents: Option<policy::rules::agent_outputs::McpAgents>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "policy::rules::present"
    )]
    pub(crate) permissions: Option<policy::rules::agent_outputs::ToolPermissions>,
}

/// Reviewed mapping semantics: an explicit argument overrides a connection
/// setting. Packs must bind this declaration to a verified tool/connector shape.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct EffectiveField {
    pub(crate) argument: String,
    pub(crate) default: String,
}

fn validate_effective(fields: &BTreeMap<String, EffectiveField>) -> Result<(), Error> {
    if fields.len() > 64 {
        return Err(Error::Limit);
    }
    for (name, mapping) in fields {
        if !valid_name(name)
            || !mapping.argument.starts_with('/')
            || !mapping.default.starts_with('/')
        {
            return Err(Error::Contract("invalid effective MCP field mapping"));
        }
        policy::validate_mcp_fields(
            &serde_json::json!({&mapping.argument:{"exact":null},&mapping.default:{"exact":null}}),
        )?;
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommandField {
    pub(crate) executable: String,
    pub(crate) pointer: String,
    /// `argv-v1` or `posix-literal-v1`; the pack asserts this tool's semantics.
    pub(crate) encoding: String,
}

impl CommandField {
    fn validate(&self) -> Result<(), Error> {
        if !valid_name(&self.executable)
            || !self.pointer.starts_with('/')
            || self.pointer.len() > 1024
            || !["argv-v1", "posix-literal-v1"].contains(&self.encoding.as_str())
        {
            return Err(Error::Contract("invalid declared MCP command field"));
        }
        policy::validate_mcp_fields(&serde_json::json!({&self.pointer:{"exact":null}}))
    }
    pub(crate) fn arguments(&self, input: &Value) -> Result<Vec<String>, Error> {
        let value = input
            .pointer(&self.pointer)
            .ok_or(Error::Contract("mapped MCP command field is missing"))?;
        let mut argv = if self.encoding == "argv-v1" {
            value
                .as_array()
                .ok_or(Error::Syntax)?
                .iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or(Error::Syntax))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            literal_words(value.as_str().ok_or(Error::Syntax)?)?
        };
        if argv.first() != Some(&self.executable)
            || argv.len() > 257
            || argv.iter().any(|s| s.len() > 4096 || s.contains('\0'))
        {
            return Err(Error::Contract(
                "mapped MCP command must name its fixed executable",
            ));
        }
        argv.remove(0);
        Ok(argv)
    }
}

fn literal_words(source: &str) -> Result<Vec<String>, Error> {
    if source.len() > 65536 {
        return Err(Error::Limit);
    }
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote = None;
    let mut chars = source.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {
                word.push(c);
                started = true;
            }
            (_, '\\') => {
                let escaped = chars.next().ok_or(Error::Syntax)?;
                if escaped.is_control()
                    || (quote == Some('"') && !['"', '\\', '$', '`'].contains(&escaped))
                {
                    return Err(Error::Syntax);
                }
                word.push(escaped);
                started = true;
            }
            (_, '$' | '`') => {
                return Err(Error::Contract(
                    "MCP literal commands cannot expand expressions",
                ));
            }
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (
                None,
                ';' | '&' | '|' | '<' | '>' | '(' | ')' | '{' | '}' | '*' | '?' | '[' | ']' | '~',
            ) => return Err(Error::Contract("unsupported syntax in MCP literal command")),
            (_, c) if c.is_control() && !matches!(c, '\t') => return Err(Error::Syntax),
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            _ => {
                word.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err(Error::Syntax);
    }
    if started {
        words.push(word);
    }
    Ok(words)
}

fn validate_commands(commands: &BTreeMap<String, CommandField>) -> Result<(), Error> {
    if commands.len() > 64 {
        return Err(Error::Limit);
    }
    for (tool, mapping) in commands {
        if !valid_name(tool) {
            return Err(Error::Contract("invalid mapped MCP tool name"));
        }
        mapping.validate()?;
    }
    Ok(())
}

/// Host-owned tool namespaces cannot be attributed to a file-configured server.
#[must_use]
pub fn reserved_mcp_alias(alias: &str) -> bool {
    let alias = alias.to_ascii_lowercase();
    alias.starts_with("plugin_") || alias.starts_with("claude_ai_") || alias == "codex_apps"
}

/// The host's tool namespace, distinct from its native configuration key.
/// Codex encodes hyphens as underscores; Claude preserves them.
///
/// # Errors
/// Returns the reason that the alias cannot identify a configured server namespace.
pub fn mcp_namespace(agent: &str, alias: &str) -> Result<String, &'static str> {
    let namespace = if agent == "codex" {
        alias.replace('-', "_")
    } else {
        alias.into()
    };
    if alias.is_empty()
        || alias.len() > 64
        || !(alias.as_bytes()[0].is_ascii_lowercase() || alias.as_bytes()[0].is_ascii_digit())
        || !alias
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
        || namespace.contains("__")
        || namespace.ends_with('_')
    {
        return Err(
            "unsupported MCP server alias; start with a lowercase letter or digit, use lowercase letters, digits, underscores or hyphens, and avoid double or trailing underscores in the host tool namespace",
        );
    }
    if reserved_mcp_alias(&namespace) {
        return Err("host-owned MCP namespace cannot be identified by a configured server alias");
    }
    Ok(namespace)
}

#[must_use]
pub fn valid_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && name != "shield"
}

impl Transport {
    /// The settings that differ between two transports, by name only: values
    /// can hold private arguments, environment or endpoints.
    #[must_use]
    pub fn differing_fields(&self, other: &Self) -> Vec<&'static str> {
        let named = match (self, other) {
            (
                Self::Stdio { command, args, env },
                Self::Stdio {
                    command: other_command,
                    args: other_args,
                    env: other_env,
                },
            ) => vec![
                ("command", command != other_command),
                ("args", args != other_args),
                ("env", env != other_env),
            ],
            (Self::Http { url }, Self::Http { url: other_url }) => vec![("url", url != other_url)],
            _ => vec![("type", self != other)],
        };
        named
            .into_iter()
            .filter_map(|(name, differs)| differs.then_some(name))
            .collect()
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        let value = serde_json::to_value(self).map_err(|_| Error::Syntax)?;
        if crate::json::contains_nul(&value)
            || crate::evidence::redact(&mut value.clone())
            || value.to_string().contains("${")
        {
            return Err(Error::Contract(
                "MCP settings cannot contain credentials, NULs or host environment placeholders",
            ));
        }
        self.validate_observed()
    }

    /// Observed settings may contain private environment credentials. They are
    /// never copied into source or output; transport shape and budgets still apply.
    ///
    /// # Errors
    /// Returns an error if the observed transport does not satisfy its supported grammar.
    pub fn validate_observed(&self) -> Result<(), Error> {
        let value = serde_json::to_value(self).map_err(|_| Error::Syntax)?;
        if crate::json::contains_nul(&value) {
            return Err(Error::Contract("MCP settings cannot contain NULs"));
        }
        match self {
            Self::Defaults { pack, integration } => {
                if pack.is_empty() || pack.len() > 256 || !valid_name(integration) {
                    return Err(Error::Contract("invalid MCP defaults reference"));
                }
            }
            Self::Stdio { command, args, env } => {
                if command.is_empty()
                    || command.len() > 4096
                    || args.len() > 256
                    || env.len() > 256
                    || command.chars().any(char::is_control)
                    || args.iter().any(|a| a.len() > 4096)
                    || env.iter().any(|(k, v)| !valid_name(k) || v.len() > 4096)
                {
                    return Err(Error::Contract("invalid MCP stdio settings"));
                }
                #[cfg(windows)]
                {
                    let mut names = std::collections::BTreeSet::new();
                    if env
                        .keys()
                        .any(|name| !names.insert(name.to_ascii_uppercase()))
                    {
                        return Err(Error::Contract(
                            "Windows MCP environment names must be unique without regard to case",
                        ));
                    }
                }
            }
            Self::Http { url } => {
                let parsed =
                    url::Url::parse(url).map_err(|_| Error::Contract("invalid MCP endpoint"))?;
                if !matches!(parsed.scheme(), "http" | "https")
                    || parsed.host_str().is_none()
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                    || parsed.fragment().is_some()
                    || url.len() > 4096
                {
                    return Err(Error::Contract(
                        "MCP endpoint requires HTTP(S) without credentials or fragment",
                    ));
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn validate(connections: &Connections) -> Result<(), Error> {
    if connections.len() > 64 {
        return Err(Error::Limit);
    }
    let mut aliases = std::collections::BTreeSet::new();
    for (id, connection) in connections {
        if !valid_name(id) {
            return Err(Error::Contract("invalid project MCP connection identity"));
        }
        connection.transport.validate()?;
        validate_commands(&connection.command_fields)?;
        validate_effective(&connection.effective_fields)?;
        if connection.agents.len() > 2 || connection.packs.len() > 64 {
            return Err(Error::Limit);
        }
        for (agent, alias) in &connection.agents {
            let namespace = mcp_namespace(agent, alias)
                .map_err(|_| Error::Contract("unsupported MCP host binding alias"))?;
            if !["claude", "codex"].contains(&agent.as_str())
                || !valid_name(alias)
                || !aliases.insert((agent, namespace))
            {
                return Err(Error::Contract(
                    "MCP host bindings require unique supported agent aliases",
                ));
            }
        }
        for integration in connection.packs.values() {
            if !valid_name(integration) {
                return Err(Error::Contract("invalid pack MCP integration identity"));
            }
        }
    }
    Ok(())
}

impl Integration {
    /// Validate the typed shape independently of sample string contents.
    pub(crate) fn defaults_transport(&self, name: &str) -> Result<Transport, Error> {
        let defaults = self
            .defaults
            .as_ref()
            .ok_or(Error::Contract("MCP integration declares no defaults"))?;
        let error = |reason| Error::mcp_defaults(name, &self.default_settings, reason);
        let transport: Transport = serde_json::from_value(defaults.clone()).map_err(|_| {
            error("expected a transport with string command/URL, string-array args and string-map env")
        })?;
        if matches!(transport, Transport::Defaults { .. }) {
            return Err(error("defaults cannot reference other defaults"));
        }
        if defaults["type"] != self.transport {
            return Err(error(
                "transport type does not match the declared integration",
            ));
        }
        Ok(transport)
    }

    pub(crate) fn validate(&self, name: &str) -> Result<(), Error> {
        validate_commands(&self.command_fields)?;
        validate_effective(&self.effective_fields)?;
        if self.agents.is_some() && self.permissions.is_some() {
            return Err(Error::Contract(
                "declare MCP tool permissions once, in permissions, without agents.claude.permissions",
            ));
        }
        // Claude reads either form, and at most one is present.
        if let Some(permissions) = self.tool_permissions("claude") {
            policy::rules::agent_outputs::validate_tool_permissions(permissions)?;
        }
        if !["stdio", "http"].contains(&self.transport.as_str()) {
            return Err(Error::Contract("invalid pack MCP transport"));
        }
        policy::validate_mcp_fields(&self.fields)?;
        if let Some(defaults) = &self.defaults {
            self.defaults_transport(name)?
                .validate()
                .map_err(|error| match error {
                    Error::Contract(reason) => {
                        Error::mcp_defaults(name, &self.default_settings, reason)
                    }
                    other => other,
                })?;
            if !policy::matches_mcp_fields(&self.fields, defaults)? {
                return Err(Error::mcp_defaults(
                    name,
                    &self.default_settings,
                    "defaults do not match their declared integration",
                ));
            }
        }
        Ok(())
    }
    /// The whole-tool decisions this integration declares for `agent`. The
    /// Claude-only form published packs use applies to Claude alone.
    pub(crate) fn tool_permissions(
        &self,
        agent: &str,
    ) -> Option<&policy::rules::agent_outputs::ToolPermissions> {
        self.permissions.as_ref().or_else(|| {
            self.agents
                .as_ref()
                .filter(|_| agent == "claude")
                .map(policy::rules::agent_outputs::McpAgents::claude_permissions)
        })
    }

    pub(crate) fn declares_tool_permissions(&self) -> bool {
        self.permissions.is_some() || self.agents.is_some()
    }

    pub(crate) fn matches(&self, connection: &Connection) -> Result<bool, Error> {
        let transport = serde_json::to_value(&connection.transport).map_err(|_| Error::Syntax)?;
        if transport["type"] != self.transport {
            return Ok(false);
        }
        policy::matches_mcp_fields(&self.fields, &transport)
    }
}

#[cfg(test)]
mod tests;
