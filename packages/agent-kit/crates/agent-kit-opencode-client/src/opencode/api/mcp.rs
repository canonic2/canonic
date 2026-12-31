//! Location-bound runtime MCP changes and session-scoped MCP App calls.
//! Acknowledgement does not imply readiness. Refresh the server status and
//! resource catalog before offering capabilities to a model or view.
use super::{Error, Location, Request, Response};
use serde_json::{Value, json};
use std::collections::BTreeSet;
mod client;
/// Standalone ES module for application-owned JavaScript socket hosts.
pub const CLIENT: &str = include_str!("mcp/client.mjs");
pub use super::Ticket;
#[cfg(feature = "relay")]
pub use client::Host;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Status {
    Connected,
    Pending,
    Disabled,
    Failed,
    NeedsAuth,
}

/// A safe status projection. Use the raw operation for private diagnostics.
pub struct Server {
    pub name: String,
    pub status: Status,
    pub integration: Option<String>,
}

/// Runtime changes do not edit the configuration on disk. Connecting may
/// override a disabled configuration and installing may launch a local command.
pub enum Change {
    Install(Value),
    Remove,
    Connect,
    Disconnect,
}

impl Server {
    /// Project the data array from `mcp.list` after verifying its location.
    /// Diagnostics and private configuration stay in the original response.
    ///
    /// # Errors
    /// Rejects duplicate identities, unknown states and missing names.
    pub fn from_entries(response: &Value) -> Result<Vec<Self>, Error> {
        let mut names = BTreeSet::new();
        response
            .as_array()
            .ok_or(Error::Response)?
            .iter()
            .map(|entry| {
                let name = entry["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(Error::Response)?;
                if !names.insert(name) {
                    return Err(Error::Response);
                }
                let status = match entry["status"]["status"].as_str() {
                    Some("connected") => Status::Connected,
                    Some("pending") => Status::Pending,
                    Some("disabled") => Status::Disabled,
                    Some("needs_auth") => Status::NeedsAuth,
                    Some("failed") => Status::Failed,
                    _ => return Err(Error::Response),
                };
                let integration = entry
                    .get("integrationID")
                    .map(|id| id.as_str().map(String::from).ok_or(Error::Response))
                    .transpose()?;
                Ok(Self {
                    name: name.into(),
                    status,
                    integration,
                })
            })
            .collect()
    }
}

impl Change {
    /// Prepare a generated SDK call for one explicit directory. Inspect
    /// the server, executable, environment and destination together before
    /// approving. Dispatch the returned private input on the same host.
    ///
    /// # Errors
    /// Refuses invalid locations, server names, plans or denied changes.
    pub fn operation(
        self,
        directory: &str,
        server: &str,
        approve: impl FnOnce(&str, &str, &Self) -> bool,
    ) -> Result<(&'static str, Value), Error> {
        if directory.trim().is_empty() || directory.contains('\0') {
            return Err(Error::Parameters);
        }
        super::paths::append(&mut String::new(), "server", server)?;
        let (_, name) = self.route()?;
        if !approve(directory, server, &self) {
            return Err(Error::Parameters);
        }
        let mut input = json!({"location":{"directory":directory}, "server":server});
        if let Self::Install(config) = self {
            input["config"] = config;
        }
        Ok((name, input))
    }

    fn route(&self) -> Result<(&'static str, &'static str), Error> {
        Ok(match self {
            Self::Install(config) => {
                let usable = match config["type"].as_str() {
                    Some("local") => config["command"].as_array().is_some_and(|args| {
                        args.first()
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                            && args.iter().all(Value::is_string)
                    }),
                    Some("remote") => config["url"].as_str().is_some_and(|url| !url.is_empty()),
                    _ => false,
                };
                if !usable {
                    return Err(Error::Parameters);
                }
                ("PUT", "experimental.mcp.add")
            }
            Self::Remove => ("DELETE", "experimental.mcp.remove"),
            Self::Connect => ("POST", "experimental.mcp.connect"),
            Self::Disconnect => ("POST", "experimental.mcp.disconnect"),
        })
    }
}

impl Location<'_> {
    /// List configured servers in their reported order.
    ///
    /// # Errors
    /// Rejects incomplete or conflicting server identities and unknown states.
    pub fn mcp_servers(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Server>, Error> {
        let request = self.request("GET", "mcp.list", &[], vec![], None)?;
        let response = self.data(send(request)?)?;
        Server::from_entries(&response)
    }

    /// Apply one reviewed runtime change. Reconcile after any failed write.
    /// The host must authorize installation, command, identity and destination
    /// together. Configuration may contain credentials.
    ///
    /// # Errors
    /// Rejects malformed install plans, policy refusal and failed acknowledgements.
    pub fn change_mcp(
        &self,
        server: &str,
        change: Change,
        approve: impl FnOnce(&Self, &str, &Change) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        self.check()?;
        let (verb, name) = change.route()?;
        if !approve(self, server, &change) {
            return Err(Error::Parameters);
        }
        let body = if let Change::Install(config) = change {
            let mut body = json!({});
            body["config"] = config;
            Some(body)
        } else {
            None
        };
        let req = self.request(verb, name, &[("server", server)], vec![], body)?;
        let response = send(req)?;
        self.check()?;
        if response.status == 204 && response.body.is_none() {
            Ok(())
        } else {
            Err(Error::Response)
        }
    }

    /// Snapshot concrete resources and templates for connected servers.
    ///
    /// # Errors
    /// Rejects a missing catalog or duplicate URI within one server and category.
    pub fn mcp_resources(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let request = self.request("GET", "mcp.resource.catalog", &[], vec![], None)?;
        let catalog = self.data(send(request)?)?;
        for (category, field) in [("resources", "uri"), ("templates", "uriTemplate")] {
            let mut seen = BTreeSet::new();
            for entry in catalog[category].as_array().ok_or(Error::Response)? {
                let server = entry["server"].as_str().ok_or(Error::Response)?;
                let uri = entry[field].as_str().ok_or(Error::Response)?;
                if server.is_empty() || uri.is_empty() || !seen.insert((server, uri)) {
                    return Err(Error::Response);
                }
            }
        }
        Ok(catalog)
    }
}

/// The host binds an admitted view to its own session, server and location.
/// Forward only operations authorized for the particular view.
pub struct App<'a> {
    pub location: &'a Location<'a>,
    pub session: &'a str,
    pub server: &'a str,
}

impl App<'_> {
    fn post(
        &self,
        method: &str,
        mut body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        if !self.session.starts_with("ses") {
            return Err(Error::Parameters);
        }
        body["sessionID"] = self.session.into();
        let request = self.location.request(
            "POST",
            method,
            &[("server", self.server)],
            vec![],
            Some(body),
        )?;
        self.location.data(send(request)?)
    }

    /// Fetch one app resource. Treat returned markup and references as untrusted.
    ///
    /// # Errors
    /// Rejects an unrelated URI, server or malformed content.
    pub fn resource(
        &self,
        uri: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let result = self.post("experimental.mcp.app.resource", json!({"uri":uri}), send)?;
        if result["server"] != self.server || result["uri"] != uri || !result["contents"].is_array()
        {
            return Err(Error::Response);
        }
        Ok(result)
    }

    /// Use the app's own server tool name. The server enforces app visibility
    /// and permissions. Check `isError` even after an HTTP success.
    ///
    /// # Errors
    /// Refuses invalid arguments, transport failures and malformed results.
    pub fn call(
        &self,
        name: &str,
        arguments: Option<Value>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let mut body = json!({"name":name});
        if let Some(input) = arguments {
            if !input.is_object() {
                return Err(Error::Parameters);
            }
            body["arguments"] = input;
        }
        let result = self.post("experimental.mcp.app.call", body, send)?;
        if !result["isError"].is_boolean() || !result["content"].is_array() {
            return Err(Error::Response);
        }
        Ok(result)
    }
}
