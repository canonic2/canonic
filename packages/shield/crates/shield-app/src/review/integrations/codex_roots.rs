//! Project effective write grants without taking ownership of host settings.
use super::{Error, Plan, Registration, codex_permissions::CONFIG, files};
use crate::configuration::{AccessPaths, Evaluator};
use std::{collections::BTreeSet, path::Path};
use toml_edit::{Array, DocumentMut, Item, Table, value};

type Roots = BTreeSet<String>;
const TABLE: &str = "sandbox_workspace_write";
const ROOTS: &str = "writable_roots";

pub(super) fn owned(registration: Option<&Registration>) -> Result<Roots, Error> {
    let roots = registration.map_or_else(Roots::new, |r| r.codex_write_roots.clone());
    for root in &roots {
        AccessPaths::validate_root(root)?;
    }
    if roots.len() > 64 {
        return Err(Error::Invalid("invalid Codex write root ownership"));
    }
    Ok(roots)
}

pub(super) fn selected(
    root: &Path,
    desired: Option<&Registration>,
    evaluator: &Evaluator,
) -> Result<Roots, Error> {
    if !crate::review::settings::read(root)?
        .unwrap_or_default()
        .values()
        .enabled()
    {
        return Ok(Roots::new());
    }
    for_enabled(root, desired, evaluator)
}

pub(in crate::review) fn for_enabled(
    root: &Path,
    desired: Option<&Registration>,
    evaluator: &Evaluator,
) -> Result<Roots, Error> {
    if !desired.is_some_and(|r| r.native_covers("codex")) {
        return Ok(Roots::new());
    }
    evaluator
        .effective()
        .access_paths()
        .write_roots()
        .iter()
        .map(|path| {
            // Policy permits only absolute grants and `.` (the project root).
            let path = crate::location::lexical_path(&root.join(path));
            let path = path
                .to_str()
                .ok_or(Error::Invalid("Codex write root is not UTF-8"))?;
            AccessPaths::validate_root(path)?;
            Ok(path.to_owned())
        })
        .collect()
}

fn document(source: Option<&str>) -> Result<DocumentMut, Error> {
    source
        .unwrap_or_default()
        .parse()
        .map_err(|_| Error::Invalid("invalid Codex TOML"))
}

fn list(document: &DocumentMut) -> Result<Option<&Array>, Error> {
    let Some(table) = document.get(TABLE) else {
        return Ok(None);
    };
    let table = table.as_table_like().ok_or(Error::Invalid(
        "Codex sandbox_workspace_write must be a table",
    ))?;
    table
        .get(ROOTS)
        .map(|item| {
            item.as_array()
                .filter(|a| a.iter().all(|v| v.as_str().is_some()))
                .ok_or(Error::Invalid(
                    "Codex writable_roots must be a string array",
                ))
        })
        .transpose()
}

/// Remove one proven occurrence, preserving duplicates another writer added.
fn merge(
    source: Option<&str>,
    previous: &Roots,
    selected: &Roots,
) -> Result<(Option<String>, Roots), Error> {
    let mut doc = document(source)?;
    list(&doc)?;
    let mut owned = Roots::new();
    let mut changed = false;
    if !selected.is_empty() {
        if doc.get(TABLE).is_none() {
            doc[TABLE] = Item::Table(Table::new());
        }
        if doc[TABLE].get(ROOTS).is_none() {
            doc[TABLE]
                .as_table_like_mut()
                .expect("validated sandbox table")
                .insert(ROOTS, value(Array::new()));
        }
    }
    if let Some(array) = doc
        .get_mut(TABLE)
        .and_then(Item::as_table_like_mut)
        .and_then(|table| table.get_mut(ROOTS))
        .and_then(Item::as_array_mut)
    {
        for root in previous.difference(selected) {
            if let Some(index) = (0..array.len())
                .rev()
                .find(|&i| array.get(i).and_then(|v| v.as_str()) == Some(root))
            {
                array.remove(index);
                changed = true;
            }
        }
        for root in selected {
            if !array.iter().any(|v| v.as_str() == Some(root)) {
                array.push(root.as_str());
                changed = true;
                owned.insert(root.clone());
            } else if previous.contains(root) {
                owned.insert(root.clone());
            }
        }
    }
    Ok((
        if changed {
            Some(doc.to_string())
        } else {
            source.map(str::to_owned)
        },
        owned,
    ))
}

pub(in crate::review) fn prepare(
    root: &Path,
    changes: &mut Vec<files::Change>,
    previous: Option<&Registration>,
    desired: Option<&mut Registration>,
    selected: &Roots,
) -> Result<(), Error> {
    let previous = owned(previous)?;
    if previous.is_empty() && selected.is_empty() {
        return Ok(());
    }
    let mut ownership = Roots::new();
    files::edit_optional(root, changes, CONFIG, |source| {
        let (source, roots) = merge(source, &previous, selected)?;
        ownership = roots;
        Ok(source)
    })?;
    if let Some(desired) = desired {
        desired.codex_write_roots = ownership;
    }
    Ok(())
}

pub(super) fn holds(source: Option<&str>, owned: &Roots) -> Result<bool, Error> {
    let doc = document(source)?;
    let array = list(&doc)?;
    Ok(owned
        .iter()
        .all(|root| array.is_some_and(|a| a.iter().any(|v| v.as_str() == Some(root)))))
}

pub(super) fn publishes(plan: &Plan) -> bool {
    owned(plan.previous.as_ref()).ok() != owned(plan.desired.as_ref()).ok()
}

pub(super) fn unproven(plan: &Plan) -> Result<Roots, Error> {
    Ok(owned(plan.desired.as_ref())?
        .difference(&owned(plan.previous.as_ref())?)
        .cloned()
        .collect())
}

pub(super) fn validate_publication(
    plan: &Plan,
    current: Option<&str>,
    finished: bool,
) -> Result<(), Error> {
    let previous = owned(plan.previous.as_ref())?;
    let desired = owned(plan.desired.as_ref())?;
    let doc = document(current)?;
    let array = list(&doc)?;
    // A started marker proves intent, never a write. Only this invocation's
    // post-write check may accept newly present roots before receipt commit.
    for root in desired.difference(&previous) {
        let present = array.is_some_and(|a| a.iter().any(|v| v.as_str() == Some(root)));
        if present != finished {
            return Err(Error::Invalid(
                "Codex write root ownership is ambiguous. Review or cancel the pending setup",
            ));
        }
    }
    if finished && !holds(current, &desired)? {
        return Err(Error::Invalid(
            "Codex write roots changed during publication",
        ));
    }
    Ok(())
}

/// Reconcile other Codex settings independently of the atomic roots array.
/// Pending additions are unproven, even if the current value matches the plan.
pub(super) fn recover(
    plan: &Plan,
    file: &files::Change,
    current: Option<&str>,
    review: bool,
) -> Result<(Option<String>, Roots, bool), Error> {
    fn stripped(source: Option<&str>) -> Result<Option<String>, Error> {
        let mut doc = document(source)?;
        list(&doc)?;
        if let Some(table) = doc.get_mut(TABLE).and_then(Item::as_table_like_mut) {
            table.remove(ROOTS);
        }
        Ok(source.map(|_| doc.to_string()))
    }
    let previous = owned(plan.previous.as_ref())?;
    let desired = owned(plan.desired.as_ref())?;
    let current_doc = document(current)?;
    let current_array = list(&current_doc)?;
    let selected = if review {
        desired
    } else {
        previous
            .intersection(&desired)
            .filter(|root| {
                current_array.is_some_and(|a| a.iter().any(|v| v.as_str() == Some(root.as_str())))
            })
            .cloned()
            .collect()
    };
    let (roots_source, ownership) = merge(current, &previous, &selected)?;
    let before = stripped(file.before.as_deref())?;
    let after = stripped(file.after.as_deref())?;
    let current_settings = stripped(current)?;
    let (settings, conflict) = super::reconcile::resolve(
        CONFIG,
        if review {
            before.as_deref()
        } else {
            after.as_deref()
        },
        if review {
            after.as_deref()
        } else {
            before.as_deref()
        },
        current_settings.as_deref(),
        if review {
            super::reconcile::Conflict::ReplaceOwned
        } else {
            super::reconcile::Conflict::KeepCurrent
        },
    )?;
    let roots_doc = document(roots_source.as_deref())?;
    let mut doc = document(settings.as_deref())?;
    if let Some(array) = list(&roots_doc)? {
        if doc.get(TABLE).is_none() {
            doc[TABLE] = Item::Table(Table::new());
        }
        doc[TABLE]
            .as_table_like_mut()
            .ok_or(Error::Invalid(
                "Codex sandbox_workspace_write must be a table",
            ))?
            .insert(ROOTS, value(array.clone()));
    }
    Ok((
        if settings.is_some() || roots_source.is_some() {
            Some(doc.to_string())
        } else {
            None
        },
        ownership,
        conflict,
    ))
}

#[cfg(test)]
mod tests;
