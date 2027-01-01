//! Terminal onboarding, integration selection and confirmation.
use super::{state, terminal::Terminal};
#[cfg(test)]
use crate::{
    agents,
    review::integrations::{DefaultMode, apply, files, native, prefix_rules, read_file},
};
use crate::{
    cli::public::IntegrationChoice,
    review::{
        self, Context, Error,
        integrations::{Plan, host_definition, pending, registration},
    },
};
use serde_json::{Value, json};
#[cfg(test)]
use std::fs;
use std::path::Path;
pub(super) mod agy_startup;
mod workflow;

/// Offer Hub's own interactive publication only after releasing every Shield
/// lease. Let Hub know Shield already owns the setup review for this root.
pub(super) fn publish_hub(root: &Path, receipt: Value) -> Result<Value, Error> {
    let Some(program) = canonic_agent_kit::search_path()
        .into_iter()
        .filter(|dir| canonic_agent_kit::on_path("hub", std::slice::from_ref(dir)))
        .find_map(|dir| dir.join("hub").canonicalize().ok())
        .filter(|path| !path.starts_with(root))
    else {
        return Ok(receipt);
    };
    let Some(mut tty) = Terminal::open() else {
        return Ok(receipt);
    };
    let message = format!(
        "{} Open {} to review publication for {}?",
        receipt["summary"].as_str().unwrap_or_default(),
        json!(program),
        json!(root)
    );
    if tty.choose(
        "Publish Shield through Hub",
        &message,
        &[
            (
                "later",
                "Leave unpublished",
                "Keep the Shield configuration for later",
            ),
            (
                "review",
                "Review in Hub",
                "Hub asks before changing agent settings",
            ),
        ],
        "later",
    )? != "review"
    {
        return Ok(receipt);
    }
    drop(tty);
    let mut command = std::process::Command::new(program);
    command
        .current_dir(root)
        .env("SHIELD_SETUP_PROJECT", root)
        .arg("--project")
        .arg(root)
        .arg("setup");
    if receipt["next"]["arguments"]["adopt"] == true {
        command.args(["--adopt", "--server", "shield"]);
    } else if receipt["next"]["arguments"]["repair_hooks"] == true {
        command.args(["--repair-hooks", "--server", "shield"]);
        for agent in receipt["next"]["arguments"]["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            command.args(["--agent", agent]);
        }
    } else if receipt["next"]["arguments"]["servers"].is_array() {
        command.args(["--server", "shield"]);
    } else {
        command.arg("--select");
    }
    if !command.status()?.success() {
        return Err(Error::Invalid(
            "Hub publication did not finish. Shield kept its configuration. Resolve the issue reported by Hub before publishing.",
        ));
    }
    let context = review::open_diagnostics(root)?;
    let status = review::project::status(&context)?;
    let mut result = review::setup::receipt(root, status, "configured");
    if result["next"]["server"] == "hub" {
        result["next_action"] = json!(
            "Check Hub’s agent selection and Shield hook settings. Publication is still unverified."
        );
    }
    Ok(result)
}

#[cfg(all(test, unix))]
use crate::review::integrations::MAX_CONFIG;
use crate::review::integrations::setup::prepare_approving;
#[cfg(test)]
use crate::review::integrations::setup::{prepare, prepare_initial, prepare_with};

#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent `shield setup` flags"
)]
pub(super) struct ProjectSetup<'a> {
    pub(super) agents: &'a [String],
    pub(super) baseline: bool,
    pub(super) remove: bool,
    pub(super) dry_run: bool,
    pub(super) json_mode: bool,
    pub(super) cache_dir: Option<&'a Path>,
}

pub(super) fn project_setup(root: &Path, options: ProjectSetup<'_>) -> Result<Value, Error> {
    let ProjectSetup {
        agents,
        baseline,
        remove,
        dry_run,
        json_mode,
        cache_dir,
    } = options;
    let checkpoint = &|| Ok(());
    if remove {
        if !crate::layout::discovery_root(root) {
            return Err(Error::Invalid("no Shield project found; nothing to remove"));
        }
        if cache_dir.is_some() {
            return Err(Error::Invalid(
                "use shield mcp setup --cache-dir to move an existing project's compiled policy folder",
            ));
        }
        let choice = Some(IntegrationChoice::RemoveAgents(
            IntegrationChoice::removal_bits(agents)?,
        ));
        if dry_run {
            let context = review::open_authorization(root)?;
            return setup_review(&context, choice, json_mode, false);
        }
        let context = review::open(root)?;
        return setup(&context, choice, json_mode, false);
    }
    if !crate::layout::discovery_root(root) {
        if !review::setup::first_run_target_allowed(root, std::env::home_dir().as_deref()) {
            return Err(Error::Invalid(
                "choose a project folder below or outside your home directory",
            ));
        }
        let agents = project_agents(root, &Value::Null, agents, json_mode || dry_run)?;
        if dry_run {
            let plan = review::initialization::Onboarding::prepare(root, baseline, &agents)?;
            let mut preview = plan.review().clone();
            preview["dry_run"] = json!(true);
            return Ok(preview);
        }
        let mut terminal = Terminal::required(json_mode)?;
        terminal.progress("Preparing Shield setup for review…")?;
        let plan = review::initialization::Onboarding::prepare(root, baseline, &agents)?;
        terminal.confirm_admin(plan.review(), &root.to_string_lossy())?;
        let receipt = plan.commit(checkpoint, "cli", cache_dir)?;
        return Ok(review::setup::receipt(root, receipt, "initialized"));
    }
    if cache_dir.is_some() {
        return Err(Error::Invalid(
            "use shield mcp setup --cache-dir to move an existing project's compiled policy folder",
        ));
    }
    let context = if dry_run {
        review::open_authorization(root)?
    } else {
        review::open(root)?
    };
    let mut args = json!({});
    if !agents.is_empty() {
        args["agents"] = json!(agents);
    } else if !dry_run && !baseline {
        if json_mode {
            if review::integrations::setup::resume_confirmed(&context)? {
                return Ok(review::setup::receipt(
                    root,
                    review::project::status(&context)?,
                    "resumed",
                ));
            }
        } else {
            let mut state = review::project::checkpoint(&context)?;
            if let Some(result) = workflow::resume_pending(&context, None, false, &mut state)? {
                return Ok(review::setup::receipt(root, result, "resumed"));
            }
            args["agents"] = json!(project_agents(root, &state.operator, agents, false)?);
        }
    }
    if baseline {
        args["baseline"] = json!(true);
    }
    let plan = review::admin::prepare(&context, review::setup::TOOL, &args, checkpoint)?;
    if dry_run {
        let mut preview = plan
            .committed_result()
            .unwrap_or_else(|| plan.review_ref().clone());
        preview["dry_run"] = json!(true);
        return Ok(preview);
    }
    if !plan.needs_review() {
        return plan.commit(&context, checkpoint);
    }
    if json_mode && agents.is_empty() && plan.optional_prefix_setup() {
        let status = review::project::status(&context)?;
        let mut receipt = review::setup::receipt(root, status, "unchanged");
        receipt["advisories"] = json!([review::integrations::prefix_rules::UNPUBLISHED]);
        return Ok(receipt);
    }
    Terminal::required(json_mode)?.confirm_admin(plan.review_ref(), &context.project_root)?;
    plan.commit(&context, checkpoint)
}

fn project_agents(
    root: &Path,
    metadata: &Value,
    requested: &[String],
    noninteractive: bool,
) -> Result<Vec<String>, Error> {
    match review::setup::agents(root, metadata, requested, None) {
        Err(error @ (Error::Ambiguous { .. } | Error::Invalid(review::setup::NO_AGENT)))
            if !noninteractive =>
        {
            let Some(mut tty) = Terminal::open() else {
                return Err(error);
            };
            tty.setup_agents(
                workflow::setup_choices(root, metadata, false)?,
                &[],
                false,
                false,
            )?
            .or_cancel()
        }
        result => result,
    }
}

pub(super) fn initialize_in_cache(
    start: &Path,
    choice: Option<IntegrationChoice>,
    json_mode: bool,
    cache_dir: Option<&Path>,
    baseline: bool,
) -> Result<Value, Error> {
    let root = review::selected_folder(start)?;
    // The policy files are the policy: a folder that has them, such as a clone,
    // worktree or copy, is already initialized and needs no review.
    if crate::layout::init_destination(&root).exists() {
        let existing = crate::layout::state(&root).join("state.json").exists();
        let context = review::open(&root)?;
        if existing && choice.is_some_and(|c| !matches!(c, IntegrationChoice::Keep)) {
            return Err(Error::Invalid(
                "project already initialized; use shield mcp setup to change agents",
            ));
        }
        write_missing_locks(&context)?;
        // A folder initialized here, such as a fresh clone, takes the chosen
        // plan location; an enrolled one changes it with mcp setup.
        if let Some(directory) = cache_dir.filter(|_| !existing) {
            crate::review::files::relocate_cache(&context, &std::path::absolute(directory)?)?;
        }
        let mut receipt = crate::review::project::status(&context)?;
        receipt["next_action"] = json!("shield mcp setup");
        if !existing
            && choice.is_some_and(|choice| {
                !matches!(
                    choice,
                    IntegrationChoice::Keep | IntegrationChoice::Agents(0)
                )
            })
        {
            receipt["agent_setup"] = setup(&context, choice, json_mode, false)?;
        }
        return Ok(receipt);
    }
    workflow::onboard(&root, choice, json_mode, cache_dir, baseline)
}

/// Write the portable lock files of policy files that arrived without them,
/// so the packs they select stay reproducible. Existing locks are kept.
fn write_missing_locks(context: &Context) -> Result<(), Error> {
    use crate::review::publication::projections::{locks, materialize};
    let root = Path::new(&context.project_root);
    let state = crate::review::project::load(context)?;
    let meta = crate::review::project::metadata(&state);
    let missing: std::collections::BTreeMap<_, _> = locks(&state.candidates["project"], &meta)?
        .into_iter()
        .filter(|(name, _)| !crate::layout::bundle_file(root, name).exists())
        .collect();
    if !missing.is_empty() {
        materialize(context, &missing)?;
    }
    Ok(())
}

pub(super) fn setup(
    context: &Context,
    choice: Option<IntegrationChoice>,
    json_mode: bool,
    reset_tool_permissions: bool,
) -> Result<Value, Error> {
    workflow::setup(context, choice, json_mode, reset_tool_permissions)
}

pub(super) fn recover(
    context: &Context,
    action: review::integrations::recovery::Action,
    json_mode: bool,
    dry_run: bool,
) -> Result<Value, Error> {
    if json_mode && !dry_run {
        return Err(Error::ApprovalRequired);
    }
    let prepared = prepare_recovery(context, action, dry_run)?;
    if dry_run {
        return Ok(prepared.public_review());
    }
    let mut terminal = Terminal::required(json_mode)?;
    terminal.confirm_admin(prepared.review_ref(), &context.project_root)?;
    prepared.commit(context, &|| Ok(()))
}

fn prepare_recovery(
    context: &Context,
    action: review::integrations::recovery::Action,
    dry_run: bool,
) -> Result<review::admin::Prepared, Error> {
    review::admin::prepare(
        context,
        "mcp_setup",
        &json!({"pending":action,"dry_run":dry_run}),
        &|| Ok(()),
    )
}

pub(super) fn setup_review(
    context: &Context,
    choice: Option<IntegrationChoice>,
    json_mode: bool,
    reset_tool_permissions: bool,
) -> Result<Value, Error> {
    workflow::review(context, choice, json_mode, reset_tool_permissions)
}

pub(super) fn repair(
    context: &Context,
    options: &crate::cli::public::Setup,
    json_mode: bool,
) -> Result<Value, Error> {
    let prepared = review::admin::prepare(
        context,
        "mcp_setup",
        &json!({"agents":options.agents,"repair":true,"dry_run":options.dry_run}),
        &|| Ok(()),
    )?;
    if options.dry_run {
        return Ok(prepared.public_review());
    }
    Terminal::required(json_mode)?.confirm_admin(prepared.review_ref(), &context.project_root)?;
    prepared.commit(context, &|| Ok(()))
}

#[cfg(test)]
pub(crate) fn configure_fixture(root: &Path, choice: IntegrationChoice, setting: DefaultMode) {
    let context = review::open(root).unwrap();
    let meta = crate::review::project::metadata(&crate::review::project::load(&context).unwrap());
    let mut plan = prepare(root, &meta, choice).unwrap().unwrap();
    if choice.contains("codex") {
        plan.desired
            .as_mut()
            .unwrap()
            .default_mode
            .insert("codex".into(), setting);
    }
    apply(&context, &meta, &plan).unwrap();
}

#[cfg(test)]
mod publisher_tests;
#[cfg(test)]
pub(in crate::review) fn json_setup(root: &Path, agents: &[String]) -> Result<Value, Error> {
    setup_fixture(root, agents, true)
}

/// `shield setup` as a person runs it, without the terminal a review needs.
/// The tests that call it don't build on Windows.
#[cfg(all(test, not(windows)))]
pub(in crate::review) fn guided_setup(root: &Path) -> Result<Value, Error> {
    setup_fixture(root, &[], false)
}

#[cfg(test)]
fn setup_fixture(root: &Path, agents: &[String], json_mode: bool) -> Result<Value, Error> {
    project_setup(
        root,
        ProjectSetup {
            agents,
            baseline: false,
            remove: false,
            dry_run: false,
            json_mode,
            cache_dir: None,
        },
    )
}

#[cfg(test)]
mod tests;
