//! Shared onboarding and later confirmed integration configuration.
use super::super::terminal::Step;
use super::{
    Context, Error, IntegrationChoice, Path, Plan, Terminal, Value, json, pending,
    prepare_approving, review, state,
};
use crate::review::integrations::recovery::Action;
pub(super) use crate::review::integrations::setup::preview;
pub(super) use crate::review::integrations::setup::with_default_modes;
use crate::review::integrations::setup::{finish, setup_preview};

/// The agent page rows: Hub, then each `canonic-agent-kit` surface.
/// When `include_unavailable` is false, user-only and manual surfaces without
/// a project MCP file are omitted (for plain list pickers without disabled rows).
pub(super) fn rows(
    host_description: impl Fn(&super::host_definition::Host) -> &'static str,
    agent_description: &'static str,
    mcp_only_description: &'static str,
    include_unavailable: bool,
) -> Vec<(&'static str, &'static str, &'static str)> {
    super::host_definition::HOSTS
        .into_iter()
        .map(|host| (host.id, host.label, host_description(host)))
        .chain(
            canonic_agent_kit::SURFACES
                .iter()
                .filter(|surface| {
                    include_unavailable
                        || crate::agents::find(surface.id).is_some()
                        || surface.file(canonic_agent_kit::Scope::Project).is_ok()
                })
                .map(|surface| {
                    let detail = if crate::agents::find(surface.id).is_some() {
                        agent_description
                    } else {
                        mcp_only_description
                    };
                    (surface.id, surface.name, detail)
                }),
        )
        .collect()
}

/// The integration to set up. A confirmed repair resumes when no selection was
/// given; otherwise the agent page starts at `answer`, the earlier choice when
/// the operator came back to it, and records the new one there. With `back`,
/// Escape on the agent page returns [`Step::Back`] to the action page.
fn choice(
    tty: &mut Terminal,
    root: &Path,
    meta: &Value,
    selected: Option<IntegrationChoice>,
    resumable: bool,
    answer: &mut Vec<String>,
    back: bool,
) -> Result<Step<IntegrationChoice>, Error> {
    if selected.is_none() && resumable {
        return Ok(Step::Done(IntegrationChoice::Keep));
    }
    if matches!(selected, Some(IntegrationChoice::RemoveAgents(0))) {
        let Step::Done(ids) =
            tty.setup_agents(setup_choices(root, meta, true)?, &[], true, back)?
        else {
            return Ok(Step::Back);
        };
        return Ok(Step::Done(IntegrationChoice::RemoveAgents(
            IntegrationChoice::removal_bits(&ids)?,
        )));
    }
    if let Some(selected) = selected {
        return Ok(Step::Done(selected));
    }
    let marked: Vec<&str> = answer.iter().map(String::as_str).collect();
    let Step::Done(ids) =
        tty.setup_agents(setup_choices(root, meta, false)?, &marked, false, back)?
    else {
        return Ok(Step::Back);
    };
    let bits = IntegrationChoice::bits(&ids)?;
    *answer = ids;
    Ok(Step::Done(IntegrationChoice::Agents(bits)))
}

/// Host facts stay in Shield; the shared setup page owns selection behavior.
pub(super) fn setup_choices(
    root: &Path,
    meta: &Value,
    remove: bool,
) -> Result<Vec<canonic_tui_kit::picker::Choice>, Error> {
    let registration = super::registration(meta)?;
    let mut choices: Vec<_> = rows(
        |_| "Hub publishes Shield hooks, MCP and permissions to each developer's agents",
        "Manage project hooks, Shield MCP and permission settings together",
        "Manage Shield MCP server only (no native hooks)",
        !remove,
    )
    .into_iter()
    .map(|(id, label, detail)| {
        let host = super::host_definition::find(id);
        let configured = registration.as_ref().is_some_and(|r| match host {
            Some(host) => r.definition.as_ref().is_some_and(|d| d.host() == host),
            None => r.agents.contains_key(id) || r.mcp_surfaces.contains_key(id),
        });
        let mut choice = canonic_tui_kit::picker::Choice::new(id, label);
        choice.detail = format!(
            "{}; {detail}",
            if configured {
                "configured; ownership checked on review"
            } else {
                "not registered"
            }
        );
        if let Some(host) = host.filter(|_| !remove) {
            if !super::host_definition::configured(host, root) {
                choice.disabled = Some(format!("requires a {} project", host.label));
            }
            if cfg!(windows) {
                choice.disabled = Some(format!(
                    "{} hook integration requires a Unix host",
                    host.label
                ));
            }
        } else if !remove
            && !configured
            && crate::agents::find(id).is_none()
            && let Some(Err(reason)) =
                canonic_agent_kit::surface(id).map(|s| s.file(canonic_agent_kit::Scope::Project))
        {
            choice.disabled = Some(reason.to_owned());
        }
        choice
    })
    .collect();
    if remove
        && let Some(host) = registration
            .as_ref()
            .and_then(|r| r.definition.as_ref())
            .map(crate::review::integrations::host_definition::Definition::host)
        && super::host_definition::find(host.id).is_none()
    {
        let mut choice = canonic_tui_kit::picker::Choice::new(host.id, "Retired publisher");
        choice.detail = "Remove the owned Shield MCP definition after review".into();
        choices.push(choice);
    }
    Ok(choices)
}

/// The agents the guided page marks first: those already set up, otherwise
/// Hub alone in a Hub project, otherwise the
/// detected agent CLIs.
pub(super) fn preselected(root: &Path, meta: &Value) -> Result<Vec<String>, Error> {
    if let Some(registered) = crate::review::setup::saved_agents(root, meta)? {
        return Ok(registered);
    }
    // Hub setup is disabled on Windows.
    Ok(
        if let Some(host) = super::host_definition::project_host(root).filter(|_| !cfg!(windows)) {
            vec![host.id.to_owned()]
        } else {
            detected()
        },
    )
}

/// The agents whose CLIs are on `PATH`.
fn detected() -> Vec<String> {
    crate::agents::detection::installed()
        .iter()
        .map(|id| (*id).to_owned())
        .collect()
}

/// The permissions page: every Shield tool, with the saved or default
/// approvals marked. Marked tools run without asking. `back` says whether an
/// earlier step exists for Escape to return to.
fn permissions(
    tty: &mut Terminal,
    meta: &Value,
    back: bool,
    reset: bool,
) -> Result<Step<Vec<String>>, Error> {
    let tools = crate::review::mcp::tool_summaries();
    let rows: Vec<_> = tools
        .iter()
        .map(|(name, description)| (name.as_str(), name.as_str(), description.as_str()))
        .collect();
    let saved = tool_permissions(meta, reset)?;
    let source = if saved.is_some() {
        "Saved selection. Use --reset-tool-permissions to restore current defaults."
    } else {
        "Current defaults: every tool except policy_apply is marked."
    };
    let approved = saved.unwrap_or_else(review::mcp::default_approved);
    let marked: Vec<&str> = approved.iter().map(String::as_str).collect();
    tty.choose_many_step(
        "Tool permissions",
        &format!("{source} Marked tools run without asking; unmarked tools ask each time. Applying a policy change always asks for your approval."),
        &rows,
        &marked,
        "Every tool asks",
        back,
    )
}

/// Return the saved selection or None for defaults. Never reset a pending plan.
fn tool_permissions(meta: &Value, reset: bool) -> Result<Option<Vec<String>>, Error> {
    if reset {
        if pending(meta)?.is_some() {
            return Err(Error::Invalid(
                "finish the confirmed setup before resetting tool permissions",
            ));
        }
        Ok(None)
    } else {
        Ok(super::registration(meta)?.and_then(|r| r.approved_tools))
    }
}

/// The plan for `selected`, asking tool permissions for a new installation.
/// Escape on the permissions returns [`Step::Back`].
fn plan(
    root: &Path,
    meta: &Value,
    selected: IntegrationChoice,
    tty: &mut Terminal,
    initial: bool,
    back: bool,
    reset: bool,
) -> Result<Step<Option<Plan>>, Error> {
    let installs = matches!(selected, IntegrationChoice::Agents(_));
    // A pending plan resumes as confirmed; only a new installation asks.
    let approved = if installs && pending(meta)?.is_none() {
        match permissions(tty, meta, back, reset)? {
            Step::Done(approved) => Some(approved),
            Step::Back => return Ok(Step::Back),
        }
    } else {
        None
    };
    prepare_approving(root, meta, selected, initial, approved, true).map(Step::Done)
}

/// The review `setup` would confirm, without writing. New installations use
/// the saved or default tool approvals instead of asking.
pub(super) fn review(
    context: &Context,
    selected: Option<IntegrationChoice>,
    json_mode: bool,
    reset: bool,
) -> Result<Value, Error> {
    let state = crate::review::project::checkpoint(context)?;
    let meta = crate::review::project::metadata(&state);
    let approved = tool_permissions(&meta, reset)?.unwrap_or_else(review::mcp::default_approved);
    let root = Path::new(&context.project_root);
    let resumable = pending(&meta)?.is_some();
    let selected = match selected {
        Some(IntegrationChoice::RemoveAgents(0)) | None if !resumable => {
            let mut tty = Terminal::required(json_mode)?;
            let shown = selected.is_none();
            let mut action = management_action(&mut tty, selected)?;
            let mut answer = preselected(root, &meta)?;
            loop {
                match choice(&mut tty, root, &meta, action, false, &mut answer, shown)? {
                    Step::Done(choice) => break choice,
                    Step::Back => action = management_action(&mut tty, None)?,
                }
            }
        }
        Some(selected) => selected,
        None => IntegrationChoice::Keep,
    };
    let mut plan = prepare_approving(root, &meta, selected, false, Some(approved), true)?;
    with_default_modes(root, &state.settings, selected, plan.as_mut());
    let mut review = setup_preview(root, plan.as_mut())?;
    review["dry_run"] = json!(true);
    Ok(review)
}

/// Where `shield init` is in integration setup.
#[derive(Clone, Copy)]
enum Stage {
    Agents,
    Permissions,
}

/// The integration for the agents marked on the init agent page.
fn agent_choice(agents: &[String]) -> Result<IntegrationChoice, Error> {
    let bits = IntegrationChoice::bits(agents)?;
    Ok(if bits == 0 {
        IntegrationChoice::Keep
    } else {
        IntegrationChoice::Agents(bits)
    })
}

pub(super) fn onboard(
    root: &Path,
    selected: Option<IntegrationChoice>,
    json_mode: bool,
    cache_dir: Option<&Path>,
    baseline: bool,
) -> Result<Value, Error> {
    let mut tty = Terminal::required(json_mode)?;
    tty.progress("Setting up Shield. Nothing is written until you confirm.")?;
    let meta = json!({});
    let mut plan = onboarding_answers(root, &mut tty, &meta, selected)?;
    let receipt = state::initialize(
        root,
        json_mode,
        &preview(root, plan.as_ref()),
        plan.as_mut(),
        cache_dir,
        baseline,
    )?;
    finish(&review::open(root)?, &meta, plan.as_ref(), Some(receipt))
}

fn onboarding_answers(
    root: &Path,
    tty: &mut Terminal,
    meta: &Value,
    fixed: Option<IntegrationChoice>,
) -> Result<Option<Plan>, Error> {
    let rows = rows(
        |host| host.write_note,
        "Install project hooks and Shield MCP",
        "Install Shield MCP server only (no native hooks)",
        false,
    );
    let mut agents = preselected(root, meta)?;
    let mut stage = Stage::Agents;
    loop {
        stage = match stage {
            Stage::Agents if fixed.is_some() => Stage::Permissions,
            Stage::Agents => {
                let marked: Vec<&str> = agents.iter().map(String::as_str).collect();
                match tty.choose_many_step(
                    "Agent integrations",
                    "Hub is preselected in a Hub project, otherwise detected CLIs. Select agents. Enter with nothing selected: Skip for now. You can configure agents later with shield mcp setup.",
                    &rows,
                    &marked,
                    "Skip for now",
                    false,
                )? {
                    Step::Done(ids) => {
                        agents = ids;
                        Stage::Permissions
                    }
                    Step::Back => return Err(Error::Cancelled),
                }
            }
            Stage::Permissions => {
                let selected = match fixed {
                    Some(selected) => selected,
                    None => agent_choice(&agents)?,
                };
                match plan(root, meta, selected, tty, true, fixed.is_none(), false)? {
                    Step::Done(plan) => return Ok(plan),
                    Step::Back if fixed.is_none() => Stage::Agents,
                    Step::Back => return Err(Error::Cancelled),
                }
            }
        };
    }
}

pub(super) fn setup(
    context: &Context,
    selected: Option<IntegrationChoice>,
    json_mode: bool,
    reset: bool,
) -> Result<Value, Error> {
    let mut state = review::project::checkpoint(context)?;
    if let Some(receipt) = resume_pending(context, selected, json_mode, &mut state)? {
        return Ok(receipt);
    }
    let meta = review::project::metadata(&state);
    let _ = tool_permissions(&meta, reset)?;
    let mut tty = Terminal::required(json_mode)?;
    let root = Path::new(&context.project_root);
    let resumable = pending(&meta)?.is_some();
    // Escape on the agent page returns to the action page when it was shown,
    // and Escape on the permissions returns to the agent page.
    let shown = selected.is_none() && !resumable;
    let mut action = if resumable {
        selected
    } else {
        management_action(&mut tty, selected)?
    };
    let mut answer = preselected(root, &meta)?;
    let mut plan = loop {
        let choice = match choice(&mut tty, root, &meta, action, resumable, &mut answer, shown)? {
            Step::Done(choice) => choice,
            Step::Back => {
                action = management_action(&mut tty, None)?;
                continue;
            }
        };
        let asked = action.is_none() && !resumable;
        match plan(root, &meta, choice, &mut tty, false, asked, reset)? {
            Step::Done(mut plan) => {
                with_default_modes(root, &state.settings, choice, plan.as_mut());
                break plan;
            }
            Step::Back if asked => {}
            Step::Back => return Err(Error::Cancelled),
        }
    };
    if plan.is_some() {
        tty.confirm_admin(&setup_preview(root, plan.as_mut())?, &context.project_root)?;
    }
    finish(context, &meta, plan.as_ref(), None)
}

pub(super) fn resume_pending(
    context: &Context,
    selected: Option<IntegrationChoice>,
    json_mode: bool,
    state: &mut review::model::State,
) -> Result<Option<Value>, Error> {
    if json_mode {
        return Ok(None);
    }
    if pending(&state.operator)?.is_none() {
        if selected.is_none() {
            // Upkeep that needs no review comes before the questions.
            review::integrations::setup::resume_confirmed(context)?;
            *state = review::project::checkpoint(context)?;
        }
        return Ok(None);
    }
    let (receipt, restart) = match review::integrations::setup::resume_confirmed(context) {
        Ok(_) => (review::project::status(context)?, false),
        Err(error) => {
            let mut terminal = Terminal::required(json_mode)?;
            terminal.note("Interrupted integration setup", &error.to_string())?;
            let (prepared, restart) = interrupted_plan(context, |message, choices| {
                terminal.choose("Resolve interrupted setup", message, choices, "leave")
            })?;
            terminal.confirm_admin(prepared.review_ref(), &context.project_root)?;
            (prepared.commit(context, &|| Ok(()))?, restart)
        }
    };
    *state = review::project::checkpoint(context)?;
    if pending(&state.operator)?.is_some() || receipt["setup_error"].is_string() {
        return Ok(Some(receipt));
    }
    Ok((selected.is_none() && !restart).then_some(receipt))
}

/// Only offer to publish fragments if we can prepare that exact review.
/// A stale plan needs a separately confirmed cancellation before fresh setup.
pub(super) fn interrupted_plan(
    context: &Context,
    choose: impl FnOnce(&str, &[(&str, &str, &str)]) -> Result<String, Error>,
) -> Result<(review::admin::Prepared, bool), Error> {
    let leave = (
        "leave",
        "Leave unchanged",
        "Keep the pending setup for later",
    );
    let cancel = (
        "cancel",
        "Cancel interrupted setup",
        "Review what Shield can restore while preserving manual changes",
    );
    let review = super::prepare_recovery(context, Action::Review, false);
    let choice = match &review {
        Ok(_) => {
            let inspect = (
                "review",
                "Review conflicting fragments",
                "Show current and proposed settings for confirmation",
            );
            choose(
                "Review the conflict or cancel the interrupted setup.",
                &[leave, inspect, cancel],
            )?
        }
        Err(Error::StaleSetup) => {
            let restart = (
                "restart",
                "Cancel and restart setup",
                "Review cancellation first, then start a new setup with the current policy",
            );
            choose(
                "The saved setup is out of date. To repeat a removal or specific agent selection, cancel and rerun the original command.",
                &[leave, restart, cancel],
            )?
        }
        Err(error) => choose(&error.to_string(), &[leave, cancel])?,
    };
    match choice.as_str() {
        "review" => Ok((review?, false)),
        "cancel" | "restart" => Ok((
            super::prepare_recovery(context, Action::Cancel, false)?,
            choice == "restart",
        )),
        _ => Err(Error::Cancelled),
    }
}

/// Ask the common action once; returning from permissions revisits the agent
/// page directly and retains the chosen operation.
fn management_action(
    tty: &mut Terminal,
    selected: Option<IntegrationChoice>,
) -> Result<Option<IntegrationChoice>, Error> {
    if selected.is_some() {
        return Ok(selected);
    }
    Ok(match tty.mcp_action()? {
        canonic_tui_kit::runtime::prompts::setup::Action::Install => None,
        canonic_tui_kit::runtime::prompts::setup::Action::Remove => {
            Some(IntegrationChoice::RemoveAgents(0))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_tool_permissions_refuses_a_pending_confirmed_plan() {
        let (root, context) = super::super::tests::fixture();
        let plan = prepare_approving(
            root.path(),
            &json!({}),
            IntegrationChoice::agent("codex"),
            false,
            None,
            true,
        )
        .unwrap()
        .unwrap();
        let meta = json!({"integration_pending": plan});
        let error = tool_permissions(&meta, true).unwrap_err();
        assert!(error.to_string().contains("finish the confirmed setup"));
        // The ordinary recovery path can still use the recorded plan.
        assert!(tool_permissions(&meta, false).is_ok());
        assert!(review::project::metadata(&review::project::checkpoint(&context).unwrap())
            ["integration_pending"].is_null());
    }
}
