//! Session discovery, activity and cost reports. Reopen a session after
//! changes before relying on any mutable field in a returned snapshot.
use super::super::{
    Direction, Pages,
    checked::{bind, exchange},
    schema::Contract,
};
use super::{Api, Error, Request, Response, Session, Value};
use std::collections::BTreeSet;

/// Omit fields to accept the server's behavior. For a root-only search
/// pass `Some("null")` as the parent, the server's literal root marker.
#[derive(Default)]
pub struct Search<'a> {
    pub parent: Option<&'a str>,
    pub directory: Option<&'a str>,
    pub project: Option<&'a str>,
    pub subpath: Option<&'a str>,
    pub title: Option<&'a str>,
    pub archived: Option<bool>,
    pub order: Option<&'a str>,
    pub limit: Option<usize>,
}

pub struct Sessions<'a> {
    api: &'a Api<'a>,
    contract: Contract<'a>,
    filter: Search<'a>,
    pages: Pages,
    seen: BTreeSet<String>,
    retired: bool,
}

/// A local activity window in Unix milliseconds. The end is exclusive.
#[derive(Default)]
pub struct Activity<'a> {
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub project: Option<&'a str>,
    pub timezone: Option<&'a str>,
    pub tools: Option<&'a str>,
}

pub(super) fn include(query: &mut Vec<(String, String)>, name: &str, value: Option<impl ToString>) {
    if let Some(value) = value {
        query.push((name.into(), value.to_string()));
    }
}

impl Search<'_> {
    fn accepts(&self, info: &Value) -> bool {
        self.parent.is_none_or(|id| {
            if id == "null" {
                info.get("parentID").is_none()
            } else {
                info["parentID"] == id
            }
        }) && self
            .directory
            .is_none_or(|d| info["location"]["directory"] == d)
            && self.project.is_none_or(|p| info["projectID"] == p)
            && self.subpath.is_none_or(|p| info["subpath"] == p)
            && self
                .archived
                .is_none_or(|v| info["time"]["archived"].is_number() == v)
    }
}

/// Inspect an unwrapped `session.active` response from one server process.
/// Poll for completion separately. Losing sight of a session can also mean
/// that a different process now owns it.
///
/// # Errors
/// Rejects malformed identities or unexpected process states.
pub fn active(data: Value) -> Result<BTreeSet<String>, Error> {
    let Value::Object(entries) = data else {
        return Err(Error::Response);
    };
    let mut active = BTreeSet::new();
    for (id, state) in entries {
        if !id.starts_with("ses")
            || state["type"] != "running"
            || super::super::paths::append(&mut String::new(), "id", &id).is_err()
        {
            return Err(Error::Response);
        }
        active.insert(id);
    }
    Ok(active)
}

impl<'a> Api<'a> {
    /// Start a bounded search in the selected order. Title patterns use the
    /// server's wildcard semantics. Subsequent requests keep the same scope.
    ///
    /// # Errors
    /// Refuses a relative filter without a project and a zero page size.
    pub fn sessions(&'a self, filter: Search<'a>, budget: usize) -> Result<Sessions<'a>, Error> {
        if filter.subpath.is_some() && filter.project.is_none() || filter.limit == Some(0) {
            return Err(Error::Parameters);
        }
        let mut query = Vec::new();
        for (name, value) in [
            ("parentID", filter.parent),
            ("directory", filter.directory),
            ("project", filter.project),
            ("subpath", filter.subpath),
            ("search", filter.title),
            ("order", filter.order),
        ] {
            include(&mut query, name, value);
        }
        include(&mut query, "limit", filter.limit);
        include(&mut query, "archived", filter.archived);
        let op = "session.list";
        Ok(Sessions {
            api: self,
            contract: self.contract(op)?,
            filter,
            pages: Pages::new(self, op, &[], query, Direction::Next, budget)?,
            seen: BTreeSet::new(),
            retired: false,
        })
    }

    /// The current server process's snapshot. Absence is not a completion
    /// receipt and says nothing about a different worker.
    ///
    /// # Errors
    /// Rejects malformed identities or statuses.
    pub fn active_sessions(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<BTreeSet<String>, Error> {
        let op = "session.active";
        let request = bind(self, op, "GET", &[], vec![], None)?;
        active(exchange(self, op, request, send)?)
    }

    /// Inspect local activity, usage and tool reliability over the requested
    /// window. The host chooses the project, time zone and tool detail.
    ///
    /// # Errors
    /// Refuses reversed ranges or unrelated reports.
    pub fn activity(
        &self,
        filter: &Activity<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        if filter
            .from
            .zip(filter.to)
            .is_some_and(|(start, end)| start >= end)
        {
            return Err(Error::Parameters);
        }
        let op = "experimental.session.stats";
        let mut query = Vec::new();
        include(&mut query, "from", filter.from);
        include(&mut query, "to", filter.to);
        include(&mut query, "timezone", filter.timezone);
        include(&mut query, "project", filter.project);
        include(&mut query, "tools", filter.tools);
        let request = bind(self, op, "GET", &[], query, None)?;
        let info = exchange(self, op, request, send)?;
        if filter.from.is_some_and(|v| info["range"]["from"] != v)
            || filter.to.is_some_and(|v| info["range"]["to"] != v)
        {
            return Err(Error::Response);
        }
        Ok(info)
    }
}

impl<'a> Sessions<'a> {
    /// Return confirmed handles and retain the server's next cursor.
    ///
    /// # Errors
    /// A scope mismatch, duplicate, exhausted budget or failed response
    /// retires this traversal. Start a new search to reconcile mutations.
    pub fn next(
        &mut self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Vec<Session<'a>>>, Error> {
        if self.retired {
            return Ok(None);
        }
        self.retired = true;
        let Some(rows) = self.pages.next(|r| self.contract.exchange(r, send))? else {
            return Ok(None);
        };
        if self.filter.limit.is_some_and(|n| rows.len() > n) {
            return Err(Error::Response);
        }
        let mut results = Vec::with_capacity(rows.len());
        for row in rows {
            let session = Session::from_info(self.api, row, None)?;
            if !self.filter.accepts(session.info()) || !self.seen.insert(session.id().to_owned()) {
                return Err(Error::Response);
            }
            results.push(session);
        }
        self.retired = false;
        Ok(Some(results))
    }
}
