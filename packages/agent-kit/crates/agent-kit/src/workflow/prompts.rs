//! Interactive registration, confirmation and optional publication through Hub.
use super::{PreparationSession, inspect_inputs, summary, validate_policy};
use crate::{
    Authorization, Context, Error, Options, Result, Scope, SetupPolicy, agents, detection,
    inputs::Inputs,
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

/// Offer interactive publication of one completed project definition through
/// a co-installed Hub. Explicit registration-only and machine calls skip this.
///
/// # Errors
/// Reports a failed terminal prompt or publisher without rolling back registration.
pub fn offer_hub_publication(result: &Value) -> Result<bool> {
    if result["scope"] != "project"
        || result["applied"] != true
        || result["configuration_written"] != true
        || result["operation"] != "install or repair"
        || !io::stdin().is_terminal()
        || !io::stdout().is_terminal()
        || !result["registrations"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["agents"] == json!(["hub"])))
    {
        return Ok(false);
    }
    let product = result["product"]
        .as_str()
        .ok_or_else(|| Error::invalid("Missing product"))?;
    let root = PathBuf::from(
        result["root"]
            .as_str()
            .ok_or_else(|| Error::invalid("Missing project"))?,
    )
    .canonicalize()?;
    let candidate =
        std::env::current_exe()?.with_file_name(format!("hub{}", std::env::consts::EXE_SUFFIX));
    let Ok(hub) = candidate.canonicalize() else {
        return Ok(false);
    };
    if !hub.is_file() || hub.starts_with(&root) || hub != candidate {
        return Ok(false);
    }
    writeln!(
        io::stdout().lock(),
        "Review publication of {product:?} in {} with {}.",
        root.display(),
        hub.display()
    )?;
    if !canonic_tui_kit::runtime::prompts::setup::confirm("Continue to Hub setup for this server?")?
    {
        return Ok(false);
    }
    let status = std::process::Command::new(hub)
        .arg("--project")
        .arg(&root)
        .args(["setup", "--server", product])
        .current_dir(&root)
        .status()?;
    if !status.success() {
        return Err(Error::Conflict(format!(
            "Definition kept. Review publication with hub setup --server {product} in {}",
            root.display()
        )));
    }
    Ok(true)
}

impl PreparationSession<'_> {
    /// Resolve the selected agents and any requested permission edits.
    /// Returns `None` when the person cancels a picker.
    ///
    /// # Errors
    /// Returns selection, unavailable-prompt and terminal I/O errors.
    pub fn select(&self, mut options: Options, interactive: bool) -> Result<Option<Options>> {
        let context = self.context;
        if options.yes && options.agents.is_empty() {
            return Err(Error::selection(
                "--yes requires explicit --agent selections",
            ));
        }
        if interactive
            && options.agents.is_empty()
            && !options.remove
            && options.scope == Scope::Project
            && self.policy.exclusive_routes
            && !options.tool_permissions
            && !options.reset_tool_permissions
            && detection::defaults(context, &options) == ["hub"]
        {
            options.agents.push("hub".into());
        }
        if options.agents.is_empty() {
            if !interactive {
                return Err(Error::ConfirmationRequired(
                    "Agent selection requires a terminal; pass --agent and --dry-run to inspect without prompts".into(),
                ));
            }
            if !options.remove && !options.reset_tool_permissions && !options.tool_permissions {
                use canonic_tui_kit::runtime::prompts::setup::{Action, action};
                match action()? {
                    Some(Action::Install) => {}
                    Some(Action::Remove) => options.remove = true,
                    None => return Ok(None),
                }
            }
            let Some(agents) = select_agents(context, &options, &self.inputs)? else {
                return Ok(None);
            };
            options.agents = agents;
        }
        validate_policy(&options, self.policy)?;
        if options.tool_permissions && !options.dry_run && options.approved.is_none() {
            if !interactive {
                return Err(Error::ConfirmationRequired(
                    "--tool-permissions requires a terminal".into(),
                ));
            }
            if !context.tools.is_empty()
                && options
                    .agents
                    .iter()
                    .any(|id| agents::APPROVALS.contains(&id.as_str()))
            {
                let Some(selected) = permissions(self, &options)? else {
                    return Ok(None);
                };
                options.approved = Some(selected);
            }
        }
        Ok(Some(options))
    }
}

/// The permissions page: every tool, with the current or default approvals
/// marked. `None` means the user cancelled.
fn permissions(session: &PreparationSession<'_>, options: &Options) -> Result<Option<Vec<String>>> {
    let context = session.context;
    let (marked, saved) = session.picker_defaults(options);
    let source = if saved {
        "Saved selection. Use --reset-tool-permissions to restore current defaults."
    } else {
        "Current product defaults."
    };
    let marked: Vec<&str> = marked.iter().map(String::as_str).collect();
    let choices = context
        .tools
        .iter()
        .map(|tool| {
            let mut choice =
                canonic_tui_kit::picker::Choice::new(tool.name.clone(), tool.name.clone());
            choice.detail.clone_from(&tool.description);
            choice
        })
        .collect();
    Ok(canonic_tui_kit::runtime::prompts::choose_many(
        "Tool permissions",
        &format!(
            "{source} Marked tools run without asking in Claude Code, Codex and the agents Hub publishes to; unmarked tools ask each time. Other agents keep their own approval settings."
        ),
        choices,
        &marked,
        0,
        "continue",
    )?)
}

/// One multiple-choice list of agents with each one's registration status.
/// Space marks, Enter continues once one is marked; `None` changes nothing.
fn select_agents(
    context: &Context,
    options: &Options,
    inputs: &Inputs,
) -> Result<Option<Vec<String>>> {
    let choices = agents::catalog()
        .map(|(id, _)| {
            let status = inspect_inputs(context, id, options.scope, options.remove, inputs);
            let mut choice = canonic_tui_kit::picker::Choice::new(&status.id, &status.id);
            choice.detail = status.detail;
            choice.disabled = status.unavailable;
            choice
        })
        .collect();
    let defaults = detection::defaults(context, options);
    let marked: Vec<&str> = defaults.iter().map(String::as_str).collect();
    Ok(canonic_tui_kit::runtime::prompts::setup::agents(
        choices,
        &marked,
        options.remove,
    )?)
}

/// Guided selection and confirmation. JSON and pipes never prompt; explicit
/// selection with `yes` can apply without terminal confirmation.
///
/// # Errors
/// Returns an error for invalid selections, unavailable confirmation, failed
/// catalog checks, terminal I/O, preparation conflicts or publication failures.
pub fn run(context: &Context, options: Options, machine: bool) -> Result<Value> {
    run_with_policy(context, options, machine, SetupPolicy::default())
}

/// Run shared setup under consumer-selected authorization and launch policy.
///
/// # Errors
/// Returns setup, confirmation, catalog and publication failures as [`run`] does.
pub fn run_with_policy(
    context: &Context,
    options: Options,
    machine: bool,
    policy: SetupPolicy,
) -> Result<Value> {
    let session = PreparationSession::new(context, options.scope, policy);
    let interactive = !machine && io::stdin().is_terminal() && io::stdout().is_terminal();
    let Some(options) = session.select(options, interactive)? else {
        return Ok(json!({"cancelled_by_user":true}));
    };
    let plan = session.prepare(&options)?;
    drop(session);
    if options.dry_run {
        return Ok(plan.review());
    }
    let ask = plan.requires_confirmation() && !options.yes;
    if ask && !interactive {
        return Err(Error::ConfirmationRequired(
            if policy.authorization == Authorization::TerminalOnly {
                "Setup needs terminal confirmation to authorize registrations and tool approvals; --dry-run --json inspects selected changes without writes".into()
            } else {
                "Setup needs terminal confirmation or --yes; --dry-run --json inspects selected changes without writes".into()
            },
        ));
    }
    if ask {
        writeln!(io::stdout().lock(), "{}", summary(&plan.review()))?;
        if !canonic_tui_kit::runtime::prompts::setup::confirm(
            "Apply this setup? Cancel keeps your configuration.",
        )? {
            return Ok(json!({"cancelled_by_user":true}));
        }
    }
    plan.preflight(policy)?;
    plan.apply()
}
