//! Atomic pure mutations, optimistic concurrency and bounded retry outcomes.

use super::{
    graph,
    model::{Change, Document, Evidence, History, Input, Retry},
    records, transitions, validation,
};
use crate::workspaces::{
    Error, Result,
    model::{id, now},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The task mutations a change list may contain.
pub(crate) const OPERATIONS: &[&str] = &[
    "update",
    "step_add",
    "step_update",
    "step_remove",
    "check_add",
    "check_update",
    "check_remove",
    "note_add",
    "note_update",
    "note_remove",
];

pub(crate) fn digest(value: &impl serde::Serialize) -> Result<String> {
    Ok(crate::interface::hash::digest(&serde_json::to_vec(value)?))
}

/// Pure single-object additions can append without a prior revision read; edits,
/// removals and imports still require `if_revision`.
pub(crate) fn append_only(input: &Input) -> bool {
    input.document.is_none()
        && input.mode.is_empty()
        && matches!(
            input.changes.as_slice(),
            [change]
                if change.key.is_none()
                    && matches!(change.op.as_str(), "note_add" | "check_add" | "step_add")
        )
}

/// Canonical retry and preview digest for a task mutation request.
pub(crate) fn request_digest(workspace_id: &str, input: &Input) -> Result<String> {
    let import_mode =
        if input.document.is_some() && !input.mode.is_empty() && !input.mode.starts_with("import_")
        {
            Some(format!("import_{}", input.mode))
        } else {
            None
        };
    let mode = import_mode.as_deref().unwrap_or(&input.mode);
    let changes = if mode.starts_with("import_") && input.document.is_some() {
        &[][..]
    } else {
        input.changes.as_slice()
    };
    digest(&(
        workspace_id,
        input.if_revision,
        changes,
        &input.document,
        mode,
    ))
}

/// Applies a public change list: task mutations only.
pub(crate) fn apply(doc: &Document, input: &Input, origin: &str) -> Result<(Document, Value)> {
    if let Some((index, change)) = input
        .changes
        .iter()
        .enumerate()
        .find(|(_, change)| !OPERATIONS.contains(&change.op.as_str()))
    {
        let mut error = Error::new(
            "task_invalid",
            if change.op.starts_with("plugin_") {
                "plugin mutations require the plugin commands".to_owned()
            } else {
                format!(
                    "unknown task mutation {}; use one of {}",
                    change.op,
                    OPERATIONS.join(", ")
                )
            },
        );
        error.context.insert("change_index".into(), json!(index));
        return Err(error);
    }
    apply_inner(doc, input, origin, None)
}

/// Plugin coordination alone may write bindings, accepted operation receipts
/// and plugin check evidence. It retains the same task CAS, preview, retry and
/// history transaction.
pub(crate) fn apply_plugin(
    doc: &Document,
    input: &Input,
    origin: &str,
) -> Result<(Document, Value)> {
    if input
        .changes
        .iter()
        .any(|change| change.op == "agent_message_add")
    {
        return Err(Error::new(
            "task_invalid",
            "agent messages require agent coordination",
        ));
    }
    apply_inner(doc, input, origin, None)
}

/// The newest agent reports and delivered messages a task keeps.
pub(crate) const RETAINED_MESSAGES: usize = 32;

/// Agent coordination alone records reports and delivered messages, with the
/// identity it established. Public change lists and imports cannot.
pub(crate) fn apply_agent(
    doc: &Document,
    input: &Input,
    origin: &str,
) -> Result<(Document, Value)> {
    if input.changes.len() != 1 || input.changes[0].op != "agent_message_add" {
        return Err(Error::new(
            "task_invalid",
            "agent coordination records exactly one message",
        ));
    }
    apply_inner(doc, input, origin, None)
}

pub(crate) fn external(
    doc: &Document,
    next: Document,
    input: &Input,
    origin: &str,
) -> Result<(Document, Value)> {
    apply_inner(doc, input, origin, Some(next))
}

fn conflict(doc: &Document, message: &str) -> Error {
    let mut error = Error::new("task_conflict", message);
    error.context.insert("revision".into(), json!(doc.revision));
    error.context.insert("read".into(), json!("hub task show"));
    error
}

#[expect(
    clippy::too_many_lines,
    reason = "One transaction owns retry lookup, CAS, validation, preview and history publication in a fixed order"
)]
fn apply_inner(
    doc: &Document,
    input: &Input,
    origin: &str,
    prepared: Option<Document>,
) -> Result<(Document, Value)> {
    if !input.preview && (input.inspect.is_some() || input.offset.is_some()) {
        return Err(Error::new(
            "invalid_arguments",
            "task inspection requires a preview",
        ));
    }
    if input.if_revision.is_none() && !append_only(input) {
        return Err(Error::new(
            "task_invalid",
            "if_revision is required; read the task with task show first",
        ));
    }
    let hash = request_digest(&doc.workspace_id, input)?;
    if let Some(request) = &input.request_id {
        if !crate::workspaces::model::valid_id(request) {
            return Err(Error::new(
                "request_id",
                "request_id must contain 32 lowercase hexadecimal digits",
            ));
        }
        if !input.preview {
            if let Some(retry) = doc
                .retries
                .iter()
                .find(|retry| &retry.request_id == request)
            {
                if retry.digest != hash {
                    return Err(Error::new(
                        "request_id",
                        "request_id was accepted with a different change",
                    ));
                }
                return Ok((doc.clone(), retry.outcome.clone()));
            }
            if doc.expired_requests.contains(request) {
                return Err(Error::new(
                    "task_request_expired",
                    "retry outcome expired; read the task and reconcile before a new change",
                ));
            }
        }
    }
    if let Some(expected) = input.if_revision
        && doc.revision != expected
    {
        return Err(conflict(
            doc,
            "the task changed; read it and reconcile before retrying",
        ));
    }
    if input
        .preview_digest
        .as_ref()
        .is_some_and(|supplied| supplied != &hash)
    {
        return Err(conflict(
            doc,
            "preview digest differs from the proposed change",
        ));
    }
    if doc.revision == u64::MAX {
        return Err(Error::new("task_capacity", "task revision exhausted"));
    }
    let max = if input.mode.starts_with("import_") {
        4096
    } else {
        128
    };
    if input.changes.is_empty() || input.changes.len() > max {
        return Err(Error::new(
            "task_invalid",
            format!("changes must contain 1–{max} mutations"),
        ));
    }
    let external = prepared.is_some();
    let mut next = prepared.unwrap_or_else(|| doc.clone());
    if next.workspace_id != doc.workspace_id || next.schema_version != doc.schema_version {
        return Err(Error::new(
            "task_invalid",
            "a task change cannot replace workspace or schema identity",
        ));
    }
    let mut keys = BTreeMap::new();
    let mut checks = transitions::Checks::default();
    for (index, change) in input.changes.iter().enumerate().filter(|_| !external) {
        let result = apply_change(&mut next, change, &mut keys, &mut checks);
        if let Err(mut error) = result {
            error.context.insert("change_index".into(), json!(index));
            return Err(error);
        }
    }
    // Step reopening and completion rules name the change to make before field
    // validation reports what that change would leave invalid.
    transitions::finish(&next, &checks)?;
    validation::validate(&next)?;
    let changed = next != *doc;
    if changed {
        next.revision = doc
            .revision
            .checked_add(1)
            .ok_or_else(|| Error::new("task_capacity", "task revision exhausted"))?;
    }
    let changed_ids = records::changed_ids(doc, &next);
    let effects = effects(doc, &next);
    if input.preview {
        let result =
            super::preview::report(doc, &next, input, &hash, &changed_ids, &keys, effects.len())?;
        return Ok((doc.clone(), result));
    }
    let mut outcome = json!({
        "workspace_id": doc.workspace_id,
        "previous_revision": doc.revision,
        "revision": next.revision,
        "changed": changed,
        "created_ids": keys,
        "changed_ids": changed_ids,
        "effects": effects,
        "summary": super::summary(&next),
        "preview": input.preview,
        "preview_digest": hash,
    });
    let added: Vec<_> = changed_ids
        .iter()
        .filter(|id| !records::exists(doc, id))
        .collect();
    outcome["added_ids"] = json!(added);
    if added.len() == 1 {
        outcome["id"] = json!(added[0]);
    }
    let history_changes: Vec<_> = input
        .changes
        .iter()
        .filter(|change| {
            !matches!(
                change.op.as_str(),
                "plugin_operation_write" | "agent_message_add"
            )
        })
        .cloned()
        .collect();
    if changed && !history_changes.is_empty() {
        let history_ids: Vec<_> = changed_ids
            .into_iter()
            .filter(|id| {
                !doc.workflow_operations.contains_key(id)
                    && !next.workflow_operations.contains_key(id)
            })
            .collect();
        next.history.push(History {
            revision: next.revision,
            recorded_at: now(),
            origin: origin.into(),
            before: previous_records(doc, &history_ids),
            changed_ids: history_ids,
            changes: history_changes,
        });
    }
    if let Some(request_id) = &input.request_id {
        next.retries.push(Retry {
            request_id: request_id.clone(),
            digest: hash,
            outcome: outcome.clone(),
        });
    }
    retain(&mut next)?;
    Ok((next, outcome))
}

/// Derived readiness of one step; done steps keep their unmet prerequisites visible.
pub(crate) fn readiness(doc: &Document, id: &str) -> Value {
    let step = &doc.steps[id];
    let causes = graph::causes(doc, id);
    json!({
        "ready": !step.status.terminal() && causes.is_empty(),
        "obstructed": !step.status.terminal() && !causes.is_empty(),
        "causes": causes,
    })
}

/// Steps whose readiness this change altered.
fn effects(before: &Document, after: &Document) -> Vec<Value> {
    graph::ordered(after)
        .into_iter()
        .filter_map(|id| {
            let now = readiness(after, &id);
            let was = before
                .steps
                .contains_key(&id)
                .then(|| readiness(before, &id));
            (was.as_ref() != Some(&now) && (was.is_some() || now["obstructed"] == true))
                .then(|| json!({"id":id,"status":after.steps[&id].status,"readiness":now}))
        })
        .collect()
}

pub(super) fn previous_records(doc: &Document, ids: &[String]) -> BTreeMap<String, Value> {
    let mut records = BTreeMap::new();
    for id in ids {
        if id == &doc.workspace_id {
            records.insert(
                id.clone(),
                json!({"goal":doc.goal,"description":doc.description,"priority":doc.priority,"labels":doc.labels}),
            );
        }
        macro_rules! capture {
            ($field:ident) => {
                if let Some(record) = doc.$field.get(id) {
                    records.insert(id.clone(), json!(record));
                }
            };
        }
        capture!(steps);
        capture!(workflow_bindings);
        capture!(workflow_operations);
        if let Some(check) = doc.check(id) {
            records.insert(id.clone(), json!(check));
        }
        if let Some(note) = doc.note(id) {
            records.insert(id.clone(), json!(note));
        }
    }
    records
}

fn apply_change(
    doc: &mut Document,
    change: &Change,
    keys: &mut BTreeMap<String, String>,
    checks: &mut transitions::Checks,
) -> Result<()> {
    let mut fields = change.fields.clone();
    if change.op != "plugin_operation_write" {
        resolve(&mut fields, keys)?;
    }
    let object = fields
        .as_object_mut()
        .ok_or_else(|| Error::new("task_invalid", "change fields must be an object"))?;
    let addition = change.op.ends_with("_add");
    let generated = if addition { Some(id()?) } else { None };
    match change.op.as_str() {
        "plugin_operation_write" => crate::features::plugins::update_operation(doc, &fields)?,
        "plugin_binding_add" => {
            let id = generated.as_ref().expect("addition identity");
            fields["id"] = json!(id);
            let binding: crate::features::plugins::Binding = records::decode(fields.clone())?;
            binding.validate()?;
            if doc.workflow_bindings.values().any(|b| {
                b.plugin == binding.plugin && b.root == binding.root && b.work == binding.work
            }) {
                return Err(Error::new(
                    "plugin_binding",
                    "this external work is already bound",
                ));
            }
            doc.workflow_bindings.insert(id.clone(), binding);
        }
        "plugin_binding_remove" => {
            if object.len() != 1 {
                return Err(Error::new(
                    "plugin_binding",
                    "binding removal accepts only id",
                ));
            }
            let id = object.get("id").and_then(Value::as_str).ok_or_else(|| {
                Error::new("plugin_binding", "binding removal requires a string id")
            })?;
            if doc
                .workflow_operations
                .values()
                .any(|op| op.active() && op.binding_id() == id)
            {
                return Err(Error::new(
                    "plugin_busy",
                    "reconcile or abandon unsettled operations before unbinding",
                ));
            }
            if doc.workflow_bindings.remove(id).is_none() {
                return Err(Error::new("plugin_binding", "binding is not present"));
            }
        }
        "plugin_check_evidence" => check_evidence(doc, object, checks)?,
        "update" => transitions::task(doc, object)?,
        "step_add" | "step_update" | "step_remove" => {
            records::step(doc, &change.op, object, generated.as_deref(), checks)?;
        }
        "check_add" | "check_update" | "check_remove" => {
            records::check(doc, &change.op, object, generated.as_deref(), checks)?;
        }
        "note_add" | "note_update" | "note_remove" => {
            records::note(doc, &change.op, object, generated.as_deref())?;
        }
        "agent_message_add" => {
            records::message(
                doc,
                object,
                generated.as_deref().expect("addition identity"),
            )?;
        }
        op => {
            return Err(Error::new(
                "task_invalid",
                format!("unknown task mutation {op}"),
            ));
        }
    }
    if let Some(key) = &change.key {
        if !addition
            || key.is_empty()
            || key.len() > 64
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || keys.contains_key(key)
        {
            return Err(Error::new(
                "task_invalid",
                "addition keys must be unique 1–64 ASCII letters/digits/underscores",
            ));
        }
        keys.insert(
            key.clone(),
            generated.expect("addition has generated identity"),
        );
    }
    Ok(())
}

/// Appends a plugin check's evidence entry, whose identity the coordinator
/// chose so that retries recognize it. Ordinary reopening rules apply.
fn check_evidence(
    doc: &mut Document,
    fields: &serde_json::Map<String, Value>,
    checks: &mut transitions::Checks,
) -> Result<()> {
    records::allowed(fields, &["check_id", "evidence"])?;
    let check_id = records::required(fields, "check_id")?;
    let evidence: Evidence = records::decode(fields.get("evidence").cloned().unwrap_or_default())?;
    if !crate::workspaces::model::valid_id(&evidence.id) {
        return Err(Error::new(
            "task_invalid",
            "evidence requires a valid identity",
        ));
    }
    let check = doc
        .checks
        .iter_mut()
        .find(|check| check.id == check_id)
        .ok_or_else(|| records::missing(&check_id))?;
    if check.evidence.iter().any(|entry| entry.id == evidence.id) {
        return Ok(());
    }
    check.evidence.push(evidence);
    check.updated_at = now();
    check.updated_revision = doc.revision + 1;
    let scope = check.scope.clone();
    records::owner_changed(doc, &scope, checks);
    Ok(())
}

fn resolve(value: &mut Value, keys: &BTreeMap<String, String>) -> Result<()> {
    match value {
        Value::String(text) if text.starts_with('@') => {
            *text = keys
                .get(&text[1..])
                .ok_or_else(|| {
                    Error::new(
                        "task_invalid",
                        format!("unknown or forward change-list reference {text}"),
                    )
                })?
                .clone();
        }
        Value::Array(values) => {
            for value in values {
                resolve(value, keys)?;
            }
        }
        Value::Object(values) => {
            for (key, value) in values {
                if matches!(
                    key.as_str(),
                    "id" | "ids"
                        | "parent_id"
                        | "depends_on"
                        | "before"
                        | "after"
                        | "step_id"
                        | "check_id"
                        | "related"
                ) || value.is_object()
                {
                    resolve(value, keys)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn retain(doc: &mut Document) -> Result<()> {
    let expired = doc.messages.len().saturating_sub(RETAINED_MESSAGES);
    doc.messages.drain(..expired);
    while doc.history.len() > 128 {
        doc.history.remove(0);
    }
    while doc.retries.len() > 128 {
        let old = doc.retries.remove(0);
        doc.expired_requests.push(old.request_id);
    }
    loop {
        while doc.expired_requests.len() > 256 {
            doc.expired_requests.remove(0);
        }
        if serde_json::to_vec(doc)?.len() <= 512 * 1024 {
            return Ok(());
        }
        if !doc.history.is_empty() {
            doc.history.remove(0);
        } else if !doc.retries.is_empty() {
            let old = doc.retries.remove(0);
            doc.expired_requests.push(old.request_id);
        } else {
            return Err(Error::new(
                "task_capacity",
                "the task exceeds 512 KiB; remove unused records before retrying",
            ));
        }
    }
}
