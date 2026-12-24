//! Native goal state for one server session. A read never starts a turn.
//! Observe events in stream order, including while the host waits for a reply.
use super::{Error, Request, Response, Session};
use crate::opencode::api::{Location, events::Event, rpc};
use semver::Version;
use serde_json::{Value, json};
use std::sync::{Arc, Weak};

#[cfg(feature = "relay")]
mod command;
#[cfg(feature = "relay")]
pub use command::{Command, Prepared, Receipt};

/// The absence of fresh evidence is distinct from a confirmed empty goal.
#[derive(Default)]
pub enum State {
    #[default]
    Unknown,
    Absent,
    Present(Goal),
}

pub struct Goal {
    pub objective: String,
    pub status: Status,
    pub rounds: u64,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Active,
    Paused,
    Complete,
}

fn decode(value: &Value) -> Result<State, Error> {
    if value.is_null() {
        return Ok(State::Absent);
    }
    let status = match value["status"].as_str() {
        Some("active") => Status::Active,
        Some("paused") => Status::Paused,
        Some("complete") => Status::Complete,
        _ => return Err(Error::Response),
    };
    let objective = value["objective"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Response)?;
    let rounds = value["rounds"].as_u64().ok_or(Error::Response)?;
    let reason = value
        .get("reason")
        .map(|v| v.as_str().map(String::from).ok_or(Error::Response))
        .transpose()?;
    Ok(State::Present(Goal {
        objective: objective.into(),
        status,
        rounds,
        reason,
    }))
}

/// A single outstanding goal read. Drop it on cancellation or timeout to
/// release the hold without claiming the server cleared the goal.
pub struct Read(Arc<()>);

/// Keep a separate tracker per authorized account, directory and session.
pub struct Tracker<'a> {
    session: &'a Session<'a>,
    location: &'a Location<'a>,
    pending: Weak<()>,
    #[cfg(feature = "relay")]
    prepared: Arc<()>,
    state: State,
}

impl<'a> Session<'a> {
    /// Bind a confirmed session to the server's resolved location and version.
    /// Reopen both handles after the session moves or the connection ends.
    ///
    /// # Errors
    /// Rejects incompatible versions, projects, directories and server catalogs.
    pub fn goals(
        &'a self,
        location: &'a Location<'a>,
        version: &str,
    ) -> Result<Tracker<'a>, Error> {
        location.check()?;
        if !std::ptr::eq(self.api, location.api)
            || self.info["location"]["directory"] != location.directory()
            || self.info["projectID"] != location.project()["id"]
        {
            return Err(Error::Parameters);
        }
        if Version::parse(version).map_err(|_| Error::Parameters)? < Version::new(2, 2, 5) {
            return Err(Error::Operation);
        }
        Ok(Tracker {
            session: self,
            location,
            pending: Weak::new(),
            #[cfg(feature = "relay")]
            prepared: Arc::default(),
            state: State::Unknown,
        })
    }
}

impl Tracker<'_> {
    /// Inspect the latest confirmed value. Retired handles have no authority.
    #[must_use]
    pub fn state(&self) -> &State {
        if self.location.check().is_ok() {
            &self.state
        } else {
            &State::Unknown
        }
    }

    /// The goal alone would keep this turn open. On idle, recheck an active
    /// goal once before waiting since other processes may pause it silently.
    #[must_use]
    pub fn holds_turn(&self) -> bool {
        self.location.check().is_ok()
            && (self.pending.strong_count() > 0
                || matches!(
                    self.state,
                    State::Present(Goal {
                        status: Status::Active,
                        ..
                    })
                ))
    }

    /// Invalidate any older observation, even a pending read.
    pub fn invalidate(&mut self) {
        self.pending = Weak::new();
        #[cfg(feature = "relay")]
        {
            self.prepared = Arc::default();
        }
        self.state = State::Unknown;
    }

    /// Prepare an explicit read, refresh or idle check. A second read
    /// supersedes the first. Send only over the issuing connection.
    ///
    /// # Errors
    /// Refuses a retired location or incompatible RPC endpoint.
    pub fn read(&mut self) -> Result<(Read, Request), Error> {
        self.invalidate();
        self.location.check()?;
        let call = rpc::Call {
            id: "opencode.goal",
            method: "get",
            directory: Some(self.location.directory()),
        };
        let request = call.prepare(self.session.api, &json!({"sessionID":self.session.id()}))?;
        let token = Read(Arc::new(()));
        self.pending = Arc::downgrade(&token.0);
        Ok((token, request))
    }

    /// Accept a correlated transport result. False means a newer observation
    /// won or the token belongs to another tracker.
    ///
    /// # Errors
    /// A failed read releases the goal hold and leaves the state unknown.
    pub fn finish(&mut self, read: Read, reply: Result<Response, Error>) -> Result<bool, Error> {
        if !self.pending.ptr_eq(&Arc::downgrade(&read.0)) {
            return Ok(false);
        }
        drop(read);
        self.invalidate();
        self.location.check()?;
        let rpc::Reply::Output(output) = rpc::Reply::decode(reply?)? else {
            return Err(Error::Response);
        };
        self.state = decode(&output)?;
        Ok(true)
    }

    /// Apply one native update. Unrelated updates leave pending reads intact.
    ///
    /// # Errors
    /// Refresh after malformed updates. Rebind after location invalidation.
    pub fn observe(&mut self, event: &Event) -> Result<bool, Error> {
        self.location.observe(event);
        self.location.check()?;
        let data = &event.raw()["data"];
        if event.kind() != "rpc.opencode.goal.changed"
            || event.directory() != Some(self.location.directory())
            || data["sessionID"] != self.session.id()
        {
            return Ok(false);
        }
        self.invalidate();
        self.state = decode(data.get("goal").ok_or(Error::Response)?)?;
        Ok(true)
    }
}
