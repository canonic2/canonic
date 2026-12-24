//! Host-specific MCP server entry encoders (stdio, environment references,
//! Streamable HTTP, headers, and native OAuth) plus `OpenCode` 2.x detection.

use crate::{Error, Format, Result, document};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// An environment variable value as the host should receive it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvValue {
    Literal(String),
    /// Read this variable from the launching host's environment.
    Reference(String),
}

/// Public OAuth client settings for a host that runs OAuth itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OAuth<'a> {
    pub client_id: &'a str,
    pub callback_url: &'a str,
    pub callback_port: u16,
}

/// A resolved MCP connection to encode for one host.
#[derive(Clone, Debug)]
pub enum Connection<'a> {
    Stdio {
        command: &'a str,
        args: &'a [String],
        cwd: Option<&'a str>,
        env: &'a BTreeMap<String, EnvValue>,
    },
    Http {
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        oauth: Option<OAuth<'a>>,
    },
}

// Wire formats describe how a value is written. Only the host's evidence
// determines whether a caller may rely on that setting.
#[derive(Clone, Copy)]
pub(crate) enum Stdio {
    Command,
    Tagged,
    Local,
    Goose,
}
#[derive(Clone, Copy)]
pub(crate) enum Env {
    Shell,
    Editor,
    OpenCode,
    Codex,
}
#[derive(Clone, Copy)]
pub(crate) enum Http {
    Tagged,
    Url,
    ServerUrl,
    StreamableUrl,
    Remote,
    Codex,
}
#[derive(Clone, Copy)]
pub(crate) enum Auth {
    SnakeCase,
    Callback,
    EnabledRedirect,
    Redirect,
}

#[derive(Clone, Copy)]
pub(crate) struct Schema {
    pub(crate) stdio: Stdio,
    pub(crate) env: Env,
    pub(crate) http: Http,
    pub(crate) auth: Auth,
}

impl Schema {
    pub(crate) const STANDARD: Self = Self {
        stdio: Stdio::Command,
        env: Env::Shell,
        http: Http::Tagged,
        auth: Auth::SnakeCase,
    };

    // The low-level encoders historically support generic entries too.
    fn for_host(host: &str) -> Self {
        crate::hosts::get(host).map_or(Self::STANDARD, |host| host.schema)
    }
}

/// Encode `connection` under `alias` in `host`'s native MCP configuration shape.
///
/// # Errors
/// Returns an error when a setting cannot be represented in `host`'s schema
/// (for example, Codex renaming an environment variable reference).
pub fn encode(host: &str, alias: &str, connection: &Connection<'_>) -> Result<Value> {
    match connection {
        Connection::Stdio {
            command,
            args,
            cwd,
            env,
        } => encode_stdio(host, alias, command, args, *cwd, env),
        Connection::Http {
            url,
            headers,
            oauth,
        } => Ok(encode_http(host, url, headers, *oauth)),
    }
}

/// A stdio or HTTP entry for T3 Code's environment settings. Use environment
/// references for private values. The encoder never reads the environment.
///
/// # Errors
/// Rejects unsupported names, working directories and callback settings.
pub fn t3(alias: &str, connection: &Connection<'_>) -> Result<Value> {
    t3_name(alias)?;
    let schema = Schema {
        http: Http::Url,
        ..Schema::STANDARD
    };
    match connection {
        Connection::Stdio {
            command,
            args,
            cwd: None,
            env,
        } => schema
            .encode_stdio(alias, command, args, None, env)
            .map_err(Error::invalid),
        Connection::Http {
            url,
            headers,
            oauth: None,
        } => Ok(schema.encode_http(url, headers, None)),
        _ => Err(Error::invalid("Unsupported T3 Code connection settings")),
    }
}

fn t3_name(alias: &str) -> Result<()> {
    if matches!(alias, "t3-code" | "t3-code-direct")
        || !alias.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || alias.len() > 48
        || !alias
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::invalid("Invalid T3 Code server name"));
    }
    Ok(())
}

/// Effective T3 Code configuration. Server entries remain private, unresolved
/// native data. A host must still review each connection before using it.
#[derive(Default)]
pub struct T3Settings {
    pub enabled_servers: BTreeMap<String, Value>,
    pub disabled_skills: BTreeSet<String>,
}

impl T3Settings {
    /// Resolve one project's overrides on a copy of the environment. A full
    /// replacement never inherits another endpoint's headers or credentials.
    ///
    /// # Errors
    /// Refuses unknown toggles, conflicting transports and malformed settings.
    pub fn resolve(settings: &Value, project: Option<&str>) -> Result<Self> {
        let invalid = || Error::invalid("Invalid T3 Code settings");
        if !settings.is_object() {
            return Err(invalid());
        }
        let mut view = Self::default();
        view.servers(settings, false)?;
        if let Some(skills) = settings.get("disabledSkills") {
            for skill in skills.as_array().ok_or_else(invalid)? {
                view.disabled_skills
                    .insert(skill.as_str().ok_or_else(invalid)?.into());
            }
        }
        if let (Some(id), Some(projects)) = (project, settings.get("projectSettingsOverrides"))
            && let Some(overrides) = projects.as_object().ok_or_else(invalid)?.get(id)
        {
            if !overrides.is_object() {
                return Err(invalid());
            }
            view.servers(overrides, true)?;
            if let Some(skills) = overrides.get("disabledSkills") {
                for (name, hidden) in skills.as_object().ok_or_else(invalid)? {
                    if hidden.as_bool().ok_or_else(invalid)? {
                        view.disabled_skills.insert(name.clone());
                    } else {
                        view.disabled_skills.remove(name);
                    }
                }
            }
        }
        view.enabled_servers
            .retain(|_, entry| entry["enabled"] != false);
        Ok(view)
    }

    fn servers(&mut self, layer: &Value, project: bool) -> Result<()> {
        let Some(servers) = layer.get("mcpServers") else {
            return Ok(());
        };
        let invalid = || Error::invalid("Invalid T3 Code server settings");
        for (name, value) in servers.as_object().ok_or_else(invalid)? {
            t3_name(name)?;
            let fields = value.as_object().ok_or_else(invalid)?;
            if fields.get("enabled").is_some_and(|flag| !flag.is_boolean()) {
                return Err(invalid());
            }
            if project && fields.len() == 1 && fields.contains_key("enabled") {
                self.enabled_servers.get_mut(name).ok_or_else(invalid)?["enabled"]
                    .clone_from(&value["enabled"]);
                continue;
            }
            let ((Some(transport), None) | (None, Some(transport))) =
                (fields.get("url"), fields.get("command"))
            else {
                return Err(invalid());
            };
            if transport.as_str().is_none_or(|s| s.trim().is_empty()) {
                return Err(invalid());
            }
            self.enabled_servers.insert(name.clone(), value.clone());
        }
        Ok(())
    }
}

/// Encode a stdio MCP server entry in `host`'s native schema.
///
/// # Errors
/// Returns an error when Codex is asked to forward an environment variable
/// under a different name.
pub fn encode_stdio(
    host: &str,
    alias: &str,
    command: &str,
    args: &[String],
    cwd: Option<&str>,
    env: &BTreeMap<String, EnvValue>,
) -> Result<Value> {
    Schema::for_host(host)
        .encode_stdio(alias, command, args, cwd, env)
        .map_err(Error::invalid)
}

/// Encode a Streamable HTTP MCP server entry in `host`'s native schema.
#[must_use]
pub fn encode_http(
    host: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    oauth: Option<OAuth<'_>>,
) -> Value {
    Schema::for_host(host).encode_http(url, headers, oauth)
}

impl Schema {
    pub(crate) fn encode_stdio(
        self,
        alias: &str,
        command: &str,
        args: &[String],
        cwd: Option<&str>,
        env: &BTreeMap<String, EnvValue>,
    ) -> std::result::Result<Value, &'static str> {
        let mut entry = match self.stdio {
            Stdio::Goose => {
                json!({"type":"stdio","name":alias,"enabled":true,"cmd":command,"args":args,"envs":{},"env_keys":[],"timeout":300})
            }
            Stdio::Local => {
                json!({"type":"local","command":std::iter::once(command.to_owned()).chain(args.iter().cloned()).collect::<Vec<_>>(),"enabled":true})
            }
            Stdio::Tagged => {
                json!({"type":"stdio","command":command,"args":args})
            }
            Stdio::Command => json!({"command":command,"args":args}),
        };
        if let Some(cwd) = cwd {
            entry["cwd"] = json!(cwd);
        }
        if !env.is_empty() {
            self.encode_env(&mut entry, env)?;
        }
        Ok(entry)
    }

    fn encode_env(
        self,
        entry: &mut Value,
        env: &BTreeMap<String, EnvValue>,
    ) -> std::result::Result<(), &'static str> {
        let mut literal = Map::new();
        let mut passthrough = Vec::new();
        for (name, value) in env {
            match value {
                EnvValue::Literal(text) => {
                    literal.insert(name.clone(), json!(text));
                }
                EnvValue::Reference(source) => match self.env {
                    // Codex forwards variables by name only.
                    Env::Codex if source == name => passthrough.push(json!(name)),
                    Env::Codex => {
                        return Err("Codex forwards a variable only under its own name");
                    }
                    Env::Editor => {
                        literal.insert(name.clone(), json!(format!("${{env:{source}}}")));
                    }
                    Env::OpenCode => {
                        literal.insert(name.clone(), json!(format!("{{env:{source}}}")));
                    }
                    Env::Shell => {
                        literal.insert(name.clone(), json!(format!("${{{source}}}")));
                    }
                },
            }
        }
        let field = match self.stdio {
            Stdio::Goose => "envs",
            Stdio::Local => "environment",
            Stdio::Command | Stdio::Tagged => "env",
        };
        if !literal.is_empty() {
            entry[field] = Value::Object(literal);
        }
        if !passthrough.is_empty() {
            entry["env_vars"] = Value::Array(passthrough);
        }
        Ok(())
    }

    pub(crate) fn encode_http(
        self,
        url: &str,
        headers: &BTreeMap<String, String>,
        oauth: Option<OAuth<'_>>,
    ) -> Value {
        let mut entry = match self.http {
            Http::Url | Http::Codex => json!({"url":url}),
            Http::ServerUrl => json!({"serverUrl":url}),
            // `url` alone means SSE in Gemini CLI and Qwen Code.
            Http::StreamableUrl => json!({"httpUrl":url}),
            Http::Remote => json!({"type":"remote","url":url,"enabled":true}),
            Http::Tagged => json!({"type":"http","url":url}),
        };
        if !headers.is_empty() {
            entry[if matches!(self.http, Http::Codex) {
                "http_headers"
            } else {
                "headers"
            }] = json!(headers);
        }
        if let Some(oauth) = oauth {
            entry["oauth"] = match self.auth {
                Auth::Callback => json!({
                    "clientId":oauth.client_id,
                    "callbackUrl":oauth.callback_url,
                    "callbackPort":oauth.callback_port,
                }),
                Auth::EnabledRedirect => json!({
                    "enabled":true,
                    "clientId":oauth.client_id,
                    "redirectUri":oauth.callback_url,
                }),
                Auth::Redirect => json!({
                    "clientId":oauth.client_id,
                    "redirectUri":oauth.callback_url,
                }),
                Auth::SnakeCase => json!({
                    "client_id":oauth.client_id,
                    "callback_url":oauth.callback_url,
                    "callback_port":oauth.callback_port,
                }),
            };
        }
        entry
    }
}

/// Recognize an `OpenCode` 2.x `mcp.servers` map without confusing it with an
/// `OpenCode` 1.x server named `servers`, whose fields carry scalar values.
///
/// # Errors
/// Returns an error if `source` cannot be parsed in `format`.
pub fn opencode_v2_file(source: &str, format: Format) -> Result<bool> {
    Ok(opencode_v2_servers(source, format)?.is_some())
}

/// Whether an `OpenCode` 2.x `mcp.servers` map defines `server`. `OpenCode` 2
/// uses that definition instead of one written directly under `mcp`.
///
/// # Errors
/// Returns an error if `source` cannot be parsed in `format`.
pub fn opencode_v2_defines(source: &str, format: Format, server: &str) -> Result<bool> {
    Ok(opencode_v2_servers(source, format)?.is_some_and(|servers| servers.contains_key(server)))
}

fn opencode_v2_servers(
    source: &str,
    format: Format,
) -> Result<Option<serde_json::Map<String, Value>>> {
    let (servers, _) = document::edit(source, format, "mcp", "servers", None)?;
    Ok(match servers {
        Some(Value::Object(map)) if map.values().all(Value::is_object) => Some(map),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_stdio_env_references_and_http_shapes_per_host() {
        let env = BTreeMap::from([
            ("LITERAL".to_owned(), EnvValue::Literal("value".into())),
            ("TOKEN".to_owned(), EnvValue::Reference("SRC_TOKEN".into())),
        ]);
        let args = vec!["serve".to_owned()];
        assert_eq!(
            encode_stdio("claude", "acme", "acme-mcp", &args, None, &env).expect("claude"),
            json!({
                "type": "stdio",
                "command": "acme-mcp",
                "args": ["serve"],
                "env": {"LITERAL": "value", "TOKEN": "${SRC_TOKEN}"}
            })
        );
        assert_eq!(
            encode_stdio("cursor", "acme", "acme-mcp", &args, None, &env).expect("cursor")["env"]["TOKEN"],
            json!("${env:SRC_TOKEN}")
        );
        assert_eq!(
            encode_stdio("opencode", "acme", "acme-mcp", &args, Some("/proj"), &env)
                .expect("opencode"),
            json!({
                "type": "local",
                "command": ["acme-mcp", "serve"],
                "enabled": true,
                "cwd": "/proj",
                "environment": {"LITERAL": "value", "TOKEN": "{env:SRC_TOKEN}"}
            })
        );
        assert!(encode_stdio("codex", "acme", "acme-mcp", &args, None, &env).is_err());

        let same_name = BTreeMap::from([("TOKEN".to_owned(), EnvValue::Reference("TOKEN".into()))]);
        assert_eq!(
            encode_stdio("codex", "acme", "acme-mcp", &args, None, &same_name).expect("codex")["env_vars"],
            json!(["TOKEN"])
        );

        let headers = BTreeMap::from([("X-Acme".to_owned(), "1".to_owned())]);
        assert_eq!(
            encode_http("codex", "https://mcp.example.com/mcp", &headers, None),
            json!({"url": "https://mcp.example.com/mcp", "http_headers": {"X-Acme": "1"}})
        );
        assert_eq!(
            encode_http("gemini", "https://mcp.example.com/mcp", &headers, None),
            json!({"httpUrl": "https://mcp.example.com/mcp", "headers": {"X-Acme": "1"}})
        );
        assert_eq!(
            encode_http("agy", "https://mcp.example.com/mcp", &BTreeMap::new(), None),
            json!({"serverUrl": "https://mcp.example.com/mcp"})
        );
    }

    #[test]
    fn distinguishes_opencode_v2_servers_map_from_v1_entry_named_servers() {
        assert!(
            opencode_v2_file(
                r#"{"mcp":{"servers":{"acme":{"type":"local"}}}}"#,
                Format::Json
            )
            .expect("v2")
        );
        assert!(
            !opencode_v2_file(
                r#"{"mcp":{"servers":{"type":"local","command":["acme"],"enabled":true}}}"#,
                Format::Json
            )
            .expect("v1")
        );
    }
}
