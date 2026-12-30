//! Location discovery, plugin negotiation and project permission management.
//! The server's catalog is private input. It cannot grant local privileges.
use super::{Error, Location, Request, Response, binary::MEDIA_TYPE};
use crate::opencode::{approval::Context, definitions::Effect, skills};
use serde_json::Value;
use std::collections::BTreeSet;

mod grants;
mod plugins;
pub use grants::Saved;
pub use plugins::{Package, Plugins};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Directory {
    Agents,
    Commands,
    Skills,
    Forms,
    Requests,
}

fn key<'a>(v: &'a Value, name: &str) -> Result<&'a str, Error> {
    v[name]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Response)
}

impl Location<'_> {
    fn load_remote(
        &self,
        op: &str,
        request: Request,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        self.data(self.api.contract(op)?.exchange(request, send)?)
    }

    /// Read private, unfiltered server records. Check visibility and policy
    /// before publishing entries or sending their content to a model. Form
    /// and permission identities include the session.
    ///
    /// # Errors
    /// Refuses stale replies and ambiguous identities within a directory.
    pub fn records(
        &self,
        directory: Directory,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let op = match directory {
            Directory::Agents => "agent.list",
            Directory::Commands => "command.list",
            Directory::Skills => "skill.list",
            Directory::Forms => "form.list",
            Directory::Requests => "permission.request.list",
        };
        let request = self.request("GET", op, &[], vec![], None)?;
        let Value::Array(rows) = self.load_remote(op, request, send)? else {
            return Err(Error::Response);
        };
        let mut seen = BTreeSet::new();
        let field = if directory == Directory::Commands {
            "name"
        } else {
            "id"
        };
        for row in &rows {
            let scope = if matches!(directory, Directory::Forms | Directory::Requests) {
                key(row, "sessionID")?
            } else {
                ""
            };
            if !seen.insert((scope, key(row, field)?)) {
                return Err(Error::Response);
            }
        }
        Ok(rows)
    }

    /// Retrieve one server agent without inserting any of its instructions.
    ///
    /// # Errors
    /// Refuses an unrelated agent or scope.
    pub fn agent(
        &self,
        id: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let op = "agent.get";
        let request = self.request("GET", op, &[("agentID", id)], vec![], None)?;
        let item = self.load_remote(op, request, send)?;
        if key(&item, "id")? != id {
            return Err(Error::Response);
        }
        Ok(item)
    }

    /// Prepare a relative file read for a skill, including on-demand skills.
    /// The host checks the exact file, version and response byte limit. Use
    /// `SKILL.md` for the body without front matter.
    ///
    /// # Errors
    /// Refuses unsafe paths, incompatible media, denied skills and missing consent.
    pub fn skill_file(
        &self,
        id: &str,
        path: &str,
        context: &Context<'_>,
        agent: &str,
        approve: impl FnOnce(&str, &str) -> bool,
    ) -> Result<Request, Error> {
        let op = "experimental.skill.file";
        let request = self.request("GET", op, &[("skillID", id), ("*", path)], vec![], None)?;
        if !self.api.operations[op].definition["responses"]["200"]["content"][MEDIA_TYPE]
            .is_object()
        {
            return Err(Error::Catalog);
        }
        match skills::decision(context, agent, id).map_err(|_| Error::Parameters)? {
            Effect::Deny => return Err(Error::Parameters),
            Effect::Ask if !approve(id, path) => return Err(Error::Parameters),
            _ => {}
        }
        self.check()?;
        Ok(request)
    }
}
