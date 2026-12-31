//! Claude Code background work on a single authenticated stream.
//! Keep this separate from the application's durable task ownership and
//! result delivery. A changed live set is not a delivery receipt.
use crate::{
    dispatch::runs::roster::{Item, Job, Kind, Roster},
    relay::{Result, error},
};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

mod background;
mod stop;
mod wire;

pub use background::{Background, BackgroundReply};
pub use stop::{Stop, StopReply};

const MAX_TASKS: usize = 4096;
const RECENT: usize = 128;

fn invalid() -> crate::relay::Error {
    error("claude_task", "Invalid or conflicting Claude task evidence")
}

fn response(frame: &Value) -> Result<(&str, bool)> {
    let reply = &frame["response"];
    let id = wire::required(reply, "request_id")?;
    if frame["type"] != "control_response" {
        return Err(invalid());
    }
    match reply["subtype"].as_str() {
        Some("success") if reply.get("error").is_none() => Ok((id, true)),
        Some("error") if reply["error"].is_string() && reply.get("response").is_none() => {
            Ok((id, false))
        }
        _ => Err(invalid()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Unknown,
    Foreground,
    Background,
    /// No longer listed. A final notification can still be in flight.
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Failed,
    Stopped,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Task {
    // Prevent a retained observation from retiring an identical legacy
    // task on a different stream or after an unversioned ID was reused.
    instance: Arc<()>,
    started: bool,
    stop: Option<Arc<Stop>>,
    pub id: String,
    pub run: Option<String>,
    pub tool: Option<String>,
    pub parent: Option<String>,
    pub task_type: Option<String>,
    pub description: String,
    pub ambient: bool,
    pub location: Location,
    /// A native pause is reversible and has no terminal outcome.
    pub paused: bool,
    /// A terminal patch is advisory until a notification supplies the result.
    pub outcome: Option<Outcome>,
}

impl Task {
    /// Map known task types. Claude reports Monitor and Bash as the same
    /// native type. Resolve the original tool name using `tool` when known.
    #[must_use]
    pub fn kind(&self, tool_name: Option<&str>) -> Option<Kind> {
        match self.task_type.as_deref()? {
            "local_bash" if tool_name == Some("Monitor") => Some(Kind::Monitor),
            "local_bash" => Some(Kind::Command),
            "mcp_task" => Some(Kind::Task),
            "local_agent" | "remote_agent" | "in_process_teammate" | "local_workflow" => {
                Some(Kind::Agent)
            }
            _ => None,
        }
    }

    fn roster_id(&self) -> String {
        let run = self.run.as_deref().unwrap_or_default();
        format!("{}:{}{run}", self.id.len(), self.id)
    }

    /// Convert to a private roster item with a host-approved label and
    /// lifetime. The key is stable within one provider session. Retire a
    /// legacy task before registering another unversioned run with its ID.
    #[must_use]
    pub fn item(&self, kind: Kind, label: String, awaited: bool) -> Item {
        Item {
            id: self.roster_id(),
            kind,
            label,
            awaited,
        }
    }
}

/// Only a matching notification finishes a task. Treat all returned text
/// as private provider output. No output file or resource link is opened.
pub struct Report<'a> {
    pub task: Task,
    pub outcome: Outcome,
    pub summary: Option<&'a str>,
    pub reason: Option<&'a str>,
}

/// Host observation of where a command notification will be handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Session,
    Subagent,
    AlreadyHandled,
}

impl Report<'_> {
    /// Keep the original delegation open until Claude handles this
    /// background command's result. Use the roster and observed command
    /// from this exact stream. A final response to an earlier request
    /// does not by itself confirm consumption of a newer notification.
    ///
    /// Returns the observation to retire after the reply or explicit
    /// reconciliation. No hold is added for stops or other recipients.
    /// The caller still decides when to retire those jobs.
    ///
    /// # Errors
    /// Rejects a different command, lost work or a stale observation.
    pub fn hold_command(
        &self,
        roster: &mut Roster,
        observed: &Job,
        delivery: Delivery,
    ) -> Result<Option<Job>> {
        if observed.item.kind != Kind::Command
            || self.task.kind(None) != Some(Kind::Command)
            || self.task.roster_id() != observed.item.id
        {
            return Err(invalid());
        }
        if self.outcome == Outcome::Stopped
            || delivery != Delivery::Session
            || self.task.parent.is_some()
        {
            return Ok(None);
        }
        roster.await_result(observed).map(Some)
    }
}

pub enum Change<'a> {
    Ignored,
    /// A start, progress event or patch. Look up the current state by ID.
    Task(&'a str),
    /// A full membership replacement, including the empty set.
    Snapshot,
    Finished(Report<'a>),
    /// A notice without a matching start or roster entry. Reconcile with
    /// the original task store before deciding whether to deliver it.
    Unmatched(&'a str),
}

/// Create a fresh tracker for each process, including on resume. Retain
/// unresolved tasks until notification or explicit host reconciliation.
/// Recent completions suppress duplicate delivery within the same stream.
pub struct Tracker {
    session: String,
    tasks: BTreeMap<String, Task>,
    retired: VecDeque<(String, Option<String>)>,
}

impl Tracker {
    /// # Errors
    /// Refuses invalid native session identifiers.
    pub fn new(session: &str) -> Result<Self> {
        wire::check_id(session)?;
        Ok(Self {
            session: session.to_owned(),
            tasks: BTreeMap::new(),
            retired: VecDeque::new(),
        })
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Task> {
        self.tasks.get(id)
    }

    /// Includes foreground and missing tasks. Filter ambient activity
    /// separately from work the application is awaiting.
    pub fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.tasks.values()
    }

    /// Remove an observed task after independent reconciliation. This
    /// does not cancel the native task or acknowledge any result.
    ///
    /// # Errors
    /// Rejects a changed or missing task.
    pub fn retire(&mut self, observed: &Task) -> Result<()> {
        self.current(observed)?;
        self.remove(&observed.id)
    }

    fn current(&mut self, observed: &Task) -> Result<&mut Task> {
        let current = self.tasks.get_mut(&observed.id).ok_or_else(invalid)?;
        if current != observed || !Arc::ptr_eq(&current.instance, &observed.instance) {
            return Err(invalid());
        }
        Ok(current)
    }

    fn remove(&mut self, id: &str) -> Result<()> {
        let task = self.tasks.remove(id).ok_or_else(invalid)?;
        if self.retired.len() == RECENT {
            self.retired.pop_front();
        }
        self.retired.push_back((task.id, task.run));
        Ok(())
    }

    fn closed(&self, id: &str, run: Option<&str>, start: bool) -> bool {
        self.retired.iter().rev().any(|(key, prior)| {
            key == id
                && match run {
                    Some(next) => prior.as_deref().is_some_and(|end| next <= end),
                    None => !start,
                }
        })
    }

    /// Apply a private stream-JSON frame in receive order. For a monitored
    /// stream check `Monitor::dropped` and reconcile gaps before acting.
    /// Only native task system messages affect this tracker.
    ///
    /// # Errors
    /// Rejects foreign sessions, malformed or conflicting frames and
    /// capacity overflow. Reconcile an unresolved older run before reuse.
    pub fn observe<'a>(&mut self, frame: &'a Value) -> Result<Change<'a>> {
        if frame["type"] != "system" {
            return Ok(Change::Ignored);
        }
        let Some(
            event @ ("task_started"
            | "task_updated"
            | "task_progress"
            | "task_notification"
            | "background_tasks_changed"),
        ) = frame["subtype"].as_str()
        else {
            return Ok(Change::Ignored);
        };
        if frame["session_id"] != self.session {
            return Err(invalid());
        }
        if event == "background_tasks_changed" {
            self.snapshot(frame)?;
            return Ok(Change::Snapshot);
        }
        let id = wire::required(frame, "task_id")?;
        if event == "task_started" {
            let Some(task) = self.prepare(frame, id, true)? else {
                return Ok(Change::Ignored);
            };
            if self.tasks.len() == MAX_TASKS && !self.tasks.contains_key(id) {
                return Err(invalid());
            }
            self.tasks.insert(id.to_owned(), task);
            return Ok(Change::Task(id));
        }
        let run = wire::optional(frame, "run_id")?;
        let Some(current) = self.tasks.get_mut(id) else {
            return Ok(
                if event == "task_notification" && !self.closed(id, run, false) {
                    Change::Unmatched(id)
                } else {
                    Change::Ignored
                },
            );
        };
        if !wire::matches_run(current, run)? {
            return Ok(Change::Ignored);
        }
        wire::check_tool(frame, current)?;
        if event == "task_notification" {
            let report = wire::result(frame, current)?;
            self.remove(id)?;
            return Ok(Change::Finished(report));
        }
        if current.outcome.is_some() {
            return Ok(Change::Ignored);
        }
        wire::update(frame, current, event == "task_updated")?;
        Ok(Change::Task(id))
    }
}
