//! Returns a short task review and reads individual items from the same proposal.

use super::{
    model::{Document, Input},
    mutation::previous_records,
    records, summary,
};
use crate::features::pagination::text_chunk;
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) const SAMPLE: usize = 8;

pub(super) fn report(
    before: &Document,
    after: &Document,
    input: &Input,
    digest: &str,
    ids: &[String],
    keys: &BTreeMap<String, String>,
    readiness_changes: usize,
) -> Result<Value> {
    let mut added = 0;
    let mut changed = 0;
    let mut removed = 0;
    let mut changed_ids = Vec::new();
    let mut removed_ids = Vec::new();
    for id in ids {
        if !records::exists(before, id) {
            added += 1;
        } else if records::exists(after, id) {
            changed += 1;
            if changed_ids.len() < SAMPLE {
                changed_ids.push(id);
            }
        } else {
            removed += 1;
            if removed_ids.len() < SAMPLE {
                removed_ids.push(id);
            }
        }
    }
    let proposed: Vec<_> = input
        .changes
        .iter()
        .take(SAMPLE)
        .enumerate()
        .map(|(index, change)| json!({"index":index,"op":change.op,"key":change.key}))
        .collect();
    let mut result = json!({
        "workspace_id": before.workspace_id, "previous_revision": before.revision,
        "revision": after.revision, "changed": before.revision != after.revision,
        "preview": true, "preview_digest": digest, "summary": summary(after),
        "preview_summary": {"added":added,"changed":changed,"removed":removed,
            "proposed":input.changes.len(),"readiness_changes":readiness_changes},
        "changed_ids":changed_ids,"removed_ids":removed_ids,"changes":proposed,
        "changed_ids_total":changed,"removed_ids_total":removed,
        "created_ids":keys.keys().take(SAMPLE).map(|key| (key, format!("@{key}"))).collect::<BTreeMap<_,_>>(),
        "created_ids_total":keys.len(),
        "inspection": "Repeat the preview with inspect set to change:INDEX (zero-based) or record:ID and the same revision and digest."
    });
    if let Some(selector) = &input.inspect {
        result["item"] = inspect(before, input, ids, selector)?;
    } else if input.offset.is_some() {
        return Err(Error::new("invalid_arguments", "offset requires inspect"));
    }
    Ok(result)
}

fn inspect(before: &Document, input: &Input, ids: &[String], selector: &str) -> Result<Value> {
    let (kind, target) = selector.split_once(':').unwrap_or_default();
    let value = match kind {
        "change" => target
            .parse::<usize>()
            .ok()
            .and_then(|index| input.changes.get(index))
            .map(|change| json!(change)),
        "record" if ids.iter().any(|id| id == target) => {
            previous_records(before, &[target.to_owned()]).remove(target)
        }
        _ => None,
    }
    .ok_or_else(|| {
        Error::new(
            "task_preview_item",
            "inspect must name an existing proposed change index or an affected prior record",
        )
    })?;
    let serialized = serde_json::to_string(&value)?;
    let offset = input.offset.unwrap_or(0);
    let (text, next_offset) = text_chunk(&serialized, offset)?;
    if offset == 0 && next_offset.is_none() {
        return Ok(json!({"selector":selector,"value":value,"next_offset":null}));
    }
    Ok(json!({"selector":selector,"format":"json","text":text,
        "offset":offset,"next_offset":next_offset}))
}
