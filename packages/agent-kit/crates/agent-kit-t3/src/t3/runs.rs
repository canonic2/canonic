//! One authenticated T3 Code `workflows.subscribe` stream. The host owns
//! ordered delivery, disclosure, persistence and authorization. Rows contain
//! private prompts and results. A list result can be truncated by the server.

use crate::{
    dispatch::workflow::Choice,
    relay::{self, Result, error},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

fn invalid() -> relay::Error {
    error("t3_workflows", "Invalid workflow update or stale question")
}

/// Per subscription. Bound the transport separately before reading a frame.
#[derive(Clone, Copy)]
pub struct Limits {
    pub frame_bytes: usize,
    pub runs: usize,
    pub questions: usize,
}

/// Omitted waiting entries. These are not totals for the whole environment.
#[derive(Clone, Copy, Default, Deserialize, Debug, PartialEq, Eq)]
pub struct Unlisted {
    pub runs: u64,
    pub questions: u64,
}

type Key = (String, String);

struct Run {
    started: String,
    frame: u64,
    position: usize,
    row: Value,
}

struct Open {
    asked: String,
    row: Arc<Value>,
    submitted: bool,
}

/// A private question tied to this exact observation, including the
/// associated agent thread when provided. A new snapshot retires it.
pub struct Review {
    key: Key,
    row: Arc<Value>,
}

impl Review {
    #[must_use]
    pub fn question(&self) -> &Value {
        &self.row
    }
}

#[derive(Default)]
pub struct View {
    frame: u64,
    workflows: Vec<Value>,
    definition: Option<Value>,
    runs: BTreeMap<String, Run>,
    questions: BTreeMap<Key, Open>,
    unlisted: Unlisted,
}

impl View {
    #[must_use]
    pub fn workflows(&self) -> &[Value] {
        &self.workflows
    }

    /// A definition problem can coexist with registered workflows.
    #[must_use]
    pub fn definition(&self) -> Option<&Value> {
        self.definition.as_ref()
    }

    #[must_use]
    pub fn unlisted(&self) -> Unlisted {
        self.unlisted
    }

    #[must_use]
    pub fn run(&self, id: &str) -> Option<&Value> {
        self.runs.get(id).map(|run| &run.row)
    }

    /// Order by start time, newest first. New runs precede prior runs
    /// with the same timestamp. Updates keep their original tie position.
    pub fn runs(&self) -> impl ExactSizeIterator<Item = &Value> {
        let mut rows: Vec<_> = self.runs.values().collect();
        rows.sort_unstable_by(|a, b| {
            (Reverse(&a.started), Reverse(a.frame), a.position).cmp(&(
                Reverse(&b.started),
                Reverse(b.frame),
                b.position,
            ))
        });
        rows.into_iter().map(|run| &run.row)
    }

    /// Oldest questions first. A run can be outside the server's visible list.
    pub fn questions(&self) -> impl ExactSizeIterator<Item = &Value> {
        let mut rows: Vec<_> = self.questions.iter().collect();
        rows.sort_unstable_by(|(ka, a), (kb, b)| (&a.asked, ka).cmp(&(&b.asked, kb)));
        rows.into_iter().map(|(_, entry)| entry.row.as_ref())
    }

    /// A submitted question stays visible but cannot be selected again
    /// until closed or replaced with a new question timestamp.
    #[must_use]
    pub fn review(&self, run: &str, name: &str) -> Option<Review> {
        let key = (run.to_owned(), name.to_owned());
        let entry = self.questions.get(&key)?;
        (!entry.submitted).then(|| Review {
            key,
            row: Arc::clone(&entry.row),
        })
    }
}

fn text(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
        .map(str::to_owned)
        .ok_or_else(invalid)
}

fn key(value: &Value) -> Result<Key> {
    Ok((text(&value["runId"])?, text(&value["name"])?))
}

fn array(value: &mut Value, field: &str) -> Result<Vec<Value>> {
    match value.get_mut(field).map(Value::take) {
        Some(Value::Array(values)) => Ok(values),
        _ => Err(invalid()),
    }
}

impl View {
    fn change(&mut self, frame: &mut Value) -> Result<()> {
        if frame["_tag"] != "changed"
            || frame.get("workflows").is_some()
            || frame.get("definition").is_some()
        {
            return Err(invalid());
        }
        self.frame = self.frame.checked_add(1).ok_or_else(invalid)?;
        for id in array(frame, "removed")? {
            self.runs.remove(&text(&id)?);
        }
        for question in array(frame, "closed")? {
            self.questions.remove(&key(&question)?);
        }
        Ok(())
    }

    fn replace(frame: &mut Value) -> Result<Self> {
        if frame.get("closed").is_some() || frame.get("removed").is_some() {
            return Err(invalid());
        }
        let workflows = array(frame, "workflows")?;
        for workflow in &workflows {
            text(&workflow["name"])?;
        }
        let definition = frame.get_mut("definition").map(Value::take);
        if definition
            .as_ref()
            .is_some_and(|d| d["revision"].as_u64().is_none())
        {
            return Err(invalid());
        }
        Ok(Self {
            workflows,
            definition,
            ..Self::default()
        })
    }

    fn update(&mut self, frame: &mut Value, limits: Limits) -> Result<()> {
        if frame.get("unlisted").is_some_and(|u| !u.is_object()) {
            return Err(invalid());
        }
        self.unlisted = frame
            .get("unlisted")
            .map(Unlisted::deserialize)
            .transpose()
            .map_err(|_| invalid())?
            .unwrap_or_default();
        let mut seen = BTreeSet::new();
        for (position, row) in array(frame, "runs")?.into_iter().enumerate() {
            let id = text(&row["runId"])?;
            let started = text(&row["startedAt"])?;
            if !seen.insert(id.clone()) {
                return Err(invalid());
            }
            if let Some(entry) = self.runs.get_mut(&id) {
                if entry.started != started {
                    return Err(invalid());
                }
                entry.row = row;
            } else {
                if self.runs.len() >= limits.runs {
                    return Err(invalid());
                }
                self.runs.insert(
                    id,
                    Run {
                        started,
                        frame: self.frame,
                        position,
                        row,
                    },
                );
            }
        }
        let mut asked = BTreeSet::new();
        for row in array(frame, "questions")? {
            let address = key(&row)?;
            let stamp = text(&row["askedAt"])?;
            if let Some(target) = row.get("thread").filter(|t| !t.is_null()) {
                text(&target["threadId"])?;
                if let Some(environment) = target.get("environmentId").filter(|v| !v.is_null()) {
                    text(environment)?;
                }
            }
            if !asked.insert(address.clone()) || row.get("request").is_none() {
                return Err(invalid());
            }
            let previous = self.questions.get(&address);
            if previous.is_none() && self.questions.len() >= limits.questions {
                return Err(invalid());
            }
            let submitted = previous.is_some_and(|q| q.asked == stamp && q.submitted);
            self.questions.insert(
                address,
                Open {
                    asked: stamp,
                    row: Arc::new(row),
                    submitted,
                },
            );
        }
        Ok(())
    }
}

/// After loss, create a fresh feed and reconnect. Never mix two streams.
pub struct Feed {
    limits: Limits,
    view: Option<View>,
}

impl Feed {
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self { limits, view: None }
    }

    #[must_use]
    pub fn view(&self) -> Option<&View> {
        self.view.as_ref()
    }

    /// Apply one complete subscription payload. An untagged snapshot
    /// replaces the whole view, including across older server versions.
    ///
    /// # Errors
    /// Oversized, misidentified or unsupported updates invalidate the view.
    /// Only fields used to reconstruct the list are decoded. Validate row
    /// payloads before using them for any operation.
    /// Require a new snapshot before displaying data or answering.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<()> {
        let previous = self.view.take();
        if bytes.len() > self.limits.frame_bytes {
            return Err(invalid());
        }
        let mut frame: Value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        let view = if frame.get("_tag").is_some() {
            let mut view = previous.ok_or_else(invalid)?;
            view.change(&mut frame)?;
            view.update(&mut frame, self.limits)?;
            view
        } else {
            let mut view = View::replace(&mut frame)?;
            view.update(&mut frame, self.limits)?;
            if let Some(previous) = previous {
                // Older servers repeat a whole snapshot while an answer is in flight.
                for (key, entry) in &mut view.questions {
                    entry.submitted = previous
                        .questions
                        .get(key)
                        .is_some_and(|prior| prior.submitted && prior.asked == entry.asked);
                }
            }
            view
        };
        self.view = Some(view);
        Ok(())
    }

    /// Prepare one private `workflows.answer` body for a reviewed question.
    /// Offered string and detailed choices are checked when present.
    /// The application validates any further request constraints,
    /// obtains authorization, and reconciles uncertain delivery before any
    /// further attempt. Preparing does not send or close the question.
    ///
    /// # Errors
    /// Refuses stale or repeated submissions, blank choices and host refusal.
    pub fn answer(
        &mut self,
        review: &Review,
        choice: &str,
        reason: Option<&str>,
        approve: impl FnOnce(&Value, &Value) -> bool,
    ) -> Result<Value> {
        let entry = self
            .view
            .as_mut()
            .and_then(|v| v.questions.get_mut(&review.key))
            .ok_or_else(invalid)?;
        if entry.submitted || !Arc::ptr_eq(&entry.row, &review.row) || choice.trim().is_empty() {
            return Err(invalid());
        }
        if let Some(options) = entry.row["request"].get("choices") {
            let choices = Vec::<Choice>::deserialize(options).map_err(|_| invalid())?;
            if !Choice::accepts(&choices, choice, reason) {
                return Err(invalid());
            }
        }
        let mut body = json!({"runId": review.key.0, "name": review.key.1, "choice": choice});
        if let Some(reason) = reason {
            body["reason"] = json!(reason);
        }
        if !approve(review.question(), &body) {
            return Err(invalid());
        }
        entry.submitted = true;
        Ok(body)
    }
}
