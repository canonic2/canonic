//! Detect inherited template-generated callbacks and prepare exact reviewed edits.
//! No command is executed and no unrecognized handler is removed or adopted.
use super::{
    Action, Document, Environment, ReviewNote, Row, codec, files, observed,
    projection::{self, Desired, EntryKey},
    state::{self, Effect},
    written,
};
use crate::integrations::agent_config::layout::Scope;
use crate::integrations::agent_config::model::Connection;
use crate::integrations::agent_config::resolve::{Activation, Effective};
use crate::integrations::agent_config::{Error, Result};
use crate::integrations::agent_setup::document;
use crate::integrations::hosts::Format;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Consume only Hub's canonical single-quoted shell-word encoding.
fn word(input: &str) -> Option<(String, &str)> {
    let mut rest = input;
    let mut value = String::new();
    loop {
        rest = rest.strip_prefix('\'')?;
        let end = rest.find('\'')?;
        value.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        if let Some(next) = rest.strip_prefix("\\'") {
            value.push('\'');
            rest = next;
        } else {
            return Some((value, rest));
        }
    }
}

/// Only the command location and project placeholder may differ. Every literal
/// byte, including flags, agent, event and failure handling, must match.
fn matches(template: &str, candidate: &str, executable: &str) -> bool {
    if !template.contains("{command}") {
        return false;
    }
    let mut template = template;
    let mut candidate = candidate;
    let mut slots = BTreeMap::new();
    while let Some(start) = template.find('{') {
        let Some(rest) = candidate.strip_prefix(&template[..start]) else {
            return false;
        };
        template = &template[start..];
        let (slot, length) = if template.starts_with("{command}") {
            ("command", 9)
        } else if template.starts_with("{project}") {
            ("project", 9)
        } else {
            return false;
        };
        let Some((value, rest)) = word(rest) else {
            return false;
        };
        if slots
            .insert(slot, value.clone())
            .is_some_and(|previous| previous != value)
        {
            return false;
        }
        let path = Path::new(&value);
        if slot == "project" {
            if !path.is_absolute() {
                return false;
            }
        } else if value != executable
            && (!path.is_absolute() || path.file_name() != Path::new(executable).file_name())
        {
            return false;
        }
        candidate = rest;
        template = &template[length..];
    }
    candidate == template
}

fn inherited(effective: &Effective, desired: &Desired, group: &Value) -> Option<Value> {
    let [hooks, _] = desired.entry.key.as_slice() else {
        return None;
    };
    if hooks != "hooks" || !desired.entry.list {
        return None;
    }
    let expected: Value = serde_json::from_str(&desired.entry.alias).ok()?;
    let mut group_fields = group.clone();
    group_fields.as_object_mut()?.remove("hooks");
    let mut expected_fields = expected.clone();
    expected_fields.as_object_mut()?.remove("hooks");
    if group_fields != expected_fields || group == &expected {
        return None;
    }
    let mut expected_handler = expected["hooks"][0].clone();
    expected_handler.as_object_mut()?.remove("command");
    let server = effective.servers.get(&desired.server)?;
    let Connection::Stdio(stdio) = &server.connection else {
        return None;
    };
    let template = desired.hook_template.as_deref()?;
    let mut remaining = Vec::new();
    let mut found = false;
    for handler in group["hooks"].as_array()? {
        let mut fields = handler.clone();
        let command = fields.as_object_mut()?.remove("command");
        let recognized = fields == expected_handler
            && command
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|command| matches(template, command, &stdio.command));
        if recognized {
            found = true;
        } else {
            remaining.push(handler.clone());
        }
    }
    if !found {
        return None;
    }
    let mut after = group.clone();
    after["hooks"] = json!(remaining);
    Some(after)
}

fn groups(text: Option<&str>, event: &str) -> Result<Vec<Value>> {
    let Some(text) = text else {
        return Ok(Vec::new());
    };
    document::hook_group(text, event, &json!({}), false)
        .map_err(|error| codec(&error, "hook settings"))?;
    let document: Value = serde_json::from_str(text)
        .map_err(|_| Error::OwnershipConflict("Invalid hook settings".into()))?;
    Ok(document["hooks"][event]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

pub(crate) fn status(effective: &Effective, environment: &Environment) -> Result<Vec<Value>> {
    let root = &effective.snapshot.root;
    let mut texts = BTreeMap::new();
    let mut entries: BTreeMap<_, Vec<(Desired, Value)>> = BTreeMap::new();
    for server in effective
        .servers
        .values()
        .filter(|server| server.activation == Activation::Active)
    {
        for host in &server.agents.effective {
            for desired in projection::hook_entries(
                root,
                server,
                host,
                &environment.agent_homes,
                "inspection",
            )? {
                let [_, event] = desired.entry.key.as_slice() else {
                    continue;
                };
                let group = serde_json::from_str(&desired.entry.alias)
                    .expect("projection produces valid hook JSON");
                entries
                    .entry((
                        server.id.clone(),
                        host.clone(),
                        desired.entry.destination.clone(),
                        event.clone(),
                    ))
                    .or_default()
                    .push((desired, group));
            }
        }
    }
    let mut conflicts = Vec::new();
    for ((server, host, path, event), expected) in entries {
        if !texts.contains_key(&path) {
            texts.insert(path.clone(), files::read(&root.path.join(&path), false)?);
        }
        let count = groups(texts[&path].as_deref(), &event)?
            .iter()
            .filter(|group| {
                !expected.iter().any(|(_, current)| current == *group)
                    && expected
                        .iter()
                        .any(|(item, _)| inherited(effective, item, group).is_some())
            })
            .count();
        if count > 0 {
            let cli = format!(
                "hub setup{} --repair-hooks",
                if root.scope == Scope::User {
                    " --scope user"
                } else {
                    ""
                }
            );
            conflicts.push(json!({"server":server,"agent":host,"destination":path,"event":event,"conflicting_groups":count,
                "repair":{"cli":cli,"tool":"setup","arguments":{"repair_hooks":true,
                    "scope":if root.scope == Scope::User {"user"} else {"project"}}}}));
        }
    }
    Ok(conflicts)
}

pub(super) fn reconcile(
    effective: &Effective,
    desired: &BTreeMap<EntryKey, Desired>,
    documents: &mut BTreeMap<String, Document>,
    effects: &mut Vec<Effect>,
    rows: &mut Vec<Row>,
    repair: bool,
) -> Result<Vec<ReviewNote>> {
    let mut current_groups: BTreeMap<_, Vec<Value>> = BTreeMap::new();
    for item in desired
        .values()
        .filter(|item| item.entry.list && item.entry.key.first().is_some_and(|key| key == "hooks"))
    {
        current_groups
            .entry((&item.entry.destination, &item.entry.key))
            .or_default()
            .push(
                serde_json::from_str(&item.entry.alias)
                    .expect("projection produces valid hook JSON"),
            );
    }
    let mut notes = BTreeSet::new();
    let mut repaired = BTreeSet::new();
    for item in desired
        .values()
        .filter(|item| item.entry.list && item.entry.key.first().is_some_and(|key| key == "hooks"))
    {
        let event = &item.entry.key[1];
        let document = documents
            .get_mut(&item.entry.destination)
            .expect("desired destination captured");
        let mut after = Vec::new();
        for group in groups(document.after.as_deref(), event)? {
            // Another configured callback on this event is current, not inherited.
            let current =
                current_groups[&(&item.entry.destination, &item.entry.key)].contains(&group);
            let remaining = (!current)
                .then(|| inherited(effective, item, &group))
                .flatten();
            let Some(remaining) = remaining else {
                after.push(group);
                continue;
            };
            let route = if repair {
                "this review reconciles the recognized callbacks"
            } else {
                "review `hub setup --repair-hooks` (MCP: setup with repair_hooks: true) to reconcile them"
            };
            let message = format!(
                "{}: inherited hooks in {} ({event}); {route}. Unrelated handlers are preserved.",
                item.server, item.entry.destination
            );
            notes.insert((message, item.server.clone()));
            if !repair {
                after.push(group);
                continue;
            }
            repaired.insert((item.entry.destination.clone(), event.clone()));
            let remaining_handlers = remaining["hooks"].as_array().expect("validated hook list");
            rows.push(repair_row(item, &group, remaining_handlers));
            if !remaining_handlers.is_empty() {
                after.push(remaining);
            }
        }
        if repair && repaired.contains(&(item.entry.destination.clone(), event.clone())) {
            document.after = Some(written(
                document.after.as_deref().expect("inherited settings exist"),
                Format::Json,
                &["hooks".into()],
                event,
                false,
                Some(&json!(after)),
                &item.entry.destination,
            )?);
        }
    }
    record_repairs(documents, effects, repaired)?;
    Ok(notes
        .into_iter()
        .map(|(message, server)| ReviewNote::entries(message, [server]))
        .collect())
}

fn repair_row(item: &Desired, group: &Value, remaining: &[Value]) -> Row {
    let removed: Vec<_> = group["hooks"]
        .as_array()
        .expect("validated hook list")
        .iter()
        .filter(|handler| !remaining.contains(handler))
        .collect();
    Row {
        action: Action::Update,
        server: item.server.clone(),
        destination: item.entry.destination.clone(),
        alias: format!(
            "hook group {}",
            crate::interface::hash::digest(group.to_string().as_bytes())
        ),
        surfaces: item.surfaces.clone(),
        private: item.review.is_some(),
        connection_approval: false,
        entry: Some(json!({"removed_handlers":removed,"preserved_handlers":remaining.len()})),
    }
}

fn record_repairs(
    documents: &BTreeMap<String, Document>,
    effects: &mut Vec<Effect>,
    repaired: BTreeSet<(String, String)>,
) -> Result<()> {
    // Journal one exact event-array replacement, including ordinary publication
    // edits already prepared for this event. Recovery then preserves multiplicity
    // and order without overlapping per-group effects.
    for (destination, event) in repaired {
        let document = &documents[&destination];
        let key = vec!["hooks".to_owned()];
        effects.retain(|effect| {
            !(effect.destination == destination
                && effect.key == ["hooks", event.as_str()]
                && effect.list)
        });
        effects.push(Effect {
            owner_only: false,
            bundle_root: None,
            destination: destination.clone(),
            key: key.clone(),
            alias: event.clone(),
            list: false,
            format: Format::Json,
            retired_private: state::RetiredPrivate,
            before: observed(
                document.before.as_deref(),
                Format::Json,
                &key,
                &event,
                false,
                &destination,
            )?,
            desired: observed(
                document.after.as_deref(),
                Format::Json,
                &key,
                &event,
                false,
                &destination,
            )?,
            done: false,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inherited_template_matching_preserves_neighboring_commands_and_flags() {
        let template = "{command} hook --project {project} --agent codex || exit 2";
        assert!(matches(
            template,
            "'/opt/acme/shield' hook --project '/projects/old' --agent codex || exit 2",
            "shield"
        ));
        assert!(matches(
            template,
            "'shield' hook --project '/projects/o'\\''ld' --agent codex || exit 2",
            "shield"
        ));
        for command in [
            "'other' hook --project '/projects/old' --agent codex || exit 2",
            "'shield' hook --project '/projects/old' --agent claude || exit 2",
            "'shield' hook --project '/projects/old' --agent codex || exit 2; other",
            "'shield' hook --project 'relative' --agent codex || exit 2",
        ] {
            assert!(!matches(template, command, "shield"), "{command}");
        }
        let portable = "{command} check --agent codex";
        assert!(matches(
            portable,
            "'/opt/acme/acme-guard' check --agent codex",
            "acme-guard"
        ));
        for candidate in [
            "'/opt/acme/other' check --agent codex",
            "'/opt/acme/acme-guard' check --agent claude",
            "'/opt/acme/acme-guard' check --agent codex --project '/projects/old'",
        ] {
            assert!(!matches(portable, candidate, "acme-guard"));
        }
    }
}
