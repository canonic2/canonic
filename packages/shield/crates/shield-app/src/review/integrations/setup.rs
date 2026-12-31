//! Transport-neutral integration planning, exact review and publication.
use super::{
    IntegrationChoice, MAX_CONFIG, Plan, Registration, binary_digest, files, host_definition,
    mcp_after, native, pending, read_file, registration,
};
use crate::configuration::settings::Values;
use crate::{
    agents,
    review::{self, Context, Error, model::State},
};
use serde_json::{Value, json};
use std::path::Path;
mod connections;
mod scope;
use connections::prepare_connections;
pub(super) use connections::{Projection, is_launcher, prepare_configured};

/// Continue already confirmed work without asking the person to repeat setup.
/// Conflicting owned edits remain pending for a new, exact human review. An
/// explicit setup with nothing to continue looks again for upkeep that needs
/// no review, so the setup that follows asks only about the rest.
pub(in crate::review) fn resume_confirmed(context: &Context) -> Result<bool, Error> {
    resume_for_checked(context, true, &|| Ok(()))
}

#[cfg(test)]
pub(in crate::review) fn resume_for(context: &Context, explicit: bool) -> Result<bool, Error> {
    resume_for_checked(context, explicit, &|| Ok(()))
}

pub(in crate::review) fn resume_for_checked(
    context: &Context,
    explicit: bool,
    checkpoint: crate::review::Checkpoint<'_>,
) -> Result<bool, Error> {
    let meta = crate::review::project::metadata(&crate::review::project::checkpoint(context)?);
    if let Some(plan) = pending(&meta)? {
        if !explicit
            && context
                .agent
                .as_deref()
                .is_some_and(|agent| !plan.affects(agent))
        {
            return Ok(false);
        }
        return resume_plan(context, &meta, &plan, explicit, checkpoint);
    }
    if explicit {
        // Explicit setup waits for an eligible Hub adoption or agent-output
        // upkeep that startup maintenance deferred while the lease was busy.
        let _ = super::rebind::adopt_waiting(context, checkpoint);
        // A failure leaves its work to that setup, which reports the cause.
        let _ = super::agent_outputs::recheck_checked(context, checkpoint);
    }
    Ok(false)
}

fn resume_plan(
    context: &Context,
    metadata: &Value,
    plan: &Plan,
    explicit: bool,
    checkpoint: crate::review::Checkpoint<'_>,
) -> Result<bool, Error> {
    review::project::checkpoint(context)?;
    let publication = review::publication::ProjectionLease::acquire(
        Path::new(&context.project_root),
        checkpoint,
    )?;
    let current = review::project::checkpoint(context)?;
    if pending(&current.operator)?.is_none() {
        drop(publication);
        if explicit {
            let _ = super::agent_outputs::recheck_checked(context, checkpoint);
        }
        return Ok(false);
    }
    resume_plan_guarded(context, metadata, plan, None, &publication)?;
    Ok(true)
}

pub(in crate::review) fn resume_plan_guarded(
    context: &Context,
    metadata: &Value,
    plan: &Plan,
    activation: Option<&str>,
    publication: &review::publication::ProjectionLease,
) -> Result<(), Error> {
    plan.check_maintenance_binary()?;
    super::apply_owned_guarded(context, metadata, plan, &|| Ok(()), activation, publication)?;
    sync_prefix_rules_for(context, Some(plan), publication)
}

pub(in crate::review) fn desired(root: &Path) -> Result<Registration, Error> {
    launcher(root, None)
}

fn launcher(root: &Path, compare: Option<&Registration>) -> Result<Registration, Error> {
    // Hooks and servers carry an explicit selection project-relative; one
    // outside the project cannot be named portably.
    crate::layout::launch_args(root)?;
    let binary = std::env::current_exe()?.canonicalize()?;
    // Claude expands environment placeholders in command and argument strings.
    for path in [&binary, root] {
        if path
            .to_str()
            .is_none_or(|s| s.contains('$') || s.contains('\0'))
        {
            return Err(Error::Invalid(
                "integration paths must be UTF-8 without environment placeholders",
            ));
        }
    }
    let compare = compare.filter(|prior| prior.binary == binary);
    Ok(Registration {
        binary_digest: match compare {
            Some(prior) => prior.binary_digest.clone(),
            None => binary_digest(&binary)?,
        },
        entry: agents::ADAPTERS
            .iter()
            .find(|a| a.spec().mcp_path.is_none())
            .map(|a| crate::json::parse(a.mcp_entry(&binary, root, &[]).as_bytes()))
            .transpose()
            .map_err(|_| Error::Invalid("invalid adapter MCP entry"))?
            .unwrap_or(Value::Null),
        binary,
        version: compare.map_or_else(
            || env!("CARGO_PKG_VERSION").into(),
            |prior| prior.version.clone(),
        ),
        agents: std::collections::BTreeMap::new(),
        mcp_surfaces: std::collections::BTreeMap::new(),
        interceptor: None,
        default_mode: std::collections::BTreeMap::new(),
        approved_tools: None,
        connections: std::collections::BTreeMap::new(),
        claude_mcp_permissions: std::collections::BTreeMap::new(),
        codex_mcp_permissions: std::collections::BTreeMap::new(),
        codex_write_roots: std::collections::BTreeSet::new(),
        access_roots: std::collections::BTreeMap::new(),
        definition: None,
    })
}

#[cfg(test)]
pub(in crate::review) fn prepare(
    root: &Path,
    meta: &Value,
    choice: IntegrationChoice,
) -> Result<Option<Plan>, Error> {
    prepare_with(root, meta, choice, false, None, true, false)
}

#[cfg(test)]
pub(in crate::review) fn prepare_initial(
    root: &Path,
    choice: IntegrationChoice,
) -> Result<Option<Plan>, Error> {
    prepare_approving(root, &json!({}), choice, true, None, true)
}

/// Prepare with the operator's tool approvals; `None` keeps the saved ones,
/// or the defaults for a first setup. `handover` drops the records of direct
/// installations the publisher replaces, leaving their files in place.
pub(in crate::review) fn prepare_approving(
    root: &Path,
    meta: &Value,
    choice: IntegrationChoice,
    initial: bool,
    approved: Option<Vec<String>>,
    handover: bool,
) -> Result<Option<Plan>, Error> {
    if initial && matches!(choice, IntegrationChoice::Keep) {
        return Ok(None);
    }
    prepare_with(root, meta, choice, initial, approved, handover, false)
}

pub(in crate::review) fn prepare_with(
    root: &Path,
    meta: &Value,
    choice: IntegrationChoice,
    initial: bool,
    approved: Option<Vec<String>>,
    handover: bool,
    repair_hooks: bool,
) -> Result<Option<Plan>, Error> {
    prepare_selection(
        root,
        meta,
        choice,
        if initial {
            Purpose::Initial
        } else {
            Purpose::Review
        },
        approved,
        handover,
        repair_hooks,
    )
}

#[derive(Clone, Copy)]
enum Purpose {
    Initial,
    Review,
    Compare,
}

/// Compare the rendered installation without hashing the same executable
/// path. Never release this comparison plan for publication or approval.
pub(in crate::review) fn current(
    root: &Path,
    state: &State,
    choice: IntegrationChoice,
) -> Result<bool, Error> {
    if state.operator["integration"].is_null() || pending(&state.operator)?.is_some() {
        return Ok(false);
    }
    let Some(mut plan) = prepare_selection(
        root,
        &state.operator,
        choice,
        Purpose::Compare,
        None,
        true,
        false,
    )?
    else {
        return Ok(false);
    };
    with_default_modes(root, &state.settings, choice, Some(&mut plan));
    if plan.previous != plan.desired {
        return Ok(false);
    }
    let preview = setup_preview(root, Some(&mut plan))?;
    Ok(preview["private_definition_access"].is_null()
        && crate::review::admin::changed_files(&preview["files"])
            .next()
            .is_none())
}

fn prepare_selection(
    root: &Path,
    meta: &Value,
    choice: IntegrationChoice,
    purpose: Purpose,
    approved: Option<Vec<String>>,
    handover: bool,
    repair_hooks: bool,
) -> Result<Option<Plan>, Error> {
    let canonical_root = root.canonicalize()?;
    let root = canonical_root.as_path();
    if let Some(plan) = pending(meta)? {
        return retained_plan(root, meta, choice, plan).map(Some);
    }
    let mut previous = registration(meta)?;
    if matches!(choice, IntegrationChoice::Keep) {
        return Ok(None);
    }
    check_retired_publisher(choice, previous.as_ref())?;
    let compare = previous
        .as_ref()
        .filter(|_| matches!(purpose, Purpose::Compare));
    let fresh = matches!(choice, IntegrationChoice::Agents(_))
        .then(|| launcher(root, compare))
        .transpose()?;
    choice.check_routes()?;
    let approved = approved
        .or_else(|| previous.as_ref()?.approved_tools.clone())
        .unwrap_or_else(review::mcp::default_approved);
    let requested = choice;
    let (choice, scope_reason) =
        scope::selection(choice, previous.as_ref(), fresh.as_ref(), &approved)?;
    if repair_hooks && scope_reason.is_some() {
        return Err(Error::Invalid(
            "The Shield executable or tool approvals changed for several agents. Review the shared update for all affected agents before repairing individual hooks.",
        ));
    }
    let targets = selected_targets(choice);
    let shared = choice.host().is_some()
        || agents::ADAPTERS
            .iter()
            .any(|a| a.spec().mcp_path.is_none() && choice.contains(a.spec().id));
    let before = if shared { read_file(root)? } else { None };
    if matches!(purpose, Purpose::Initial)
        && previous.is_none()
        && !matches!(choice, IntegrationChoice::RemoveAgents(_))
    {
        previous = capture_initial(root, choice, before.as_deref())?;
    }
    let mut desired = next_registration(previous.as_ref(), fresh, &approved, choice);
    let handed_over = handed_over(previous.as_ref(), choice, handover);
    check_handed_over_plugin(previous.as_ref(), &handed_over)?;
    // Reconcile as if Shield never recorded the handed-over installations,
    // so it leaves their native entries alone.
    let mut planned = previous.clone();
    for registration in [&mut desired, &mut planned].into_iter().flatten() {
        for agent in &handed_over {
            registration.agents.remove(agent);
        }
    }
    let mut files = Vec::new();
    let file_choice = file_selection(choice, requested, previous.as_ref())?;
    prepare_files(
        root,
        file_choice,
        planned.as_ref(),
        desired.as_mut(),
        &approved,
        &handed_over,
        &mut files,
        repair_hooks,
    )?;
    check_desired(choice, &handed_over, &mut desired)?;
    if desired.is_none() && previous.is_none() {
        return Ok(None);
    }
    let after = shared_after(
        choice,
        shared,
        before.as_deref(),
        planned.as_ref(),
        desired.as_ref(),
        repair_hooks,
    )?;
    let (after, policy_revision, claude_mcp_bindings, codex_mcp_bindings) = prepare_connections(
        root,
        &after,
        planned.as_ref(),
        desired.as_mut(),
        &mut files,
        &targets,
    )?;
    let after = planned_mcp(before.as_deref(), after)?;
    let plan = Plan {
        targets: Some(targets),
        scope_reason,
        policy_revision,
        prefix_review: None,
        before,
        after,
        previous,
        desired,
        files,
        handed_over,
        claude_mcp_bindings,
        codex_mcp_bindings,
    };
    super::maintenance::validate(&plan)?;
    Ok(Some(plan))
}

/// Preserve unchanged shared text and bound the rendered MCP configuration.
fn planned_mcp(before: Option<&str>, after: String) -> Result<String, Error> {
    let after = super::reconcile::planned(".mcp.json", before, Some(after)).unwrap_or_default();
    if after.len() as u64 > MAX_CONFIG {
        return Err(Error::Invalid("MCP configuration exceeds limit"));
    }
    Ok(after)
}

fn shared_after(
    choice: IntegrationChoice,
    shared: bool,
    before: Option<&str>,
    planned: Option<&Registration>,
    desired: Option<&Registration>,
    repair_hooks: bool,
) -> Result<String, Error> {
    let repair_shared = repair_hooks
        && agents::ADAPTERS
            .iter()
            .any(|adapter| adapter.spec().mcp_path.is_none() && choice.contains(adapter.spec().id));
    if shared {
        mcp_after(before, planned, desired, repair_shared)
    } else {
        Ok(String::new())
    }
}

fn check_desired(
    choice: IntegrationChoice,
    handed_over: &[String],
    desired: &mut Option<Registration>,
) -> Result<(), Error> {
    if let Some(definition) = desired.as_ref().and_then(|r| r.definition.as_ref())
        && handed_over.iter().any(|id| !definition.covers(id))
    {
        return Err(Error::Invalid(
            "Hub does not publish hooks for every direct installation. Keep the existing setup or review removal of the omitted agent first.",
        ));
    }
    check_hub_alone(choice, desired.as_ref())?;
    if desired.as_ref().is_some_and(|registration| {
        registration.agents.is_empty()
            && registration.mcp_surfaces.is_empty()
            && registration.definition.is_none()
            && registration.interceptor.is_none()
    }) {
        *desired = None;
    }
    Ok(())
}

fn check_retired_publisher(
    choice: IntegrationChoice,
    previous: Option<&Registration>,
) -> Result<(), Error> {
    if choice.contains(host_definition::BOX.id)
        && previous
            .and_then(|registration| registration.definition.as_ref())
            .is_none_or(|definition| definition.host() != &host_definition::BOX)
    {
        return Err(Error::Invalid(
            "no retired publisher definition is registered",
        ));
    }
    Ok(())
}

/// Refuse an installation whose result records Hub next to a direct
/// installation of an agent Hub publishes to: both would publish Shield entries
/// to that agent. The selection check cannot see installations already recorded.
fn check_hub_alone(choice: IntegrationChoice, desired: Option<&Registration>) -> Result<(), Error> {
    // Removal stays available for a record that already holds both.
    if matches!(choice, IntegrationChoice::Agents(_))
        && let Some(registration) = desired
        && let Some(definition) = &registration.definition
        && definition.host() == &host_definition::HUB
        && (registration
            .agents
            .keys()
            .any(|agent| definition.covers(agent))
            || !registration.mcp_surfaces.is_empty())
    {
        if choice.host() == Some(&host_definition::HUB)
            && registration.agents.contains_key("copilot-cli")
        {
            return Err(Error::Invalid(
                "Remove the direct Copilot installation with shield mcp setup --remove --agent copilot-cli before setting up Hub",
            ));
        }
        if choice.host() == Some(&host_definition::HUB) && !registration.mcp_surfaces.is_empty() {
            return Err(Error::Invalid(
                "Remove direct MCP-only registrations with shield mcp setup --remove --agent <agent> before setting up Hub",
            ));
        }
        return Err(Error::Invalid(
            "Hub covers this project's agents; set them up with --agent hub, or remove Hub first with --remove --agent hub",
        ));
    }
    Ok(())
}

/// Shared-launcher review does not select an omitted SDK-to-native migration.
fn file_selection(
    choice: IntegrationChoice,
    requested: IntegrationChoice,
    previous: Option<&Registration>,
) -> Result<IntegrationChoice, Error> {
    match choice {
        IntegrationChoice::Agents(selected)
            if !requested.contains("claude")
                && previous.is_some_and(|r| r.interceptor.is_some()) =>
        {
            Ok(IntegrationChoice::Agents(
                selected & !IntegrationChoice::bits(&["claude"])?,
            ))
        }
        _ => Ok(choice),
    }
}

fn selected_targets(choice: IntegrationChoice) -> Vec<String> {
    host_definition::RECEIPT_HOSTS
        .into_iter()
        .map(|host| host.id)
        .chain(canonic_agent_kit::SURFACES.iter().map(|s| s.id))
        .filter(|id| choice.contains(id))
        .map(str::to_owned)
        .collect()
}

fn retained_plan(
    root: &Path,
    meta: &Value,
    choice: IntegrationChoice,
    plan: Plan,
) -> Result<Plan, Error> {
    super::validate_pending_ownership(meta)?;
    files::validate_plan_recovery(root, &plan)?;
    if plan.touches_shared() {
        super::reconcile::reconcile(
            ".mcp.json",
            plan.before.as_deref(),
            super::shared_after(&plan),
            read_file(root)?.as_deref(),
        )?;
    }
    if !matches!(choice, IntegrationChoice::Keep) {
        return Err(Error::Invalid(
            "a confirmed setup is unfinished; review or cancel it through mcp_setup before selecting another change",
        ));
    }
    Ok(plan)
}

fn next_registration(
    previous: Option<&Registration>,
    mut fresh: Option<Registration>,
    approved: &[String],
    choice: IntegrationChoice,
) -> Option<Registration> {
    if !choice.contains("claude")
        && let Some((fresh, previous)) = fresh.as_mut().zip(previous)
    {
        fresh.entry.clone_from(&previous.entry);
    }
    let mut next = previous.cloned().or_else(|| fresh.clone());
    if let (Some(next), Some(fresh)) = (&mut next, fresh) {
        next.binary = fresh.binary;
        next.binary_digest = fresh.binary_digest;
        next.version = fresh.version;
        next.entry = fresh.entry;
        next.approved_tools = Some(approved.to_vec());
    }
    next
}

/// The direct installations transferred to the selected publisher.
/// Hub publishes the current `OpenCode` plugin and keeps a file with other
/// contents, so an outdated direct installation can't pass to it unchanged.
pub(in crate::review) fn check_handed_over_plugin(
    previous: Option<&Registration>,
    handed_over: &[String],
) -> Result<(), Error> {
    let id = "opencode";
    let outdated = handed_over.iter().any(|agent| agent == id)
        && previous
            .and_then(|registration| registration.agents.get(id))
            .zip(agents::find(id))
            .is_some_and(|(installed, adapter)| {
                let current = adapter.hook_group("");
                installed.groups.values().any(|group| *group != current)
            });
    if outdated {
        return Err(Error::Invalid(
            "Shield's OpenCode plugin is out of date. Update it with `shield mcp setup --agent opencode`, then run this setup again.",
        ));
    }
    Ok(())
}

pub(in crate::review) fn handed_over(
    previous: Option<&Registration>,
    choice: IntegrationChoice,
    handover: bool,
) -> Vec<String> {
    handed_over_with(previous, choice, handover, |agent| {
        agents::find(agent).is_some_and(agents::AgentAdapter::supports_hub_handover)
    })
}

fn handed_over_with(
    previous: Option<&Registration>,
    choice: IntegrationChoice,
    handover: bool,
    supports_hub_handover: impl Fn(&str) -> bool,
) -> Vec<String> {
    match previous {
        Some(registration)
            if (handover || choice.host() == Some(&host_definition::HUB))
                && matches!(choice, IntegrationChoice::Agents(_))
                && choice.host().is_some() =>
        {
            registration
                .agents
                .keys()
                .filter(|agent| !choice.contains(agent))
                // A retained Hub definition may deliberately omit an optional
                // host. Keep its direct installation until Hub covers it.
                .filter(|agent| {
                    registration.definition.as_ref().is_none_or(|definition| {
                        definition.host() != &host_definition::HUB || definition.covers(agent)
                    })
                })
                .filter(|agent| supports_hub_handover(agent))
                .cloned()
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Plan native and publisher files, then keep only the default modes of agents the
/// desired record still covers. `handed_over` names the direct installations
/// moving to the selected publisher.
#[expect(
    clippy::too_many_arguments,
    reason = "one planning pass over native, MCP and publisher files"
)]
pub(in crate::review) fn prepare_files(
    root: &Path,
    choice: IntegrationChoice,
    previous: Option<&Registration>,
    mut desired: Option<&mut Registration>,
    approved: &[String],
    handed_over: &[String],
    files: &mut Vec<files::Change>,
    repair_hooks: bool,
) -> Result<(), Error> {
    prepare_native(
        root,
        choice,
        previous,
        desired.as_deref_mut(),
        approved,
        files,
        repair_hooks,
    )?;
    super::mcp_surfaces::prepare(root, choice, previous, desired.as_deref_mut(), files)?;
    prepare_host(
        root,
        choice,
        previous,
        desired.as_deref_mut(),
        approved,
        handed_over,
        files,
    )?;
    let replace_legacy = choice.contains("claude")
        || (desired.as_ref().is_some_and(|r| r.native_covers("claude"))
            && previous.is_none_or(|r| !r.native_covers("claude")));
    super::legacy::prepare(
        root,
        previous,
        desired.as_deref_mut(),
        replace_legacy,
        files,
    )?;
    if let Some(registration) = desired {
        let covered: Vec<String> = registration
            .default_mode
            .keys()
            .filter(|agent| {
                registration.covers(agent)
                    || !(choice.contains(agent)
                        || choice.host().is_some()
                            && agents::find(agent)
                                .is_some_and(agents::AgentAdapter::supports_published_hooks))
            })
            .cloned()
            .collect();
        registration
            .default_mode
            .retain(|agent, _| covered.contains(agent));
    }
    Ok(())
}

/// Add each native adapter's hooks, MCP entry and settings to the plan:
/// installed, refreshed or removed only when selected. Omitted records stay intact.
pub(in crate::review) fn prepare_native(
    root: &Path,
    choice: IntegrationChoice,
    previous: Option<&Registration>,
    mut desired: Option<&mut Registration>,
    approved: &[String],
    files: &mut Vec<files::Change>,
    repair_hooks: bool,
) -> Result<(), Error> {
    let removing = matches!(choice, IntegrationChoice::RemoveAgents(_));
    for adapter in agents::ADAPTERS {
        let agent = adapter.spec().id;
        let old = previous.and_then(|r| r.agents.get(agent));
        if !choice.contains(agent) {
            continue;
        }
        // Removal reaches here only for selected agents, which are removed.
        let retain = !removing;
        let binary = desired
            .as_deref()
            .filter(|_| retain)
            .map(|r| r.binary.clone());
        let installation = native::prepare(
            root,
            agent,
            old,
            binary.as_deref(),
            approved,
            files,
            repair_hooks,
        )?;
        if let (Some(r), Some(installation)) = (desired.as_deref_mut(), installation) {
            r.agents.insert(agent.into(), installation);
        } else if removing && let Some(r) = desired.as_deref_mut() {
            r.agents.remove(agent);
        }
    }
    // A later installation can invalidate an omitted adapter's supported
    // runtime contract. Validate the complete desired set against the final
    // projected files, including edits staged by another adapter above.
    if let Some(registration) = desired.as_deref() {
        for adapter in agents::ADAPTERS {
            if registration.agents.contains_key(adapter.spec().id) {
                adapter.check_native_setup(root, &|name| {
                    files
                        .iter()
                        .find(|change| change.path == name)
                        .map(|change| change.after.clone())
                })?;
            }
        }
    }
    Ok(())
}

/// Add the publisher's MCP definition to the plan: written when its host is
/// selected, replacing the other host's owned definition, or removed on
/// request. Omitted definitions are preserved without inspection.
pub(in crate::review) fn prepare_host(
    root: &Path,
    choice: IntegrationChoice,
    previous: Option<&Registration>,
    desired: Option<&mut Registration>,
    approved: &[String],
    handed_over: &[String],
    files: &mut Vec<files::Change>,
) -> Result<(), Error> {
    let old = previous.and_then(|r| r.definition.as_ref());
    let removing = matches!(choice, IntegrationChoice::RemoveAgents(_));
    // Removal acts on the owned host when selected; removing one host never
    // removes the other's definition.
    let host = if removing {
        old.map(host_definition::Definition::host)
            .filter(|host| choice.contains(host.id))
    } else {
        choice.host()
    };
    let (Some(host), Some(desired)) = (host, desired) else {
        return Ok(());
    };
    let binary = (!removing).then_some(desired.binary.as_path());
    desired.definition =
        host_definition::prepare(host, root, old, binary, Some(handed_over), approved, files)?;
    Ok(())
}

pub(in crate::review) fn capture_initial(
    root: &Path,
    choice: IntegrationChoice,
    before: Option<&str>,
) -> Result<Option<Registration>, Error> {
    let mut captured = desired(root)?;
    for adapter in agents::ADAPTERS {
        let agent = adapter.spec().id;
        if choice.contains(agent) {
            let mcp_present = adapter.spec().mcp_path.is_none()
                && before.is_some_and(|bytes| {
                    crate::json::parse(bytes.as_bytes())
                        .is_ok_and(|v| v["mcpServers"]["shield"] == captured.entry)
                });
            if let Some(existing) =
                native::capture_matching(root, agent, &captured.binary, mcp_present)?
            {
                captured.agents.insert(agent.into(), existing);
            }
        }
    }
    for surface in canonic_agent_kit::SURFACES {
        let id = surface.id;
        if super::mcp_surfaces::is_mcp_only(id)
            && choice.contains(id)
            && let Some(existing) = super::mcp_surfaces::capture_matching(root, id)?
        {
            captured.mcp_surfaces.insert(id.into(), existing);
        }
    }
    Ok((!captured.agents.is_empty() || !captured.mcp_surfaces.is_empty()).then_some(captured))
}

/// Carry legacy default modes through integration maintenance.
pub(in crate::review) fn with_default_modes(
    root: &Path,
    settings: &Values,
    selected: IntegrationChoice,
    plan: Option<&mut Plan>,
) {
    let Some(plan) = plan else {
        return;
    };
    if review::uses_explicit_policy(root) {
        if let Some(desired) = plan.desired.as_mut() {
            desired.default_mode.clear();
        }
        return;
    }
    let needed = crate::agents::ADAPTERS
        .iter()
        .filter(|adapter| adapter.spec().needs_default_mode);
    if let Some(previous) = plan.previous.as_mut() {
        for adapter in needed.clone() {
            let id = adapter.spec().id;
            if let Some(named) = settings
                .default_mode
                .get(id)
                .filter(|_| previous.covers(id))
            {
                previous.default_mode.insert(id.into(), *named);
            }
        }
    }
    let Some(desired) = plan.desired.as_mut() else {
        return;
    };
    let removing = matches!(selected, IntegrationChoice::RemoveAgents(_));
    for adapter in needed {
        let id = adapter.spec().id;
        let chosen = !removing
            && (selected.contains(id)
                || (selected.host().is_some()
                    && adapter.supports_published_hooks()
                    && desired.covers(id)));
        let kept = plan.previous.as_ref().and_then(|r| r.default_mode.get(id));
        // An existing agent without a saved mode denies asks. A repair or
        // publisher transfer must not propose the first-install default.
        let mode = if chosen && !plan.previous.as_ref().is_some_and(|r| r.covers(id)) {
            Some(
                settings
                    .default_mode
                    .get(id)
                    .or(kept)
                    .copied()
                    .unwrap_or_else(|| adapter.initial_legacy_default_mode()),
            )
        } else {
            kept.filter(|_| desired.covers(id)).copied()
        };
        if let Some(mode) = mode {
            desired.default_mode.insert(id.into(), mode);
        }
    }
}

/// The review of a setup plan, including the agents' prefix rules.
pub(in crate::review) fn setup_preview(
    root: &Path,
    plan: Option<&mut Plan>,
) -> Result<Value, Error> {
    let enabled = crate::review::mode::current(root)?;
    let mut review = preview(root, plan.as_deref());
    let Some(plan) = plan else {
        return Ok(review);
    };
    if let Some(previous) = plan.previous.as_ref().and_then(|r| r.definition.as_ref()) {
        let host = previous.host();
        if plan.files.iter().any(|file| {
            file.before != file.after
                && file.before.as_ref().is_some_and(|before| {
                    (file.path == host.path && before != &previous.shared)
                        || (file.path == host.local_path && before != &previous.local)
                })
        }) {
            review["edited_definition"] = json!(true);
        }
    }
    let prefixes = super::prefix_rules::active(root).unwrap_or_default();
    let desired = plan.desired.as_ref();
    super::prefix_rules::preview_for(root, &mut review, desired, &prefixes, enabled, Some(plan));
    if plan.affects_definition()
        && let Some(definition) = desired.and_then(|registration| registration.definition.as_ref())
        && files::private_exposed(root, definition.host())
    {
        review["private_definition_access"] =
            json!("Restore owner-only access to the private Shield publisher definition.");
    }
    if crate::review::uses_explicit_policy(root) {
        plan.bind_prefix_review(&review);
    }
    Ok(review)
}

/// The publisher rows of an integration review. A switch between hosts shows
/// the old host removed and the new one added.
fn host_rows(p: &Plan) -> Vec<Value> {
    let before = p.previous.as_ref().and_then(|r| r.definition.as_ref());
    let after = p.desired.as_ref().and_then(|r| r.definition.as_ref());
    host_definition::RECEIPT_HOSTS
        .into_iter()
        .filter(|_| p.affects_definition())
        .filter_map(|host| {
            let before = before.filter(|d| d.host() == host);
            let after = after.filter(|d| d.host() == host);
            let change = match (before, after) {
                (None, None) => return None,
                (None, Some(_)) => "added",
                (Some(_), None) => "removed",
                (Some(b), Some(a)) if b == a => "unchanged",
                _ => "updated",
            };
            Some(json!({"agent":host.id,"change":change,"mcp_server":"shield"}))
        })
        .collect()
}

fn mcp_only_rows(p: &Plan) -> Vec<Value> {
    canonic_agent_kit::SURFACES
        .iter()
        .map(|s| s.id)
        .filter(|id| super::mcp_surfaces::is_mcp_only(id) && p.affects(id))
        .filter_map(|agent| {
            let before = p.previous.as_ref().and_then(|r| r.mcp_surfaces.get(agent));
            let after = p.desired.as_ref().and_then(|r| r.mcp_surfaces.get(agent));
            let change = match (before, after) {
                (None, None) => return None,
                (None, Some(_)) => "added",
                (Some(_), None) => "removed",
                (Some(b), Some(a)) if b == a => "unchanged",
                _ => "updated",
            };
            Some(json!({
                "agent": agent,
                "change": change,
                "hooks": [],
                "removed_hooks": [],
                "mcp_server": "shield",
                "mcp_ownership": "shield",
                "mcp_only": true
            }))
        })
        .collect()
}

fn default_mode_preview(p: &Plan) -> serde_json::Map<String, Value> {
    crate::agents::ADAPTERS
        .iter()
        .filter(|a| a.spec().needs_default_mode && p.affects(a.spec().id))
        .filter_map(|a| {
            let id = a.spec().id;
            let before = p.previous.as_ref().and_then(|r| r.default_mode.get(id));
            let after = p.desired.as_ref().and_then(|r| r.default_mode.get(id));
            before.or(after)?;
            Some((id.to_owned(), json!({"before":before,"after":after})))
        })
        .collect()
}

/// The operator review of an integration plan: each agent's hooks and MCP
/// server, the Codex default mode and every owned file's exact before/after.
pub(in crate::review) fn preview(root: &Path, plan: Option<&Plan>) -> Value {
    let Some(p) = plan else {
        return json!({"operation":"keep integrations"});
    };
    let host_rows = host_rows(p);
    let direct = p.desired.as_ref().is_some_and(|r| !r.agents.is_empty());
    let native = crate::agents::ADAPTERS
        .iter()
        .map(|a| a.spec().id)
        .filter(|agent| p.affects(agent))
        .filter_map(|agent| {
            let before = p
                .previous
                .as_ref()
                .and_then(|r| r.agents.get(agent))
                .map(|i| json!(i));
            let after = p
                .desired
                .as_ref()
                .and_then(|r| r.agents.get(agent))
                .map(|i| json!(i));
            let change = match (&before, &after) {
                (None, None) => return None,
                (None, Some(_)) => "added",
                (Some(_), None) if p.handed_over.iter().any(|id| id == agent) => "handed over",
                (Some(_), None) => "removed",
                (Some(b), Some(a)) if b == a => "unchanged",
                _ => "updated",
            };
            let shown = after.as_ref().or(before.as_ref())?;
            let hooks: Vec<_> = shown["groups"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(event, _)| event.clone())
                .collect();
            let removed_hooks: Vec<_> = if change == "updated" {
                before.as_ref().and_then(|row| row["groups"].as_object()).into_iter().flatten()
                    .filter(|(event, _)| !hooks.contains(event)).map(|(event, _)| event).collect()
            } else {
                Vec::new()
            };
            Some(
                json!({"agent":agent,"change":change,"hooks":hooks,"removed_hooks":removed_hooks,"mcp_server":"shield",
                "mcp_ownership":if shown["mcp_borrowed"] == true {"external"} else {"shield"}}),
            )
        });
    let host_next = host_rows
        .iter()
        .find(|row| row["change"] != "removed")
        .and_then(|row| row["agent"].as_str().and_then(host_definition::find))
        .map(|host| {
            json!({"agent":host.id,"label":host.label,"publish":host.publish,
            "hook_agents":p.desired.as_ref().and_then(|r| r.definition.as_ref()).map(|definition|
                agents::ADAPTERS.iter().map(|a| a.spec().id).filter(|id| definition.covers(id)).collect::<Vec<_>>()),
            "direct_installations":direct,"handed_over":p.handed_over})
        });
    let agents: Vec<_> = host_rows
        .into_iter()
        .chain(native)
        .chain(mcp_only_rows(p))
        .collect();
    let modes = default_mode_preview(p);
    let (tool_approvals, approval_changes) = tool_approval_preview(p);
    let binary_changed =
        p.previous
            .as_ref()
            .zip(p.desired.as_ref())
            .is_some_and(|(before, after)| {
                before.binary != after.binary || before.binary_digest != after.binary_digest
            });
    json!({
        "tool_approvals":tool_approvals,
        "approval_changes":approval_changes,
        "initial_tool_approvals":p.previous.is_none(),
        "maintenance_scope":{"targets":p.targets,"reason":p.scope_reason},
        "operation":if p.desired.is_some() {"set up agent integrations"} else {"remove Shield integrations"},
        "project":root,
        "host_path_warning":super::HOST_PATH_WARNING,
        "binary":p.desired.as_ref().or(p.previous.as_ref()).map(|r| &r.binary),
        "binary_changed":binary_changed,
        "previous_binary":p.previous.as_ref().map(|r| &r.binary),
        "binary_digest":p.desired.as_ref().map(|r| &r.binary_digest),
        "previous_binary_digest":p.previous.as_ref().map(|r| &r.binary_digest),
        "agents":agents,
        "host":host_next,
        "connections":p.desired.as_ref().map_or_default(|r|r.connections.iter().filter(|(agent,_)|p.affects(agent)).flat_map(|(agent,value)|value["review"].as_array().into_iter().flatten().map(move |row| {let mut row=row.clone();row["agent"]=json!(agent);row})).collect::<Vec<_>>()),
        "connection_changes":connection_changes(p),
        "claude_mcp_permission_changes":super::claude_permissions::changes(p),
        "codex_mcp_permission_changes":super::codex_permissions::changes(p),
        "default_modes":modes,
        "adopt_existing_entries":p.previous.is_some() && !crate::layout::enrolled(root),
        "files":preview_files(p),
    })
}

fn preview_files(plan: &Plan) -> Vec<Value> {
    // Publication leaves an absent shared MCP file absent when nothing goes in it.
    (plan.before.is_some() || !plan.after.is_empty())
        .then(|| json!({"path":".mcp.json","before":plan.before,"after":plan.after}))
        .into_iter()
        .chain(plan.files.iter().map(|change| json!(change)))
        .collect()
}

fn tool_approval_preview(p: &Plan) -> (Option<Value>, Value) {
    let tool_approvals = p
        .desired
        .as_ref()
        .and_then(|r| r.approved_tools.as_ref())
        .map(|approved| {
            let ask: Vec<_> = crate::review::mcp::tool_summaries()
                .into_iter()
                .map(|(name, _)| name)
                .filter(|name| !approved.contains(name))
                .collect();
            json!({"approved":approved,"ask":ask})
        });
    let approvals = |registration: &Option<Registration>| {
        registration
            .as_ref()
            .and_then(|r| r.approved_tools.as_ref())
            .cloned()
            .unwrap_or_default()
    };
    let before_approvals = approvals(&p.previous);
    let after_approvals = approvals(&p.desired);
    let approval_changes = json!({
        "added":after_approvals.iter().filter(|name| !before_approvals.contains(name)).collect::<Vec<_>>(),
        "removed":before_approvals.iter().filter(|name| !after_approvals.contains(name)).collect::<Vec<_>>()
    });
    (tool_approvals, approval_changes)
}

/// Describe a replacement in the review without changing the saved projection.
fn replaces_launcher(plan: &Plan, agent: &str, row: &Value) -> bool {
    if row["projection"] != "private Shield launcher" || row["enabled"] != true {
        return false;
    }
    let (Some(adapter), Some(alias)) = (agents::find(agent), row["alias"].as_str()) else {
        return false;
    };
    let source = match adapter.spec().mcp_path {
        None => plan.before.as_deref(),
        Some(path) => plan
            .files
            .iter()
            .find(|file| file.path == path)
            .and_then(|file| file.before.as_deref()),
    };
    source.is_some_and(|s| matches!(adapter.connection(s, alias), Ok(Some(_))))
}

fn connection_changes(plan: &Plan) -> Vec<Value> {
    let mut connections = std::collections::BTreeMap::new();
    for (index, registration) in [plan.previous.as_ref(), plan.desired.as_ref()]
        .into_iter()
        .enumerate()
    {
        for (agent, owned) in registration
            .into_iter()
            .flat_map(|r| &r.connections)
            .filter(|(agent, _)| plan.affects(agent))
        {
            for row in owned["review"].as_array().into_iter().flatten() {
                if let Some(id) = row["id"].as_str() {
                    connections.entry((agent, id)).or_insert([None, None])[index] = Some(row);
                }
            }
        }
    }
    connections
        .into_iter()
        .filter_map(|((agent, id), [before, after])| {
            let change = match (before, after) {
                (before, after) if before == after => return None,
                (None, Some(row)) if replaces_launcher(plan, agent, row) => "Replace",
                (None, _) => "Add",
                (_, None) => "Remove",
                _ => "Update",
            };
            Some(json!({"agent":agent,"id":id,"change":change,"before":before,"after":after}))
        })
        .collect()
}

/// Apply a confirmed plan, then bring prefix rules in line with the active
/// policy. `receipt` replaces the status receipt only when nothing was applied.
pub(in crate::review) fn finish(
    context: &Context,
    meta: &Value,
    plan: Option<&Plan>,
    receipt: Option<Value>,
) -> Result<Value, Error> {
    finish_checked(context, meta, plan, receipt, &|| Ok(()))
}

pub(in crate::review) fn finish_checked(
    context: &Context,
    meta: &Value,
    plan: Option<&Plan>,
    receipt: Option<Value>,
    checkpoint: crate::review::Checkpoint<'_>,
) -> Result<Value, Error> {
    review::project::checkpoint(context)?;
    let publication = review::publication::ProjectionLease::acquire(
        Path::new(&context.project_root),
        checkpoint,
    )?;
    finish_guarded(context, meta, plan, receipt, checkpoint, &publication)
}
pub(in crate::review) fn finish_guarded(
    context: &Context,
    meta: &Value,
    plan: Option<&Plan>,
    receipt: Option<Value>,
    checkpoint: crate::review::Checkpoint<'_>,
    publication: &review::publication::ProjectionLease,
) -> Result<Value, Error> {
    publication.check(context)?;
    if let Some(plan) = plan
        && let Err(error) =
            super::apply_owned_guarded(context, meta, plan, checkpoint, None, publication)
    {
        if pending(&crate::review::project::metadata(
            &crate::review::project::checkpoint(context)?,
        ))?
        .is_none()
        {
            return Err(error);
        }
        let mut receipt = crate::review::project::status(context)?;
        receipt["setup_error"] = json!(error.to_string());
        receipt["repair_route"] = json!("mcp_setup");
        receipt["repair_arguments"] = json!({"pending":"review"});
        receipt["pending_setup"] = json!({"review":{"tool":"mcp_setup","arguments":{"pending":"review"}},"cancel":{"tool":"mcp_setup","arguments":{"pending":"cancel"}}});
        return Ok(receipt);
    }
    let synced = if plan.is_some() {
        sync_prefix_rules_for(context, plan, publication)
    } else {
        Ok(())
    };
    let mut receipt = match receipt {
        Some(receipt) if plan.is_none() => receipt,
        _ => crate::review::project::status(context)?,
    };
    if let Err(error) = synced {
        receipt["setup_error"] = json!(error.to_string());
        receipt["repair_route"] = json!("mcp_setup");
        receipt["next_action"] = json!(
            "Review agent setup in this session. The integration publication is settled; this separate prefix-rule failure is not a pending setup conflict."
        );
    }
    if let Some(plan) = plan {
        receipt["maintenance_scope"] = json!({"targets":plan.targets,"reason":plan.scope_reason});
        if !plan.handed_over.is_empty() {
            receipt["handed_over"] = json!(plan.handed_over);
        }
    }
    Ok(receipt)
}

/// Write only the prefix rules covered by this setup's review.
fn sync_prefix_rules_for(
    context: &Context,
    plan: Option<&Plan>,
    publication: &review::publication::ProjectionLease,
) -> Result<(), Error> {
    publication.check(context)?;
    // Automatic maintenance has no review to bind; the agent output upkeep
    // that follows it publishes the prefix rules from the policy files.
    if plan.is_some_and(Plan::automatic) {
        return Ok(());
    }
    let root = Path::new(&context.project_root);
    let Ok((state, evaluator)) =
        super::Store::open(root).and_then(|store| store.read_current_evaluated())
    else {
        return Ok(());
    };
    // The evaluator is the policy files' own plan, which requests follow.
    state.check(context)?;
    let meta = crate::review::project::metadata(&state);
    super::prefix_rules::sync_effective(
        context,
        &meta,
        &evaluator,
        state.settings.enabled(),
        plan,
        plan.and_then(|plan| plan.prefix_review.as_deref()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration;
    use review::session_modes::{self, Mode};

    const PREFIX_FILE: &str = ".codex/rules/shield.rules";

    fn github_fixture(list_decision: &str, overrides: &Value) -> configuration::Bundle {
        let list = json!([{"one_of":["issue","pr"]}, "list"]);
        let rules = json!([
            {"id":"issue-pr-list","decision":list_decision,
             "agents":{"codex":{"prefixes":[["gh",["issue","pr"],"list"]]}},
             "conditions":{"domain":"argv","executable":"gh","arguments":{"kind":"sequence","prefix":list,"rest":{"kind":"none"}}}},
            {"id":"read-options","decision":"allow",
             "conditions":{"domain":"argv","executable":"gh","arguments":{"kind":"options","prefix":["pr","list"],"flags":[],
                 "values":["--limit","-R","--json"],"operands":false}}},
            {"id":"auth-status","decision":"allow",
             "conditions":{"domain":"argv","executable":"gh","arguments":{"kind":"exact","values":["auth","status"]}}},
            {"id":"review-destination","decision":"ask",
             "conditions":{"domain":"argv","executable":"gh","arguments":{"kind":"exact","values":["pr","list","--repo","acme/other"]}}},
            {"id":"denied-destination","decision":"deny",
             "conditions":{"domain":"argv","executable":"gh","arguments":{"kind":"exact","values":["pr","list","--repo","acme/denied"]}}},
            {"id":"scoped-deny","decision":"deny",
             "conditions":{"domain":"argv","executable":"gh","arguments":{"kind":"exact","values":["pr","list","-R","acme/repo","--json","blocked"]},
                  "cwd":{"exact":{"root":"project","path":"restricted"}}}}
        ]);
        let pack = json!({"schema_version":2,"kind":"pack","id":"acme/github","version":"1.0.0",
            "description":"Review GitHub list commands","license":"MIT","maintainers":["Acme"],
            "engines":{"shield":env!("CARGO_PKG_VERSION")},
            "capabilities":["agent-outputs-v1","argument-rules-v1","location-v1","structured-rules-v1"],"rules":rules});
        let config = json!({"schema_version":2,"packs":[{"id":"acme/github","version":"1.0.0",
            "path":"github.yml","overrides":overrides}],
            "access_paths":{"write":["."],"deny_write":["excluded.txt"]}});
        configuration::Bundle::capture(&config.to_string(), &[pack.to_string()], None).unwrap()
    }

    #[test]
    fn explicit_codex_prefix_review_publishes_only_effective_pack_outputs() {
        for (decision, override_, published) in [
            ("allow", json!({}), true),
            ("ask", json!({}), false),
            ("allow", json!({"issue-pr-list":"ask"}), false),
            ("allow", json!({"issue-pr-list":"deny"}), false),
            ("allow", json!({"issue-pr-list":"off"}), false),
        ] {
            let root = assert_fs::TempDir::new().unwrap();
            let bundle = github_fixture(decision, &override_);
            let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
            let meta = review::project::metadata(&review::project::checkpoint(&context).unwrap());
            let mut plan = prepare(root.path(), &meta, IntegrationChoice::agent("codex")).unwrap();
            let review = setup_preview(root.path(), plan.as_mut()).unwrap();
            let path = root.path().join(PREFIX_FILE);
            assert!(!path.exists());
            if published {
                let prefixes = review["codex_prefixes"].as_array().unwrap();
                assert_eq!(prefixes.len(), 1, "{review}");
                assert_eq!(prefixes[0]["rule"], "issue-pr-list");
                assert_eq!(
                    prefixes[0]["pattern"],
                    json!([["gh"], ["issue", "pr"], ["list"]])
                );
            } else {
                assert!(review["codex_prefixes"].is_null(), "{review}");
            }
            let receipt = finish(&context, &meta, plan.as_ref(), None).unwrap();
            assert!(receipt["setup_error"].is_null(), "{receipt}");
            if published {
                let file = std::fs::read_to_string(&path).unwrap();
                assert_eq!(file.matches("prefix_rule(").count(), 1, "{file}");
                assert!(
                    file.contains(r#"["gh", ["issue", "pr"], "list"]"#),
                    "{file}"
                );
                check_pack_prefix_native_boundary(&context, root.path());
                std::fs::remove_file(&path).unwrap();
                let repeat =
                    review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
                assert!(repeat.optional_prefix_setup());
                let preview = repeat.public_review();
                assert_eq!(preview["codex_prefix_count"], 1);
                assert_eq!(preview["files"].as_array().unwrap().len(), 1);
                let run = review::operator::integrations::json_setup;
                let result = run(root.path(), &[]).unwrap();
                assert_eq!(result["setup_status"], "unchanged");
                assert!(
                    result["advisories"][0]
                        .as_str()
                        .unwrap()
                        .contains("shield setup")
                );
                assert!(run(root.path(), &["codex".into()]).is_err());
                assert!(!path.exists());
                std::fs::write(&path, "foreign").unwrap();
                let conflict =
                    review::admin::prepare(&context, "setup", &json!({}), &|| Ok(())).unwrap();
                assert!(!conflict.optional_prefix_setup());
            } else {
                assert!(!path.exists());
            }
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one publish-and-repair scenario across two account homes"
    )]
    fn explicit_codex_executable_prefix_preserves_command_decisions() {
        const TEST: &str = concat!(
            module_path!(),
            "::explicit_codex_executable_prefix_preserves_command_decisions"
        );
        const PROJECT: &str = "SHIELD_TEST_CODEX_PREFIX_PROJECT";
        const PREVIOUS_EXECUTABLE: &str = "SHIELD_TEST_CODEX_PREVIOUS_EXECUTABLE";
        let path_in_home = |home: &Path| home.join(".local").join("bin").join("acme-tool");
        let Some(project) = std::env::var_os(PROJECT) else {
            let root = assert_fs::TempDir::new().unwrap();
            let mut previous_executable = None;
            // Publish and then repair the same project from two account homes.
            for _ in 0..2 {
                assert!(!shield_test_support::isolated_home_with(
                    TEST,
                    false,
                    |home| {
                        let mut child =
                            std::process::Command::new(std::env::current_exe().unwrap());
                        child.env(PROJECT, root.path());
                        if let Some(previous) = previous_executable.replace(path_in_home(home)) {
                            child.env(PREVIOUS_EXECUTABLE, previous);
                        }
                        child
                    }
                ));
            }
            return;
        };
        assert!(shield_test_support::isolated_home(TEST));
        let root = Path::new(&project);
        let portable = "~/.local/bin/acme-tool";
        let relative = "./vendor/bin/acme-test";
        let absolute = path_in_home(&std::env::home_dir().unwrap());
        let pack = json!({"schema_version":2,"kind":"pack","id":"acme/git","version":"1.0.0",
        "description":"Decide Git and Acme tool invocations","license":"MIT","maintainers":["Acme"],
        "engines":{"shield":env!("CARGO_PKG_VERSION")},
        "capabilities":["agent-outputs-v1","argument-rules-v1","codex-executable-prefixes-v1",
                        "codex-home-executable-prefixes-v1","codex-relative-executable-prefixes-v1",
                        "structured-rules-v1"],
        "codex_executable_prefixes":[["git"],[portable],[relative]],
        "rules":[
            {"id":"commit","decision":"allow",
                "agents":{"codex":{"prefixes":[["git","-C",".","commit","-m","acme"]]}},
                "conditions":{"domain":"argv","executable":"git",
                "arguments":{"kind":"exact","values":["-C",".","commit","-m","acme"]}}},
            {"id":"publish","decision":"ask","conditions":{"domain":"argv","executable":"git",
                "arguments":{"kind":"exact","values":["push"]}}},
            {"id":"private-log","decision":"deny","conditions":{"domain":"argv","executable":"git",
                "arguments":{"kind":"exact","values":["log","private"]}}},
            {"id":"inspect","decision":"allow","conditions":{"domain":"argv","executable":portable,
                "arguments":{"kind":"exact","values":["inspect"]}}},
            {"id":"publish-tool","decision":"ask","conditions":{"domain":"argv","executable":portable,
                "arguments":{"kind":"exact","values":["publish"]}}},
            {"id":"private-tool","decision":"deny","conditions":{"domain":"argv","executable":portable,
                "arguments":{"kind":"exact","values":["private"]}}}
        ]});
        let config = json!({"schema_version":2,"packs":[{"id":"acme/git","version":"1.0.0",
            "path":"git.yml"}],"access_paths":{"write":["."]}});
        let path = root.join(PREFIX_FILE);
        let previous = path
            .exists()
            .then(|| std::fs::read_to_string(&path).unwrap());
        let context = if previous.is_some() {
            let context = review::open(root).unwrap();
            let stale = native_receipt(&context, root, "git push", false);
            assert_eq!(stale["code"], "codex-prefix-drift", "{stale}");
            context
        } else {
            let bundle =
                configuration::Bundle::capture(&config.to_string(), &[pack.to_string()], None)
                    .unwrap();
            crate::review::mcp::initialize_fixture(root, &bundle)
        };
        let meta = review::project::metadata(&review::project::checkpoint(&context).unwrap());
        let mut plan = prepare(root, &meta, IntegrationChoice::agent("codex")).unwrap();
        let preview = setup_preview(root, plan.as_mut()).unwrap();
        assert_eq!(preview["prefix_files_changed"], true, "{preview}");
        let prefixes = preview["codex_prefixes"].as_array().unwrap();
        assert_eq!(prefixes.len(), 3, "{preview}");
        for pattern in [json!([["git"]]), json!([[portable]]), json!([[relative]])] {
            assert!(
                prefixes.iter().any(|prefix| prefix["pattern"] == pattern),
                "{preview}"
            );
        }
        if let Some(previous) = previous.as_deref() {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
        } else {
            assert!(!path.exists());
        }
        let receipt = finish(&context, &meta, plan.as_ref(), None).unwrap();
        assert!(receipt["setup_error"].is_null(), "{receipt}");
        let file = std::fs::read_to_string(path).unwrap();
        assert_eq!(file.matches("prefix_rule(").count(), 3, "{file}");
        assert!(file.contains(r#"pattern = ["git"]"#), "{file}");
        assert!(
            file.contains(&format!(r#"pattern = ["{relative}"]"#)),
            "{file}"
        );
        let quoted = serde_json::to_string(absolute.to_str().unwrap()).unwrap();
        assert!(
            file.contains(&format!(r#"pattern = [["{portable}", {quoted}]]"#)),
            "{file}"
        );
        if let Some(previous) = previous {
            assert!(!previous.contains(&quoted), "{previous}");
        }
        let ignore =
            std::fs::read_to_string(root.join(super::super::prefix_rules::CODEX_RULES_IGNORE))
                .unwrap();
        assert_eq!(ignore.lines().last(), Some("/shield.rules"));

        for (source, disposition, code) in [
            ("git -C . commit -m acme", "allowed", "policy-allow"),
            ("git push", "blocked", "approval-required"),
            ("git log private", "blocked", "policy-deny"),
            (
                "./vendor/bin/acme-test --filter one",
                "blocked",
                "approval-required",
            ),
            // Codex compares tokens literally, so this spelling has no prefix.
            (
                "vendor/bin/acme-test --filter one",
                "allowed",
                "host-policy",
            ),
            ("other unclassified", "allowed", "host-policy"),
        ] {
            let receipt = native_receipt(&context, root, source, false);
            assert_eq!(receipt["disposition"], disposition, "{source}: {receipt}");
            assert_eq!(receipt["code"], code, "{source}: {receipt}");
        }
        for source in ["git unclassified", "git -C $UNKNOWN commit -m acme"] {
            let receipt = native_receipt(&context, root, source, false);
            assert_eq!(receipt["disposition"], "blocked", "{source}: {receipt}");
        }
        #[cfg(unix)]
        {
            let quote = |path: &str| format!("'{}'", path.replace('\'', "'\\''"));
            let executable = quote(absolute.to_str().unwrap());
            for (argument, code) in [
                ("inspect", "policy-allow"),
                ("publish", "approval-required"),
                ("private", "policy-deny"),
                ("unclassified", "approval-required"),
            ] {
                let source = format!("{executable} {argument}");
                let receipt = native_receipt(&context, root, &source, false);
                assert_eq!(receipt["code"], code, "{source}: {receipt}");
            }
            let unknown_home =
                native_receipt(&context, root, &format!("{portable} inspect"), false);
            assert_eq!(unknown_home["code"], "request-rewrite", "{unknown_home}");
            let unrelated =
                native_receipt(&context, root, "/opt/acme/bin/acme-tool inspect", false);
            assert_eq!(unrelated["code"], "host-policy", "{unrelated}");
            if let Ok(old_executable) = std::env::var(PREVIOUS_EXECUTABLE) {
                let stale = format!("{} inspect", quote(&old_executable));
                let receipt = native_receipt(&context, root, &stale, false);
                assert_eq!(receipt["code"], "approval-required", "{receipt}");
            }
        }
    }

    /// Codex's hook input omits the command's workdir. Commands a published
    /// prefix covers are decided by policy in the reported session cwd.
    #[test]
    fn explicit_codex_prefix_decides_covered_commands_in_the_session_cwd() {
        let root = assert_fs::TempDir::new().unwrap();
        let read = |repository: Value| {
            json!({"kind":"options","prefix":[{"one_of":["issue","pr"]},{"one_of":["list","view"]}],
                "flags":["--comments"],"values":[repository,"--json","--search","--state"],"operands":true})
        };
        let options = read(json!("-R"));
        let mut scoped_options = read(json!({"name":"-R","match":"acme/repo"}));
        scoped_options["require_any"] = json!(["-R"]);
        let pack = json!({"schema_version":2,"kind":"pack","id":"acme/github","version":"1.0.0",
            "description":"Review explicitly scoped GitHub reads","license":"MIT","maintainers":["Acme"],
            "engines":{"shield":env!("CARGO_PKG_VERSION")},
            "capabilities":["agent-outputs-v1","argument-rules-v1","location-v1","preconditions-v1","structured-rules-v1"],
            "rules":[{"id":"read","decision":"allow","conditions":{"domain":"argv","executable":"gh","arguments":options},
                "agents":{"codex":{"prefixes":[["gh",["issue","pr"],["list","view"]]]}}}],
            "preconditions":[{"id":"repository-scope","conditions":{"domain":"argv","executable":"gh","arguments":options},
                "requires_any":[{"arguments":scoped_options}],"on_unmet":{"decision":"deny"}},
                {"id":"cwd-scope","conditions":{"domain":"argv","executable":"gh","cwd":{"exact":{"root":"project","path":"restricted"}},
                    "arguments":{"kind":"exact","values":["issue","view","8","-R","acme/repo"]}},
                 "requires_any":[{"arguments":{"kind":"exact","values":["--help"]}}],"on_unmet":{"decision":"deny"}}]});
        let config = json!({"schema_version":2,"packs":[{"id":"acme/github","version":"1.0.0",
            "path":"github.yml"}],"access_paths":{"write":["."]}});
        let bundle =
            configuration::Bundle::capture(&config.to_string(), &[pack.to_string()], None).unwrap();
        let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let meta = review::project::metadata(&review::project::checkpoint(&context).unwrap());
        let mut plan = prepare(root.path(), &meta, IntegrationChoice::agent("codex")).unwrap();
        setup_preview(root.path(), plan.as_mut()).unwrap();
        let setup = finish(&context, &meta, plan.as_ref(), None).unwrap();
        assert!(setup["setup_error"].is_null(), "{setup}");

        for (source, code) in [
            (
                "gh pr list -R acme/repo --state open --search 7 --json number,title",
                "policy-allow",
            ),
            (
                "gh issue view 7 -R acme/repo --json number,title,comments",
                "policy-allow",
            ),
            ("gh pr view -R acme/repo 7 --comments", "policy-allow"),
            ("gh issue view 7 -R acme/other", "policy-deny"),
            ("gh issue view 8 -R acme/repo", "policy-allow"),
            ("gh pr view -R acme/repo", "policy-allow"),
            ("gh pr list", "policy-deny"),
        ] {
            let receipt = native_receipt(&context, root.path(), source, false);
            assert_eq!(receipt["code"], code, "{source}: {receipt}");
        }
    }

    #[test]
    fn explicit_codex_prefix_repair_requires_the_reviewed_file_change() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle = github_fixture("allow", &json!({}));
        let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let meta = || review::project::metadata(&review::project::checkpoint(&context).unwrap());
        let plan = || prepare(root.path(), &meta(), IntegrationChoice::agent("codex")).unwrap();
        let path = root.path().join(PREFIX_FILE);
        // A retained setup plan can predate explicit-policy exports. It can
        // settle its registration, while its confirmation grants no prefixes.
        let receipt = finish(&context, &meta(), plan().as_ref(), None).unwrap();
        assert_eq!(receipt["repair_route"], "mcp_setup", "{receipt}");
        assert!(!path.exists());
        // An enrollment from before Shield recorded projections, with no file,
        // has nothing Codex could have loaded from Shield since its removal.
        let pre_upgrade = native_receipt(&context, root.path(), "gh retired-command", true);
        assert_eq!(pre_upgrade["code"], "host-policy", "{pre_upgrade}");
        assert_legacy_codex_allowed(root.path(), "gh auth status");

        let mut reviewed = plan();
        setup_preview(root.path(), reviewed.as_mut()).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let stale = "# Generated by Shield from the active policy.\n";
        std::fs::write(&path, stale).unwrap();
        let receipt = finish(&context, &meta(), reviewed.as_ref(), None).unwrap();
        assert_eq!(receipt["repair_route"], "mcp_setup", "{receipt}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stale);

        let mut reviewed = plan();
        let shown = setup_preview(root.path(), reviewed.as_mut()).unwrap();
        assert_eq!(shown["prefix_files_changed"], true);
        let receipt = finish(&context, &meta(), reviewed.as_ref(), None).unwrap();
        assert!(receipt["setup_error"].is_null(), "{receipt}");
        assert!(
            std::fs::read_to_string(path)
                .unwrap()
                .contains("issue-pr-list")
        );
        let record =
            &review::project::checkpoint(&context).unwrap().operator["retained_codex_prefixes"];
        assert_eq!(
            record,
            &json!({"version":2,"patterns":[[["gh"],["issue","pr"],["list"]]],"unverified":false})
        );
        check_codex_prefix_repair_handoff(&context, root.path());

        // Shield 0.77 saved an unverified record during this same repair.
        // Its known patterns remain; its unverified flag converts on read.
        for (record, unknown) in [
            (json!({"patterns":[],"unverified":true}), false),
            (
                json!({"patterns":[[["gh"],["pr"],["list"]]],"unverified":false}),
                false,
            ),
            (json!({"version":2,"patterns":[],"unverified":true}), true),
            (json!({"version":3,"patterns":[],"unverified":false}), true),
        ] {
            crate::review::storage::Store::open(root.path())
                .unwrap()
                .update_checkpoint_if_changed(&context, &|| Ok(()), |state| {
                    state.operator["retained_codex_prefixes"] = record.clone();
                    Ok(true)
                })
                .unwrap();
            if unknown {
                // Unknown coverage, including a future record, refuses what
                // policy would leave to Codex, but not a policy Allow.
                let receipt = native_receipt(&context, root.path(), "gh pr status", false);
                assert_eq!(receipt["code"], "approval-required", "{record}");
                assert_ne!(legacy_codex_hook(root.path(), "gh pr status"), json!({}));
                let receipt = native_receipt(&context, root.path(), "gh auth status", false);
                assert_eq!(receipt["code"], "policy-allow", "{record}");
            } else {
                check_codex_prefix_repair_handoff(&context, root.path());
            }
        }
    }

    /// After repair, Codex builds whose hook omits the call's working
    /// directory run Allow rules, published prefixes included, while policy
    /// refusals still stop them.
    fn check_codex_prefix_repair_handoff(context: &Context, root: &Path) {
        assert_legacy_codex_allowed(root, "gh auth status");
        for (source, code) in [
            ("gh auth status", "policy-allow"),
            ("gh pr status", "host-policy"),
            ("gh pr list --limit 5", "policy-allow"),
            ("gh pr list --repo acme/denied", "policy-deny"),
        ] {
            let receipt = native_receipt(context, root, source, false);
            assert_eq!(receipt["code"], code, "{source}: {receipt}");
        }
        assert_legacy_codex_allowed(root, "gh pr list --limit 5");
        let reply = legacy_codex_hook(root, "gh pr list --repo acme/denied");
        assert_ne!(reply, json!({}), "{reply}");
    }

    /// Bare Codex `Bash` hooks map to PowerShell on Windows, where `gh` is
    /// outside the literal native allowlist and must fail closed as
    /// `unsupported-shell`. On POSIX hosts they evaluate as POSIX shell.
    fn assert_legacy_codex_allowed(root: &Path, source: &str) {
        let reply = legacy_codex_hook(root, source);
        if cfg!(windows) {
            assert_eq!(
                reply["hookSpecificOutput"]["permissionDecision"], "deny",
                "{source}: {reply}"
            );
            assert!(
                reply["hookSpecificOutput"]["permissionDecisionReason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("(unsupported-shell)")),
                "{source}: {reply}"
            );
        } else {
            assert_eq!(reply, json!({}), "{source}: {reply}");
        }
    }

    /// A Codex `PreToolUse` payload without `workdir` or `tool_target_is_remote`.
    fn legacy_codex_hook(root: &Path, source: &str) -> Value {
        let input = json!({"hook_event_name":"PreToolUse","tool_name":"Bash",
            "tool_use_id":"acme-call","session_id":"acme-session","cwd":root,
            "tool_input":{"command":source}});
        crate::agents::translate_event(
            root,
            crate::agents::find("codex").unwrap(),
            &serde_json::to_vec(&input).unwrap(),
            crate::agents::Event::Before,
            &crate::diagnostics::Log::disabled(),
        )
    }

    #[test]
    fn explicit_codex_prefix_opt_out_retires_the_file_without_forgetting_loaded_prefixes() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle = github_fixture("allow", &json!({}));
        let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let meta = review::project::metadata(&review::project::checkpoint(&context).unwrap());
        let mut plan = prepare(root.path(), &meta, IntegrationChoice::agent("codex")).unwrap();
        setup_preview(root.path(), plan.as_mut()).unwrap();
        finish(&context, &meta, plan.as_ref(), None).unwrap();
        let path = root.path().join(PREFIX_FILE);
        assert!(path.is_file());

        let config = crate::layout::config_file(root.path());
        let mut edited: Value =
            crate::policy::parse(&std::fs::read_to_string(&config).unwrap()).unwrap();
        edited["publish_codex_prefixes"] = json!(false);
        // Remove the prefix from current declarations too, so only the
        // retained publication can still warn about Codex's cached grant.
        edited["packs"][0]["overrides"] = json!({"issue-pr-list":"off"});
        std::fs::write(config, edited.to_string()).unwrap();
        // Taking prefixes away needs no review: the first request removes the
        // file, and Codex may still have loaded what it held.
        for (command, code) in [
            ("gh pr list --unknown", "approval-required"),
            ("gh pr status", "host-policy"),
            ("gh pr list -R acme/repo --limit 5", "policy-allow"),
        ] {
            let receipt = native_receipt(&context, root.path(), command, false);
            assert_eq!(receipt["code"], code, "{command}: {receipt}");
            assert!(!path.exists(), "{command}");
        }
    }

    fn check_pack_prefix_native_boundary(context: &Context, root: &Path) {
        for (source, complete, decision, code) in [
            ("gh pr list --limit 5", true, "allowed", "policy-allow"),
            (
                "gh pr list -R acme/repo --json title",
                false,
                "allowed",
                "policy-allow",
            ),
            (
                "gh pr list -R acme/repo --json blocked",
                false,
                "allowed",
                "policy-allow",
            ),
            ("gh issue list", true, "allowed", "policy-allow"),
            ("gh pr list --limit 5", false, "allowed", "policy-allow"),
            (
                "gh pr list --repo acme/other",
                true,
                "blocked",
                "approval-required",
            ),
            (
                "gh pr list --repo acme/denied",
                true,
                "blocked",
                "policy-deny",
            ),
            ("gh pr list --unknown", true, "blocked", "approval-required"),
            (
                "gh pr list --unknown && git status",
                true,
                "blocked",
                "approval-required",
            ),
            (
                "gh pr list $ACME_UNKNOWN",
                true,
                "blocked",
                "request-rewrite",
            ),
            (
                "gh pr list > excluded.txt",
                true,
                "blocked",
                "project-write-denied",
            ),
            ("gh pr status", true, "allowed", "host-policy"),
        ] {
            let receipt = native_receipt(context, root, source, complete);
            assert_eq!(receipt["disposition"], decision, "{source}: {receipt}");
            assert_eq!(receipt["code"], code, "{source}: {receipt}");
        }
    }

    #[test]
    fn explicit_codex_rule_executable_prefix_repairs_and_enforces_full_requests() {
        let root = assert_fs::TempDir::new().unwrap();
        let portable = "~/bin/acme";
        let rules = crate::policy::rules::document(&[
            json!({"id":"launch","decision":"allow",
                "conditions":{"domain":"argv","executable":{"one_of":["acme",portable]},
                    "arguments":{"kind":"any"}},
                "requirements":{"cwd":{"exact":{"root":"project"}}},"on_unmet":{"decision":"deny"},
                "agents":{"codex":{"prefixes":[[["acme",portable]]]}}}),
            json!({"id":"review","decision":"ask","conditions":{"domain":"argv",
                "executable":"acme","arguments":{"kind":"exact","values":["publish"]}}}),
            json!({"id":"stop","decision":"deny","conditions":{"domain":"argv",
                "executable":"acme","arguments":{"kind":"exact","values":["delete"]}}}),
        ])
        .unwrap();
        let bundle = configuration::Bundle::capture(
            "schema_version: 2\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules.to_string()),
        )
        .unwrap();
        let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let path = root.path().join(PREFIX_FILE);
        let setup = || {
            let meta = review::project::metadata(&review::project::checkpoint(&context).unwrap());
            let mut plan = prepare(root.path(), &meta, IntegrationChoice::agent("codex")).unwrap();
            let preview = setup_preview(root.path(), plan.as_mut()).unwrap();
            assert_eq!(
                preview["codex_prefixes"][0]["pattern"],
                json!([["acme", portable]])
            );
            assert!(!path.exists());
            let receipt = finish(&context, &meta, plan.as_ref(), None).unwrap();
            assert!(receipt["setup_error"].is_null(), "{receipt}");
            std::fs::read_to_string(&path).unwrap()
        };
        let file = setup();
        let absolute = std::env::home_dir().unwrap().join("bin").join("acme");
        let quoted = serde_json::to_string(&absolute).unwrap();
        assert!(
            file.contains(&format!(r#"pattern = [["acme", "{portable}", {quoted}]]"#)),
            "{file}"
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(setup(), file);
        // Explicit policy reads the conversation's saved mode, ignoring the
        // fallback mode supplied by the native adapter.
        let mut context = context;
        context.agent = Some("codex".into());
        context.session_id = Some("acme-session".into());
        for mode in [Mode::Default, Mode::AllowAsks, Mode::AllowAll] {
            if mode != Mode::Default {
                let confirmation = session_modes::confirmation(&context, &json!({"mode":mode}))
                    .unwrap()
                    .unwrap();
                session_modes::set(&context, &confirmation.arguments.unwrap(), true).unwrap();
            }
            for (source, disposition, code) in [
                ("acme", "allowed", "policy-allow"),
                ("acme --arbitrary --version", "allowed", "policy-allow"),
                ("acme publish", "blocked", "approval-required"),
                ("acme delete", "blocked", "policy-deny"),
            ] {
                let receipt = native_receipt(&context, root.path(), source, false);
                if mode != Mode::Default {
                    assert_eq!(receipt["mode"], mode.as_str(), "{receipt}");
                }
                assert_eq!(receipt["code"], code, "{mode:?} {source}: {receipt}");
                assert_eq!(
                    receipt["disposition"], disposition,
                    "{mode:?} {source}: {receipt}"
                );
            }
        }
    }

    fn native_receipt(context: &Context, root: &Path, source: &str, complete: bool) -> Value {
        use crate::{
            agents::Event,
            enforcement::protocol::{NativeApproval, NativeContext, evaluate_native},
        };
        let cwd = root.canonicalize().unwrap();
        let input = json!({"protocol_version":1,"request_id":"acme-native","expected_project_id":context.project_id,
                "cwd":cwd,"operation":{"kind":"shell","source":source,"dialect":"posix","dialect_version":null},
                "host":{"agent":"codex","session_id":"acme-session","tool_use_id":"acme-call",
                   "event":"PreToolUse","consumer_id":null},"approval_request_id":null});
        let (receipt, exit) = evaluate_native(
            root,
            &serde_json::to_vec(&input).unwrap(),
            &json!({"command":source}),
            NativeContext {
                integration: "codex",
                event: Event::Before,
                approval: NativeApproval::Fallback,
                session_mode: Mode::Default,
                context_complete: complete,
                working_files: None,
            },
            None,
            &|_| {},
        );
        assert_eq!(exit, 0, "{source}: {receipt}");
        receipt
    }

    #[test]
    fn full_registry_selection_refuses_incompatible_copilot_and_claude() {
        let root = assert_fs::TempDir::new().unwrap();
        let ids: Vec<_> = crate::agents::ADAPTERS
            .iter()
            .map(|adapter| adapter.spec().id)
            .collect();
        let selection = IntegrationChoice::Agents(IntegrationChoice::bits(&ids).unwrap());
        let mut next = desired(root.path()).unwrap();
        let mut changes = vec![];
        let error = prepare_native(
            root.path(),
            selection,
            None,
            Some(&mut next),
            &[],
            &mut changes,
            false,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("separate trusted Copilot"));
        assert!(!root.path().join(".claude/settings.local.json").exists());
        assert!(!root.path().join(".github/hooks/shield.json").exists());
    }

    #[test]
    fn copilot_existing_registration_refuses_claude_later_and_removal_stays_available() {
        let root = assert_fs::TempDir::new().unwrap();
        let mut previous = desired(root.path()).unwrap();
        previous.agents.insert(
            "copilot-cli".into(),
            serde_json::from_value(json!({"groups":{}})).unwrap(),
        );
        let mut next = previous.clone();
        let mut changes = vec![];
        let error = prepare_native(
            root.path(),
            IntegrationChoice::agent("claude"),
            Some(&previous),
            Some(&mut next),
            &[],
            &mut changes,
            false,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("separate trusted Copilot"));
        assert!(!root.path().join(".claude/settings.local.json").exists());
        let mut next = previous.clone();
        let mut changes = vec![];
        prepare_native(
            root.path(),
            IntegrationChoice::RemoveAgents(IntegrationChoice::bits(&["copilot-cli"]).unwrap()),
            Some(&previous),
            Some(&mut next),
            &[],
            &mut changes,
            false,
        )
        .unwrap();
        assert!(!next.agents.contains_key("copilot-cli"));
    }

    #[test]
    fn shield_mode_setup_preview_refuses_unreadable_or_invalid_enrolled_state() {
        let root = assert_fs::TempDir::new().unwrap();
        let rules = json!({"schema_version":1,"kind":"custom",
            "capabilities":["agent-outputs-v1","argument-rules-v1","structured-rules-v1"],
            "rules":[{"id":"logs","decision":"allow","agents":{"codex":{"prefixes":[["acme","logs"]]}},
                "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["logs"]}}}]}).to_string();
        let bundle = crate::configuration::Bundle::capture(
            "schema_version: 2\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let metadata = crate::review::project::metadata(
            &crate::review::project::checkpoint(&context).unwrap(),
        );
        let mut plan = prepare(root.path(), &metadata, IntegrationChoice::agent("codex")).unwrap();
        let shown = setup_preview(root.path(), plan.as_mut()).unwrap();
        assert_ne!(
            shown["codex_prefixes"].as_array().unwrap().as_slice(),
            [] as [serde_json::Value; 0]
        );
        let path = root.path().join(".shield/state/state.json");
        let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        state["enforcement"] = json!({"enabled":"unreadable-mode","generation":0});
        let damaged = state.to_string();
        std::fs::write(&path, &damaged).unwrap();
        assert!(matches!(
            setup_preview(root.path(), plan.as_mut()),
            Err(Error::StateCorrupt { .. })
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
        assert!(!root.path().join(".codex/rules/shield.rules").exists());
    }
}
