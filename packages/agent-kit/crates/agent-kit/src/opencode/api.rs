//! Prepare requests from a trusted, version-matched `OpenCode` server schema.
//! This module never chooses an origin, attaches credentials or sends a request.

use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(feature = "relay")]
pub mod artifacts;
pub mod auth;
#[cfg(feature = "relay")]
pub mod automation;
pub mod binary;
pub mod blob;
pub mod catalog;
#[cfg(feature = "relay")]
mod checked;
mod display_json;
pub mod events;
pub mod files;
#[cfg(feature = "relay")]
pub mod generate;
mod location;
pub use location::{Location, loaded_directories};
#[cfg(feature = "relay")]
pub mod machine;
pub mod mcp;
#[cfg(feature = "relay")]
pub mod media;
mod paths;
#[cfg(feature = "relay")]
pub mod project;
#[cfg(feature = "relay")]
pub mod remote;
pub mod rpc;
#[cfg(feature = "relay")]
pub mod schema;
#[cfg(feature = "relay")]
pub mod server;
#[cfg(feature = "relay")]
pub mod services;
pub mod session;
pub mod spaces;
#[cfg(feature = "relay")]
pub mod terminal;
mod ticket;
pub use paths::Route;
pub use ticket::Ticket;
mod pages;
pub use pages::{Direction, MessagePages, Pages};

/// An operation selected by its published ID.
pub struct Operation<'a> {
    pub method: &'static str,
    pub template: &'a str,
    /// Inspect the full parameter, body, response and security descriptions.
    pub definition: &'a Value,
}

/// Discovery is separate from authorization. Applications may expose only a
/// reviewed subset of the operations advertised by their server.
pub struct Api<'a> {
    operations: BTreeMap<&'a str, Operation<'a>>,
    generation: std::sync::atomic::AtomicUsize,
    #[cfg(feature = "relay")]
    components: &'a Value,
}

/// URL path and method for an application-provided HTTP client. Query parameters
/// are unencoded pairs for the HTTP client's own query encoder.
pub struct Request {
    pub method: &'static str,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub body: Option<Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("server did not confirm the requested operation")]
    Response,
    #[error("server transport failed")]
    Transport,
    #[error("invalid or ambiguous server operation catalog")]
    Catalog,
    #[error("unknown server operation")]
    Operation,
    #[error("invalid or missing server operation parameters")]
    Parameters,
}

/// Host-authenticated HTTP response. The host bounds and decodes the body.
pub struct Response {
    pub status: u16,
    pub body: Option<Value>,
}

/// The receipt and newest page after the server becomes idle. Neither a
/// receipt nor an idle wait proves that the agent succeeded. Check the
/// messages and execution events for the intended answer.
pub struct Exchange {
    pub receipt: Value,
    pub messages: Value,
}

impl Api<'_> {
    /// Submit one server turn over the application transport. Preflight all
    /// three operations before submitting private content. The caller owns
    /// the connection, timeouts, session exclusivity and any reconciliation.
    /// Never automatically replay an ambiguous write.
    ///
    /// # Errors
    /// Refuses incompatible catalogs, inbox-only delivery and unexpected replies.
    pub fn turn(
        &self,
        session: &str,
        body: Value,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<Exchange, Error> {
        if !body["text"].is_string() || body.get("resume").is_some_and(|v| v != true) {
            return Err(Error::Parameters);
        }
        let ids = [("sessionID", session)];
        let submit = self.prepare("session.prompt", &ids, vec![], Some(body))?;
        let wait = self.prepare("experimental.session.wait", &ids, vec![], None)?;
        let read = self.prepare(
            "session.message.list",
            &ids,
            vec![("order".into(), "desc".into())],
            None,
        )?;
        if (submit.method, wait.method, read.method) != ("POST", "POST", "GET") {
            return Err(Error::Catalog);
        }
        let receipt = send(submit)?.json()?;
        let item = &receipt["data"];
        if !item.is_object() || item.get("sessionID").is_some_and(|id| id != session) {
            return Err(Error::Response);
        }
        if send(wait)?.status != 204 {
            return Err(Error::Response);
        }
        let messages = send(read)?.json()?;
        Ok(Exchange { receipt, messages })
    }
}

impl Response {
    fn json(self) -> Result<Value, Error> {
        if self.status != 200 {
            return Err(Error::Response);
        }
        self.body.filter(Value::is_object).ok_or(Error::Response)
    }
}

impl<'a> Api<'a> {
    /// Index the server's HTTP operations without fetching external references.
    ///
    /// # Errors
    /// Rejects duplicate IDs, malformed definitions and nonlocal paths.
    pub fn discover(schema: &'a Value) -> Result<Self, Error> {
        let mut operations = BTreeMap::new();
        for (path, item) in schema["paths"].as_object().ok_or(Error::Catalog)? {
            if !paths::valid(path) {
                return Err(Error::Catalog);
            }
            for method in ["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS", "HEAD"] {
                let Some(definition) = item.get(method.to_ascii_lowercase()) else {
                    continue;
                };
                let id = definition["operationId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(Error::Catalog)?;
                if operations
                    .insert(
                        id,
                        Operation {
                            method,
                            template: path,
                            definition,
                        },
                    )
                    .is_some()
                {
                    return Err(Error::Catalog);
                }
            }
        }
        if operations.is_empty() {
            return Err(Error::Catalog);
        }
        Ok(Self {
            operations,
            generation: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "relay")]
            components: &schema["components"]["schemas"],
        })
    }

    /// Includes experimental routes when advertised by the selected version.
    pub fn operations(&self) -> impl Iterator<Item = (&str, &Operation<'a>)> {
        self.operations.iter().map(|(&id, op)| (id, op))
    }

    /// Expand a reviewed route with opaque IDs. Bind a trailing wildcard
    /// using the key `*` and a relative path. The host validates the body
    /// and query against the selected version and handles streaming responses.
    ///
    /// # Errors
    /// Fails on unknown operation IDs, missing or unused path values, unsafe
    /// segments and absent required bodies. Never includes values in errors.
    pub fn prepare(
        &self,
        operation: &str,
        ids: &[(&str, &str)],
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> Result<Request, Error> {
        self.bind(operation, ids, query, body, false)
    }

    fn bind(
        &self,
        operation: &str,
        ids: &[(&str, &str)],
        query: Vec<(String, String)>,
        body: Option<Value>,
        binary: bool,
    ) -> Result<Request, Error> {
        let op = self.operations.get(operation).ok_or(Error::Operation)?;
        if op.definition["requestBody"]["required"] == true && body.is_none() && !binary {
            return Err(Error::Parameters);
        }
        for parameter in op.definition["parameters"].as_array().into_iter().flatten() {
            if parameter["in"] == "query" && parameter["required"] == true {
                let name = parameter["name"].as_str().ok_or(Error::Catalog)?;
                if !query.iter().any(|(key, _)| key == name) {
                    return Err(Error::Parameters);
                }
            }
        }
        let mut path = String::new();
        let mut used = BTreeSet::new();
        for part in op.template[1..].split('/') {
            path.push('/');
            if let Some(key) = parameter(part).or_else(|| (part == "*").then_some("*")) {
                let (_, value) = ids
                    .iter()
                    .find(|(name, _)| *name == key)
                    .ok_or(Error::Parameters)?;
                paths::append(&mut path, key, value)?;
                used.insert(key);
            } else {
                path.push_str(part);
            }
        }
        if used.len() != ids.len() || self.route(op.method, &path)?.operation != operation {
            return Err(Error::Parameters);
        }
        Ok(Request {
            method: op.method,
            path,
            query,
            body,
        })
    }
}

fn parameter(part: &str) -> Option<&str> {
    part.strip_prefix('{')?
        .strip_suffix('}')
        .filter(|key| segment(key))
}

pub(super) fn segment(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}
