//! Encodes one resolved connection as a host's native MCP server entry, refusing
//! any setting the host cannot represent instead of dropping it.

use super::{Feature, get};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// An environment value as the host should receive it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NativeEnv {
    Literal(String),
    /// Read this variable from the launching host's environment.
    Reference(String),
}

/// A connection already resolved for one host: a stdio launch or a remote URL.
#[derive(Clone, Debug)]
pub(crate) enum NativeConnection<'a> {
    Stdio {
        command: &'a str,
        args: &'a [String],
        /// The resolved working directory, when the source declares one the
        /// host does not already use.
        cwd: Option<&'a str>,
        env: &'a BTreeMap<String, NativeEnv>,
    },
    Http {
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        oauth: Option<NativeOAuth<'a>>,
    },
}

/// Public OAuth client settings for a host that logs in itself.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NativeOAuth<'a> {
    pub(crate) client_id: &'a str,
    pub(crate) callback_url: &'a str,
    pub(crate) callback_port: u16,
}

/// Why a host cannot represent a connection.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{host} cannot represent {feature:?}: {reason}")]
pub(crate) struct EntryError {
    pub(crate) host: String,
    pub(crate) feature: Feature,
    pub(crate) reason: &'static str,
}

fn require(host: &str, feature: Feature) -> Result<(), EntryError> {
    let support = get(host).map_or(
        super::Support::Unavailable {
            reason: "unknown host",
        },
        |surface| surface.support(feature),
    );
    match support.reason() {
        None => Ok(()),
        Some(reason) => Err(EntryError {
            host: host.into(),
            feature,
            reason,
        }),
    }
}

/// The host's native entry for `connection`, registered under `alias`.
pub(crate) fn entry(
    host: &str,
    alias: &str,
    connection: &NativeConnection<'_>,
) -> Result<Value, EntryError> {
    match connection {
        NativeConnection::Stdio {
            command,
            args,
            cwd,
            env,
        } => stdio(host, alias, command, args, *cwd, env),
        NativeConnection::Http {
            url,
            headers,
            oauth,
        } => http(host, url, headers, *oauth),
    }
}

fn stdio(
    host: &str,
    alias: &str,
    command: &str,
    args: &[String],
    cwd: Option<&str>,
    env: &BTreeMap<String, NativeEnv>,
) -> Result<Value, EntryError> {
    require(host, Feature::Stdio)?;
    if cwd.is_some() {
        require(host, Feature::StdioCwd)?;
    }
    if env.values().any(|v| matches!(v, NativeEnv::Literal(_))) {
        require(host, Feature::StdioEnv)?;
    }
    if env.values().any(|v| matches!(v, NativeEnv::Reference(_))) {
        require(host, Feature::EnvReference)?;
    }
    let mut entry = match host {
        "goose" => {
            json!({"type":"stdio","name":alias,"enabled":true,"cmd":command,"args":args,"envs":{},"env_keys":[],"timeout":300})
        }
        "opencode" | "kilo" => {
            json!({"type":"local","command":std::iter::once(command.to_owned()).chain(args.iter().cloned()).collect::<Vec<_>>(),"enabled":true})
        }
        "claude" | "copilot-vscode" | "copilot-cli" | "droid" => {
            json!({"type":"stdio","command":command,"args":args})
        }
        _ => json!({"command":command,"args":args}),
    };
    if let Some(cwd) = cwd {
        entry["cwd"] = json!(cwd);
    }
    if !env.is_empty() {
        encode_env(host, &mut entry, env)?;
    }
    Ok(entry)
}

/// Each host spells launch-time references differently; only encodings a
/// reviewed claim admits reach here.
fn encode_env(
    host: &str,
    entry: &mut Value,
    env: &BTreeMap<String, NativeEnv>,
) -> Result<(), EntryError> {
    let mut literal = Map::new();
    let mut passthrough = Vec::new();
    for (name, value) in env {
        match value {
            NativeEnv::Literal(text) => {
                literal.insert(name.clone(), json!(text));
            }
            NativeEnv::Reference(source) => match host {
                // Codex forwards variables by name only.
                "codex" if source == name => passthrough.push(json!(name)),
                "codex" => {
                    return Err(EntryError {
                        host: host.into(),
                        feature: Feature::EnvReference,
                        reason: "Codex forwards a variable only under its own name",
                    });
                }
                // Each documented expansion syntax, in a string value.
                "copilot-vscode" | "cursor" => {
                    literal.insert(name.clone(), json!(format!("${{env:{source}}}")));
                }
                "opencode" | "kilo" => {
                    literal.insert(name.clone(), json!(format!("{{env:{source}}}")));
                }
                _ => {
                    literal.insert(name.clone(), json!(format!("${{{source}}}")));
                }
            },
        }
    }
    let field = match host {
        "goose" => "envs",
        "opencode" | "kilo" => "environment",
        _ => "env",
    };
    if !literal.is_empty() {
        entry[field] = Value::Object(literal);
    }
    if !passthrough.is_empty() {
        entry["env_vars"] = Value::Array(passthrough);
    }
    Ok(())
}

fn http(
    host: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    oauth: Option<NativeOAuth<'_>>,
) -> Result<Value, EntryError> {
    require(host, Feature::Http)?;
    if !headers.is_empty() {
        require(host, Feature::HttpHeaders)?;
    }
    if oauth.is_some() {
        require(host, Feature::NativeOAuth)?;
    }
    // Streamable HTTP in each host's documented shape.
    let mut entry = match host {
        "codex" | "cursor" | "kiro" | "kimi" | "amp" => json!({"url":url}),
        "agy" => json!({"serverUrl":url}),
        // `url` alone means SSE here.
        "gemini" | "qwen" => json!({"httpUrl":url}),
        "opencode" | "kilo" => json!({"type":"remote","url":url,"enabled":true}),
        _ => json!({"type":"http","url":url}),
    };
    if !headers.is_empty() {
        entry[if host == "codex" {
            "http_headers"
        } else {
            "headers"
        }] = json!(headers);
    }
    if let Some(oauth) = oauth {
        entry["oauth"] = match host {
            "claude" => json!({
                "clientId":oauth.client_id,
                "callbackUrl":oauth.callback_url,
                "callbackPort":oauth.callback_port,
            }),
            "gemini" | "qwen" => json!({
                "enabled":true,
                "clientId":oauth.client_id,
                "redirectUri":oauth.callback_url,
            }),
            "kiro" | "kilo" => json!({
                "clientId":oauth.client_id,
                "redirectUri":oauth.callback_url,
            }),
            _ => json!({
                "client_id":oauth.client_id,
                "callback_url":oauth.callback_url,
                "callback_port":oauth.callback_port,
            }),
        };
    }
    Ok(entry)
}
