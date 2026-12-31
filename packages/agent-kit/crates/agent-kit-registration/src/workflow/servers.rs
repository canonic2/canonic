//! Reconcile native server entries and whole publisher definitions.
use super::{
    Change, Kind, OwnershipChange, hooks,
    ownership::{owned_sides, read_ledger},
};
use crate::{Context, Error, Options, Result, Scope, agents, inputs::Inputs, storage};
use serde_json::{Value, json};

/// The agent's registration in the scope not being configured, which the host
/// may load alongside or instead of this one. `None` when that file is absent.
pub(super) fn other_scope(
    context: &Context,
    id: &str,
    scope: Scope,
    inputs: &Inputs,
) -> Option<Value> {
    let other_scope = if scope == Scope::Project {
        Scope::User
    } else {
        Scope::Project
    };
    let other = agents::destination(context, id, other_scope).ok()?;
    let status = match inputs.exists(&other.path) {
        Ok(true) => {
            match inputs
                .document(&other.path, other.format)
                .and_then(|doc| doc.entry(other.key, &context.product))
            {
                Ok(Some(_)) => "registration exists; host scope precedence applies",
                Ok(None) => "no registration",
                Err(_) => "invalid configuration; host loading may fail",
            }
        }
        Ok(false) => return None,
        Err(_) => "unreadable configuration; host loading is unverified",
    };
    Some(json!({"agent":id,"scope":other_scope,"path":other.path,"status":status}))
}

pub(super) fn server_entry(value: Option<&Value>) -> Option<&Value> {
    let value = value?;
    if value.get("prompt_hook").is_some() || value.get("mcp").is_some() {
        value.get("mcp").filter(|v| !v.is_null())
    } else {
        Some(value)
    }
}

pub(super) fn gemini_record(server: Option<Value>, prompt_hook: Option<Value>) -> Option<Value> {
    match (server, prompt_hook) {
        (None, None) => None,
        (Some(server), None) => Some(server),
        (Some(server), Some(hook)) => Some(json!({"mcp": server, "prompt_hook": hook})),
        (None, Some(hook)) => Some(json!({"prompt_hook": hook})),
    }
}

/// Whether an owned file holds an entry setup neither wrote nor was writing.
fn edited_definition(record: &storage::Record, current: Option<&Value>) -> bool {
    current.is_some()
        && current != record.desired.as_ref()
        && !(record.pending && current == record.previous.as_ref())
}

fn edited_server(record: &storage::Record, current: Option<&Value>) -> bool {
    current.is_some()
        && current != server_entry(record.desired.as_ref())
        && !(record.pending && current == server_entry(record.previous.as_ref()))
}

/// The server-entry change for one destination file, refusing entries setup
/// does not own. `None` when removing an entry that is already absent.
pub(super) fn server_change(
    context: &Context,
    options: &Options,
    destination: agents::Destination,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<Change>> {
    let before = inputs.read(&destination.path)?;
    if !options.remove
        && destination.surfaces.iter().any(|host| host == "opencode")
        && let Some(source) = before.as_deref()
        && crate::entries::opencode_v2_defines(source, destination.format, &context.product)?
    {
        return Err(Error::Conflict(format!(
            "OpenCode already defines a server named {} under mcp.servers in {}, which it would use instead; remove or rename it before setup",
            context.product,
            destination.path.display()
        )));
    }
    let desired = (!options.remove).then_some(destination.entry);
    // One edit yields both the observed entry and the reviewed result.
    let (current, mut after) = inputs
        .document(&destination.path, destination.format)?
        .edit(destination.key, &context.product, desired.as_ref())?;
    let ledger = read_ledger(context, &destination.path, inputs, project_ledger_dir)?;
    let owned = ledger.record.as_ref();
    if let Some(record) = owned {
        if edited_server(record, current.as_ref()) {
            return Err(Error::Conflict(format!(
                "Owned {} entry was edited in {}; resolve it manually",
                context.product,
                destination.path.display()
            )));
        }
    } else if current.is_some() {
        return Err(Error::Conflict(format!(
            "Unowned {} entry in {}; preserve or rename it before setup",
            context.product,
            destination.path.display()
        )));
    }
    let gemini_has_hook = destination.surfaces.iter().any(|s| s == "gemini")
        && (context.prompt_hook.is_some()
            || owned_sides(owned).any(|side| hooks::settings_hook(Some(side)).is_some()));
    let (previous_value, desired_value) = if gemini_has_hook {
        let desired_hook = match context.prompt_hook.as_ref().filter(|_| !options.remove) {
            Some(group) => Some(hooks::gemini_group(context, group)?),
            None => None,
        };
        let document = if before.as_deref() == Some(&after) {
            inputs.document(&destination.path, destination.format)?
        } else {
            std::rc::Rc::new(crate::document::Prepared::parse(
                after.clone(),
                destination.format,
            )?)
        };
        let hook = hooks::gemini(&document, owned, desired_hook.as_ref())?;
        if let Some(groups) = hook.groups_for_edit() {
            after = document.edit_settings(None, Some(groups))?;
        }
        (
            gemini_record(current.clone(), hook.observed),
            gemini_record(desired, hook.owned.filter(|_| !options.remove)),
        )
    } else {
        (current.clone(), desired)
    };
    // An absent removal is a genuine no-op, including no ownership file.
    if options.remove && current.is_none() && owned.is_none() {
        return Ok(None);
    }
    let after = if options.remove && before.is_none() {
        None
    } else {
        Some(after)
    };
    let (record, ownership) = ledger.next_record(context, previous_value, desired_value);
    Ok(Some(Change {
        kind: Kind::Server,
        agents: destination.surfaces,
        path: destination.path,
        before,
        after,
        ledger: ledger.path,
        ledger_before: ledger.before,
        legacy_ledger: ledger.legacy,
        record,
        ownership,
        launch: None,
    }))
}

/// Keep exact shared definitions unowned. Legacy upgrades remain material
/// changes and require review. Absent unowned removals are no-ops.
#[expect(
    clippy::too_many_arguments,
    reason = "composes host definition rendering with ownership and ledger relocation"
)]
pub(super) fn definition_change(
    host: &agents::ConfigHost,
    context: &Context,
    options: &Options,
    approved: &[String],
    remembered: &[String],
    write_approvals: bool,
    inputs: &Inputs,
    project_ledger_dir: Option<&str>,
) -> Result<Option<Change>> {
    let path = agents::definition_path(host, context, options.scope, options.remove)?;
    let before = inputs.read(&path)?;
    let ledger = read_ledger(context, &path, inputs, project_ledger_dir)?;
    let current = before.clone().map(Value::String);
    // A fresh checkout can hold a definition an older release committed, with
    // no ownership record; compare it in the form this release writes.
    let generated = before
        .as_deref()
        .map(|text| agents::definition_in_current_form(context, text))
        .transpose()?;
    let connection_only = !options.remove
        && !options.chooses_approvals()
        && !options.tool_permissions
        && options.scope == Scope::Project
        && context.prompt_hook.is_none()
        && ledger.record.is_none()
        && before
            .as_deref()
            .is_some_and(|source| matching_connection(context, source))
        && agents::launch_command(context, options.scope)? == context.product;
    let after = if connection_only {
        before.clone()
    } else if options.remove {
        None
    } else {
        let render = |record_offered| {
            agents::definition(
                host,
                context,
                options.scope,
                approved,
                remembered,
                record_offered,
            )
        };
        // Preserve the legacy shape until the user chooses approvals again.
        let legacy = match &ledger.record {
            Some(record) => record
                .desired
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|text| agents::definition_unapproved(text).is_none()),
            None => generated.is_some() && generated == Some(render(false)?),
        };
        Some(render(
            write_approvals && (options.chooses_approvals() || !legacy),
        )?)
    };
    // Keep matching shared bytes in the reviewed input set. A fresh checkout
    // can use them without acquiring permission to update or remove them.
    let borrowed = ledger.record.is_none() && before.is_some() && before == after;
    let desired = after.clone().map(Value::String);
    match &ledger.record {
        Some(record) if edited_definition(record, current.as_ref()) => {
            return Err(Error::Conflict(format!(
                "Kept edited definition {}. Review connection, hooks and permissions before updating registration",
                path.display()
            )));
        }
        None if current.is_some() && generated != after => {
            return Err(Error::Conflict(format!(
                "Kept unowned definition {}. Review connection, hooks and permissions with the publisher before changing registration",
                path.display()
            )));
        }
        _ => {}
    }
    if options.remove && current.is_none() && ledger.record.is_none() {
        return Ok(None);
    }
    let (record, ownership) = ledger.next_record(context, current, desired);
    Ok(Some(Change {
        kind: Kind::Definition,
        launch: if options.remove {
            None
        } else {
            Some(
                json!({"command":agents::launch_command(context, options.scope)?,"args":context.arguments}),
            )
        },
        agents: vec![host.id.into()],
        record,
        path,
        before,
        after,
        ledger: ledger.path,
        ledger_before: ledger.before,
        legacy_ledger: ledger.legacy,
        ownership: if borrowed {
            OwnershipChange::Unchanged
        } else {
            ownership
        },
    }))
}

/// Whether a shared definition contains only this product's stdio connection.
fn matching_connection(context: &Context, source: &str) -> bool {
    serde_saphyr::from_str::<Value>(source).is_ok_and(|value| {
        value
            == json!({"schema_version":1,"connection":{
                "transport":"stdio","command":context.product,"args":context.arguments
            }})
    })
}
