//! Edit an existing T3 scheduled task against ordered, authorized snapshots.
//! Hosts validate and authorize the complete upsert before sending it.
use crate::{
    Error, Result,
    dispatch::workflow::schedule::{Daily, Interval},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn invalid() -> Error {
    Error::invalid("Invalid or conflicting scheduled task")
}

fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid)
}

/// These are the editable fields of a task in a fixed project. Treat
/// structured fields as units so concurrent changes cannot mix models,
/// workspace strategies or schedule types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Title,
    Prompt,
    Enabled,
    Schedule,
    Model,
    Workspace,
    Runtime,
    Interaction,
    Gate,
    Thread,
    ThreadMode,
    SendMode,
}

impl Field {
    const REQUIRED: [Self; 8] = [
        Self::Title,
        Self::Prompt,
        Self::Enabled,
        Self::Schedule,
        Self::Model,
        Self::Workspace,
        Self::Runtime,
        Self::Interaction,
    ];
    const OPTIONAL: [Self; 4] = [Self::Gate, Self::Thread, Self::ThreadMode, Self::SendMode];

    fn key(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Prompt => "prompt",
            Self::Enabled => "enabled",
            Self::Schedule => "schedule",
            Self::Model => "modelSelection",
            Self::Workspace => "workspaceStrategy",
            Self::Runtime => "runtimeMode",
            Self::Interaction => "interactionMode",
            Self::Gate => "gateScript",
            Self::Thread => "threadId",
            Self::ThreadMode => "threadMode",
            Self::SendMode => "sendMode",
        }
    }

    fn normalize(self, mut value: Value, saved: bool) -> Result<Value> {
        match self {
            Self::Enabled if value.is_boolean() => {}
            Self::Schedule => match value["type"].as_str() {
                Some("interval") => {
                    let ms = value["everyMs"].as_u64().ok_or_else(invalid)?;
                    let interval = if saved {
                        Interval::t3_saved(0, ms)?
                    } else {
                        Interval::t3(0, ms)?
                    };
                    value["everyMs"] = interval.period_ms.get().into();
                }
                Some("once") => {
                    text(&value["runAt"])?;
                }
                Some("fixed_time") => {
                    Daily::t3(text(&value["timeOfDay"])?)?;
                    if let Some(days) = value.get("weekdays") {
                        for day in days.as_array().ok_or_else(invalid)? {
                            if !matches!(day.as_u64(), Some(0..=6)) {
                                return Err(invalid());
                            }
                        }
                    }
                }
                Some("webhook") => {}
                _ => return Err(invalid()),
            },
            Self::Model if value.is_object() => {}
            Self::Workspace if !value.is_null() => {}
            Self::ThreadMode
                if matches!(
                    value.as_str(),
                    Some("new_thread" | "continue" | "fresh_session")
                ) => {}
            Self::SendMode if matches!(value.as_str(), Some("auto" | "queue")) => {}
            Self::Gate | Self::Thread if value.is_null() => {}
            Self::Title
            | Self::Prompt
            | Self::Runtime
            | Self::Interaction
            | Self::Gate
            | Self::Thread => {
                text(&value)?;
            }
            _ => return Err(invalid()),
        }
        Ok(value)
    }
}

type Fields = BTreeMap<Field, Value>;

fn matches_saved(saved: Option<&Value>, edit: &Value) -> bool {
    saved.map_or_else(|| edit.is_null(), |value| value == edit)
}

fn fields(task: &Value) -> Result<Fields> {
    let mut fields = Fields::new();
    for field in Field::REQUIRED {
        fields.insert(field, field.normalize(task[field.key()].clone(), true)?);
    }
    for field in Field::OPTIONAL {
        if let Some(value) = task.get(field.key()) {
            fields.insert(field, field.normalize(value.clone(), true)?);
        }
    }
    Ok(fields)
}

/// The exact instant and the original local representation travel together.
/// Never reinterpret an untouched local minute in a different time zone.
pub struct OnceTime {
    instant: String,
    displayed: String,
}

impl OnceTime {
    /// Capture the date control's initial value, for a suggested or saved time.
    /// The host validates the ISO instant and supplies its own zone rules.
    #[must_use]
    pub fn capture(instant: &str, display: impl FnOnce(&str) -> String) -> Self {
        Self {
            instant: instant.to_owned(),
            displayed: display(instant),
        }
    }

    #[must_use]
    pub fn displayed(&self) -> &str {
        &self.displayed
    }

    /// Convert a changed value using the host's current calendar policy.
    ///
    /// # Errors
    /// Propagates invalid or ambiguous local times from the resolver.
    pub fn schedule(
        &self,
        input: &str,
        resolve: impl FnOnce(&str) -> Result<String>,
    ) -> Result<Value> {
        let instant = if input == self.displayed {
            self.instant.clone()
        } else {
            resolve(input)?
        };
        Ok(json!({"type":"once","runAt":instant}))
    }
}

/// Only continuing conversations can join an existing turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    NewThread,
    Continue { auto: bool },
    FreshSession,
}

/// A successful enqueue can still be waiting for the agent to read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Never,
    Queued,
    Running,
    Succeeded,
    Failed,
}

impl Status {
    /// # Errors
    /// Refuses unknown or missing run statuses.
    pub fn reported(task: &Value) -> Result<Self> {
        Ok(match task["lastRunStatus"].as_str() {
            Some("never") => Self::Never,
            Some("failed") => Self::Failed,
            Some("succeeded") if task["lastRunQueued"] == true => Self::Queued,
            Some("succeeded") if task["lastRunInProgress"] == true => Self::Running,
            Some("succeeded") => Self::Succeeded,
            Some("running") => Self::Running,
            _ => return Err(invalid()),
        })
    }
}

/// In-memory draft scoped to one task and an ordered stream of snapshots.
/// Supply a host sequence that increases across reconnects.
pub struct Draft {
    environment: String,
    id: String,
    project: String,
    revision: u64,
    latest: Fields,
    edits: Fields,
    conflicts: BTreeSet<Field>,
}

impl Draft {
    /// # Errors
    /// Requires a complete task from one authenticated environment.
    pub fn open(environment: &str, revision: u64, task: &Value) -> Result<Self> {
        if environment.trim().is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            environment: environment.to_owned(),
            id: text(&task["id"])?.to_owned(),
            project: text(&task["projectId"])?.to_owned(),
            revision,
            latest: fields(task)?,
            edits: Fields::new(),
            conflicts: BTreeSet::new(),
        })
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn value(&self, field: Field) -> Option<&Value> {
        self.edits.get(&field).or_else(|| self.latest.get(&field))
    }

    #[must_use]
    pub fn conflicts(&self) -> &BTreeSet<Field> {
        &self.conflicts
    }

    /// Derive the effective destination even for tasks created before
    /// explicit thread and send modes. The host authorizes actual dispatch.
    #[must_use]
    pub fn delivery(&self) -> Delivery {
        let continuing = Delivery::Continue {
            auto: self.value(Field::SendMode).and_then(Value::as_str) == Some("auto"),
        };
        match self.value(Field::ThreadMode).and_then(Value::as_str) {
            Some("fresh_session") => Delivery::FreshSession,
            Some("continue") => continuing,
            None if self.value(Field::Thread).and_then(Value::as_str).is_some() => continuing,
            _ => Delivery::NewThread,
        }
    }

    /// Accept a reviewed edit, including a deliberate conflict resolution.
    /// To clear a bound thread or gate command, set the field to JSON null.
    ///
    /// # Errors
    /// Invalid input or a new interval below the minimum.
    pub fn set(&mut self, field: Field, value: Value) -> Result<()> {
        let value = field.normalize(value, false)?;
        self.discard(field);
        if !matches_saved(self.latest.get(&field), &value) {
            self.edits.insert(field, value);
        }
        Ok(())
    }

    /// Accept the server's current value, including omission.
    pub fn discard(&mut self, field: Field) {
        self.edits.remove(&field);
        self.conflicts.remove(&field);
    }

    /// Advance the base even if only run state changed. Local edits survive
    /// until accepted by the server or explicitly resolved. A repeated or
    /// older snapshot returns false.
    ///
    /// # Errors
    /// Refuses a different environment, project or task and invalid snapshots.
    pub fn observe(&mut self, environment: &str, revision: u64, task: &Value) -> Result<bool> {
        if environment != self.environment
            || task["id"] != self.id
            || task["projectId"] != self.project
        {
            return Err(invalid());
        }
        if revision <= self.revision {
            return Ok(false);
        }
        let next = fields(task)?;
        self.edits.retain(|field, edit| {
            let remote = next.get(field);
            if matches_saved(remote, edit) {
                self.conflicts.remove(field);
                return false;
            }
            if remote != self.latest.get(field) {
                self.conflicts.insert(*field);
            }
            true
        });
        self.latest = next;
        self.revision = revision;
        Ok(true)
    }

    /// Assemble a proposed upsert. Recheck the revision, task, policy,
    /// calendar and any sensitive fields in the host before sending.
    /// Omit unchanged binding and gate fields so a concurrent first run
    /// cannot lose its thread. Omit status fields and the webhook endpoint.
    ///
    /// # Errors
    /// Refuses unresolved conflicts or a stale reviewed revision.
    pub fn upsert(&self, reviewed: u64) -> Result<Value> {
        if reviewed != self.revision || !self.conflicts.is_empty() {
            return Err(invalid());
        }
        let mut output = json!({"id":self.id, "projectId":self.project, "requireExisting":true});
        for field in Field::REQUIRED {
            output[field.key()] = self.value(field).ok_or_else(invalid)?.clone();
        }
        for field in Field::OPTIONAL {
            if let Some(value) = self.edits.get(&field) {
                if field == Field::Thread && value.is_null() {
                    output["unbindThread"] = true.into();
                } else {
                    output[field.key()] = value.clone();
                }
            }
        }
        Ok(output)
    }
}
