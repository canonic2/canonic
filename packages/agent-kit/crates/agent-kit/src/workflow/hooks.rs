//! Reviewed native prompt-hook edits, sharing setup's publication and ownership.
use super::{
    Change, Context, Error, Inputs, Kind, Options, Result, next_record, owned_sides, read_ledger,
    storage,
};
use crate::Format;
use crate::document::Prepared;
use crate::hooks::{
    CommandHook, Event, encode_group, hooks_path, native_event, validate_copilot_envelope,
};
use serde_json::{Map, Value, json};

const EVENT: &str = "UserPromptSubmit";
const GEMINI_EVENT: &str = "BeforeAgent";
const COPILOT_EVENT: &str = "userPromptSubmitted";

#[derive(Default)]
pub(super) struct HookEdit {
    pub(super) owned: Option<Value>,
    pub(super) observed: Option<Value>,
    event: Option<&'static str>,
    groups: Option<Vec<Value>>,
}

impl HookEdit {
    pub(super) fn groups_for_edit(&self) -> Option<(&'static str, &[Value])> {
        Some((self.event?, self.groups.as_deref()?))
    }
}

pub(super) fn settings_hook(value: Option<&Value>) -> Option<&Value> {
    value
        .and_then(|v| v.get("prompt_hook"))
        .filter(|v| !v.is_null())
}

pub(super) fn claude(
    document: &Prepared,
    record: Option<&storage::Record>,
    desired: Option<&Value>,
) -> Result<HookEdit> {
    let previous: Vec<_> = owned_sides(record)
        .filter_map(|side| settings_hook(Some(side)))
        .collect();
    if desired.is_none() && previous.is_empty() {
        return Ok(HookEdit::default());
    }
    if let Some(desired) = desired {
        crate::agents::prompt_handlers(desired)?;
    }
    edit(document, EVENT, &previous, desired)
}

/// Encode `context.prompt_hook` into Gemini CLI's `BeforeAgent` nested group
/// (timeout in milliseconds, required `name`, `statusMessage` mapped to `description`).
pub(super) fn gemini_group(context: &Context, group: &Value) -> Result<Value> {
    let handlers = crate::agents::prompt_handlers(group)?;
    let matcher = group.get("matcher").and_then(Value::as_str);
    let mut encoded = Vec::with_capacity(handlers.len());
    for (index, hook) in handlers.iter().enumerate() {
        let name = if handlers.len() == 1 {
            format!("{}-user-prompt", context.product)
        } else {
            format!("{}-user-prompt-{}", context.product, index + 1)
        };
        let command = hook["command"].as_str().expect("validated command");
        let timeout = hook.get("timeout").and_then(Value::as_u64);
        let description = hook.get("statusMessage").and_then(Value::as_str);
        let single = encode_group(
            "gemini",
            &name,
            &CommandHook {
                command,
                matcher,
                timeout,
                status_message: None,
                description,
            },
        )?;
        encoded.push(single["hooks"][0].clone());
    }
    let mut out = Map::new();
    if let Some(matcher) = matcher {
        out.insert("matcher".into(), json!(matcher));
    }
    out.insert("hooks".into(), Value::Array(encoded));
    Ok(Value::Object(out))
}

pub(super) fn gemini(
    document: &Prepared,
    record: Option<&storage::Record>,
    desired: Option<&Value>,
) -> Result<HookEdit> {
    let previous: Vec<_> = owned_sides(record)
        .filter_map(|side| settings_hook(Some(side)))
        .collect();
    if desired.is_none() && previous.is_empty() {
        return Ok(HookEdit::default());
    }
    edit(document, GEMINI_EVENT, &previous, desired)
}

/// Own newly inserted groups, leaving an equivalent pre-existing group unowned.
fn edit(
    document: &Prepared,
    event: &'static str,
    previous: &[&Value],
    desired: Option<&Value>,
) -> Result<HookEdit> {
    let mut groups = document.hook_groups(event)?;
    let observed = groups
        .iter()
        .find(|group| previous.contains(group))
        .cloned();
    let original_count = groups.len();
    groups.retain(|group| !previous.contains(&group) || Some(group) == desired);
    let removed = groups.len() != original_count;
    for group in previous {
        refuse_modified_group(event, groups.iter().filter(|g| Some(*g) != desired), group)?;
    }
    let owned = if let Some(desired) = desired {
        let present = groups.contains(desired);
        if !present {
            refuse_modified_group(event, &groups, desired)?;
            groups.push(desired.clone());
        }
        (!present || previous.contains(&desired)).then(|| desired.clone())
    } else {
        None
    };
    Ok(HookEdit {
        owned,
        observed,
        event: Some(event),
        groups: (removed || groups.len() != original_count).then_some(groups),
    })
}

fn refuse_modified_group<'a>(
    event: &str,
    groups: impl IntoIterator<Item = &'a Value>,
    group: &Value,
) -> Result<()> {
    let commands: Vec<_> = group["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| h["command"].as_str())
        .collect();
    if groups.into_iter().any(|g| {
        g["hooks"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|h| h["command"].as_str().is_some_and(|c| commands.contains(&c)))
    }) {
        return Err(Error::Conflict(format!(
            "{event} hook command exists with different fields; align the existing group with the requested definition or remove it before setup"
        )));
    }
    Ok(())
}

pub(super) fn codex(
    context: &Context,
    options: &Options,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<Change>> {
    // Native Codex homes follow the same override as its MCP configuration.
    let destination = crate::agents::destination(context, "codex", options.scope)?;
    let path = destination.path.with_file_name("hooks.json");
    let ledger = read_ledger(context, &path, inputs, project_ledger_dir)?;
    let owned = ledger.record.as_ref();
    if owned.is_none() && (options.remove || context.prompt_hook.is_none()) {
        return Ok(None);
    }
    // Codex also loads inline `[[hooks.UserPromptSubmit]]` from the same layer's
    // config.toml. An equal inline group already runs, so it stays unowned and
    // is not duplicated; the same command with other fields conflicts.
    let inline = if inputs.exists(&destination.path)? {
        inputs
            .document(&destination.path, Format::Toml)?
            .hook_groups(EVENT)?
    } else {
        Vec::new()
    };
    let requested = context.prompt_hook.as_ref().filter(|_| !options.remove);
    if let Some(group) = requested {
        crate::agents::prompt_handlers(group)?;
        refuse_modified_group(EVENT, inline.iter().filter(|g| *g != group), group)?;
    }
    let requested = requested.filter(|group| !inline.contains(group));
    if owned.is_none() && requested.is_none() {
        return Ok(None);
    }
    let before = inputs.read(&path)?;
    let previous_groups: Vec<_> = owned_sides(owned).collect();
    let document = inputs.document(&path, Format::Json)?;
    let update = edit(&document, EVENT, &previous_groups, requested)?;
    let edited = document.edit_settings(None, update.groups_for_edit())?;
    if before.as_deref() == Some(&edited) && owned.is_none() {
        return Ok(None);
    }
    let desired = update.owned.filter(|_| !options.remove);
    let (record, ownership) = next_record(
        context,
        &path,
        owned,
        update.observed,
        desired,
        ledger.legacy.is_some(),
        project_ledger_dir,
    );
    let after = if before.is_none() && options.remove {
        None
    } else {
        Some(edited)
    };
    Ok(Some(Change {
        kind: Kind::PromptHook,
        agents: vec!["codex".into()],
        record,
        path,
        before,
        after,
        ledger: ledger.path,
        ledger_before: ledger.before,
        legacy_ledger: ledger.legacy,
        ownership,
        launch: None,
    }))
}

fn copilot_handlers(group: &Value) -> Result<Option<Vec<Value>>> {
    let handlers = crate::agents::prompt_handlers(group)?;
    if group.get("matcher").is_some() {
        return Ok(None);
    }
    let mut encoded = Vec::with_capacity(handlers.len());
    for hook in handlers {
        let command = hook["command"].as_str().expect("validated command");
        let timeout = hook.get("timeout").and_then(Value::as_u64);
        encoded.push(encode_group(
            "copilot-cli",
            "",
            &CommandHook {
                command,
                matcher: None,
                timeout,
                status_message: None,
                description: None,
            },
        )?);
    }
    Ok(Some(encoded))
}

fn flat_items(side: &Value) -> Vec<&Value> {
    if let Some(items) = side.as_array() {
        items.iter().collect()
    } else {
        vec![side]
    }
}

fn refuse_modified_flat<'a>(
    handlers: impl IntoIterator<Item = &'a Value>,
    target: &[&Value],
) -> Result<()> {
    let commands: Vec<_> = target
        .iter()
        .filter_map(|h| h["command"].as_str())
        .collect();
    if handlers
        .into_iter()
        .any(|h| h["command"].as_str().is_some_and(|c| commands.contains(&c)))
    {
        return Err(Error::Conflict(format!(
            "{COPILOT_EVENT} hook command exists with different fields; align the existing handler with the requested definition or remove it before setup"
        )));
    }
    Ok(())
}

struct FlatEdit {
    owned: Option<Value>,
    observed: Option<Value>,
    handlers: Option<Vec<Value>>,
}

fn edit_flat(
    document: &Prepared,
    previous_items: &[&Value],
    requested: Option<&[Value]>,
) -> Result<FlatEdit> {
    let mut handlers = document.hook_groups(COPILOT_EVENT)?;
    let observed_list: Vec<Value> = handlers
        .iter()
        .filter(|h| previous_items.contains(h))
        .cloned()
        .collect();
    let observed = (!observed_list.is_empty()).then_some(Value::Array(observed_list));
    let desired_slice = requested.unwrap_or(&[]);
    let original_count = handlers.len();
    handlers.retain(|h| !previous_items.contains(&h) || desired_slice.contains(h));
    let removed = handlers.len() != original_count;
    refuse_modified_flat(
        handlers.iter().filter(|h| !desired_slice.contains(h)),
        previous_items,
    )?;
    let mut newly_owned = Vec::new();
    if let Some(wanted) = requested {
        for item in wanted {
            let present = handlers.contains(item);
            if !present {
                refuse_modified_flat(&handlers, &[item])?;
                handlers.push(item.clone());
            }
            if !present || previous_items.contains(&item) {
                newly_owned.push(item.clone());
            }
        }
    }
    Ok(FlatEdit {
        owned: (!newly_owned.is_empty()).then_some(Value::Array(newly_owned)),
        observed,
        handlers: (removed || handlers.len() != original_count).then_some(handlers),
    })
}

fn claude_project_has_active_hooks(context: &Context, inputs: &Inputs) -> Result<bool> {
    for relative in [".claude/settings.json", ".claude/settings.local.json"] {
        let path = context.root.join(relative);
        let Some(text) = inputs.read(&path)? else {
            continue;
        };
        let value = crate::document::parse_json_object(&text)?;
        if value
            .get("hooks")
            .and_then(Value::as_object)
            .is_some_and(|events| {
                events
                    .values()
                    .any(|list| list.as_array().is_none_or(|groups| !groups.is_empty()))
            })
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn copilot_cli(
    context: &Context,
    options: &Options,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<Change>> {
    let Some(path) = hooks_path(
        "copilot-cli",
        options.scope,
        &context.root,
        &context.home,
        &context.agent_homes,
        &context.product,
    )?
    else {
        return Ok(None);
    };
    let ledger = read_ledger(context, &path, inputs, project_ledger_dir)?;
    let owned = ledger.record.as_ref();
    let requested = match context.prompt_hook.as_ref().filter(|_| !options.remove) {
        Some(group) => copilot_handlers(group)?,
        None => None,
    };
    if owned.is_none() && requested.is_none() {
        return Ok(None);
    }
    if options.scope == crate::Scope::Project
        && requested.is_some()
        && (options.agents.iter().any(|id| id == "claude")
            || claude_project_has_active_hooks(context, inputs)?)
    {
        return Err(Error::Conflict(
            "Copilot CLI imports repository Claude Code hooks; configure Claude Code and Copilot CLI prompt hooks separately or remove the competing hooks before setup"
                .into(),
        ));
    }
    let before = inputs.read(&path)?;
    let has_version = before
        .as_deref()
        .map(|text| validate_copilot_envelope(text, &path.display().to_string()))
        .transpose()?
        .is_some_and(|config| config.get("version").is_some());
    let previous_items: Vec<&Value> = owned_sides(owned).flat_map(flat_items).collect();
    let document = inputs.document(&path, Format::Json)?;
    let update = edit_flat(&document, &previous_items, requested.as_deref())?;
    let desired = update.owned.filter(|_| !options.remove);
    let needs_version = desired.is_some() && !has_version;
    let after = if update.handlers.is_some() || needs_version {
        let mut text = if let Some(handlers) = update.handlers.as_deref() {
            document.edit_settings(None, Some((COPILOT_EVENT, handlers)))?
        } else {
            before.clone().unwrap_or_else(|| "{}\n".into())
        };
        if needs_version {
            (_, text) =
                crate::document::edit_path(&text, Format::Json, &[], "version", Some(&json!(1)))?;
        }
        Some(text)
    } else {
        before.clone()
    };
    if before == after && owned.is_none() {
        return Ok(None);
    }
    let (record, ownership) = next_record(
        context,
        &path,
        owned,
        update.observed,
        desired,
        ledger.legacy.is_some(),
        project_ledger_dir,
    );
    Ok(Some(Change {
        kind: Kind::PromptHook,
        agents: vec!["copilot-cli".into()],
        record,
        path,
        before,
        after,
        ledger: ledger.path,
        ledger_before: ledger.before,
        legacy_ledger: ledger.legacy,
        ownership,
        launch: None,
    }))
}

pub(super) fn event_label(agents: &[Value]) -> &'static str {
    if agents.iter().any(|a| a.as_str() == Some("gemini")) {
        native_event("gemini", Event::UserPromptSubmit).unwrap_or(GEMINI_EVENT)
    } else if agents.iter().any(|a| a.as_str() == Some("copilot-cli")) {
        native_event("copilot-cli", Event::UserPromptSubmit).unwrap_or(COPILOT_EVENT)
    } else {
        EVENT
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Scope, prepare};
    use serde_json::json;
    use std::{collections::BTreeMap, fs};

    /// Persist the plan's pending Claude settings record without replacing the
    /// host file, as publication does before an interruption.
    fn interrupt_claude_settings(context: &Context, options: &Options) {
        let plan = prepare(context, options).unwrap();
        let change = plan
            .changes
            .iter()
            .find(|c| c.kind == Kind::Approvals)
            .unwrap();
        let mut record = change.record.clone();
        record.pending = true;
        storage::write(
            &change.ledger,
            &serde_json::to_string(&record).unwrap(),
            true,
            change.ledger_before.as_deref(),
        )
        .unwrap();
    }

    #[test]
    fn claude_hook_removal_keeps_ownership_across_repeated_interruptions() {
        for remove in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let group = json!({"hooks":[{"type":"command","command":"acme hook","timeout":5}]});
            let mut context = Context {
                product: "acme".into(),
                program: base.join("acme"),
                arguments: vec!["serve".into()],
                launch_command: None,
                check_arguments: Vec::new(),
                root: base.join("project"),
                home: base.join("home"),
                state: base.join("state"),
                agent_homes: BTreeMap::new(),
                tools: Vec::new(),
                prompt_hook: Some(group.clone()),
            };
            fs::create_dir_all(&context.root).unwrap();
            fs::create_dir_all(&context.home).unwrap();
            let mut options = Options {
                agents: vec!["claude".into()],
                ..Options::default()
            };
            prepare(&context, &options).unwrap().apply().unwrap();
            // Either a removal or a consumer that stops supplying the hook.
            if remove {
                options.remove = true;
            } else {
                context.prompt_hook = None;
            }
            interrupt_claude_settings(&context, &options);
            interrupt_claude_settings(&context, &options);
            let path = crate::agents::claude_settings(&context, Scope::Project);
            let installed: Value =
                serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(installed["hooks"][EVENT], json!([group]));
            prepare(&context, &options).unwrap().apply().unwrap();
            let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(value["hooks"][EVENT], json!([]), "remove={remove}");
        }
    }

    #[test]
    fn prompt_hook_repair_retains_the_observed_group_if_publication_is_interrupted_again() {
        let old = json!({"hooks":[{"type":"command","command":"acme hook old"}]});
        let new = json!({"hooks":[{"type":"command","command":"acme hook user-prompt"}]});
        let source = json!({"hooks":{"UserPromptSubmit":[old]}}).to_string();
        let document = Prepared::parse(source, Format::Json).unwrap();
        let update = edit(&document, EVENT, &[&new, &old], Some(&new)).unwrap();
        assert_eq!(update.observed, Some(old.clone()));
        // A second pending record must still accept the unchanged on-disk old
        // group if replacement did not happen before another interruption.
        let update = edit(
            &document,
            EVENT,
            &[
                update.owned.as_ref().unwrap(),
                update.observed.as_ref().unwrap(),
            ],
            Some(&new),
        )
        .unwrap();
        assert_eq!(update.owned, Some(new.clone()));
        assert_eq!(update.observed, Some(old));
        assert_eq!(update.groups.as_deref(), Some([new].as_slice()));
    }
}
