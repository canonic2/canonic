//! Step, check and note edits normalize external fields into typed task records.

use super::{
    graph,
    model::{
        Check, CheckState, Direction, Document, Evidence, Message, MessageKind, Note, Scope, Step,
        StepStatus,
    },
    transitions::{self, Checks},
};
use crate::workspaces::{
    Error, Result,
    model::{id, now},
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Decodes a client value, reporting malformed input as `task_invalid`.
pub(super) fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|error| Error::new("task_invalid", error.to_string()))
}

fn field<T: DeserializeOwned>(fields: &Map<String, Value>, key: &str) -> Result<Option<T>> {
    fields.get(key).cloned().map(decode).transpose()
}

pub(super) fn allowed(fields: &Map<String, Value>, names: &[&str]) -> Result<()> {
    if let Some(key) = fields.keys().find(|key| !names.contains(&key.as_str())) {
        let mut error = Error::new("task_invalid", format!("unknown or read-only field {key}"));
        error.context.insert("field".into(), json!(key));
        return Err(error);
    }
    Ok(())
}

pub(super) fn required(fields: &Map<String, Value>, key: &str) -> Result<String> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            let mut error = Error::new("task_invalid", format!("{key} requires nonempty text"));
            error.context.insert("field".into(), json!(key));
            error
        })
}

pub(super) fn step(
    doc: &mut Document,
    op: &str,
    fields: &mut Map<String, Value>,
    generated: Option<&str>,
    checks: &mut Checks,
) -> Result<()> {
    if op == "step_remove" {
        allowed(fields, &["id", "ids"])?;
        checks.material = true;
        let ids = if let Some(ids) = field::<Vec<String>>(fields, "ids")? {
            ids
        } else {
            vec![required(fields, "id")?]
        };
        for id in ids {
            let removed = doc.steps.remove(&id).ok_or_else(|| missing(&id))?;
            doc.order.retain(|old| old != &id);
            // Removing work inside a completed group changes that group's scope.
            require_done_ancestors(doc, removed.parent_id.as_deref(), checks);
        }
        return Ok(());
    }
    allowed(
        fields,
        &[
            "id",
            "title",
            "description",
            "status",
            "parent_id",
            "depends_on",
            "result",
            "reason",
            "before",
            "after",
            "position",
        ],
    )?;
    checks.material = true;
    let id = generated
        .map(str::to_owned)
        .map_or_else(|| required(fields, "id"), Ok)?;
    let old = doc.steps.get(&id).cloned();
    if generated.is_none() && old.is_none() {
        return Err(missing(&id));
    }
    let mut value = serde_json::to_value(old.clone().unwrap_or_default())?;
    for (key, field) in fields
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "id" | "before" | "after" | "position"))
    {
        value[key] = field.clone();
    }
    value["id"] = json!(id);
    let mut next: Step = decode(value)?;
    if let Some(old) = &old {
        transitions::step_transition(old, &next, fields, checks)?;
        if (old.description != next.description || old.depends_on != next.depends_on)
            && old.status == StepStatus::Done
        {
            checks.require_reopen.insert(id.clone());
        }
        if old.parent_id != next.parent_id {
            // Moving work into a completed group changes that group's scope.
            require_done_ancestors(doc, next.parent_id.as_deref(), checks);
        }
    } else {
        if next.status != StepStatus::Todo {
            transitions::step_transition(
                &Step {
                    id: id.clone(),
                    ..Step::default()
                },
                &next,
                fields,
                checks,
            )?;
        }
        require_done_ancestors(doc, next.parent_id.as_deref(), checks);
    }
    let revision = doc.revision + 1;
    if old.is_none() {
        next.created_at = now();
        doc.order.push(id.clone());
    }
    if old.as_ref() != Some(&next) {
        next.updated_at = now();
        next.updated_revision = revision;
    }
    let moved = old
        .as_ref()
        .is_some_and(|old| old.parent_id != next.parent_id);
    doc.steps.insert(id.clone(), next);
    position(doc, &id, fields, moved)
}

/// A done `parent`, and each done ancestor of it, must be reopened.
fn require_done_ancestors(doc: &Document, parent: Option<&str>, checks: &mut Checks) {
    if let Some(parent) = parent {
        for id in std::iter::once(parent.to_owned()).chain(graph::ancestors(doc, parent)) {
            if doc
                .steps
                .get(&id)
                .is_some_and(|step| step.status == StepStatus::Done)
            {
                checks.require_reopen.insert(id);
            }
        }
    }
}

fn position(doc: &mut Document, id: &str, fields: &Map<String, Value>, moved: bool) -> Result<()> {
    let anchors = ["before", "after", "position"]
        .iter()
        .filter(|key| fields.contains_key(**key))
        .count();
    if anchors > 1 {
        return Err(Error::new(
            "task_invalid",
            "choose one before, after or position anchor",
        ));
    }
    if anchors == 0 && !moved {
        return Ok(());
    }
    doc.order.retain(|candidate| candidate != id);
    let siblings = graph::children(doc, doc.steps[id].parent_id.as_deref());
    let position = if let Some(anchor) = fields.get("before").or_else(|| fields.get("after")) {
        let anchor = anchor
            .as_str()
            .ok_or_else(|| Error::new("task_invalid", "position anchor must be a step ID"))?;
        if !siblings.iter().any(|sibling| sibling == anchor) {
            return Err(Error::new(
                "task_invalid",
                "anchor must identify another sibling",
            ));
        }
        doc.order
            .iter()
            .position(|candidate| candidate == anchor)
            .expect("sibling exists")
            + usize::from(fields.contains_key("after"))
    } else {
        match fields
            .get("position")
            .and_then(Value::as_str)
            .unwrap_or("last")
        {
            "first" => siblings
                .first()
                .and_then(|id| doc.order.iter().position(|candidate| candidate == id))
                .unwrap_or(0),
            "last" => doc.order.len(),
            _ => {
                return Err(Error::new("task_invalid", "position must be first or last"));
            }
        }
    };
    doc.order.insert(position, id.into());
    Ok(())
}

/// One evidence entry as a client supplies it, before Hub assigns its identity.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NewEvidence {
    summary: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    execution_id: Option<String>,
    #[serde(default)]
    operation_id: Option<String>,
}

pub(super) fn check(
    doc: &mut Document,
    op: &str,
    fields: &Map<String, Value>,
    generated: Option<&str>,
    checks: &mut Checks,
) -> Result<()> {
    let revision = doc.revision + 1;
    match op {
        "check_remove" => {
            allowed(fields, &["id"])?;
            let id = required(fields, "id")?;
            let index = doc
                .checks
                .iter()
                .position(|check| check.id == id)
                .ok_or_else(|| missing(&id))?;
            let removed = doc.checks.remove(index);
            owner_changed(doc, &removed.scope, checks);
            Ok(())
        }
        "check_add" => {
            allowed(
                fields,
                &["scope", "text", "state", "result", "reason", "add_evidence"],
            )?;
            let mut check = Check {
                id: generated.expect("addition identity").to_owned(),
                scope: field(fields, "scope")?.unwrap_or_default(),
                text: field(fields, "text")?.unwrap_or_default(),
                created_at: now(),
                updated_at: now(),
                updated_revision: revision,
                ..Check::default()
            };
            super::validation::scope(doc, &check.scope)?;
            edit_check(&mut check, fields)?;
            owner_changed(doc, &check.scope, checks);
            doc.checks.push(check);
            Ok(())
        }
        "check_update" => {
            allowed(
                fields,
                &[
                    "id",
                    "scope",
                    "text",
                    "state",
                    "result",
                    "reason",
                    "add_evidence",
                    "remove_evidence",
                ],
            )?;
            let id = required(fields, "id")?;
            let index = doc
                .checks
                .iter()
                .position(|check| check.id == id)
                .ok_or_else(|| missing(&id))?;
            let before = doc.checks[index].clone();
            if let Some(scope) = field::<Scope>(fields, "scope")?
                && scope != before.scope
            {
                return Err(Error::new(
                    "task_invalid",
                    "a check's scope cannot change; remove it and add a new check",
                ));
            }
            let mut after = before.clone();
            if let Some(text) = field::<String>(fields, "text")?
                && text != after.text
            {
                after.text = text;
                after.state = CheckState::Pending;
            }
            if let Some(remove) = field::<Vec<String>>(fields, "remove_evidence")? {
                for evidence in remove {
                    let index = after
                        .evidence
                        .iter()
                        .position(|entry| entry.id == evidence)
                        .ok_or_else(|| missing(&evidence))?;
                    after.evidence.remove(index);
                }
            }
            edit_check(&mut after, fields)?;
            if after != before {
                after.updated_at = now();
                after.updated_revision = revision;
                owner_changed(doc, &after.scope, checks);
                doc.checks[index] = after;
            }
            Ok(())
        }
        _ => Err(Error::new("task_invalid", format!("unknown mutation {op}"))),
    }
}

/// Applies state, result, reason and new evidence; leaves text and removal to the caller.
fn edit_check(check: &mut Check, fields: &Map<String, Value>) -> Result<()> {
    if let Some(result) = field(fields, "result")? {
        check.result = result;
    }
    if let Some(reason) = field(fields, "reason")? {
        check.reason = reason;
    }
    if let Some(state) = field(fields, "state")? {
        check.state = state;
    }
    for entry in field::<Vec<NewEvidence>>(fields, "add_evidence")?.unwrap_or_default() {
        check.evidence.push(Evidence {
            id: id()?,
            summary: entry.summary,
            recorded_at: now(),
            url: entry.url,
            path: entry.path,
            execution_id: entry.execution_id,
            operation_id: entry.operation_id,
        });
    }
    Ok(())
}

/// A changed check edits its owner: a done step must be reopened in the same
/// change list, and a task-level check is a material task edit. A step removed
/// earlier in the change list has no status left to protect; final validation
/// reports any check still naming it.
pub(super) fn owner_changed(doc: &Document, scope: &Scope, checks: &mut Checks) {
    checks.material = true;
    if let Scope::Step { step_id } = scope
        && doc
            .steps
            .get(step_id)
            .is_some_and(|step| step.status == StepStatus::Done)
    {
        checks.require_reopen.insert(step_id.clone());
    }
}

/// Notes stay editable on terminal tasks and never count as material edits.
pub(super) fn note(
    doc: &mut Document,
    op: &str,
    fields: &Map<String, Value>,
    generated: Option<&str>,
) -> Result<()> {
    let revision = doc.revision + 1;
    match op {
        "note_add" => {
            allowed(fields, &["text", "related"])?;
            doc.notes.push(Note {
                id: generated.expect("addition identity").to_owned(),
                text: field(fields, "text")?.unwrap_or_default(),
                related: field(fields, "related")?.unwrap_or_default(),
                created_at: now(),
                updated_at: now(),
                updated_revision: revision,
            });
        }
        "note_update" => {
            allowed(fields, &["id", "text", "related"])?;
            let id = required(fields, "id")?;
            let note = doc
                .notes
                .iter_mut()
                .find(|note| note.id == id)
                .ok_or_else(|| missing(&id))?;
            let before = note.clone();
            if let Some(text) = field(fields, "text")? {
                note.text = text;
            }
            if let Some(related) = field(fields, "related")? {
                note.related = related;
            }
            if *note != before {
                note.updated_at = now();
                note.updated_revision = revision;
            }
        }
        "note_remove" => {
            allowed(fields, &["id"])?;
            let id = required(fields, "id")?;
            let index = doc
                .notes
                .iter()
                .position(|note| note.id == id)
                .ok_or_else(|| missing(&id))?;
            doc.notes.remove(index);
        }
        _ => return Err(Error::new("task_invalid", format!("unknown mutation {op}"))),
    }
    Ok(())
}

/// The largest report text, in bytes.
pub(crate) const MESSAGE_TEXT_BYTES: usize = 4096;

/// Records one agent report or delivered message. Agent coordination fills
/// identity; reports and messages stay recordable on terminal tasks.
pub(super) fn message(doc: &mut Document, fields: &Map<String, Value>, id: &str) -> Result<()> {
    allowed(
        fields,
        &[
            "direction",
            "kind",
            "text",
            "bytes",
            "execution_id",
            "identity",
        ],
    )?;
    let direction: Direction = field(fields, "direction")?.unwrap_or_default();
    let kind: MessageKind = field(fields, "kind")?.unwrap_or_default();
    let text: String = field(fields, "text")?.unwrap_or_default();
    let (bytes, digest) = match direction {
        Direction::FromAgent => {
            if kind == MessageKind::Message {
                return Err(Error::new(
                    "task_invalid",
                    "a report kind is progress, question, blocked or done",
                ));
            }
            super::validation::text(&text, MESSAGE_TEXT_BYTES, true, "text")?;
            (
                text.len() as u64,
                Some(crate::interface::hash::digest(text.as_bytes())),
            )
        }
        Direction::ToAgent => {
            if kind != MessageKind::Message || !text.is_empty() {
                return Err(Error::new(
                    "task_invalid",
                    "a delivered message records the prompt's byte count",
                ));
            }
            (field(fields, "bytes")?.unwrap_or_default(), None)
        }
    };
    doc.messages.push(Message {
        id: id.to_owned(),
        recorded_at: now(),
        revision: doc.revision + 1,
        direction,
        kind,
        text,
        bytes,
        digest,
        execution_id: field(fields, "execution_id")?,
        identity: field(fields, "identity")?.unwrap_or_default(),
    });
    Ok(())
}

pub(super) fn changed_ids(before: &Document, after: &Document) -> Vec<String> {
    let mut ids = BTreeSet::new();
    macro_rules! collect {
        ($field:ident) => {
            for id in before.$field.keys().chain(after.$field.keys()) {
                if before.$field.get(id) != after.$field.get(id) {
                    ids.insert(id.clone());
                }
            }
        };
    }
    collect!(steps);
    collect!(workflow_bindings);
    collect!(workflow_operations);
    for check in before.checks.iter().chain(&after.checks) {
        if before.check(&check.id) != after.check(&check.id) {
            ids.insert(check.id.clone());
        }
    }
    for note in before.notes.iter().chain(&after.notes) {
        if before.note(&note.id) != after.note(&note.id) {
            ids.insert(note.id.clone());
        }
    }
    for message in before.messages.iter().chain(&after.messages) {
        if before.message(&message.id) != after.message(&message.id) {
            ids.insert(message.id.clone());
        }
    }
    if before.goal != after.goal
        || before.description != after.description
        || before.work_status != after.work_status
        || before.priority != after.priority
        || before.labels != after.labels
        || before.result != after.result
        || before.reason != after.reason
        || before.order != after.order
    {
        ids.insert(after.workspace_id.clone());
    }
    ids.into_iter().collect()
}

pub(super) fn exists(doc: &Document, id: &str) -> bool {
    id == doc.workspace_id
        || doc.steps.contains_key(id)
        || doc.workflow_bindings.contains_key(id)
        || doc.workflow_operations.contains_key(id)
        || doc.check(id).is_some()
        || doc.note(id).is_some()
        || doc.message(id).is_some()
}

pub(super) fn missing(id: &str) -> Error {
    let mut error = Error::new("task_not_found", format!("task object {id} does not exist"));
    error.context.insert("id".into(), json!(id));
    error
}
