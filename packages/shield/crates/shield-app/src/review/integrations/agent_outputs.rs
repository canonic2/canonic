//! Shield-owned agent output upkeep at the local maintenance point. A
//! registered folder whose owned Claude Code and Codex outputs differ from
//! what its active policy produces, such as a fresh worktree that just adopted
//! its committed Hub definition, gets them published as policy activation
//! would, from the same policy files: native MCP tool permissions through a
//! staged plan. A verified Hub workspace also gets its Codex rules once its
//! main project publishes every prefix they hold, and explicit rules lose the
//! prefixes a policy edit took away. Upkeep never restores explicit rules that
//! were published here and then removed.
use super::{Context, Error, Plan, State, activation, claude_permissions, codex_permissions};
use super::{files, host_definition::HUB, json, pending, prefix_rules, registration};
use crate::{
    configuration::Evaluator,
    review::{publication::ProjectionLease, storage::Store},
};
use serde_json::Value;
use std::path::Path;

#[cfg(test)]
mod tests;

pub(super) const REASON: &str = "active policy agent outputs";

/// Operator metadata naming the last inputs whose outputs were brought up to
/// date, so ordinary requests skip policy loading until the policy, the
/// registration or an agent file changes.
const CHECKED: &str = "agent_outputs_checked";

/// The identity of one upkeep check: the policy files' bytes and the mode, the
/// registration and the agent files upkeep reads or writes for the agents it
/// covers. `None` without a native Claude Code or Codex registration, where
/// there is nothing to publish.
///
/// The fast path and the record must derive the same key from the same
/// sources: a checkpoint-only read carries no policy revision, so `policy`,
/// from [`policy_files`], stands in for it. An unreadable file is part of the
/// identity rather than an error, so one agent's broken file never blocks the
/// other agent's upkeep; publication reports it through its own ownership checks.
fn key(root: &Path, state: &State, policy: &Value) -> Result<Option<String>, Error> {
    let Some(owned) = registration(&state.operator)? else {
        return Ok(None);
    };
    let (claude, codex) = (owned.native_covers("claude"), owned.native_covers("codex"));
    if !claude && !codex {
        return Ok(None);
    }
    let file =
        |path: &str| files::read(root, path).map_or_else(|_| unreadable(), |text| json!(text));
    let mut inputs = vec![
        policy.clone(),
        json!(state.settings.enabled()),
        state.operator["integration"].clone(),
        json!(env!("CARGO_PKG_VERSION")),
    ];
    if claude {
        inputs.push(file(claude_permissions::SETTINGS));
        inputs.push(super::read_file(root).map_or_else(|_| unreadable(), |text| json!(text)));
    }
    if codex {
        inputs.push(file(codex_permissions::CONFIG));
        let rules = prefix_rules::codex_path().map(file);
        // A workspace without rules can be waiting for the hooks and the
        // definition that decide the commands they cover.
        if rules.as_ref().is_some_and(Value::is_null) {
            let hooks = crate::agents::find("codex").map(|adapter| adapter.spec().hooks_path);
            inputs.extend(
                hooks
                    .into_iter()
                    .chain([HUB.path, HUB.local_path])
                    .map(file),
            );
        }
        inputs.extend(rules);
    }
    let key = json!(inputs).to_string();
    Ok(Some(crate::policy::fingerprint(key.as_bytes())))
}

fn unreadable() -> Value {
    json!({"unreadable": true})
}

/// The policy files' part of the [`key`]. Upkeep reads it before it loads the
/// policy and records that value, so a file edited meanwhile is a new input.
fn policy_files(root: &Path) -> Value {
    crate::review::files::digest(root).map_or_else(|_| unreadable(), |digest| json!(digest))
}

/// Bring the owned agent outputs to what the active policy produces. `known`
/// is a checkpoint read by the caller; `None` reads it.
pub(super) fn resume(context: &Context, known: Option<&State>) -> Result<(), Error> {
    reconcile(context, known, false)
}

/// Repeat the upkeep even where its recorded inputs are unchanged. They leave
/// out a Hub workspace's main project, which can publish its Codex rules
/// after the workspace last looked.
pub(super) fn recheck(context: &Context) -> Result<(), Error> {
    reconcile(context, None, true)
}

fn reconcile(context: &Context, known: Option<&State>, repeat: bool) -> Result<(), Error> {
    let root = Path::new(&context.project_root);
    let read;
    let initial = if let Some(state) = known {
        state
    } else {
        read = Store::open(root)?.read_checkpoint()?;
        &read
    };
    let policy = policy_files(root);
    let Some(key) = key(root, initial, &policy)? else {
        return Ok(());
    };
    if !repeat && initial.operator[CHECKED] == key.as_str() || pending(&initial.operator)?.is_some()
    {
        return Ok(());
    }
    initial.check_operations()?;
    let guard = ProjectionLease::acquire(root)?;
    guard.check(context)?;
    let store = Store::open(root)?;
    let state = store.read_following_files()?;
    state.check(context)?;
    state.check_operations()?;
    if pending(&state.operator)?.is_some() {
        return Ok(());
    }
    let evaluator = crate::review::files::load(root)?.evaluator;
    if evaluator.revision() != state.policy_revision {
        return Err(Error::StaleSnapshot);
    }
    let explicit = evaluator.effective().explicit_access();
    match prepare(root, &state, &evaluator) {
        Ok(Some(plan)) => super::rebind::publish(context, &store, &state, &plan, &guard)?,
        Err(Error::Invalid(_)) if explicit => {
            return record_checked(context, &store, &policy);
        }
        Ok(None) | Err(Error::Invalid(_)) => {}
        Err(error) => return Err(error),
    }
    // Publication changed the registration the prefix rules follow.
    guard.check(context)?;
    let state = store.read_following_files()?;
    state.check(context)?;
    if state.policy_revision != evaluator.revision() {
        return Err(Error::StaleSnapshot);
    }
    match prefix_rules::maintain(context, &state, &evaluator) {
        Ok(()) | Err(Error::Invalid(_)) => {}
        Err(error) => return Err(error),
    }
    record_checked(context, &store, &policy)
}

/// The activation plan for unchanged connections: only the permission
/// reconciliation it performs when owned entries differ from the selection.
/// Conflicting or edited host entries refuse with `Invalid`, keeping their
/// diagnostics and the explicit setup review; an unchanged refusal is not retried.
fn prepare(root: &Path, state: &State, evaluator: &Evaluator) -> Result<Option<Plan>, Error> {
    let connections = evaluator.effective().mcp_connections();
    if let Some(owned) = registration(&state.operator)? {
        check_owned(root, &owned, connections)?;
    }
    let plan = activation::prepare(
        root,
        &state.operator,
        connections,
        connections,
        &state.policy_revision,
        evaluator,
    )?;
    Ok(plan.map(|plan| Plan {
        scope_reason: Some(REASON.into()),
        ..plan
    }))
}

/// Upkeep grants only what reviewed setup would leave exactly as it is. Every
/// MCP server table Shield projected must still match its reviewed
/// transport, and every permission entry the registration owns must still be
/// in the host file. Otherwise the user edited Shield's outputs, and an
/// unreviewed merge would grant approvals to an edited server or restore an
/// entry the user removed. That folder waits for reviewed `shield mcp setup`.
fn check_owned(
    root: &Path,
    owned: &super::Registration,
    connections: &crate::mcp_connections::Connections,
) -> Result<(), Error> {
    let edited = || Error::Invalid("Shield's agent outputs were edited; run shield mcp setup");
    for (id, connection) in connections.iter().filter(|(_, c)| c.enabled) {
        for (agent, alias) in &connection.agents {
            let projected = owned
                .connections
                .get(agent)
                .is_some_and(|entries| entries["entries"].get(alias).is_some());
            if projected
                && super::connections::projected(root, owned, agent, id, connection)
                    .and_then(|transport| {
                        super::verify_mcp_connection(root, agent, alias, &transport)
                    })
                    .is_err()
            {
                return Err(edited());
            }
        }
    }
    let claude = &owned.claude_mcp_permissions;
    if !claude.is_empty() {
        let source = files::read(root, claude_permissions::SETTINGS)?;
        if !crate::agents::claude_permissions::holds(source.as_deref(), claude)? {
            return Err(edited());
        }
    }
    if !super::access_roots::held(root, &super::access_roots::owned(Some(owned))?)? {
        return Err(edited());
    }
    let codex = codex_permissions::owned(Some(owned))?;
    if !codex.is_empty() {
        let source = files::read(root, codex_permissions::CONFIG)?;
        if !crate::agents::codex_permissions::holds_all(source.as_deref(), &codex)? {
            return Err(edited());
        }
    }
    Ok(())
}

fn record_checked(context: &Context, store: &Store, policy: &Value) -> Result<(), Error> {
    let root = Path::new(&context.project_root);
    store.update_checkpoint_if_changed(context, &|| Ok(()), |state| {
        // A publication that did not finish is retried, not recorded.
        if pending(&state.operator)?.is_some() {
            return Ok(false);
        }
        let Some(key) = key(root, state, policy)? else {
            return Ok(false);
        };
        if state.operator[CHECKED] == key.as_str() {
            return Ok(false);
        }
        state.operator[CHECKED] = json!(key);
        Ok(true)
    })
}
