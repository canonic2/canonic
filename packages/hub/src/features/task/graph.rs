//! Step ordering, inherited prerequisites and deterministic graph validation.

use super::model::{Document, StepStatus};
use crate::workspaces::{Error, Result};
use serde::Serialize;
use std::collections::BTreeSet;

/// One unmet prerequisite and the step whose edge it comes from: the step
/// itself, or an ancestor whose prerequisite gates its whole group.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Cause {
    pub(crate) kind: &'static str,
    pub(crate) id: String,
    pub(crate) origin: String,
}

pub(crate) fn ancestors(doc: &Document, id: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = doc.steps.get(id).and_then(|step| step.parent_id.clone());
    while let Some(parent) = current {
        if result.contains(&parent) {
            break;
        }
        result.push(parent.clone());
        current = doc
            .steps
            .get(&parent)
            .and_then(|step| step.parent_id.clone());
    }
    result
}

pub(crate) fn children(doc: &Document, parent: Option<&str>) -> Vec<String> {
    doc.order
        .iter()
        .filter(|id| {
            doc.steps
                .get(*id)
                .is_some_and(|step| step.parent_id.as_deref() == parent)
        })
        .cloned()
        .collect()
}

pub(crate) fn ordered(doc: &Document) -> Vec<String> {
    fn visit(doc: &Document, parent: Option<&str>, result: &mut Vec<String>) {
        for id in children(doc, parent) {
            result.push(id.clone());
            visit(doc, Some(&id), result);
        }
    }
    let mut result = Vec::new();
    visit(doc, None, &mut result);
    result
}

/// Direct and inherited prerequisite IDs.
pub(crate) fn prerequisites(doc: &Document, id: &str) -> BTreeSet<String> {
    std::iter::once(id.to_owned())
        .chain(ancestors(doc, id))
        .filter_map(|id| doc.steps.get(&id))
        .flat_map(|step| step.depends_on.iter().cloned())
        .collect()
}

/// Prerequisites, direct or inherited, that are not done.
pub(crate) fn causes(doc: &Document, id: &str) -> Vec<Cause> {
    let mut result = Vec::new();
    for origin in std::iter::once(id.to_owned()).chain(ancestors(doc, id)) {
        for dependency in doc
            .steps
            .get(&origin)
            .into_iter()
            .flat_map(|step| &step.depends_on)
        {
            if doc
                .steps
                .get(dependency)
                .is_some_and(|step| step.status != StepStatus::Done)
                && !result.iter().any(|cause: &Cause| &cause.id == dependency)
            {
                result.push(Cause {
                    kind: "prerequisite",
                    id: dependency.clone(),
                    origin: origin.clone(),
                });
            }
        }
    }
    result
}

pub(crate) fn validate(doc: &Document) -> Result<()> {
    let order: BTreeSet<_> = doc.order.iter().collect();
    if order.len() != doc.steps.len()
        || order.len() != doc.order.len()
        || doc.steps.keys().any(|id| !order.contains(id))
    {
        return Err(Error::new(
            "task_invalid",
            "step order must contain each step exactly once",
        ));
    }
    for (id, step) in &doc.steps {
        if step
            .parent_id
            .as_ref()
            .is_some_and(|p| !doc.steps.contains_key(p))
            || ancestors(doc, id).len() >= 8
        {
            return Err(Error::new(
                "task_invalid",
                format!("step {id} has a missing parent or excessive nesting"),
            ));
        }
        let deps = prerequisites(doc, id);
        if deps.contains(id) || deps.iter().any(|dep| !doc.steps.contains_key(dep)) {
            return Err(Error::new(
                "task_invalid",
                format!("step {id} has a missing or self prerequisite"),
            ));
        }
    }
    let mut complete = BTreeSet::new();
    for id in doc.steps.keys() {
        visit(doc, id, &mut BTreeSet::new(), &mut complete)?;
    }
    if ordered(doc).len() != doc.steps.len() {
        return Err(Error::new("task_invalid", "step nesting contains a cycle"));
    }
    Ok(())
}

fn visit(
    doc: &Document,
    id: &str,
    visiting: &mut BTreeSet<String>,
    complete: &mut BTreeSet<String>,
) -> Result<()> {
    if complete.contains(id) {
        return Ok(());
    }
    if !visiting.insert(id.into()) {
        return Err(Error::new(
            "task_invalid",
            format!("completion cycle includes step {id}"),
        ));
    }
    let mut deps = prerequisites(doc, id);
    deps.extend(children(doc, Some(id)));
    for dep in deps {
        visit(doc, &dep, visiting, complete)?;
    }
    visiting.remove(id);
    complete.insert(id.into());
    Ok(())
}
