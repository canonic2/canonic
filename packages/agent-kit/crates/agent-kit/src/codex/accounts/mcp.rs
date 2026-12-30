//! Native MCP operations on a trusted Codex app-server connection.
//! Use [`Client::attached`] for an initialized host transport. All returned
//! data and outbound frames are private. The host authorizes every operation.
use super::{Client, Event, Operation, Result, Value, json};
use crate::relay;

mod callback;
mod inventory;
mod login;

pub use callback::Delivery;
pub use inventory::{Catalog, Detail, Query, Server};
pub use login::{Challenge, Login, Registration, Start};

fn invalid() -> relay::Error {
    relay::error("codex_mcp", "Invalid or unexpected Codex MCP operation")
}

fn identifier(s: &str) -> Result<&str> {
    if s.len() > 512 || s.trim().is_empty() || s.contains(char::is_control) {
        return Err(invalid());
    }
    Ok(s)
}

fn optional(value: &Value) -> Result<Option<&str>> {
    match value {
        Value::Null => Ok(None),
        Value::String(id) => identifier(id).map(Some),
        _ => Err(invalid()),
    }
}

/// Select the registration within the thread that owns its environment.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub server: String,
    pub thread: Option<String>,
    pub environment: Option<String>,
}

impl Target {
    fn params(&self, key: &str) -> Result<Value> {
        let mut params = json!({key: identifier(&self.server)?});
        if let Some(thread) = &self.thread {
            params["threadId"] = json!(identifier(thread)?);
        }
        if let Some(env) = &self.environment {
            if self.thread.is_none() {
                return Err(invalid());
            }
            params["environmentId"] = json!(identifier(env)?);
        }
        Ok(params)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    List,
    Login,
    Reload,
    Resource,
    Tool,
}

impl Action {
    pub(super) fn method(self) -> &'static str {
        match self {
            Self::List => "mcpServerStatus/list",
            Self::Login => "mcpServer/oauth/login",
            Self::Reload => "config/mcpServer/reload",
            Self::Resource => "mcpServer/resource/read",
            Self::Tool => "mcpServer/tool/call",
        }
    }
}

pub enum Response {
    Page {
        more: bool,
    },
    /// The private browser challenge is available on `Client::mcp_challenge`.
    Challenge,
    /// The completion notification preceded its matching response.
    Completed {
        success: bool,
    },
    Reloaded,
    Resource(Value),
    /// Includes native structured content, metadata and tool-level errors.
    Tool(Value),
}

/// Outcome of the dedicated process's status check and optional login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Connected,
    Challenge,
    Completed { success: bool },
}

#[derive(Default)]
pub(super) struct State {
    listing: Option<inventory::Listing>,
    login: login::Flow,
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.login.busy()
    }

    pub(super) fn invalidate(&mut self) {
        self.listing = None;
        self.login.retire();
    }

    pub(super) fn failed(&mut self, action: Action) {
        match action {
            Action::List => self.listing = None,
            Action::Login => self.invalidate(),
            _ => {}
        }
    }

    pub(super) fn reply(&mut self, action: Action, data: Value) -> Result<Response> {
        match action {
            Action::List => {
                let mut listing = self.listing.take().ok_or_else(invalid)?;
                let progress = listing.page(data)?;
                self.listing = Some(listing);
                Ok(progress)
            }
            Action::Login => self.login.challenge(&data),
            Action::Reload => Ok(Response::Reloaded),
            Action::Resource if data["contents"].is_array() => Ok(Response::Resource(data)),
            Action::Tool
                if data["content"].is_array()
                    && data.get("isError").is_none_or(Value::is_boolean) =>
            {
                Ok(Response::Tool(data))
            }
            _ => Err(invalid()),
        }
    }
}

/// Native resource routing options. The provider enforces reserved metadata.
#[derive(Default)]
pub struct Resource {
    pub origin_call: Option<String>,
    pub connector: Option<String>,
    pub target: Option<Value>,
    pub metadata: Option<Value>,
}

impl Client {
    fn mcp_request(&mut self, action: Action, params: Option<Value>) -> Result<Value> {
        if !self.idle() || self.outstanding(Operation::Mcp(Action::Reload)) {
            return Err(invalid());
        }
        self.request(Operation::Mcp(action), params)
    }

    /// Reload the native server configuration and discard cached status.
    ///
    /// # Errors
    /// Rejects busy or uninitialized connections.
    pub fn reload_mcp(&mut self) -> Result<Value> {
        if !self.pending.is_empty() {
            return Err(invalid());
        }
        let frame = self.mcp_request(Action::Reload, None)?;
        self.mcp.listing = None;
        Ok(frame)
    }

    /// Read a resource through the host-selected registration.
    ///
    /// # Errors
    /// Rejects invalid routing, oversized frames or unavailable connections.
    pub fn mcp_resource(&mut self, target: &Target, uri: &str, options: Resource) -> Result<Value> {
        if uri.trim().is_empty() || uri.contains(char::is_control) {
            return Err(invalid());
        }
        let mut params = target.params("server")?;
        params["uri"] = json!(uri);
        for (key, id) in [
            ("connectorId", options.connector),
            ("originCallId", options.origin_call),
        ] {
            if let Some(id) = id {
                params[key] = json!(identifier(&id)?);
            }
        }
        for (key, value) in [("_meta", options.metadata), ("target", options.target)] {
            if let Some(value) = value {
                if !value.is_object() {
                    return Err(invalid());
                }
                params[key] = value;
            }
        }
        self.mcp_request(Action::Resource, Some(params))
    }

    /// Call a tool after host admission. Never replay an ambiguous delivery.
    ///
    /// # Errors
    /// Requires a thread, valid identifiers and a free request slot.
    pub fn mcp_tool(
        &mut self,
        target: &Target,
        tool: &str,
        arguments: Option<Value>,
        metadata: Option<Value>,
    ) -> Result<Value> {
        if target.thread.is_none() {
            return Err(invalid());
        }
        let mut params = target.params("server")?;
        params["tool"] = json!(identifier(tool)?);
        if let Some(value) = arguments {
            params["arguments"] = value;
        }
        if let Some(value) = metadata {
            params["_meta"] = value;
        }
        self.mcp_request(Action::Tool, Some(params))
    }
}
