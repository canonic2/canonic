//! Explicit work transitions and reopening rules, with no runtime effects.

use super::{
    graph,
    model::{Document, Step, StepStatus, WorkStatus},
    records, validation,
};
use crate::workspaces::{Error, Result, model::now};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Checks {
    /// A change to the task's scope, steps, checks or status, as opposed to
    /// notes, labels, priority or a complete task's result.
    pub(super) material: bool,
    task_reopened: bool,
    task_completed: bool,
    reopened: BTreeSet<String>,
    started: BTreeSet<String>,
    completed: BTreeSet<String>,
    /// Done steps whose completion result changed without a status change.
    results: BTreeSet<String>,
    cancelled: BTreeSet<String>,
    /// Done steps this change list must reopen.
    pub(super) require_reopen: BTreeSet<String>,
}

pub(super) fn task(
    doc: &mut Document,
    fields: &Map<String, Value>,
    checks: &mut Checks,
) -> Result<()> {
    records::allowed(
        fields,
        &[
            "goal",
            "clear_goal",
            "description",
            "work_status",
            "priority",
            "labels",
            "result",
            "reason",
        ],
    )?;
    if fields.contains_key("goal") && fields.get("clear_goal") == Some(&Value::Bool(true)) {
        return Err(Error::new("task_invalid", "goal and clear_goal conflict"));
    }
    let goal = doc.goal.clone();
    let description = doc.description.clone();
    let previous_result = doc.result.clone();
    let previous_reason = doc.reason.clone();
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
    if let Some(value) = fields.get("result") {
        doc.result = records::decode(value.clone())?;
    }
    if let Some(value) = fields.get("reason") {
        doc.reason = records::decode(value.clone())?;
    }
    if let Some(value) = fields.get("work_status") {
        let next: WorkStatus = records::decode(value.clone())?;
        if doc.work_status != next {
            if doc.work_status.terminal() {
                if next.terminal() {
                    return Err(Error::new(
                        "task_precondition",
                        "reopen the task before changing its terminal outcome",
                    ));
                }
                records::required(fields, "reason")?;
                checks.task_reopened = true;
                doc.completed_at = None;
            }
            if next == WorkStatus::Cancelled {
                records::required(fields, "reason")?;
            }
            if next == WorkStatus::Complete {
                checks.task_completed = true;
                doc.completed_at = Some(now());
            }
            doc.work_status = next;
            checks.material = true;
        }
    }
    // Changing the goal or description leaves checks as they are; the caller
    // returns an invalidated check to pending explicitly.
    checks.material |= goal != doc.goal || description != doc.description;
    // A complete task may amend its final result without changing the
    // assessment. Cancelled work keeps its terminal outcome behind reopening.
    checks.material |= (previous_result != doc.result && doc.work_status != WorkStatus::Complete)
        || previous_reason != doc.reason;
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

pub(super) fn finish(before: &Document, doc: &mut Document, checks: &Checks) -> Result<()> {
    if before.work_status.terminal() && checks.material && !checks.task_reopened {
        let mut error = Error::new(
            "work_terminal",
            "reopen the task in this change list before editing its work",
        );
        error
            .context
            .insert("work_status".into(), serde_json::json!(before.work_status));
        return Err(error);
    }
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
    if doc.work_status == WorkStatus::Complete
        && (checks.task_completed || before.result != doc.result)
    {
        validation::task_complete(doc)?;
    }
    Ok(())
}
