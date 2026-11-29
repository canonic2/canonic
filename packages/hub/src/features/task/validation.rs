//! Task bounds, reference integrity and completion preconditions.

use super::{
    graph,
    model::{Check, CheckState, Document, Evidence, Scope, StepStatus},
};
use crate::workspaces::{Error, Result};
use std::collections::BTreeSet;

pub(super) fn text(value: &str, max: usize, required: bool, field: &str) -> Result<()> {
    if value.len() > max || (required && value.trim().is_empty()) || value.contains('\0') {
        return Err(Error::new(
            "task_invalid",
            format!(
                "{field} must contain {}UTF-8 text of at most {max} bytes",
                if required { "nonempty " } else { "" }
            ),
        ));
    }
    Ok(())
}

pub(super) fn scope(doc: &Document, value: &Scope) -> Result<()> {
    if let Scope::Step { step_id } = value {
        require(doc.steps.contains_key(step_id), step_id)?;
    }
    Ok(())
}

fn require(present: bool, id: &str) -> Result<()> {
    if present {
        Ok(())
    } else {
        Err(Error::new(
            "task_referenced",
            format!(
                "missing referenced object {id}; remove or replace its references in the same change list"
            ),
        ))
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "One pass checks every record family's identity, references and bounds against the same ID set"
)]
pub(super) fn validate(doc: &Document) -> Result<()> {
    if doc.schema_version != super::model::SCHEMA_VERSION {
        return Err(Error::new("task_schema", "unsupported task schema"));
    }
    if let Some(goal) = &doc.goal {
        text(goal, 4096, true, "goal")?;
    }
    text(&doc.description, 32768, false, "description")?;
    text(&doc.result, 8192, false, "result")?;
    text(&doc.reason, 8192, false, "reason")?;
    bounds(doc)?;
    crate::features::plugins::validate_operations(doc)?;
    if doc.workflow_bindings.len() > 32 {
        return Err(Error::new(
            "task_capacity",
            "workspace has more than 32 workflow bindings",
        ));
    }
    for binding in doc.workflow_bindings.values() {
        binding.validate()?;
    }
    crate::features::agents::state::validate(doc)?;
    let mut ids = BTreeSet::new();
    let mut identity = |id: &str, what: &str| {
        if crate::workspaces::model::valid_id(id) && ids.insert(id.to_owned()) {
            Ok(())
        } else {
            Err(Error::new(
                "task_invalid",
                format!("{what} has an invalid or duplicate identity"),
            ))
        }
    };
    for (id, step) in &doc.steps {
        if id != &step.id {
            return Err(Error::new(
                "task_invalid",
                "step identity differs from its key",
            ));
        }
        identity(id, "step")?;
    }
    for check in &doc.checks {
        identity(&check.id, "check")?;
        for evidence in &check.evidence {
            identity(&evidence.id, "evidence")?;
        }
    }
    for note in &doc.notes {
        identity(&note.id, "note")?;
    }
    macro_rules! identities {
        ($field:ident) => {
            for (id, record) in &doc.$field {
                if id != &record.id {
                    return Err(Error::new(
                        "task_invalid",
                        concat!(stringify!($field), " record identity differs from its key"),
                    ));
                }
                identity(id, stringify!($field))?;
            }
        };
    }
    identities!(workflow_bindings);
    identities!(workflow_operations);
    identities!(agents);
    identities!(agent_operations);
    for (id, step) in &doc.steps {
        for target in step.parent_id.iter().chain(&step.depends_on) {
            if !doc.steps.contains_key(target) {
                let mut error = Error::new(
                    "task_referenced",
                    format!(
                        "step {id} still names removed or missing step {target}; remove or replace that reference in the same change list"
                    ),
                );
                error
                    .context
                    .insert("referenced_by".into(), serde_json::json!(id));
                error.context.insert("id".into(), serde_json::json!(target));
                return Err(error);
            }
        }
    }
    graph::validate(doc)?;
    for step in doc.steps.values() {
        text(&step.title, 512, true, "step title")?;
        text(&step.description, 8192, false, "step description")?;
        text(&step.result, 8192, false, "step result")?;
        text(&step.reason, 8192, false, "step reason")?;
        if step.depends_on.iter().collect::<BTreeSet<_>>().len() != step.depends_on.len() {
            return Err(Error::new("task_invalid", "duplicate prerequisite"));
        }
    }
    for check in &doc.checks {
        validate_check(doc, check)?;
    }
    for note in &doc.notes {
        text(&note.text, 16384, true, "note")?;
        if note.related.iter().collect::<BTreeSet<_>>().len() != note.related.len() {
            return Err(Error::new("task_invalid", "duplicate note relation"));
        }
        for id in &note.related {
            require(doc.steps.contains_key(id) || doc.check(id).is_some(), id)?;
        }
    }
    Ok(())
}

fn validate_check(doc: &Document, check: &Check) -> Result<()> {
    scope(doc, &check.scope)?;
    text(&check.text, 8192, true, "check text")?;
    text(&check.result, 8192, false, "check result")?;
    text(&check.reason, 8192, false, "check reason")?;
    if check.evidence.len() > 16 {
        return Err(Error::new(
            "task_capacity",
            "a check holds at most 16 evidence entries",
        ));
    }
    for evidence in &check.evidence {
        validate_evidence(evidence)?;
    }
    match check.state {
        CheckState::Met if check.evidence.is_empty() => {
            text(&check.result, 8192, true, "check result")?;
        }
        CheckState::Waived => text(&check.reason, 8192, true, "waiver reason")?,
        _ => {}
    }
    Ok(())
}

pub(super) fn validate_evidence(evidence: &Evidence) -> Result<()> {
    text(&evidence.summary, 8192, true, "evidence summary")?;
    let references = [
        &evidence.url,
        &evidence.path,
        &evidence.execution_id,
        &evidence.operation_id,
    ];
    if references.iter().filter(|v| v.is_some()).count() > 1 {
        return Err(Error::new(
            "task_invalid",
            "evidence takes at most one url, path, execution_id or operation_id",
        ));
    }
    if let Some(url) = &evidence.url {
        let authority = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .and_then(|s| s.split('/').next())
            .unwrap_or_default();
        if authority.is_empty()
            || authority.contains('@')
            || url.chars().any(char::is_whitespace)
            || url.chars().any(char::is_control)
        {
            return Err(Error::new(
                "task_invalid",
                "evidence URL requires HTTP(S) and no credentials or controls",
            ));
        }
        text(url, 8192, true, "evidence URL")?;
    }
    if let Some(path) = &evidence.path {
        if std::path::Path::new(path).is_absolute()
            || path.split(['/', '\\']).any(|part| part == "..")
            || path.chars().any(char::is_control)
        {
            return Err(Error::new(
                "task_invalid",
                "evidence path must stay relative to the project",
            ));
        }
        text(path, 4096, true, "evidence path")?;
    }
    for id in [&evidence.execution_id, &evidence.operation_id]
        .into_iter()
        .flatten()
    {
        if !crate::workspaces::model::valid_id(id) {
            return Err(Error::new(
                "task_invalid",
                "evidence execution and operation IDs are 32 lowercase hexadecimal digits",
            ));
        }
    }
    Ok(())
}

fn bounds(doc: &Document) -> Result<()> {
    for (count, max) in [
        (doc.steps.len(), 512),
        (doc.checks.len(), 512),
        (doc.checks.iter().map(|c| c.evidence.len()).sum(), 512),
        (doc.notes.len(), 128),
        (doc.labels.len(), 32),
        (doc.steps.values().map(|s| s.depends_on.len()).sum(), 4096),
    ] {
        if count > max {
            return Err(Error::new(
                "task_capacity",
                format!("task collection exceeds {max} records"),
            ));
        }
    }
    let mut labels = BTreeSet::new();
    for label in &doc.labels {
        text(label, 64, true, "label")?;
        if label.chars().any(char::is_control) || !labels.insert(label) {
            return Err(Error::new(
                "task_invalid",
                "labels must be unique and contain no controls",
            ));
        }
    }
    Ok(())
}

pub(super) fn step_complete(doc: &Document, id: &str) -> Result<()> {
    let causes = graph::causes(doc, id);
    if !causes.is_empty() {
        let mut error = Error::new(
            "task_precondition",
            format!("step {id} has prerequisites that are not done"),
        );
        error.context.insert(
            "prerequisites".into(),
            serde_json::json!(causes.iter().map(|c| &c.id).collect::<Vec<_>>()),
        );
        return Err(error);
    }
    let open: Vec<_> = graph::children(doc, Some(id))
        .into_iter()
        .filter(|c| !doc.steps[c].status.terminal())
        .collect();
    if !open.is_empty() {
        let mut error = Error::new(
            "task_precondition",
            format!("step {id} has children that are not done or cancelled"),
        );
        error
            .context
            .insert("children".into(), serde_json::json!(open));
        return Err(error);
    }
    checks_complete(doc, &Scope::Step { step_id: id.into() })?;
    step_result(doc, id)
}

/// A done step without checks must explain itself in its result.
pub(super) fn step_result(doc: &Document, id: &str) -> Result<()> {
    let scope = Scope::Step { step_id: id.into() };
    if doc.scoped_checks(&scope).next().is_none() {
        text(&doc.steps[id].result, 8192, true, "completion result")?;
    }
    Ok(())
}

pub(super) fn checks_complete(doc: &Document, scope: &Scope) -> Result<()> {
    let pending: Vec<_> = doc
        .scoped_checks(scope)
        .filter(|c| c.state == CheckState::Pending)
        .map(|c| c.id.clone())
        .collect();
    if !pending.is_empty() {
        let mut error = Error::new("task_precondition", "checks remain pending");
        error
            .context
            .insert("checks".into(), serde_json::json!(pending));
        return Err(error);
    }
    Ok(())
}

pub(super) fn task_complete(doc: &Document) -> Result<()> {
    let open: Vec<_> = graph::ordered(doc)
        .into_iter()
        .filter(|id| !doc.steps[id].status.terminal())
        .collect();
    if !open.is_empty() {
        let mut error = Error::new(
            "task_precondition",
            "every step must be done or cancelled before the task completes",
        );
        error
            .context
            .insert("steps".into(), serde_json::json!(open));
        return Err(error);
    }
    checks_complete(doc, &Scope::Task)?;
    if doc.steps.is_empty() && doc.scoped_checks(&Scope::Task).next().is_none() {
        text(&doc.result, 8192, true, "task completion result")?;
    }
    Ok(())
}

/// Steps done while one of their prerequisites is no longer done.
pub(super) fn done_with_open_prerequisites(doc: &Document) -> Vec<String> {
    graph::ordered(doc)
        .into_iter()
        .filter(|id| doc.steps[id].status == StepStatus::Done && !graph::causes(doc, id).is_empty())
        .collect()
}
