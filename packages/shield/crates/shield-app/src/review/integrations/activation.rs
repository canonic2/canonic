//! Connection projection publication belongs to the same confirmed policy activation.
use super::{
    Context, Error, Plan, Value, access_roots, agents, claude_permissions, codex_permissions,
    files, json, pending, registration, setup,
};
use crate::{configuration::Evaluator, mcp_connections::Connections, review::storage::Store};
use std::path::Path;
#[cfg(test)]
mod tests;

/// The agents an activation publishes to: its connection targets, then each
/// agent whose permissions it reconciles or whose directory access changes.
fn publication_targets(
    connection_targets: &[String],
    reconciled: [(&str, bool); 2],
    root_agents: &[String],
) -> Vec<String> {
    let mut targets = connection_targets.to_vec();
    let reconciled = reconciled
        .into_iter()
        .filter(|(_, wanted)| *wanted)
        .map(|(agent, _)| agent.to_owned());
    for agent in reconciled.chain(root_agents.iter().cloned()) {
        if !targets.contains(&agent) {
            targets.push(agent);
        }
    }
    targets
}

pub(in crate::review) fn prepare(
    root: &Path,
    metadata: &Value,
    before: &Connections,
    after: &Connections,
    revision: &str,
    evaluator: &Evaluator,
) -> Result<Option<Plan>, Error> {
    let Some(previous) = registration(metadata)? else {
        return Ok(None);
    };
    let connection_targets: Vec<String> = agents::ADAPTERS
        .iter()
        .map(|a| a.spec().id)
        .filter(|agent| previous.covers(agent) && affected(before, after, agent))
        .map(str::to_owned)
        .collect();
    let prev = Some(&previous);
    let claude_connections = connection_targets.iter().any(|agent| agent == "claude");
    let owned = claude_permissions::owned(prev)?;
    let rules = claude_permissions::selected(root, prev, prev, evaluator, claude_connections)?;
    let reconcile_claude = claude_connections || rules.rules != owned;
    let codex_connections = connection_targets.iter().any(|agent| agent == "codex");
    let codex_owned = codex_permissions::owned(prev)?;
    let roots = access_roots::selected(root, prev, evaluator)?;
    // Agents whose directory-access roots this activation changes.
    let root_agents = access_roots::changed(&access_roots::owned(prev)?, &roots);
    let reconcile_codex = codex_connections
        || root_agents.iter().any(|agent| agent == "codex")
        || codex_permissions::selected(root, prev, prev, evaluator)?.tools != codex_owned;
    let reconciled = [("claude", reconcile_claude), ("codex", reconcile_codex)];
    let targets = publication_targets(&connection_targets, reconciled, &root_agents);
    if targets.is_empty() {
        return Ok(None);
    }
    let before = targets
        .iter()
        .any(|id| agents::find(id).is_some_and(|a| a.spec().mcp_path.is_none()))
        .then(|| super::read_file(root))
        .transpose()?
        .flatten();
    let mut desired = previous.clone();
    let mut files = Vec::new();
    let after = setup::prepare_configured(
        root,
        before.as_deref().unwrap_or(""),
        Some(&previous),
        Some(&mut desired),
        &mut files,
        &connection_targets,
        setup::Projection::Activation(after),
    )?;
    if !root_agents.is_empty() {
        // Only the agents whose roots changed: an untouched agent's file
        // stays out of the plan, which targets only the changed agents.
        access_roots::prepare_for(
            root,
            &mut files,
            prev,
            Some(&mut desired),
            &roots,
            &|agent| root_agents.iter().any(|changed| changed == agent),
        )?;
    }
    let claude_mcp_bindings = if reconcile_claude {
        claude_permissions::prepare(root, &mut files, &owned, Some(&mut desired), &rules, &after)?
    } else {
        claude_permissions::Bindings::new()
    };
    let codex_mcp_bindings = if reconcile_codex {
        prepare_codex(
            root,
            &mut files,
            &previous,
            &mut desired,
            &codex_owned,
            evaluator,
        )?
    } else {
        codex_permissions::Bindings::new()
    };
    if connection_targets.is_empty()
        && previous == desired
        && files.iter().all(|change| change.before == change.after)
    {
        return Ok(None);
    }
    if pending(metadata)?.is_some() {
        return Err(Error::Invalid(
            "confirmed agent setup is pending; continue or review it in this session before changing connections",
        ));
    }
    let plan = Plan {
        targets: Some(targets),
        scope_reason: None,
        policy_revision: Some(revision.into()),
        prefix_review: None,
        before,
        after,
        previous: Some(previous),
        desired: Some(desired),
        files,
        handed_over: Vec::new(),
        claude_mcp_bindings,
        codex_mcp_bindings,
    };
    super::maintenance::validate(&plan)?;
    super::privacy::validate(root, &plan)?;
    files::validate_plan_before(root, &plan)?;
    Ok(Some(plan))
}

fn prepare_codex(
    root: &Path,
    files: &mut Vec<files::Change>,
    previous: &super::Registration,
    desired: &mut super::Registration,
    owned: &crate::agents::codex_permissions::Tools,
    evaluator: &Evaluator,
) -> Result<codex_permissions::Bindings, Error> {
    // Reprojection can add or withdraw the tables Shield owns.
    let tools = codex_permissions::selected(root, Some(previous), Some(desired), evaluator)?;
    codex_permissions::prepare(root, files, owned, Some(desired), &tools)
}

fn affected(before: &Connections, after: &Connections, agent: &str) -> bool {
    before.keys().chain(after.keys()).any(|id| {
        let old = before
            .get(id)
            .filter(|connection| connection.agents.contains_key(agent));
        let new = after
            .get(id)
            .filter(|connection| connection.agents.contains_key(agent));
        match (old, new) {
            (Some(old), Some(new)) => {
                old.enabled != new.enabled
                    || old.local != new.local
                    || old.transport != new.transport
                    || old.agents.get(agent) != new.agents.get(agent)
                    || old.packs != new.packs
            }
            (None, None) => false,
            _ => true,
        }
    })
}

pub(in crate::review) fn stage(
    metadata: &mut Value,
    plan: &Plan,
    proposal: Option<&str>,
) -> Result<(), Error> {
    metadata["integration_pending"] = json!(plan);
    metadata["integration_publication"] = json!({"proposal_id":proposal,"plan_digest":crate::json::fingerprint(plan).map_err(|_|Error::Invalid("connection publication encoding"))?});
    Ok(())
}

/// The pending publication's owner while it may still finish: the policy
/// revision written with it. A marker an earlier release staged for an
/// activation has no owner; `mcp_setup` reviews or cancels it.
pub(super) fn current_owner(state: &super::State) -> Option<String> {
    let revision = state.operator["integration_publication"]["policy_revision"].as_str()?;
    (revision == state.policy_revision).then(|| revision.to_owned())
}

/// Record the policy revision a staged publication belongs to.
pub(in crate::review) fn own(metadata: &mut Value, revision: &str) {
    if metadata["integration_publication"].is_object() {
        metadata["integration_publication"]["policy_revision"] = json!(revision);
    }
}

/// Retry only this owner's exact confirmed plan, never a later setup.
pub(in crate::review) fn resume(
    context: &Context,
    proposal: Option<&str>,
    owner: &str,
    checkpoint: crate::review::Checkpoint<'_>,
) -> Result<bool, Error> {
    let state = Store::open(Path::new(&context.project_root))?.read_checkpoint()?;
    state.check(context)?;
    state.check_operations()?;
    let guard = crate::review::publication::ProjectionLease::acquire(
        Path::new(&context.project_root),
        checkpoint,
    )?;
    resume_guarded(context, proposal, owner, &guard)
}

pub(in crate::review) fn resume_guarded(
    context: &Context,
    proposal: Option<&str>,
    owner: &str,
    guard: &crate::review::publication::ProjectionLease,
) -> Result<bool, Error> {
    guard.check(context)?;
    // The owner is a policy revision, which only the files give.
    let state = Store::open(Path::new(&context.project_root))?.read_following_files()?;
    state.check(context)?;
    state.check_operations()?;
    let Some(plan) = pending(&state.operator)? else {
        return Ok(true);
    };
    let marker = &state.operator["integration_publication"];
    if current_owner(&state).as_deref() != Some(owner)
        || marker["proposal_id"] != json!(proposal)
        || marker["plan_digest"]
            != crate::json::fingerprint(&plan)
                .map_err(|_| Error::Invalid("connection publication encoding"))?
    {
        return Ok(false);
    }
    setup::resume_plan_guarded(context, &state.operator, &plan, Some(owner), guard)?;
    Ok(true)
}

/// Check under each publication writer, including after partial publication.
pub(super) fn check_owner(
    state: &super::State,
    expected: &Value,
    owner: Option<&str>,
) -> Result<(), Error> {
    // The owner is the policy revision the publication was staged for.
    if owner.is_some_and(|id| {
        state.policy_revision != id
            || state.operator["integration_publication"] != expected["integration_publication"]
    }) {
        return Err(Error::StaleSnapshot);
    }
    Ok(())
}

/// Generic setup resume must honor the same owner as activation resume.
pub(super) fn publication_owner<'a>(
    expected: &'a Value,
    activation: Option<&'a str>,
    native: bool,
) -> Result<Option<&'a str>, Error> {
    let marker = &expected["integration_publication"];
    if activation.is_none() && native && marker.is_object() {
        return marker["policy_revision"]
            .as_str()
            .map(Some)
            .ok_or(Error::StaleSnapshot);
    }
    Ok(activation)
}

/// A cached launcher can finish its own confirmed publication before resolving
/// its locator. Unknown locators and unrelated setup cause no host writes.
pub(crate) fn resume_launch(context: &Context, token: &str) -> Result<(), Error> {
    if !crate::mcp_connections::launcher::valid_token(token) {
        return Ok(());
    }
    crate::mcp_connections::launcher::private_state(Path::new(&context.project_root))?;
    let state = Store::open(Path::new(&context.project_root))?.read_checkpoint()?;
    state.check(context)?;
    state.check_operations()?;
    let marker = &state.operator["integration_publication"];
    if !marker.is_object() {
        return Ok(());
    }
    let Some(plan) = pending(&state.operator)? else {
        return Ok(());
    };
    let owns = [plan.previous.as_ref(), plan.desired.as_ref()]
        .into_iter()
        .flatten()
        .flat_map(|registration| registration.connections.iter())
        .filter(|(agent, _)| plan.affects(agent))
        .any(|(agent, owned)| {
            owned["launches"]
                .as_object()
                .into_iter()
                .flatten()
                .any(|(id, binding)| {
                    let old = plan
                        .previous
                        .as_ref()
                        .and_then(|r| r.connections.get(agent))
                        .and_then(|owned| owned["launches"].get(id));
                    let new = plan
                        .desired
                        .as_ref()
                        .and_then(|r| r.connections.get(agent))
                        .and_then(|owned| owned["launches"].get(id));
                    binding["token"] == token && old != new
                })
        });
    if !owns {
        return Ok(());
    }
    // Only a publication this launch owns reads the files for its revision.
    let state = Store::open(Path::new(&context.project_root))?.read_following_files()?;
    if let Some(owner) = current_owner(&state) {
        resume(
            context,
            state.operator["integration_publication"]["proposal_id"].as_str(),
            &owner,
            &|| Ok(()),
        )?;
    }
    Ok(())
}
