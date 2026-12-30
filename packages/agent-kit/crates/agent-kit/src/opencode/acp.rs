//! Optional `OpenCode` extensions to the shared ACP v1 client. Consume
//! correlated events from one authenticated agent at a time. Raw provider
//! messages, forms, arguments and summaries can contain private data.
pub mod children;
pub mod commands;
pub mod compaction;
pub mod interaction;
pub mod mcp;
pub mod options;
pub mod parts;
pub mod prompt;
pub mod sessions;
pub mod view;

use crate::acp::{Client, Event};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("unsupported ACP capability")]
    Capability,
    #[error("invalid ACP extension")]
    Invalid,
    #[error("unexpected ACP session or reply")]
    Scope,
    #[error("ACP state exceeds the selected limit")]
    Limit,
}

fn id(value: &Value) -> Result<&str, Error> {
    identifier(value.as_str().ok_or(Error::Invalid)?)
}

fn identifier(value: &str) -> Result<&str, Error> {
    if value.len() > 1024 || value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(value)
}

/// Choose only the login path your UI implements. A terminal login requires
/// a new handshake after the application runs the reviewed program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Login {
    Agent,
    Terminal,
    LegacyTerminal,
}

impl Login {
    #[must_use]
    pub fn capabilities(self, forms: bool, compaction: bool) -> Value {
        let mut caps = match self {
            Self::Agent => json!({}),
            Self::Terminal => json!({"auth":{"terminal":true}}),
            Self::LegacyTerminal => json!({"_meta":{"terminal-auth":true}}),
        };
        if forms {
            caps["elicitation"] = json!({"form":{}});
        }
        if compaction {
            caps["session"] = json!({"compaction":{}});
        }
        caps
    }

    /// Confirm one advertised method before offering it to the user. No
    /// executable name or argument supplied by a peer is trusted.
    ///
    /// # Errors
    /// Refuses ambiguous or unexpected terminal instructions and mismatched
    /// protocol versions.
    pub fn negotiate(self, result: &Value) -> Result<Authentication, Error> {
        if result["protocolVersion"] != 1 {
            return Err(Error::Capability);
        }
        let methods = result["authMethods"].as_array().ok_or(Error::Capability)?;
        let [method] = methods.as_slice() else {
            return Err(Error::Capability);
        };
        if method["id"] != "opencode-login" {
            return Err(Error::Capability);
        }
        let legacy = method["_meta"].get("terminal-auth");
        let kind = method.get("type").map_or(Some("agent"), Value::as_str);
        let route = match self {
            Self::Agent if kind == Some("agent") && legacy.is_none() => None,
            Self::Terminal if kind == Some("terminal") && method["args"] == json!(["--login"]) => {
                Some(["acp", "--login"])
            }
            Self::LegacyTerminal
                if kind == Some("agent")
                    && legacy.is_some_and(|data| {
                        data["command"] == "opencode" && data["args"] == json!(["auth", "login"])
                    }) =>
            {
                Some(["auth", "login"])
            }
            _ => return Err(Error::Capability),
        };
        Ok(Authentication(route))
    }
}

pub struct Authentication(Option<[&'static str; 2]>);

impl Authentication {
    /// Append these arguments to the host-selected executable only after
    /// interactive approval. Never send terminal credentials through ACP.
    #[must_use]
    pub fn terminal_args(&self) -> Option<[&'static str; 2]> {
        self.0
    }

    /// # Errors
    /// Refuses terminal methods and clients without a v1 handshake.
    pub fn authenticate(&self, client: &mut Client) -> Result<Value, Error> {
        if self.0.is_some() || client.version() != Some(1) {
            return Err(Error::Capability);
        }
        client
            .authenticate("opencode-login")
            .map_err(|_| Error::Invalid)
    }
}

/// Child identity on session entries, forwarded updates and tool calls.
/// The parent may be an intermediate child for nested requests.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Child<'a> {
    pub id: &'a str,
    pub parent: &'a str,
    pub depth: Option<u64>,
    pub title: Option<&'a str>,
}

impl<'a> Child<'a> {
    /// # Errors
    /// Refuses malformed identities, zero depth and inconsistent direct
    /// parent metadata. This is display information only.
    pub fn parse(data: &'a Value, root: Option<&str>) -> Result<Option<Self>, Error> {
        let Some(child) = data["_meta"].get("opencode/child-session") else {
            return Ok(None);
        };
        Self::identity(child, &child["id"], &child["parentID"], root).map(Some)
    }

    fn identity(
        child: &'a Value,
        key: &'a Value,
        parent: &'a Value,
        root: Option<&str>,
    ) -> Result<Self, Error> {
        let key = id(key)?;
        let parent = id(parent)?;
        let depth = child
            .get("depth")
            .map(|v| v.as_u64().filter(|n| *n > 0).ok_or(Error::Invalid))
            .transpose()?;
        if key == parent
            || root.is_some_and(|session| {
                session == key || depth.is_none_or(|n| (n == 1) != (parent == session))
            })
        {
            return Err(Error::Scope);
        }
        let title = child
            .get("title")
            .map(|s| s.as_str().ok_or(Error::Invalid))
            .transpose()?;
        Ok(Self {
            id: key,
            parent,
            depth,
            title,
        })
    }
}

/// Read the public classification of a provider or command failure. Omit
/// error text and response bodies from diagnostics.
pub struct Failure<'a> {
    pub name: Option<&'a str>,
    pub status: Option<u16>,
    pub retry_after_ms: Option<u64>,
    pub command: bool,
    pub directory: Option<&'a str>,
    pub auth_required: bool,
}

impl<'a> Failure<'a> {
    #[must_use]
    pub fn from_reply(event: &'a Event) -> Option<Self> {
        let Event::Reply {
            result: Err(error), ..
        } = event
        else {
            return None;
        };
        let data = &error["data"];
        Some(Self {
            name: data["errorName"].as_str(),
            status: data["status"].as_u64().and_then(|s| u16::try_from(s).ok()),
            retry_after_ms: data["retryAfterMs"].as_u64(),
            command: data["service"] == "command",
            directory: data["directory"].as_str(),
            auth_required: error["code"] == -32000,
        })
    }
}
