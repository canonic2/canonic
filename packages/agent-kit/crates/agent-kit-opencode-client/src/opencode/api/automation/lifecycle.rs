//! Persistent local scheduling for the `OpenCode` automation service.
//! Store records privately, separate from the workflow receipts used for
//! individual effects. The host serializes claims and settles them once.
use super::{Error, Value, json};
use serde::{Deserialize, Serialize};

mod changes;
pub use changes::Edit;
mod prompts;
pub use prompts::{Admission, Target};
mod delivery;
pub use delivery::{Claim, Completion, Failures, Source};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Active,
    Paused,
    Done,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Fired,
    Late,
    Skipped,
    Disabled,
    Failed,
    Expired,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Position {
    agent: String,
    cursor: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Columns {
    id: String,
    project_id: String,
    session_id: Option<String>,
    directory: String,
    name: String,
    trigger: Value,
    tz: String,
    action: Value,
    status: Status,
    next_due_at: Option<u64>,
    retry_at: Option<u64>,
    event_position: Option<Position>,
    expires_at: Option<u64>,
    timeout: Option<String>,
    state: Value,
    run_count: u64,
    failures: u64,
    last_run_at: Option<u64>,
    last_outcome: Option<Outcome>,
    last_output: Option<String>,
    last_message_id: Option<String>,
    time_created: u64,
    time_updated: u64,
}

/// A trusted, already authorized definition and its scheduling state.
/// Use one storage namespace per principal and server.
#[derive(Clone)]
pub struct Record(Columns);

/// How a local scheduler interprets expiry. A timer with a grace period
/// can still fire at expiry or briefly after. Event watches never do.
#[derive(Clone, Copy)]
pub enum Expiry {
    Exclusive,
    TimerGrace { late_after_ms: u64 },
}

impl Expiry {
    pub const OPENCODE: Self = Self::TimerGrace {
        late_after_ms: 60_000,
    };
    pub(super) fn elapsed(self, due: Option<u64>, now: u64, end: Option<u64>) -> bool {
        let Some(end) = end else { return false };
        match (self, due) {
            (Self::TimerGrace { late_after_ms }, Some(slot)) => {
                now > end && (slot > end || now.saturating_sub(slot) >= late_after_ms)
            }
            _ => now >= end,
        }
    }

    pub(super) fn beyond(self, at: u64, end: Option<u64>) -> bool {
        end.is_some_and(|end| match self {
            Self::Exclusive => at >= end,
            Self::TimerGrace { .. } => at > end,
        })
    }
}

/// Resolve the first occurrence strictly after the given clock for a
/// repeating timer. The callback receives the trigger, zone, previous
/// due time and clock. Keep interval phase anchored to the due time.
pub type Calendar<'a> = dyn FnMut(&Value, &str, u64, u64) -> Result<u64, Error> + 'a;

impl Record {
    /// Read a private automation row with decoded JSON columns. Validate
    /// the definition against the trusted server schema and check
    /// ownership before use. Loading a record authorizes no effects.
    ///
    /// # Errors
    /// Rejects malformed or contradictory scheduling state.
    pub fn restore(row: Value) -> Result<Self, Error> {
        let data: Columns = serde_json::from_value(row).map_err(|_| Error::Response)?;
        let event = match data.trigger["type"].as_str() {
            Some("at" | "every" | "cron") => false,
            Some("event") => true,
            _ => return Err(Error::Response),
        };
        if !data.id.starts_with("aut_")
            || data.id.len() == 4
            || data.id.chars().any(char::is_control)
            || [&data.project_id, &data.directory, &data.name, &data.tz]
                .iter()
                .any(|v| v.is_empty())
            || data
                .session_id
                .as_ref()
                .is_some_and(|s| !s.starts_with("ses"))
            || !matches!(
                data.action["type"].as_str(),
                Some("prompt" | "shell" | "code")
            )
            || event != data.event_position.is_some()
            || (event && data.session_id.is_none())
            || data
                .event_position
                .as_ref()
                .is_some_and(|p| p.agent.trim().is_empty())
            || data.next_due_at.is_some() != (!event && data.status != Status::Done)
            || (data.retry_at.is_some() && data.status != Status::Active)
        {
            return Err(Error::Response);
        }
        Ok(Self(data))
    }

    /// Create from the resolved, host-approved automation info. Supply
    /// the authenticating agent only for an event watch. Normalize the
    /// first timer slot and expiry before creation.
    ///
    /// # Errors
    /// Refuses inconsistent schedules and first slots outside expiry.
    pub fn new(info: &Value, agent: Option<&str>, now: u64, expiry: Expiry) -> Result<Self, Error> {
        let position = agent.map(|a| json!({"agent":a,"cursor":null}));
        let active = info["trigger"]["type"] == "event" || info.get("nextDueAt").is_some();
        let record = Self::restore(json!({
            "id":info["id"],"name":info["name"],"directory":info["directory"],
            "project_id":info["projectID"],"session_id":info["sessionID"],
            "action":info["action"],"trigger":info["trigger"],"tz":info["tz"],
            "expires_at":info["expires"],"timeout":info["timeout"],"state":info["state"],
            "status":if active {"active"} else {"done"},"event_position":position,
            "next_due_at":info["nextDueAt"],"run_count":0,"failures":0,
            "time_created":now,"time_updated":now
        }))?;
        if expiry.beyond(record.0.next_due_at.unwrap_or(now), record.0.expires_at) {
            return Err(Error::Parameters);
        }
        Ok(record)
    }

    /// Serialize the private row including the retry clock and event cursor.
    ///
    /// # Errors
    /// Propagates serialization errors without exposing row data.
    pub fn row(&self) -> Result<Value, Error> {
        serde_json::to_value(&self.0).map_err(|_| Error::Response)
    }

    /// Project the private row as service info. Only include the running
    /// flag for a currently executing shell or code action.
    #[must_use]
    pub fn info(&self, running: bool) -> Value {
        let row = &self.0;
        let mut result = json!({
            "id":row.id,"name":row.name,"directory":row.directory,"projectID":row.project_id,
            "trigger":row.trigger,"tz":row.tz,"action":row.action,"status":row.status,
            "runCount":row.run_count,"time":{"created":row.time_created,"updated":row.time_updated}
        });
        for (key, value) in [
            ("sessionID", json!(row.session_id)),
            ("expires", json!(row.expires_at)),
            ("timeout", json!(row.timeout)),
            ("lastOutput", json!(row.last_output)),
            ("lastOutcome", json!(row.last_outcome)),
            ("lastRunAt", json!(row.last_run_at)),
            ("nextDueAt", json!(row.next_due_at)),
            ("state", row.state.clone()),
        ] {
            if !value.is_null() {
                result[key] = value;
            }
        }
        if running && row.action["type"] != "prompt" {
            result["running"] = true.into();
        }
        result
    }

    /// Project a confirmed session move without changing run history.
    /// Persist it together with the move and reauthorize before execution.
    ///
    /// # Errors
    /// Rejects a malformed destination or automation target.
    pub fn relocate(
        &self,
        destination: &crate::opencode::api::session::Move<'_>,
    ) -> Result<Self, Error> {
        let mut info = self.info(false);
        destination.retarget(std::slice::from_mut(&mut info))?;
        let mut next = self.clone();
        info["projectID"]
            .as_str()
            .ok_or(Error::Response)?
            .clone_into(&mut next.0.project_id);
        info["directory"]
            .as_str()
            .ok_or(Error::Response)?
            .clone_into(&mut next.0.directory);
        Ok(next)
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.0.status
    }

    #[must_use]
    pub fn next_due(&self) -> Option<u64> {
        self.0.next_due_at
    }

    #[must_use]
    pub fn count(&self) -> u64 {
        self.0.run_count
    }

    #[must_use]
    pub fn state(&self) -> &Value {
        &self.0.state
    }

    /// Check a live event owner before subscribing and on every message.
    /// The host separately checks credentials and the current event grant.
    ///
    /// # Errors
    /// Rejects inactive watches, workspace execution or changed authority.
    pub fn watch<'a>(&'a self, session: &Value, agent: &str) -> Result<Option<&'a str>, Error> {
        let row = &self.0;
        let position = row.event_position.as_ref().ok_or(Error::Parameters)?;
        crate::opencode::api::session::Session::check_owner(session, row.session_id.as_deref())?;
        if row.status != Status::Active
            || agent != position.agent
            || session["projectID"] != row.project_id
            || session["location"]["directory"] != row.directory
            || session["location"].get("workspaceID").is_some()
        {
            return Err(Error::Response);
        }
        Ok(position.cursor.as_deref())
    }
}
