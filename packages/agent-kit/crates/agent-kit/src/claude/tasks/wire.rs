//! Validate all fields before advancing a native task or replacing a roster.
use super::{Location, MAX_TASKS, Outcome, Report, Result, Task, Tracker, Value, invalid};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(super) fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || id.trim() != id || id.len() > 240 || id.contains(char::is_control) {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn required<'a>(frame: &'a Value, key: &str) -> Result<&'a str> {
    let value = frame[key].as_str().ok_or_else(invalid)?;
    check_id(value)?;
    Ok(value)
}

pub(super) fn optional<'a>(frame: &'a Value, key: &str) -> Result<Option<&'a str>> {
    frame.get(key).map(|_| required(frame, key)).transpose()
}

fn flag(frame: &Value, key: &str) -> Result<Option<bool>> {
    frame
        .get(key)
        .map(|v| v.as_bool().ok_or_else(invalid))
        .transpose()
}

fn location(frame: &Value) -> Result<Location> {
    Ok(match flag(frame, "is_backgrounded")? {
        Some(true) => Location::Background,
        Some(false) => Location::Foreground,
        None => Location::Unknown,
    })
}

fn description(frame: &Value) -> Result<&str> {
    frame["description"]
        .as_str()
        .filter(|s| s.len() <= 4096)
        .ok_or_else(invalid)
}

// A resumed process can close an old task without a run ID. Never let a
// newer run displace unresolved work or change a legacy task's roster key.
pub(super) fn matches_run(current: &Task, run: Option<&str>) -> Result<bool> {
    let Some(run) = run else { return Ok(true) };
    let id = current.run.as_deref().ok_or_else(invalid)?;
    match run.cmp(id) {
        std::cmp::Ordering::Less => Ok(false),
        std::cmp::Ordering::Equal => Ok(true),
        std::cmp::Ordering::Greater => Err(invalid()),
    }
}

pub(super) fn check_tool(frame: &Value, current: &Task) -> Result<()> {
    for (key, known) in [
        ("tool_use_id", &current.tool),
        ("task_type", &current.task_type),
    ] {
        if let (Some(observed), Some(expected)) = (optional(frame, key)?, known)
            && observed != expected
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn result<'a>(frame: &'a Value, current: &Task) -> Result<Report<'a>> {
    let outcome = match frame["status"].as_str() {
        Some("completed") => Outcome::Completed,
        Some("failed") => Outcome::Failed,
        Some("stopped") => Outcome::Stopped,
        _ => return Err(invalid()),
    };
    if current.outcome.is_some_and(|prior| prior != outcome) {
        return Err(invalid());
    }
    let summary = frame
        .get("summary")
        .map(|s| s.as_str().ok_or_else(invalid))
        .transpose()?;
    let mut task = current.clone();
    task.paused = false;
    task.outcome = Some(outcome);
    if let Some(tool) = optional(frame, "tool_use_id")? {
        task.tool = Some(tool.to_owned());
    }
    if let Some(kind) = optional(frame, "task_type")? {
        task.task_type = Some(kind.to_owned());
    }
    if let Some(parent) = optional(frame, "parent_task_id")? {
        if parent == task.id || task.parent.as_deref().is_some_and(|old| old != parent) {
            return Err(invalid());
        }
        task.parent = Some(parent.to_owned());
    }
    task.ambient = flag(frame, "ambient")?.unwrap_or(task.ambient);
    Ok(Report {
        task,
        outcome,
        summary,
        reason: optional(frame, "reason")?,
    })
}

pub(super) fn update(frame: &Value, current: &mut Task, patch: bool) -> Result<()> {
    if !patch {
        let tool = optional(frame, "tool_use_id")?;
        description(frame)?.clone_into(&mut current.description);
        if current.tool.is_none() {
            current.tool = tool.map(str::to_owned);
        }
        return Ok(());
    }
    let change = frame
        .get("patch")
        .filter(|p| p.is_object())
        .ok_or_else(invalid)?;
    let outcome = match change.get("status") {
        None => None,
        Some(status) => match status.as_str() {
            Some("pending" | "running" | "paused") => None,
            Some("completed") => Some(Outcome::Completed),
            Some("failed") => Some(Outcome::Failed),
            Some("killed") => Some(Outcome::Stopped),
            _ => return Err(invalid()),
        },
    };
    let place = location(change)?;
    if change.get("description").is_some() {
        description(change)?.clone_into(&mut current.description);
    }
    if place != Location::Unknown {
        current.location = place;
    }
    if let Some(status) = change.get("status") {
        current.paused = status == "paused";
    }
    current.outcome = outcome;
    Ok(())
}

impl Tracker {
    pub(super) fn prepare(&self, frame: &Value, id: &str, start: bool) -> Result<Option<Task>> {
        let run = optional(frame, "run_id")?;
        let current = self.tasks.get(id);
        if let Some(task) = current {
            if !matches_run(task, run)? {
                return Ok(None);
            }
            check_tool(frame, task)?;
        } else if self.closed(id, run, start) {
            return Ok(None);
        }
        let parent = optional(frame, "parent_task_id")?;
        let ambient = flag(frame, "ambient")?.unwrap_or_default();
        if parent == Some(id) {
            return Err(invalid());
        }
        let task_type = optional(frame, "task_type")?;
        if !start && task_type.is_none() {
            return Err(invalid());
        }
        let place = if start {
            current
                .map(|task| task.location)
                .filter(|v| *v != Location::Unknown)
                .unwrap_or(location(frame)?)
        } else {
            Location::Background
        };
        let mut task = Task {
            instance: current.map_or_else(Arc::default, |t| Arc::clone(&t.instance)),
            started: start || current.is_some_and(|t| t.started),
            stop: current.and_then(|t| t.stop.clone()),
            id: id.to_owned(),
            run: run.or_else(|| current?.run.as_deref()).map(str::to_owned),
            tool: optional(frame, "tool_use_id")?
                .or_else(|| current?.tool.as_deref())
                .map(str::to_owned),
            parent: parent.map(str::to_owned),
            task_type: task_type
                .or_else(|| current?.task_type.as_deref())
                .map(str::to_owned),
            description: description(frame)?.to_owned(),
            ambient,
            location: place,
            paused: current.is_some_and(|t| t.paused),
            outcome: current.and_then(|t| t.outcome),
        };
        // A start can follow the live snapshot. Enrich identity without
        // rolling back metadata supplied by the more recent membership.
        if start && let Some(previous) = current {
            task.parent.clone_from(&previous.parent);
            task.description.clone_from(&previous.description);
            task.ambient = previous.ambient;
        }
        Ok(Some(task))
    }

    pub(super) fn snapshot(&mut self, frame: &Value) -> Result<()> {
        let entries = frame["tasks"]
            .as_array()
            .filter(|a| a.len() <= MAX_TASKS)
            .ok_or_else(invalid)?;
        let mut seen = BTreeSet::new();
        let mut next = BTreeMap::new();
        let mut count = self.tasks.len();
        for entry in entries {
            let id = required(entry, "task_id")?;
            if !seen.insert(id) {
                return Err(invalid());
            }
            if let Some(task) = self.prepare(entry, id, false)? {
                count += usize::from(!self.tasks.contains_key(id));
                next.insert(id.to_owned(), task);
            }
        }
        if count > MAX_TASKS {
            return Err(invalid());
        }
        for task in self.tasks.values_mut() {
            if task.location == Location::Background && !seen.contains(task.id.as_str()) {
                task.location = Location::Missing;
            }
        }
        self.tasks.extend(next);
        Ok(())
    }
}
