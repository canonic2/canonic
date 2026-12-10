//! Merge exact Claude MCP permission entries by occurrence ownership.
use crate::{policy::Decision, review::Error};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) type Rules = BTreeMap<String, Decision>;

pub(crate) struct Update {
    pub(crate) source: Option<String>,
    pub(crate) owned: Rules,
    pub(crate) added: BTreeSet<String>,
}

/// Whether every entry in `owned` is still in its decision's list in the
/// settings `source`. A missing entry is the user's edit, which unreviewed
/// maintenance must not undo.
pub(crate) fn holds(source: Option<&str>, owned: &Rules) -> Result<bool, Error> {
    let settings = super::super::setup::parse(source)?;
    Ok(owned.iter().all(|(rule, decision)| {
        let key = match decision {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Deny => "deny",
        };
        settings["permissions"][key]
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == rule))
    }))
}

pub(crate) fn merge(
    source: Option<&str>,
    previous: &Rules,
    selected: &Rules,
) -> Result<Update, Error> {
    let mut settings = super::super::setup::parse(source)?;
    let settings_object = settings
        .as_object_mut()
        .ok_or(Error::Invalid("Claude settings must be an object"))?;
    let before = settings_object.get("permissions").cloned();
    let mut owned = Rules::new();
    let mut added = BTreeSet::new();
    if !selected.is_empty() {
        settings_object
            .entry("permissions")
            .or_insert_with(|| json!({}));
    }
    if let Some(permissions) = settings_object.get_mut("permissions") {
        let permissions = permissions
            .as_object_mut()
            .ok_or(Error::Invalid("Claude permissions must be an object"))?;
        for (key, decision) in [
            ("allow", Decision::Allow),
            ("ask", Decision::Ask),
            ("deny", Decision::Deny),
        ] {
            let additions = selected.iter().filter(|(_, value)| **value == decision);
            if selected.values().any(|value| *value == decision) {
                permissions.entry(key).or_insert_with(|| json!([]));
            } else if !previous.values().any(|value| *value == decision) {
                continue;
            }
            let Some(list) = permissions.get_mut(key) else {
                continue;
            };
            let list = list
                .as_array_mut()
                .filter(|rows| rows.iter().all(Value::is_string))
                .ok_or(Error::Invalid(
                    "Claude permission lists must contain strings",
                ))?;
            for (rule, prior) in previous {
                if *prior == decision
                    && selected.get(rule) != Some(prior)
                    && let Some(index) = list.iter().rposition(|item| item == rule)
                {
                    list.remove(index);
                }
            }
            for (rule, _) in additions {
                if !list.iter().any(|item| item == rule) {
                    list.push(json!(rule));
                    added.insert(rule.clone());
                } else if previous.get(rule) != Some(&decision) {
                    // An entry already in the file belongs to its existing owner.
                    continue;
                }
                owned.insert(rule.clone(), decision);
            }
        }
    }
    let after = if before.as_ref() == settings_object.get("permissions") {
        source.map(str::to_owned)
    } else {
        let text = serde_json::to_string_pretty(&settings)
            .map_err(|_| Error::Invalid("Claude MCP permissions encoding"))?;
        Some(format!("{text}\n"))
    };
    Ok(Update {
        source: after,
        owned,
        added,
    })
}
