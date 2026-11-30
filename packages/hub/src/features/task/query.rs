//! Bounded task reads, portable summaries and actionable steps.

use super::{
    graph,
    model::{Check, CheckState, Document, Input, Scope, StepStatus},
    mutation::readiness,
};
use crate::features::pagination::{self, Arguments};
use crate::workspaces::{Error, Result};
use canonic_mcp_kit::page::{self, Builder, Casing, Limits, Position};
use serde_json::{Value, json};

/// The compact counts stored with each task pointer and shown in status.
pub(crate) fn summary(doc: &Document) -> Value {
    let leaves: Vec<_> = doc
        .steps
        .values()
        .filter(|s| graph::children(doc, Some(&s.id)).is_empty())
        .collect();
    json!({
        "work_status": doc.work_status,
        "priority": doc.priority,
        "revision": doc.revision,
        "done": leaves.iter().filter(|s| s.status == StepStatus::Done).count(),
        "total": leaves.len(),
        "cancelled": leaves.iter().filter(|s| s.status == StepStatus::Cancelled).count(),
        "parent_steps": doc.steps.len() - leaves.len(),
        "open_parent_steps": doc.steps.values().filter(|s| !s.status.terminal() && !graph::children(doc, Some(&s.id)).is_empty()).count(),
        "obstructed_steps": doc.steps.values().filter(|s| !s.status.terminal() && !graph::causes(doc, &s.id).is_empty()).count(),
        "pending_checks": doc.checks.iter().filter(|c| c.state == CheckState::Pending).count(),
        "pending_task_checks": doc.scoped_checks(&Scope::Task).filter(|c| c.state == CheckState::Pending).count(),
        "notes": doc.notes.len(),
        "messages": doc.messages.len(),
        "labels": doc.labels,
        "agents": doc.agents.len(),
        "agent_operations": doc.agent_operations.len(),
        "agent_pending": doc.agent_operations.values().filter(|op| op.sending || op.phase.active()).count(),
        "agent_unknown": doc.agent_operations.values().filter(|op| op.phase == crate::features::agents::model::Phase::OutcomeUnknown && op.acknowledged_unknown.is_none()).count(),
    })
}

fn step(doc: &Document, id: &str) -> Value {
    let record = &doc.steps[id];
    let mut value = json!(record);
    value["children"] = json!(graph::children(doc, Some(id)));
    value["checks"] = json!(
        doc.scoped_checks(&Scope::Step { step_id: id.into() })
            .collect::<Vec<_>>()
    );
    value["readiness"] = readiness(doc, id);
    for field in ["children", "checks"] {
        if let Some(items) = value[field].as_array_mut() {
            let total = items.len();
            items.truncate(16);
            value[format!("{field}_total")] = json!(total);
            value[format!("{field}_tool")] = json!("task_step_list");
        }
    }
    value["checks_tool"] = json!("task_show");
    value["checks_section"] = json!("checks");
    value
}

pub(crate) fn read(doc: &Document, name: &str, input: &Input) -> Result<Value> {
    if input.limit.is_some_and(|limit| !(1..=100).contains(&limit)) {
        return Err(Error::new("invalid_arguments", "limit must be 1–100"));
    }
    if name == "task_show"
        && matches!(input.section.as_str(), "" | "summary")
        && input.cursor.is_some()
    {
        return Err(page::Error::InvalidCursor.into());
    }
    let mut value = match name {
        "task_step_next" => return next_page(doc, input),
        "task_export" => return export(doc, input),
        "task_history" => {
            return page(
                doc,
                name,
                input,
                doc.history
                    .iter()
                    .map(|v| (format!("{:020}", v.revision), v)),
                |v| Ok(json!(v)),
            );
        }
        "task_step_list" => {
            return page(
                doc,
                name,
                input,
                doc.steps.keys().map(|id| (id.clone(), id)),
                |id| Ok(step(doc, id)),
            );
        }
        "task_show" => match input.section.as_str() {
            "summary" => compact_summary(doc),
            "" => {
                json!({"workspace_id":doc.workspace_id,"revision":doc.revision,"goal":doc.goal,"description":doc.description,"work_status":doc.work_status,"priority":doc.priority,"labels":doc.labels,"result":doc.result,"reason":doc.reason,"completed_at":doc.completed_at,"summary":summary(doc)})
            }
            "steps" => return read(doc, "task_step_list", input),
            "checks" => {
                return page(
                    doc,
                    name,
                    input,
                    ordered_records(doc.checks.iter().map(|v| (&v.id, v))),
                    |v| Ok(json!(v)),
                );
            }
            "notes" => {
                return page(doc, name, input, ordered_notes(doc), |v| Ok(json!(v)));
            }
            "messages" => {
                let rows = doc
                    .messages
                    .iter()
                    .rev()
                    .map(|v| (format!("{:020}{}", u64::MAX - v.revision, v.id), v));
                return page(doc, name, input, rows, |v| Ok(json!(v)));
            }
            _ => {
                return Err(Error::new(
                    "task_invalid",
                    "unknown task section; use summary, steps, checks, notes or messages",
                ));
            }
        },
        _ => {
            return Err(Error::new(
                "task_invalid",
                format!("unknown task query {name}"),
            ));
        }
    };
    crate::workspaces::pagination::preview(&mut value, "labels", "task_export");
    crate::workspaces::pagination::preview(&mut value["summary"], "labels", "task_export");
    if serde_json::to_vec(&value)?.len() > 256 * 1024 {
        return Err(Error::new(
            "task_capacity",
            "task response exceeds 256 KiB; request a paginated section",
        ));
    }
    Ok(value)
}

fn ordered_notes(doc: &Document) -> impl Iterator<Item = (String, &super::model::Note)> {
    let mut notes: Vec<_> = doc.notes.iter().collect();
    notes.sort_by_key(|note| {
        (
            std::cmp::Reverse(note.updated_revision),
            std::cmp::Reverse(note.created_at),
            &note.id,
        )
    });
    notes.into_iter().map(|note| {
        (
            format!(
                "{:020}{:020}{}",
                u64::MAX - note.updated_revision,
                u64::MAX - note.created_at,
                note.id
            ),
            note,
        )
    })
}

fn ordered_records<'a, T>(
    records: impl Iterator<Item = (&'a String, T)>,
) -> impl Iterator<Item = (String, T)> {
    let mut records: Vec<_> = records.collect();
    records.sort_by(|a, b| a.0.cmp(b.0));
    records.into_iter().map(|(id, record)| (id.clone(), record))
}

pub(super) fn arguments(input: &Input) -> Arguments {
    Arguments {
        cursor: input.cursor.clone(),
        limit: input.limit.map(|limit| limit as u64),
    }
}

fn page<T>(
    doc: &Document,
    name: &str,
    input: &Input,
    rows: impl Iterator<Item = (String, T)>,
    view: impl FnMut(T) -> Result<Value>,
) -> Result<Value> {
    let scope = pagination::scope(name, &(&doc.workspace_id, &input.section, &input.format))?;
    let arguments = arguments(input);
    let start = pagination::start(&scope, &arguments)?;
    if let Some(key) = start.as_deref() {
        let key = std::str::from_utf8(key).map_err(|_| page::Error::InvalidCursor)?;
        let valid = if name == "task_history" {
            key.len() == 20 && key.bytes().all(|byte| byte.is_ascii_digit())
        } else if name == "task_step_next" {
            matches!(key.as_bytes().first(), Some(b'0' | b'1'))
                && key.get(1..).is_some_and(crate::workspaces::model::valid_id)
        } else if input.section == "notes" {
            key.len() == 72
                && key
                    .get(..40)
                    .is_some_and(|prefix| prefix.bytes().all(|byte| byte.is_ascii_digit()))
                && key
                    .get(40..)
                    .is_some_and(crate::workspaces::model::valid_id)
        } else if input.section == "messages" {
            key.len() == 52
                && key
                    .get(..20)
                    .is_some_and(|prefix| prefix.bytes().all(|byte| byte.is_ascii_digit()))
                && key
                    .get(20..)
                    .is_some_and(crate::workspaces::model::valid_id)
        } else {
            crate::workspaces::model::valid_id(key)
        };
        if !valid {
            return Err(page::Error::InvalidCursor.into());
        }
    }
    let rows = rows
        .filter(|(key, _)| {
            start
                .as_ref()
                .is_none_or(|start| key.as_bytes() > start.as_slice())
        })
        .map(|(key, row)| (key.into_bytes(), row));
    let mut result = pagination::collect(&scope, &arguments, rows, view, "task_show")?;
    let collection = match (name, input.section.as_str()) {
        ("task_step_list", _) => "steps",
        ("task_history", _) => "history",
        ("task_export", _) => "export",
        (_, section) => section,
    };
    result["workspace_id"] = json!(doc.workspace_id);
    result["revision"] = json!(doc.revision);
    result["collection"] = json!(collection);
    result["total"] = json!(match collection {
        "steps" => doc.steps.len(),
        "checks" => doc.checks.len(),
        "notes" => doc.notes.len(),
        "messages" => doc.messages.len(),
        "history" => doc.history.len(),
        _ => 0,
    });
    result["earliest_history_revision"] = json!(doc.history.first().map(|h| h.revision));
    let objects = result
        .as_object_mut()
        .expect("page object")
        .remove("items")
        .expect("page items");
    result["objects"] = objects;
    Ok(result)
}

/// Unobstructed nonterminal leaf steps of an open task, in paging order: in
/// progress (key rank `0`), then to do (`1`), each by step ID. The key is the
/// rank followed by the step ID.
pub(crate) fn actionable(doc: &Document) -> Vec<(String, &super::model::Step)> {
    if doc.work_status.terminal() {
        return Vec::new();
    }
    let mut steps: Vec<_> = doc
        .steps
        .iter()
        .filter(|(id, step)| {
            !step.status.terminal()
                && graph::children(doc, Some(id)).is_empty()
                && graph::causes(doc, id).is_empty()
        })
        .map(|(id, step)| {
            let rank = if step.status == StepStatus::InProgress {
                '0'
            } else {
                '1'
            };
            (format!("{rank}{id}"), step)
        })
        .collect();
    steps.sort_by(|a, b| a.0.cmp(&b.0));
    steps
}

/// Actionable leaf steps, parent steps awaiting their own completion and
/// obstructed work. Actionable steps page in [`actionable`] order. A
/// recommendation, never a claim.
fn next_page(doc: &Document, input: &Input) -> Result<Value> {
    let mut result = next(doc, 16);
    for field in ["steps", "omitted_steps"] {
        result.as_object_mut().expect("next object").remove(field);
    }
    let rows = actionable(doc).into_iter();
    let page = page(doc, "task_step_next", input, rows, |candidate| {
        Ok(json!({"id":candidate.id,"title":candidate.title,"status":candidate.status}))
    })?;
    result["steps"] = page["objects"].clone();
    result["next_cursor"] = page["next_cursor"].clone();
    result["steps_tool"] = json!("task_step_next");
    result["parent_steps_tool"] = json!("task_step_list");
    result["obstructed_tool"] = json!("task_step_list");
    Ok(result)
}

fn next(doc: &Document, limit: usize) -> Value {
    let limit = limit.min(16);
    let ordered = graph::ordered(doc);
    let mut actionable = Vec::new();
    let mut parents = Vec::new();
    let mut obstructed = Vec::new();
    let mut omitted_obstructed = 0;
    let mut omitted_parents = 0;
    let mut steps_total = 0;
    if !doc.work_status.terminal() {
        for status in [StepStatus::InProgress, StepStatus::Todo] {
            for id in &ordered {
                let candidate = &doc.steps[id];
                if candidate.status != status {
                    continue;
                }
                let causes = graph::causes(doc, id);
                let children = graph::children(doc, Some(id));
                if !causes.is_empty() {
                    if obstructed.len() < limit {
                        obstructed.push(json!({"id":id,"title":candidate.title,"status":status,"causes":causes.iter().take(16).collect::<Vec<_>>(),"omitted_causes":causes.len().saturating_sub(16)}));
                    } else {
                        omitted_obstructed += 1;
                    }
                } else if children.is_empty() {
                    steps_total += 1;
                    if actionable.len() < limit {
                        actionable.push(json!({"id":id,"title":candidate.title,"status":status}));
                    }
                } else if children
                    .iter()
                    .all(|child| doc.steps[child].status.terminal())
                {
                    if parents.len() < limit {
                        parents.push(json!({"id":id,"title":candidate.title,"status":status,"pending_checks":doc.scoped_checks(&Scope::Step { step_id: id.clone() }).filter(|c| c.state == CheckState::Pending).count()}));
                    } else {
                        omitted_parents += 1;
                    }
                }
            }
        }
    }
    let parent_steps_total = parents.len() + omitted_parents;
    let obstructed_total = obstructed.len() + omitted_obstructed;
    let state = if doc.work_status.terminal() {
        "task_terminal"
    } else if doc.steps.is_empty() {
        "no_steps"
    } else if !actionable.is_empty() || !parents.is_empty() {
        "actionable"
    } else if !obstructed.is_empty() {
        "obstructed"
    } else {
        "all_terminal"
    };
    let mut value = json!({"workspace_id":doc.workspace_id,"revision":doc.revision,"state":state,"steps":actionable,"steps_total":steps_total,"steps_tool":"task_step_next","parent_steps":parents,"parent_steps_total":parent_steps_total,"parent_steps_tool":"task_step_list","obstructed":obstructed,"obstructed_total":obstructed_total,"obstructed_tool":"task_step_list","done_with_open_prerequisites":super::validation::done_with_open_prerequisites(doc),"summary":summary(doc)});
    crate::workspaces::pagination::preview(
        &mut value,
        "done_with_open_prerequisites",
        "task_step_list",
    );
    crate::workspaces::pagination::preview(&mut value["summary"], "labels", "task_export");
    value
}

fn compact_summary(doc: &Document) -> Value {
    let pending: Vec<&Check> = doc
        .checks
        .iter()
        .filter(|c| c.state == CheckState::Pending)
        .collect();
    let mut value = json!({
        "workspace_id": doc.workspace_id,
        "revision": doc.revision,
        "goal": doc.goal,
        "description": doc.description,
        "work_status": doc.work_status,
        "priority": doc.priority,
        "labels": doc.labels,
        "summary": summary(doc),
        "next": next(doc, 5),
        "pending_checks": pending.iter().take(5).collect::<Vec<_>>(),
        "omitted_pending_checks": pending.len().saturating_sub(5),
        "notes": doc.newest_notes().take(3).collect::<Vec<_>>(),
        "omitted_notes": doc.notes.len().saturating_sub(3),
        "messages": doc.messages.iter().rev().take(3).collect::<Vec<_>>(),
        "omissions": [],
    });
    value["workflow_bindings"] = json!(doc.workflow_bindings.values().take(16).collect::<Vec<_>>());
    for (field, total, tool) in [
        ("pending_checks", pending.len(), "task_show"),
        ("notes", doc.notes.len(), "task_show"),
        ("messages", doc.messages.len(), "task_show"),
        (
            "workflow_bindings",
            doc.workflow_bindings.len(),
            "plugin_binding_list",
        ),
    ] {
        if let Some(items) = value[field].as_array_mut() {
            items.truncate(16);
        }
        value[format!("{field}_total")] = json!(total);
        value[format!("{field}_tool")] = json!(tool);
    }
    for field in [
        "description",
        "workflow_bindings",
        "pending_checks",
        "next",
        "notes",
        "messages",
    ] {
        if serde_json::to_vec(&value).is_ok_and(|bytes| bytes.len() <= 16384) {
            break;
        }
        value.as_object_mut().expect("summary object").remove(field);
        value["omissions"]
            .as_array_mut()
            .expect("omission list")
            .push(json!(field));
    }
    value
}

fn export(doc: &Document, input: &Input) -> Result<Value> {
    let text = exchange(doc, &input.format)?;
    let query = page::digest(&serde_json::to_vec(&(&doc.workspace_id, &input.format))?);
    let scope = page::Scope::offset("task_export", query, page::digest(text.as_bytes()));
    let arguments = arguments(input);
    let request = page::Request::from_cli(
        arguments.cursor.as_deref(),
        arguments.limit,
        Limits::STANDARD,
    )?;
    let mut start = match arguments
        .cursor
        .as_deref()
        .map(|cursor| scope.decode(cursor))
        .transpose()?
    {
        Some(Position::Offset(offset)) => {
            usize::try_from(offset).map_err(|_| page::Error::InvalidCursor)?
        }
        None => 0,
        _ => return Err(page::Error::InvalidCursor.into()),
    };
    if start > text.len() || !text.is_char_boundary(start) {
        return Err(page::Error::InvalidCursor.into());
    }
    let mut builder = Builder::new(
        &scope,
        request.limit,
        Limits::STANDARD,
        1024 * 1024,
        "task_export",
    )?;
    while start < text.len() && !builder.is_full() {
        let mut end = (start + 60000).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if !builder.push(json!(&text[start..end]), &Position::Offset(end as u64))? {
            break;
        }
        start = end;
    }
    let mut result = builder.finish(start < text.len()).render(Casing::Snake);
    result["workspace_id"] = json!(doc.workspace_id);
    result["revision"] = json!(doc.revision);
    result["collection"] = json!("export");
    let objects = result
        .as_object_mut()
        .expect("page object")
        .remove("items")
        .expect("page items");
    result["objects"] = objects;
    Ok(result)
}

pub(crate) fn exchange(doc: &Document, format: &str) -> Result<String> {
    if format == "markdown" {
        return Ok(markdown(doc));
    }
    if format != "json" && !format.is_empty() {
        return Err(Error::new(
            "task_invalid",
            "export format must be json or markdown",
        ));
    }
    let mut value = json!(doc);
    for field in [
        "history",
        "messages",
        "retries",
        "expired_requests",
        "agents",
        "agent_operations",
        "agent_expired",
        "workflow_bindings",
        "workflow_operations",
        "workflow_expired",
    ] {
        value.as_object_mut().expect("document").remove(field);
    }
    Ok(serde_json::to_string_pretty(&value)?)
}

#[expect(
    clippy::format_push_string,
    reason = "Bounded Markdown fragments favor readable explicit appends; the complete task is capped at 512 KiB"
)]
fn checks_markdown(text: &mut String, indent: &str, checks: impl Iterator<Item = Check>) {
    for check in checks {
        text.push_str(&format!(
            "{indent}- Check ({}): {} ({})\n",
            status(&check.state),
            check.text,
            check.id
        ));
        for line in [&check.result, &check.reason]
            .into_iter()
            .filter(|s| !s.is_empty())
        {
            text.push_str(&format!("{indent}  {line}\n"));
        }
        for evidence in &check.evidence {
            let reference = [
                &evidence.url,
                &evidence.path,
                &evidence.execution_id,
                &evidence.operation_id,
            ]
            .into_iter()
            .flatten()
            .next()
            .map_or(String::new(), |r| format!(" [{r}]"));
            text.push_str(&format!(
                "{indent}  Evidence: {}{reference}\n",
                evidence.summary
            ));
        }
    }
}

#[expect(
    clippy::format_push_string,
    reason = "Bounded Markdown fragments favor readable explicit appends; the complete task is capped at 512 KiB"
)]
fn markdown(doc: &Document) -> String {
    let mut text = format!(
        "# Workspace {}\n\nRevision: {}\nWork status: {}\nPriority: {}\nLabels: {}\n\n",
        doc.workspace_id,
        doc.revision,
        status(&doc.work_status),
        status(&doc.priority),
        doc.labels.join(", "),
    );
    if let Some(goal) = &doc.goal {
        text.push_str(&format!("## Goal\n\n{goal}\n\n"));
    }
    if !doc.description.is_empty() {
        text.push_str(&format!("## Description\n\n{}\n\n", doc.description));
    }
    if !doc.result.is_empty() {
        text.push_str(&format!("Result: {}\n\n", doc.result));
    }
    if doc.scoped_checks(&Scope::Task).next().is_some() {
        text.push_str("## Checks\n\n");
        checks_markdown(&mut text, "", doc.scoped_checks(&Scope::Task).cloned());
        text.push('\n');
    }
    if !doc.steps.is_empty() {
        text.push_str("## Steps\n\n");
    }
    for id in graph::ordered(doc) {
        let candidate = &doc.steps[&id];
        let indent = "  ".repeat(graph::ancestors(doc, &id).len());
        text.push_str(&format!(
            "{indent}- [{}] {} ({}; {})\n",
            if candidate.status == StepStatus::Done {
                "x"
            } else {
                " "
            },
            candidate.title,
            status(&candidate.status),
            id
        ));
        if !candidate.depends_on.is_empty() {
            text.push_str(&format!(
                "{indent}  After: {}\n",
                candidate.depends_on.join(", ")
            ));
        }
        for line in [&candidate.description, &candidate.result, &candidate.reason]
            .into_iter()
            .filter(|s| !s.is_empty())
        {
            text.push_str(&format!("{indent}  {line}\n"));
        }
        checks_markdown(
            &mut text,
            &format!("{indent}  "),
            doc.scoped_checks(&Scope::Step {
                step_id: id.clone(),
            })
            .cloned(),
        );
    }
    if !doc.notes.is_empty() {
        text.push_str("\n## Notes\n");
    }
    for note in doc.newest_notes() {
        text.push_str(&format!("\n{} ({})\n", note.text, note.id));
    }
    text
}

/// The snake-case wire name of a task enum value.
fn status(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}
