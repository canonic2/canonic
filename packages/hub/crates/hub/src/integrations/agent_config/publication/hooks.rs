//! Detect inherited template-generated callbacks and prepare exact reviewed edits.
//! No command is executed and no unrecognized handler is removed or adopted.
use super::{
    Action, Document, Environment, Operation, ReviewNote, Root, Row, codec, empty_document, files,
    inherited_text, observed,
    projection::{self, Desired, EntryKey},
    state::{self, Effect, Receipts},
    written,
};
use crate::integrations::agent_config::layout::Scope;
use crate::integrations::agent_config::model::Connection;
use crate::integrations::agent_config::resolve::{Activation, Effective};
use crate::integrations::agent_config::{Error, Result};
use crate::integrations::agent_setup::document;
use crate::integrations::hosts::Format;
use crate::integrations::mcp_project;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

// These event names distinguish Copilot's flat lists in both live entries and
// journaled effects, including an event-array replacement from hook repair.
pub(super) fn is_copilot_event(key: &[String], alias: &str, list: bool) -> bool {
    let event = match key {
        [hooks, event] if hooks == "hooks" && list => event,
        [hooks] if hooks == "hooks" && !list => alias,
        _ => return false,
    };
    matches!(event, "preToolUse" | "postToolUse" | "postToolUseFailure")
}

fn copilot_envelope(text: &str, path: &str) -> Result<Value> {
    let invalid = || Error::OwnershipConflict(format!("{path}: invalid Copilot CLI hook settings"));
    let config =
        canonic_mcp_kit::json::parse(text.as_bytes(), text.len()).map_err(|_| invalid())?;
    if !config.is_object() {
        return Err(invalid());
    }
    if config
        .get("version")
        .is_some_and(|version| version.as_u64() != Some(1))
    {
        return Err(Error::OwnershipConflict(format!(
            "{path}: Copilot CLI hooks require version 1"
        )));
    }
    if config.get("hooks").is_some_and(|hooks| {
        hooks
            .as_object()
            .is_none_or(|events| events.values().any(|event| !event.is_array()))
    }) {
        return Err(invalid());
    }
    Ok(config)
}

pub(super) fn has_copilot_version(text: &str, path: &str) -> Result<bool> {
    Ok(copilot_envelope(text, path)?.get("version").is_some())
}

pub(super) fn copilot_version(text: &str, path: &str) -> Result<String> {
    if has_copilot_version(text, path)? {
        return Ok(text.to_owned());
    }
    document::edit_path(text, Format::Json, &[], "version", Some(&json!(1)))
        .map(|(_, after)| after)
        .map_err(|error| codec(&error, path))
}

const CLAUDE_SETTINGS: [&str; 2] = [".claude/settings.json", projection::CLAUDE_PROJECT_SETTINGS];
const COPILOT_SETTINGS: &str = ".github/hooks";
const MAX_COPILOT_FILES: usize = 128;

fn targets_hook(key: &[String], surfaces: &[String], host: &str) -> bool {
    key.first().is_some_and(|key| key == "hooks") && surfaces.iter().any(|surface| surface == host)
}

pub(super) fn received_hooks(receipts: &Receipts, host: &str) -> bool {
    receipts
        .entries
        .values()
        .any(|entry| targets_hook(&entry.key, &entry.surfaces, host))
}

fn coexistence_error() -> Error {
    Error::OwnershipConflict(
        "Copilot CLI imports repository Claude Code hooks. Withdraw the competing hooks in the same plan, or use separate checkouts".into()
    )
}

fn active_events(hooks: &Value) -> bool {
    hooks.as_object().is_none_or(|events| {
        events
            .values()
            .any(|event| event.as_array().is_none_or(|groups| !groups.is_empty()))
    })
}

fn checked(root: &Root, relative: &str) -> Result<PathBuf> {
    mcp_project::checked(&root.path, Path::new(relative)).map_err(Error::Other)
}

fn copilot_files(root: &Root) -> Result<BTreeSet<String>> {
    let entries = match std::fs::read_dir(checked(root, COPILOT_SETTINGS)?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error.into()),
    };
    let mut paths = BTreeSet::new();
    for entry in entries {
        let name = entry?.file_name();
        if Path::new(&name)
            .extension()
            .is_some_and(|ext| ext == "json")
        {
            if paths.len() == MAX_COPILOT_FILES {
                return Err(Error::OwnershipConflict(format!(
                    "{COPILOT_SETTINGS} contains more than {MAX_COPILOT_FILES} Copilot CLI hook files"
                )));
            }
            let name = name.to_str().ok_or_else(|| {
                Error::OwnershipConflict(format!(
                    "{COPILOT_SETTINGS} contains a non-UTF-8 hook filename"
                ))
            })?;
            let relative = format!("{COPILOT_SETTINGS}/{name}");
            checked(root, &relative)?;
            paths.insert(relative);
        }
    }
    Ok(paths)
}

fn check_project(
    root: &Root,
    mut claude: bool,
    mut copilot: bool,
    mut read: impl FnMut(&str) -> Result<Option<String>>,
) -> Result<bool> {
    for relative in CLAUDE_SETTINGS {
        if let Some(text) = read(relative)? {
            let (hooks, _) = document::edit_path(&text, Format::Json, &[], "hooks", None)
                .map_err(|error| codec(&error, relative))?;
            claude |= hooks.as_ref().is_some_and(active_events);
        }
    }
    if claude && copilot {
        return Err(coexistence_error());
    }
    if claude || copilot {
        for relative in copilot_files(root)? {
            let text = read(&relative)?;
            if claude && let Some(text) = text {
                let config = copilot_envelope(&text, &relative)?;
                copilot |= config.get("hooks").is_some_and(active_events);
            }
        }
    }
    if claude && copilot {
        return Err(coexistence_error());
    }
    Ok(claude || copilot)
}

pub(super) fn check_coexistence(
    root: &Root,
    desired: &BTreeMap<EntryKey, Desired>,
    receipts: &Receipts,
    documents: &BTreeMap<String, Document>,
    inputs: &mut BTreeMap<PathBuf, Option<String>>,
) -> Result<bool> {
    let has_hooks = |host: &str| {
        desired
            .values()
            .any(|item| targets_hook(&item.entry.key, &item.surfaces, host))
            || received_hooks(receipts, host)
    };
    check_project(
        root,
        has_hooks("claude"),
        has_hooks("copilot-cli"),
        |relative| {
            if let Some(document) = documents.get(relative) {
                inputs
                    .entry(document.path.clone())
                    .or_insert_with(|| document.before.clone());
                return Ok(document.after.clone());
            }
            Ok(inherited_text(inputs, checked(root, relative)?)?.map(str::to_owned))
        },
    )
}

fn checks_project(root: &Root, operation: &Operation) -> bool {
    root.scope == Scope::Project
        && (received_hooks(&operation.receipts, "copilot-cli")
            || operation.copilot_hooks && !operation.receipts.agents.is_empty())
}

pub(super) fn recovery_inputs(root: &Root, operation: &Operation) -> Result<Vec<PathBuf>> {
    if !checks_project(root, operation) {
        return Ok(Vec::new());
    }
    CLAUDE_SETTINGS
        .into_iter()
        .map(str::to_owned)
        .chain(copilot_files(root)?)
        .map(|relative| checked(root, &relative))
        .collect()
}

/// Check the hook files as they will look after the accepted effects.
pub(super) fn check_recovery(root: &Root, operation: &Operation) -> Result<()> {
    check_operation(root, operation, |_| true)
}

pub(super) fn check_before_native(root: &Root, operation: &Operation) -> Result<()> {
    check_operation(root, operation, |effect| effect.desired.is_some())
}

pub(super) fn check_published(root: &Root, operation: &Operation) -> Result<()> {
    check_operation(root, operation, |_| false)
}

fn check_operation(
    root: &Root,
    operation: &Operation,
    project: impl Fn(&Effect) -> bool,
) -> Result<()> {
    if !checks_project(root, operation) {
        return Ok(());
    }
    let has = |host| received_hooks(&operation.receipts, host);
    check_project(root, has("claude"), has("copilot-cli"), |relative| {
        let mut text = files::read(&checked(root, relative)?, false)?;
        for effect in operation.effects.iter().filter(|effect| {
            effect.destination == relative
                && effect.key.first().is_some_and(|key| key == "hooks")
                && project(effect)
        }) {
            let current = observed(
                text.as_deref(),
                effect.format,
                &effect.key,
                &effect.alias,
                effect.list,
                relative,
            )?;
            if current == effect.desired {
                continue;
            }
            if current != effect.before {
                return Err(Error::OwnershipConflict(format!(
                    "{relative} hooks changed after publication was accepted"
                )));
            }
            text = Some(written(
                text.as_deref()
                    .unwrap_or_else(|| empty_document(effect.format)),
                effect.format,
                &effect.key,
                &effect.alias,
                effect.list,
                effect.desired.as_ref(),
                relative,
            )?);
        }
        Ok(text)
    })
    .map(|_| ())
}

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

fn handlers(group: &Value) -> Option<&[Value]> {
    match group.get("hooks") {
        Some(handlers) => handlers.as_array().map(Vec::as_slice),
        None => Some(std::slice::from_ref(group)),
    }
}

fn same_fields_except(
    left: &Map<String, Value>,
    right: &Map<String, Value>,
    ignored: &str,
) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .all(|(name, value)| name == ignored || right.get(name) == Some(value))
}

fn inherited(effective: &Effective, desired: &Desired, group: &Value) -> Option<Vec<Value>> {
    let [hooks, _] = desired.entry.key.as_slice() else {
        return None;
    };
    if hooks != "hooks" || !desired.entry.list {
        return None;
    }
    let expected: Value = serde_json::from_str(&desired.entry.alias).ok()?;
    let nested = expected.get("hooks").is_some();
    if group == &expected || group.get("hooks").is_some() != nested {
        return None;
    }
    if nested && !same_fields_except(group.as_object()?, expected.as_object()?, "hooks") {
        return None;
    }
    let expected_handler = handlers(&expected)?.first()?.as_object()?;
    let server = effective.servers.get(&desired.server)?;
    let Connection::Stdio(stdio) = &server.connection else {
        return None;
    };
    let template = desired.hook_template.as_deref()?;
    let handlers = handlers(group)?;
    let mut remaining = Vec::new();
    for handler in handlers {
        let recognized = same_fields_except(handler.as_object()?, expected_handler, "command")
            && handler["command"]
                .as_str()
                .is_some_and(|command| matches(template, command, &stdio.command));
        if !recognized {
            remaining.push(handler.clone());
        }
    }
    (remaining.len() != handlers.len()).then_some(remaining)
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
        for mut group in groups(document.after.as_deref(), event)? {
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
            rows.push(repair_row(item, &group, &remaining));
            if !remaining.is_empty() {
                group["hooks"] = json!(remaining);
                after.push(group);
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
    let removed: Vec<_> = handlers(group)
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
            plugin_hook: false,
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
