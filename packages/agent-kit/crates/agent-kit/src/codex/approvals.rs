//! Host-reviewed native approval choices. These codecs never save a rule,
//! send a response, or establish the identity of a requester.
use serde_json::{Value, json};
use std::collections::BTreeMap;

mod mcp;
pub(crate) use mcp::has_scope_field;

pub(crate) fn valid_tool(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Lifetimes are distinct. A turn can cover more than a single operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    Once,
    Turn,
    Session,
    Always,
}

impl Scope {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Turn => "turn",
            Self::Session => "session",
            Self::Always => "always",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Command,
    File,
    Permissions,
    Mcp,
}

/// One validated reply per supported scope. The application must first bind
/// the native request ID and review the full proposal, including any file diff.
/// A server's labels and application name are untrusted presentation data.
#[derive(PartialEq, Eq)]
pub struct Offer {
    kind: Kind,
    app: Option<String>,
    tool: Option<String>,
    choices: BTreeMap<Scope, (Value, Option<String>)>,
}

impl Offer {
    /// Recognize a Codex server request. Returns `None` for unsupported shapes,
    /// including URL consent and forms requiring unrelated user input.
    /// This does not check routing, the active turn or prior user consent.
    #[must_use]
    pub fn parse(method: &str, params: &Value) -> Option<Self> {
        let kind = match method {
            "item/commandExecution/requestApproval" => Kind::Command,
            "item/fileChange/requestApproval" => Kind::File,
            "item/permissions/requestApproval" => Kind::Permissions,
            "mcpServer/elicitation/request" => Kind::Mcp,
            _ => return None,
        };
        let mut offer = Self {
            kind,
            app: None,
            tool: None,
            choices: BTreeMap::new(),
        };
        params.as_object()?;
        match kind {
            Kind::Command | Kind::File => {
                if kind == Kind::Command
                    && !params["networkApprovalContext"].is_object()
                    && (params["command"]
                        .as_str()
                        .is_none_or(|v| v.trim().is_empty())
                        || !params["cwd"].is_string())
                {
                    return None;
                }
                for (scope, decision) in [
                    (Scope::Once, "accept"),
                    (Scope::Session, "acceptForSession"),
                ] {
                    let options = &params["availableDecisions"];
                    if options.is_null() || options.as_array()?.iter().any(|v| v == decision) {
                        offer
                            .choices
                            .insert(scope, (json!({"decision":decision}), None));
                    }
                }
            }
            Kind::Permissions => {
                let mut permissions = params["permissions"].as_object()?.clone();
                permissions.retain(|_, v| !v.is_null());
                if permissions.is_empty()
                    || permissions.iter().any(|(key, v)| match key.as_str() {
                        "network" => v
                            .as_object()
                            .is_none_or(|obj| obj.len() != 1 || !v["enabled"].is_boolean()),
                        "fileSystem" => v.as_object().is_none_or(serde_json::Map::is_empty),
                        _ => true,
                    })
                {
                    return None;
                }
                for scope in [Scope::Turn, Scope::Session] {
                    offer.choices.insert(
                        scope,
                        (
                            json!({"permissions":permissions,"scope":scope.name()}),
                            None,
                        ),
                    );
                }
            }
            Kind::Mcp => mcp::populate(&mut offer, params)?,
        }
        (!offer.choices.is_empty()).then_some(offer)
    }

    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    #[must_use]
    pub fn application(&self) -> Option<&str> {
        self.app.as_deref()
    }

    /// Tool eligible for a separate, host-owned settings decision. The host
    /// must also authenticate the server and check which configuration it owns.
    #[must_use]
    pub fn persistable_tool(&self) -> Option<&str> {
        self.tool.as_deref()
    }

    pub fn choices(&self) -> impl Iterator<Item = (Scope, Option<&str>)> {
        self.choices
            .iter()
            .map(|(s, (_, label))| (*s, label.as_deref()))
    }

    /// The exact native result, without a JSON-RPC envelope.
    #[must_use]
    pub fn grant(&self, scope: Scope) -> Option<&Value> {
        self.choices.get(&scope).map(|(result, _)| result)
    }

    /// Dismissal and explicit denial differ on providers that remember a refusal.
    #[must_use]
    pub fn refuse(&self, cancel: bool) -> Value {
        let action = if cancel { "cancel" } else { "decline" };
        match self.kind {
            Kind::Mcp => json!({"action":action}),
            Kind::Permissions => json!({"permissions":{},"scope":"turn"}),
            Kind::Command | Kind::File => json!({"decision":action}),
        }
    }

    pub(crate) fn restrict(&mut self, scopes: &[Scope]) {
        self.choices.retain(|scope, _| scopes.contains(scope));
    }
}
