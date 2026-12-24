//! Server-side automation controls. A session identifier over HTTP never
//! authorizes a local MCP event watch. The application approves each action,
//! its targets, timeout, persistence and working directory before sending.
use super::checked::{bind, confirm, exchange, id};
use super::{Api, Error, Request, Response};
use serde_json::{Value, json};
use std::collections::BTreeSet;
mod event;
pub use event::Event;
mod jobs;
pub use jobs::{Job, Jobs};
pub mod cancel;
pub mod host;
pub mod lifecycle;
pub mod tools;

/// Scope each listing explicitly. An empty filter includes all entries
/// visible to this server connection.
#[derive(Default, Clone, Copy)]
pub struct Filter<'a> {
    pub session: Option<&'a str>,
    pub directory: Option<&'a str>,
}

pub struct Automation<'a> {
    api: &'a Api<'a>,
    info: Value,
}

pub enum Change {
    Edit(Value),
    Pause,
    Resume,
    Run,
}

fn remote_action(body: &Value) -> Result<(), Error> {
    if body["trigger"]["type"] == "event" {
        return Err(Error::Parameters);
    }
    Ok(())
}

impl Filter<'_> {
    fn accepts(&self, info: &Value) -> bool {
        self.session.is_none_or(|v| info["sessionID"] == v)
            && self.directory.is_none_or(|v| info["directory"] == v)
    }

    /// Select an existing automation from a confirmed SDK result.
    /// Review the whole definition including its delivery target before
    /// accepting a change. The filter does not authorize access.
    ///
    /// # Errors
    /// Rejects malformed IDs and records outside the selected scope.
    pub fn snapshot(&self, expected: &str, info: Value) -> Result<Snapshot, Error> {
        if id(&info)? != expected
            || !self.accepts(&info)
            || ["directory", "projectID"]
                .into_iter()
                .any(|k| info[k].as_str().is_none_or(str::is_empty))
            || !info["action"].is_object()
            || !info["trigger"].is_object()
            || info.get("running").is_some_and(|v| !v.is_boolean())
            || !matches!(info["status"].as_str(), Some("active" | "paused" | "done"))
        {
            return Err(Error::Response);
        }
        super::paths::append(&mut String::new(), "automationID", expected)?;
        Ok(Snapshot(info))
    }
}

/// An inspected automation. Use one host, instance and exclusive writer
/// for review, the final read and submission. A timeout can hide a run.
pub struct Snapshot(Value);

impl Snapshot {
    #[must_use]
    pub fn info(&self) -> &Value {
        &self.0
    }

    /// Reopen the reviewed record through an authenticated HTTP connection
    /// to the same server and principal. Keep the host's exclusive writer
    /// through the subsequent change. The server offers no atomic condition.
    ///
    /// # Errors
    /// Rejects a failed read or any difference in the current record.
    /// Sends only a read, including when the review is stale.
    pub fn reopen<'a>(
        self,
        api: &'a Api<'a>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Automation<'a>, Error> {
        let entry = api.automation(id(&self.0)?, send)?;
        self.confirm(entry.info())?;
        Ok(entry)
    }

    /// Bind a generated SDK operation to the reviewed scope and current
    /// status. A manual run may submit a model turn or execute code.
    ///
    /// # Errors
    /// Rejects concurrent changes, conflicting IDs and unavailable runs.
    pub fn change(self, latest: &Value, change: Change) -> Result<(&'static str, Value), Error> {
        self.confirm(latest)?;
        change.operation(latest)
    }

    /// Prepare removal after confirming the exact record again.
    ///
    /// # Errors
    /// Rejects a changed record. A successful response cannot undo effects.
    pub fn remove(self, latest: &Value) -> Result<(&'static str, Value), Error> {
        let key = self.confirm(latest)?;
        Ok((
            "experimental.automation.delete",
            json!({"automationID":key}),
        ))
    }

    fn confirm(&self, latest: &Value) -> Result<&str, Error> {
        if latest != &self.0 {
            return Err(Error::Response);
        }
        id(&self.0)
    }
}

impl Change {
    fn operation(self, info: &Value) -> Result<(&'static str, Value), Error> {
        let key = id(info)?;
        let (op, _, body) = self.route(info)?;
        let mut fields = body.unwrap_or_else(|| json!({}));
        fields["automationID"] = key.into();
        Ok((op, fields))
    }

    fn route(self, info: &Value) -> Result<(&'static str, &'static str, Option<Value>), Error> {
        Ok(match self {
            Self::Edit(patch) => {
                remote_action(&patch)?;
                if patch.get("automationID").is_some()
                    || !["name", "trigger", "action", "expires", "timeout", "state"]
                        .iter()
                        .any(|key| patch.get(*key).is_some())
                {
                    return Err(Error::Parameters);
                }
                ("experimental.automation.update", "PATCH", Some(patch))
            }
            Self::Pause => ("experimental.automation.pause", "POST", None),
            Self::Resume => ("experimental.automation.resume", "POST", None),
            Self::Run => {
                if info["status"] != "active"
                    || !matches!(
                        info["trigger"]["type"].as_str(),
                        Some("every" | "at" | "cron")
                    )
                    || info
                        .get("running")
                        .is_some_and(|v| v.as_bool() != Some(false))
                {
                    return Err(Error::Parameters);
                }
                ("experimental.automation.run", "POST", None)
            }
        })
    }
}

impl<'a> Api<'a> {
    /// List matching automations without resolving relative schedules locally.
    ///
    /// # Errors
    /// Rejects repeated IDs, another session or a different directory.
    pub fn automations(
        &'a self,
        filter: Filter<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Automation<'a>>, Error> {
        let op = "experimental.automation.list";
        let mut query = Vec::new();
        if let Some(s) = filter.session {
            query.push(("sessionID".into(), s.into()));
        }
        if let Some(d) = filter.directory {
            query.push(("directory".into(), d.into()));
        }
        let request = bind(self, op, "GET", &[], query, None)?;
        let Value::Array(rows) = exchange(self, op, request, send)? else {
            return Err(Error::Response);
        };
        let mut seen = BTreeSet::new();
        for row in &rows {
            if !filter.accepts(row) || !seen.insert(id(row)?) {
                return Err(Error::Response);
            }
        }
        Ok(rows
            .into_iter()
            .map(|info| Automation { api: self, info })
            .collect())
    }

    /// Start a timer automation from the approved payload. Omitting both
    /// scope fields delegates directory choice to the server.
    ///
    /// # Errors
    /// Rejects event watches, unrelated receipts and malformed requests.
    pub fn create_automation(
        &'a self,
        body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Automation<'a>, Error> {
        remote_action(&body)?;
        let op = "experimental.automation.create";
        let session = body["sessionID"].as_str().map(str::to_owned);
        let directory = body["directory"].as_str().map(str::to_owned);
        let request = bind(self, op, "POST", &[], vec![], Some(body))?;
        let info = exchange(self, op, request, send)?;
        id(&info)?;
        let filter = Filter {
            session: session.as_deref(),
            directory: directory.as_deref(),
        };
        if !filter.accepts(&info) {
            return Err(Error::Response);
        }
        Ok(Automation { api: self, info })
    }

    /// Refresh status before authorizing a change. Verify session, directory
    /// and project when reopening an ID from storage.
    ///
    /// # Errors
    /// Rejects a mismatched identity or an invalid reply.
    pub fn automation(
        &'a self,
        key: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Automation<'a>, Error> {
        let op = "experimental.automation.get";
        let request = bind(self, op, "GET", &[("automationID", key)], vec![], None)?;
        let info = exchange(self, op, request, send)?;
        if id(&info)? != key {
            return Err(Error::Response);
        }
        Ok(Automation { api: self, info })
    }
}

impl Automation<'_> {
    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Edit, pause, resume or run once. A manual run leaves the schedule in
    /// the server's hands. Reopen after a lost response before taking action.
    ///
    /// # Errors
    /// Refuses a manual event delivery, a nonactive timer or changed identity.
    pub fn change(
        mut self,
        change: Change,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Self, Error> {
        let (op, verb, body) = change.route(&self.info)?;
        let request = bind(
            self.api,
            op,
            verb,
            &[("automationID", id(&self.info)?)],
            vec![],
            body,
        )?;
        let next = exchange(self.api, op, request, send)?;
        if ["id", "projectID", "directory", "sessionID"]
            .iter()
            .any(|&field| self.info[field] != next[field])
        {
            return Err(Error::Response);
        }
        self.info = next;
        Ok(self)
    }

    /// Delete only this automation. Existing side effects may remain.
    ///
    /// # Errors
    /// Requires confirmation from the same server.
    pub fn remove(
        self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let op = "experimental.automation.delete";
        let request = bind(
            self.api,
            op,
            "DELETE",
            &[("automationID", id(&self.info)?)],
            vec![],
            None,
        )?;
        confirm(self.api, op, request, send)
    }
}
