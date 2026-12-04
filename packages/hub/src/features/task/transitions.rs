//! Explicit step transitions and reopening rules, with no runtime effects.

use super::{
    graph,
    model::{Document, Step, StepStatus},
    records, validation,
};
use crate::workspaces::{Error, Result};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Checks {
    reopened: BTreeSet<String>,
    started: BTreeSet<String>,
    completed: BTreeSet<String>,
    /// Done steps whose completion result changed without a status change.
    results: BTreeSet<String>,
    cancelled: BTreeSet<String>,
    /// Done steps this change list must reopen.
    pub(super) require_reopen: BTreeSet<String>,
}

pub(super) fn task(doc: &mut Document, fields: &Map<String, Value>) -> Result<()> {
    records::allowed(
        fields,
        &["goal", "clear_goal", "description", "priority", "labels"],
    )?;
    if fields.contains_key("goal") && fields.get("clear_goal") == Some(&Value::Bool(true)) {
        return Err(Error::new("task_invalid", "goal and clear_goal conflict"));
    }
    if let Some(value) = fields.get("goal") {
        doc.goal = Some(records::decode(value.clone())?);
    }
    if fields.get("clear_goal") == Some(&Value::Bool(true)) {
        doc.goal = None;
    }
    if let Some(value) = fields.get("description") {
        doc.description = records::decode(value.clone())?;
    }
    if let Some(value) = fields.get("priority") {
        doc.priority = records::decode(value.clone())?;
    }
    if let Some(value) = fields.get("labels") {
        doc.labels = records::decode(value.clone())?;
    }
    Ok(())
}

pub(super) fn step_transition(
    old: &Step,
    next: &Step,
    fields: &Map<String, Value>,
    checks: &mut Checks,
) -> Result<()> {
    if old.status == next.status {
        if next.status == StepStatus::Done && old.result != next.result {
            checks.results.insert(next.id.clone());
        }
        return Ok(());
    }
    if old.status.terminal() {
        if next.status.terminal() {
            return Err(Error::new(
                "task_precondition",
                "reopen the step before changing its terminal outcome",
            ));
        }
        records::required(fields, "reason")?;
        checks.reopened.insert(next.id.clone());
    }
    match next.status {
        StepStatus::Todo if old.status == StepStatus::InProgress => {
            records::required(fields, "reason")?;
        }
        StepStatus::InProgress => {
            checks.started.insert(next.id.clone());
        }
        StepStatus::Done => {
            checks.completed.insert(next.id.clone());
        }
        StepStatus::Cancelled => {
            records::required(fields, "reason")?;
            checks.cancelled.insert(next.id.clone());
        }
        StepStatus::Todo => {}
    }
    Ok(())
}

pub(super) fn finish(doc: &Document, checks: &Checks) -> Result<()> {
    // A step removed in this change list has no status left to protect.
    if let Some(id) = checks
        .require_reopen
        .difference(&checks.reopened)
        .find(|id| doc.steps.contains_key(*id))
    {
        let mut error = Error::new(
            "task_precondition",
            format!(
                "reopen done step {id} in this change list before changing its scope or checks"
            ),
        );
        error
            .context
            .insert("step_id".into(), serde_json::json!(id));
        return Err(error);
    }
    for id in &checks.started {
        if doc
            .steps
            .get(id)
            .is_some_and(|s| s.status == StepStatus::InProgress)
        {
            let causes = graph::causes(doc, id);
            if !causes.is_empty() {
                let mut error = Error::new(
                    "task_precondition",
                    format!("step {id} has prerequisites that are not done"),
                );
                error
                    .context
                    .insert("readiness".into(), serde_json::json!({"causes":causes}));
                return Err(error);
            }
        }
    }
    for id in &checks.completed {
        if doc
            .steps
            .get(id)
            .is_some_and(|s| s.status == StepStatus::Done)
        {
            validation::step_complete(doc, id)?;
        }
    }
    // A done step keeps the result its completion required.
    for id in &checks.results {
        if doc
            .steps
            .get(id)
            .is_some_and(|s| s.status == StepStatus::Done)
        {
            validation::step_result(doc, id)?;
        }
    }
    for id in &checks.cancelled {
        if doc
            .steps
            .get(id)
            .is_some_and(|s| s.status == StepStatus::Cancelled)
        {
            let open: Vec<_> = doc
                .steps
                .iter()
                .filter(|(child, step)| {
                    !step.status.terminal() && graph::ancestors(doc, child).contains(id)
                })
                .map(|(child, _)| child.clone())
                .collect();
            if !open.is_empty() {
                let mut error = Error::new(
                    "task_precondition",
                    format!(
                        "cancel nonterminal descendants of {id} explicitly in the same change list"
                    ),
                );
                error
                    .context
                    .insert("steps".into(), serde_json::json!(open));
                return Err(error);
            }
        }
    }
    Ok(())
}
