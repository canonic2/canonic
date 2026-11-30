//! Structured exchange import remaps local identities and uses ordinary task mutations.

use super::model::{Change, Document, Input};
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

#[expect(
    clippy::too_many_lines,
    reason = "Import follows one dependency-ordered transform before a single revisioned transaction"
)]
pub(crate) fn apply(doc: &Document, input: &Input, origin: &str) -> Result<(Document, Value)> {
    if !matches!(input.mode.as_str(), "merge" | "replace") {
        return Err(Error::new(
            "task_invalid",
            "an exchange import needs mode merge or replace",
        ));
    }
    let raw = input
        .document
        .clone()
        .ok_or_else(|| Error::new("task_invalid", "import requires a document"))?;
    if raw["schema_version"] != super::model::SCHEMA_VERSION {
        return Err(Error::new(
            "task_schema",
            "unsupported task exchange schema",
        ));
    }
    for field in [
        "retries",
        "expired_requests",
        "history",
        "messages",
        "agents",
        "agent_operations",
        "agent_expired",
        "workflow_bindings",
        "workflow_operations",
        "workflow_expired",
    ] {
        if raw.get(field).is_some() {
            return Err(Error::new(
                "task_invalid",
                format!("import cannot supply internal {field}"),
            ));
        }
    }
    let source: Document = super::records::decode(raw.clone())?;
    super::validation::validate(&source)?;
    let same = source.workspace_id == doc.workspace_id;
    let mut changes = Vec::new();
    let mut mapping = BTreeMap::new();
    if input.mode == "replace" {
        remove_existing(doc, &source, same, &mut changes);
    }
    let mut fields = json!({"goal":source.goal,"description":source.description,"priority":source.priority,"labels":source.labels});
    let fields = fields.as_object_mut().expect("task patch");
    if input.mode == "merge" {
        // Defaults make a partial exchange valid, but omitted task context is
        // not an instruction to clear or replace the destination's context.
        fields.retain(|field, _| raw.get(field).is_some());
    }
    if fields.get("goal").is_some_and(Value::is_null) {
        fields.remove("goal");
        fields.insert("clear_goal".into(), json!(true));
    }
    changes.push(Change {
        op: "update".into(),
        fields: json!(fields),
        key: None,
    });
    let ordered = super::graph::ordered(&source);
    for (index, id) in ordered.iter().enumerate() {
        let candidate = &source.steps[id];
        let existing = same && doc.steps.contains_key(id);
        let key = format!("step_{index}");
        mapping.insert(
            id.clone(),
            if existing {
                id.clone()
            } else {
                format!("@{key}")
            },
        );
        // Reposition reused IDs too: traversing the source in display order
        // and appending each sibling applies its explicit imported ordering.
        let mut fields = json!({"title":candidate.title,"description":candidate.description,"parent_id":candidate.parent_id,"position":"last"});
        remap(&mut fields, &mapping);
        if existing {
            fields["id"] = json!(id);
        }
        changes.push(Change {
            op: if existing { "step_update" } else { "step_add" }.into(),
            fields,
            key: (!existing).then_some(key),
        });
    }
    for (index, check) in source.checks.iter().enumerate() {
        let existing = same.then(|| doc.check(&check.id)).flatten();
        let key = format!("check_{index}");
        mapping.insert(
            check.id.clone(),
            if existing.is_some() {
                check.id.clone()
            } else {
                format!("@{key}")
            },
        );
        let mut fields = json!({"text":check.text,"state":check.state,"result":check.result,"reason":check.reason});
        let known: Vec<_> =
            existing.map_or_default(|local| local.evidence.iter().map(|e| e.id.clone()).collect());
        let added: Vec<_> = check
            .evidence
            .iter()
            .filter(|entry| !known.contains(&entry.id))
            .map(|entry| {
                let mut value = json!(entry);
                let object = value.as_object_mut().expect("evidence");
                object.remove("id");
                object.remove("recorded_at");
                value
            })
            .collect();
        if !added.is_empty() {
            fields["add_evidence"] = json!(added);
        }
        if let Some(local) = existing {
            fields["id"] = json!(check.id);
            if input.mode == "replace" {
                let removed: Vec<_> = local
                    .evidence
                    .iter()
                    .filter(|entry| !check.evidence.iter().any(|source| source.id == entry.id))
                    .map(|entry| entry.id.clone())
                    .collect();
                if !removed.is_empty() {
                    fields["remove_evidence"] = json!(removed);
                }
            }
        } else {
            fields["scope"] = json!(check.scope);
        }
        remap(&mut fields, &mapping);
        changes.push(Change {
            op: if existing.is_some() {
                "check_update"
            } else {
                "check_add"
            }
            .into(),
            fields,
            key: existing.is_none().then_some(key),
        });
    }
    for id in &ordered {
        let candidate = &source.steps[id];
        let mut fields = json!({"id":mapping[id],"depends_on":candidate.depends_on,"status":candidate.status,"result":candidate.result,"reason":candidate.reason});
        remap(&mut fields, &mapping);
        changes.push(Change {
            op: "step_update".into(),
            fields,
            key: None,
        });
    }
    for (index, note) in source.notes.iter().enumerate() {
        let existing = same && doc.note(&note.id).is_some();
        let key = format!("note_{index}");
        mapping.insert(
            note.id.clone(),
            if existing {
                note.id.clone()
            } else {
                format!("@{key}")
            },
        );
        let mut fields = json!({"text":note.text,"related":note.related});
        remap(&mut fields, &mapping);
        if existing {
            fields["id"] = json!(note.id);
        }
        changes.push(Change {
            op: if existing { "note_update" } else { "note_add" }.into(),
            fields,
            key: (!existing).then_some(key),
        });
    }
    if doc.work_status != source.work_status
        || doc.result != source.result
        || doc.reason != source.reason
    {
        changes.push(Change {
            op: "update".into(),
            fields: json!({"work_status":source.work_status,"result":source.result,"reason":source.reason}),
            key: None,
        });
    }
    let mut request = input.clone();
    request.changes = changes;
    request.mode = format!("import_{}", input.mode);
    // Freeze ordinary task semantics first, then publish them with the
    // import's CAS, revision, retry and preview transaction.
    if !request.preview
        && request.request_id.as_ref().is_some_and(|id| {
            doc.retries.iter().any(|retry| &retry.request_id == id)
                || doc.expired_requests.contains(id)
        })
    {
        return super::external(doc, doc.clone(), &request, origin);
    }
    let mut preparation = request.clone();
    preparation.preview = false;
    preparation.request_id = None;
    preparation.preview_digest = None;
    preparation.inspect = None;
    preparation.offset = None;
    let (mut next, created_result) = super::apply(doc, &preparation, origin)?;
    next.revision = doc.revision;
    next.history.clone_from(&doc.history);
    next.retries.clone_from(&doc.retries);
    next.expired_requests.clone_from(&doc.expired_requests);
    let (mut next, mut result) = super::external(doc, next, &request, origin)?;
    let created = created_result["created_ids"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if input.preview {
        result["id_mapping_total"] = json!(mapping.len());
    }
    let ids: BTreeMap<_, _> = mapping
        .into_iter()
        .take(if input.preview {
            super::preview::SAMPLE
        } else {
            usize::MAX
        })
        .map(|(source, target)| {
            let target = if input.preview {
                target
            } else {
                target
                    .strip_prefix('@')
                    .and_then(|key| created.get(key))
                    .and_then(Value::as_str)
                    .unwrap_or(&target)
                    .to_owned()
            };
            (source, target)
        })
        .collect();
    result["id_mapping"] = json!(ids);
    if !input.preview
        && let Some(request) = &input.request_id
        && let Some(retry) = next
            .retries
            .iter_mut()
            .find(|retry| &retry.request_id == request)
    {
        retry.outcome.clone_from(&result);
    }
    Ok((next, result))
}

fn remove_existing(doc: &Document, source: &Document, same: bool, changes: &mut Vec<Change>) {
    for note in &doc.notes {
        if !same || source.note(&note.id).is_none() {
            changes.push(Change {
                op: "note_remove".into(),
                fields: json!({"id":note.id}),
                key: None,
            });
        }
    }
    for check in &doc.checks {
        if !same || source.check(&check.id).is_none() {
            changes.push(Change {
                op: "check_remove".into(),
                fields: json!({"id":check.id}),
                key: None,
            });
        }
    }
    let removed: Vec<_> = super::graph::ordered(doc)
        .into_iter()
        .filter(|id| !same || !source.steps.contains_key(id))
        .collect();
    if !removed.is_empty() {
        changes.push(Change {
            op: "step_remove".into(),
            fields: json!({"ids":removed}),
            key: None,
        });
    }
}

fn remap(value: &mut Value, mapping: &BTreeMap<String, String>) {
    match value {
        Value::String(text) => {
            if let Some(mapped) = mapping.get(text) {
                *text = mapped.clone();
            }
        }
        Value::Array(values) => {
            for value in values {
                remap(value, mapping);
            }
        }
        Value::Object(values) => {
            for (key, value) in values {
                if matches!(
                    key.as_str(),
                    "id" | "parent_id" | "step_id" | "depends_on" | "related"
                ) || value.is_object()
                {
                    remap(value, mapping);
                }
            }
        }
        _ => {}
    }
}
