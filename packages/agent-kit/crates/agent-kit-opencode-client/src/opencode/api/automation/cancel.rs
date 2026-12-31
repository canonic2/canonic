//! Session-scoped background cancellation. The host authorizes each
//! mutation against current state and serializes competing admissions.
use super::{Error, Jobs, Value};
use crate::opencode::api::session::{Session, subagent::completion::Work};
use serde_json::json;
use std::collections::BTreeSet;

mod tree;
pub use tree::{Drain, Limit, State, stop_tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Cancelled,
    Finished,
    Idle,
    Missing,
}

/// A direct child's current execution and pending intake. Include
/// authorized descendants, excluding cancelled and stopping activity.
pub struct Child<'a> {
    pub info: &'a Value,
    pub work: Work<'a>,
}

/// Read all outstanding and unsettled jobs for the caller. Include its
/// undelivered synthetic reports, even after the job record disappears.
#[derive(Default)]
pub struct Snapshot<'a> {
    pub jobs: &'a [Value],
    pub inbox: &'a [Value],
    pub child: Option<Child<'a>>,
}

pub enum Decision<'a> {
    Quiet(&'a Value),
    StopTree(&'a Value),
    Settled(Outcome),
}

fn reported(inbox: &[Value], owner: &str, key: &str, id: &str) -> bool {
    inbox.iter().any(|item| {
        item["sessionID"] == owner
            && item["type"] == "synthetic"
            && item["payload"]["metadata"][key] == id
    })
}

fn direct(row: &Value, caller: &str, id: &str) -> bool {
    let marker = &row["metadata"]["codemodeAgent"];
    caller.starts_with("ses")
        && !caller.chars().any(char::is_control)
        && id.starts_with("ses")
        && !id.starts_with("ses_aut_")
        && row["id"] == id
        && row["parentID"] == caller
        && id != caller
        && !(marker["childID"] == id && marker["structured"].is_boolean())
}

impl<'a> Snapshot<'a> {
    /// Plan one cancellation. A settled job or pending report wins over
    /// a missing ID. Never stop workers belonging to another controller.
    ///
    /// # Errors
    /// Rejects invalid identities, conflicting running jobs and inconsistent
    /// trees. Refresh immediately before effecting any decision.
    pub fn decide(&self, caller: &str, id: &str) -> Result<Decision<'a>, Error> {
        if !caller.starts_with("ses")
            || caller.chars().any(char::is_control)
            || id.is_empty()
            || id.chars().any(char::is_control)
        {
            return Err(Error::Parameters);
        }
        let mut running = None;
        let mut finished = false;
        let mut active_child = false;
        for row in self
            .jobs
            .iter()
            .filter(|job| job["id"] == id && job["sessionID"] == caller)
        {
            if row["kind"] == "subagent" {
                active_child |= row["status"] == "running" && row["childSessionID"] == id;
                continue;
            }
            match row["status"].as_str() {
                Some("running") if running.is_none() && row["kind"].is_string() => {
                    running = Some(row);
                }
                Some("completed" | "error") => finished = true,
                Some("cancelled") => {}
                _ => return Err(Error::Response),
            }
        }
        if let Some(job) = running {
            return Ok(Decision::Quiet(job));
        }
        if finished || reported(self.inbox, caller, "jobID", id) {
            return Ok(Decision::Settled(Outcome::Finished));
        }
        let Some(child) = self.child.as_ref().filter(|c| direct(c.info, caller, id)) else {
            return Ok(Decision::Settled(Outcome::Missing));
        };
        Session::check_owner(child.info, Some(id))?;
        if active_child || child.work.busy_child(child.info)? {
            return Ok(Decision::StopTree(child.info));
        }
        if reported(self.inbox, caller, "childID", id) {
            return Ok(Decision::Settled(Outcome::Finished));
        }
        Ok(Decision::Settled(Outcome::Idle))
    }
}

impl Decision<'_> {
    /// Recheck a quiet job against a fresh SDK list before submitting.
    ///
    /// # Errors
    /// Rejects changed jobs, unrelated owners and non-job decisions.
    pub fn quiet_operation(
        &self,
        caller: &str,
        fresh: &Value,
    ) -> Result<(&'static str, Value), Error> {
        let Self::Quiet(row) = self else {
            return Err(Error::Parameters);
        };
        if row["sessionID"] != caller || row["kind"] == "subagent" {
            return Err(Error::Parameters);
        }
        Jobs {
            session: Some(caller),
            ..Jobs::default()
        }
        .cancel_operation(row, fresh, true)
    }
}

pub trait Host {
    /// Read fresh state for this ID after any preceding stops.
    ///
    /// # Errors
    /// Propagate access, scope and read failures.
    fn snapshot(&mut self, caller: &str, id: &str) -> Result<Snapshot<'_>, Error>;
    /// Authorize and cancel this exact job quietly. Return true only for
    /// a confirmed quiet cancellation. A completed race returns false.
    ///
    /// # Errors
    /// Reject replacements and uncertain writes.
    fn quiet(&mut self, job: &Value) -> Result<bool, Error>;
    /// Approve this exact tree and quiesce it, e.g. with [`stop_tree`].
    ///
    /// # Errors
    /// Reject stale identities or incomplete cleanup.
    fn stop(&mut self, child: &Value) -> Result<(), Error>;
}

/// Execute in first-occurrence order and report each result before
/// proceeding. After a lost write reconcile instead of replaying.
///
/// # Errors
/// Rejects invalid batches before the first host call. Stops on a host
/// error, retaining already reported results.
pub fn run(
    caller: &str,
    input: &Value,
    limit: usize,
    host: &mut impl Host,
    mut result: impl FnMut(&str, Outcome),
) -> Result<(), Error> {
    let ids = input["ids"]
        .as_array()
        .filter(|ids| !ids.is_empty() && ids.len() <= limit)
        .ok_or(Error::Parameters)?;
    let ids = ids
        .iter()
        .map(|id| {
            id.as_str()
                .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
                .ok_or(Error::Parameters)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !caller.starts_with("ses") || caller.chars().any(char::is_control) {
        return Err(Error::Parameters);
    }
    let mut seen = BTreeSet::new();
    for id in ids.into_iter().filter(|id| seen.insert(*id)) {
        let outcome = match host.snapshot(caller, id)?.decide(caller, id)? {
            Decision::Quiet(job) => {
                let job = job.clone();
                if host.quiet(&job)? {
                    Outcome::Cancelled
                } else {
                    Outcome::Finished
                }
            }
            Decision::StopTree(child) => {
                let child = child.clone();
                host.stop(&child)?;
                if reported(host.snapshot(caller, id)?.inbox, caller, "childID", id) {
                    Outcome::Finished
                } else {
                    Outcome::Cancelled
                }
            }
            Decision::Settled(state) => state,
        };
        result(id, outcome);
    }
    Ok(())
}

#[must_use]
pub fn schema() -> Value {
    json!({"type":"object","required":["ids"],"properties":{"ids":{"type":"array","items":{"type":"string"},"minItems":1}}})
}
