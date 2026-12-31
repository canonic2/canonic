//! Terminal and shell clients for a trusted server contract. The application
//! authorizes the exact executable, environment, directory and socket origin.
//! Treat terminal output, commands and metadata as private and untrusted.
use super::{Api, Error, Location, Request, Response};
use serde_json::Value;
use std::collections::BTreeSet;
mod attach;
pub mod control;
mod local;
mod persistent;
mod record;
mod shell;
pub use attach::{Attach, Role};
pub use local::{LocalReplay, LocalStream};
pub use persistent::{Snapshot, prepare_restart};
pub use record::Record;
pub use shell::{Page, Shell};

/// Optional ES module for an approved local or persistent terminal socket.
pub const PORT: &str = include_str!("terminal/port.mjs");

/// Local terminals belong to a specific location epoch. Persistent terminals
/// belong to a server session and use a separate set of operations.
#[derive(Clone)]
pub struct Terminals<'a> {
    api: &'a Api<'a>,
    scope: Scope<'a>,
}

#[derive(Clone)]
enum Scope<'a> {
    Local(Location<'a>),
    Session(String),
}

/// A checked server identity plus its most recent metadata.
pub struct Pty<'a> {
    terminals: Terminals<'a>,
    id: String,
    info: Value,
}

impl<'a> Location<'a> {
    #[must_use]
    pub fn terminals(&self) -> Terminals<'a> {
        Terminals {
            api: self.api,
            scope: Scope::Local(self.clone()),
        }
    }
}

fn identity(info: &Value) -> Result<&str, Error> {
    info["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Response)
}

impl<'a> Terminals<'a> {
    fn operation<'s>(&self, local: &'s str, persistent: &'s str) -> &'s str {
        match self.scope {
            Scope::Local(_) => local,
            Scope::Session(_) => persistent,
        }
    }

    fn request(
        &self,
        verb: &str,
        operation: &str,
        id: Option<&str>,
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> Result<Request, Error> {
        let ids = id.map(|id| [("ptyID", id)]);
        let request = match &self.scope {
            Scope::Local(location) => {
                location.request(verb, operation, ids.as_slice().as_flattened(), query, body)?
            }
            Scope::Session(session) => {
                let fallback = [("sessionID", session.as_str())];
                self.api
                    .prepare(operation, ids.as_ref().unwrap_or(&fallback), query, body)?
            }
        };
        if request.method != verb {
            return Err(Error::Catalog);
        }
        Ok(request)
    }

    fn exchange(
        &self,
        operation: &str,
        request: Request,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let reply = self.api.contract(operation)?.exchange(request, send)?;
        match &self.scope {
            Scope::Local(location) => location.data(reply),
            Scope::Session(_) => data(reply),
        }
    }

    fn verify(&self, info: &Value, expected: Option<&str>) -> Result<(), Error> {
        let id = identity(info)?;
        if expected.is_some_and(|wanted| wanted != id) {
            return Err(Error::Response);
        }
        if let Scope::Session(session) = &self.scope
            && info["sessionID"] != session.as_str()
        {
            return Err(Error::Response);
        }
        Ok(())
    }

    fn bind(&self, info: Value, expected: Option<&str>) -> Result<Pty<'a>, Error> {
        self.verify(&info, expected)?;
        Ok(Pty {
            terminals: self.clone(),
            id: identity(&info)?.to_owned(),
            info,
        })
    }

    /// Read the terminal inventory without attaching to any process.
    ///
    /// # Errors
    /// Rejects duplicated IDs, foreign sessions or an invalid response.
    pub fn list(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Pty<'a>>, Error> {
        let operation = self.operation("pty.list", "experimental.persistentPty.list");
        let request = self.request("GET", operation, None, vec![], None)?;
        let Value::Array(items) = self.exchange(operation, request, send)? else {
            return Err(Error::Response);
        };
        let mut ids = BTreeSet::new();
        items
            .into_iter()
            .map(|item| {
                let pty = self.bind(item, None)?;
                if !ids.insert(pty.id.clone()) {
                    return Err(Error::Response);
                }
                Ok(pty)
            })
            .collect()
    }

    /// Start one explicitly authorized process. The server interprets any
    /// omitted fields. Reconcile with the list after an ambiguous failure.
    ///
    /// # Errors
    /// Refuses incompatible input or a response outside the selected scope.
    pub fn create(
        &self,
        body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Pty<'a>, Error> {
        let operation = self.operation("pty.create", "experimental.persistentPty.create");
        let request = self.request("POST", operation, None, vec![], Some(body))?;
        self.bind(self.exchange(operation, request, send)?, None)
    }

    /// Reopen a terminal from a saved server, scope and ID.
    ///
    /// # Errors
    /// Refuses another terminal or session and stale locations.
    pub fn get(
        &self,
        id: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Pty<'a>, Error> {
        let operation = self.operation("pty.get", "experimental.persistentPty.get");
        let request = self.request("GET", operation, Some(id), vec![], None)?;
        self.bind(self.exchange(operation, request, send)?, Some(id))
    }
}

fn data(reply: Response) -> Result<Value, Error> {
    reply
        .json()?
        .as_object_mut()
        .and_then(|o| o.remove("data"))
        .ok_or(Error::Response)
}

impl Pty<'_> {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Update the title or dimensions, including a controller attachment ID
    /// for persistent terminals when required.
    ///
    /// # Errors
    /// Preserve the last known state on failure or an identity mismatch.
    pub fn update(
        &mut self,
        body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let group = &self.terminals;
        let operation = group.operation("pty.update", "experimental.persistentPty.update");
        let request = group.request("PUT", operation, Some(&self.id), vec![], Some(body))?;
        let value = group.exchange(operation, request, send)?;
        group.verify(&value, Some(&self.id))?;
        self.info = value;
        Ok(())
    }

    /// Stop and remove only this terminal. Dropping a handle leaves it alone.
    ///
    /// # Errors
    /// Confirmation requires a successful empty response. On failure look
    /// up the ID before deciding whether to attempt another removal.
    pub fn remove(
        self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let group = self.terminals;
        let operation = group.operation("pty.remove", "experimental.persistentPty.remove");
        let request = group.request("DELETE", operation, Some(&self.id), vec![], None)?;
        let reply = group.api.contract(operation)?.exchange(request, send)?;
        if reply.status != 204 || reply.body.is_some() {
            return Err(Error::Response);
        }
        if let Scope::Local(location) = group.scope {
            location.check()?;
        }
        Ok(())
    }
}
