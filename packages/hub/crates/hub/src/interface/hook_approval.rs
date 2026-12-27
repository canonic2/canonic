//! Works out when a request needs the user's answer about the commands a
//! project's checkout hooks run, and asks the person at this terminal. An MCP
//! host asks through [`super::mcp`]. Without either, the request is refused
//! before it creates anything: no flag or tool argument answers for the user.

use super::{
    batch,
    cli::{Cli, Command, WorkspaceCommand},
    output,
};
use crate::{
    checkout::{
        hooks::approval::{Decision, REVIEW, Review, declared},
        preparation,
    },
    execution::hooks,
    features::configuration::{self, Configuration},
    workspaces::{self, Error, Result, model::Registry, project, storage::Store},
};
use canonic_tui_kit::runtime::prompts::{Selection, select};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt::Write as _, io::Write as _, path::Path};

/// The question and its answers, in the terminal and in a host's form.
pub(super) const QUESTION: &str = "Run these commands in new checkouts?";
pub(super) const RUN: &str = "Run them";
pub(super) const CONTINUE: &str = "Continue without them";

/// The checkout hook commands `cli` would run that the user hasn't decided on.
/// `None` when it can go ahead without asking.
pub(super) fn pending(cli: &Cli) -> Result<Option<Review>> {
    let Command::Workspace { command } = &cli.command else {
        return Ok(None);
    };
    if cfg!(not(unix)) {
        // The request itself reports that this host manages no workspaces.
        return Ok(None);
    }
    match command {
        WorkspaceCommand::Create {
            names,
            request_id,
            provider,
            ..
        } => {
            let project = project::for_creation(&cli.root, cli.root_explicit)?;
            let Some(config) = reviewed(&project.root) else {
                return Ok(None);
            };
            let commands = declared(&config);
            let review = Review::undecided(&project.root, &config, commands, REVIEW.into())?;
            if review.is_none()
                || !creates(&project.state, names, request_id.as_deref())?
                // The creation itself reports a provider it cannot use.
                || workspaces::gate(&project.root, cli.config.as_deref(), provider.as_deref())
                    .is_err()
            {
                return Ok(None);
            }
            Ok(review)
        }
        WorkspaceCommand::Prepare {
            workspace,
            workspaces,
            operation,
            generation,
            request_id,
            from,
            repo_from,
            ..
        } => {
            let project = workspaces::location(cli)?;
            let Some(config) = reviewed(&project.root) else {
                return Ok(None);
            };
            let state = Store::snapshot(&project.state)?;
            if request_id
                .as_deref()
                .is_some_and(|request| state.request_known(request))
            {
                return Ok(None);
            }
            let mut selected = batch::combine_selectors(workspace, workspaces);
            if selected.is_empty() {
                let here = project::working_directory()?;
                selected.push(workspaces::select_registered(&state, &here)?);
            }
            let attempt = Attempt {
                pinned: operation.as_deref().zip(generation.as_deref()),
                revised: from.is_some() || !repo_from.is_empty(),
            };
            let (commands, asks) = attempt.commands(&state, &selected, &config);
            Review::undecided(&project.root, &config, commands, asks)
        }
        _ => Ok(None),
    }
}

/// The configuration of a project whose checkout hook commands need the user's
/// answer. The request itself reports one it cannot read.
fn reviewed(project: &Path) -> Option<Configuration> {
    configuration::load(project, &BTreeMap::new())
        .ok()
        .filter(|config| !config.recipe.hooks.allow_commands)
}

/// Whether creating `names` under `request` makes new workspaces. A repeated
/// request returns what it made, and a registered name is refused.
fn creates(state: &Path, names: &[String], request: Option<&str>) -> Result<bool> {
    let state = Store::snapshot(state)?;
    Ok(request.is_none_or(|request| !state.request_known(request))
        && !state
            .workspaces
            .values()
            .any(|workspace| workspace.removal.is_none() && names.contains(&workspace.name)))
}

/// How a request prepares its workspaces again.
struct Attempt<'a> {
    /// The exact operation and generation it continues.
    pinned: Option<(&'a str, &'a str)>,
    /// Whether it starts from another revision.
    revised: bool,
}

impl Attempt<'_> {
    /// The commands that preparing `selected` runs, and the command that asks
    /// about them in a terminal. The preparation itself reports a workspace or
    /// an attempt it cannot use.
    fn commands(
        &self,
        state: &Registry,
        selected: &[String],
        config: &Configuration,
    ) -> (Vec<hooks::Command>, String) {
        let mut commands = Vec::new();
        let mut retry = String::from("workspace prepare");
        for selector in selected {
            let Ok(workspace) = state.live_workspace(selector) else {
                continue;
            };
            let Some(attempt) = state.operations.get(&workspace.operation_id) else {
                continue;
            };
            let current = self.pinned.is_none_or(|(operation, generation)| {
                operation == attempt.id && generation == attempt.generation_id
            });
            let runs = if self.revised {
                preparation::revisable(workspace, attempt)
            } else {
                preparation::retryable(workspace, attempt)
            };
            if current && runs {
                // An attempt that got as far as its hooks repeats the ones it
                // recorded, whatever the project declares now.
                commands.extend(match &attempt.checkout_hooks {
                    Some(progress) => progress.remaining_commands(),
                    None => declared(config),
                });
                let _ = write!(retry, " -w {}", workspace.id);
            }
        }
        // Only a plain retry can ask in place of the request: another revision
        // is the caller's choice, and it runs what the project declares.
        let asks = if self.revised { REVIEW.into() } else { retry };
        (commands, asks)
    }
}

/// Settles the hook commands `cli` would run and the user hasn't decided on.
/// `false` when they cancelled the request instead.
pub(crate) fn settle(cli: &Cli) -> Result<bool> {
    let Some(review) = pending(cli)? else {
        return Ok(true);
    };
    if !asks(cli) {
        return Err(review.refusal());
    }
    let Some(decision) = ask(&review, CONTINUE)? else {
        return Ok(false);
    };
    review.save(decision)?;
    Ok(true)
}

/// `hub hook approve`: reviews every checkout hook command the project
/// declares, so the user can also change an earlier answer.
pub(crate) fn run(cli: &Cli) -> Result<Value> {
    let project = project::locate(&cli.root, cli.root_explicit)?.root;
    if !configuration::location::present(&project) {
        return Ok(json!({"outcome":"no_commands"}));
    }
    let config = configuration::load(&project, &BTreeMap::new())
        .map_err(|error| Error::new("runtime_configuration", error.to_string()))?;
    let Some(review) = Review::declared(&project, &config) else {
        return Ok(json!({"outcome":"no_commands"}));
    };
    if config.recipe.hooks.allow_commands {
        return Ok(json!({"outcome":"allowed_locally"}));
    }
    if !asks(cli) {
        let decided = review.decided()?.ok_or_else(|| review.refusal())?;
        return Ok(json!({"outcome":decided}));
    }
    let Some(decision) = ask(&review, "Skip them")? else {
        return Ok(json!({"cancelled_by_user":true}));
    };
    review.save(decision)?;
    Ok(json!({"outcome":decision}))
}

fn asks(cli: &Cli) -> bool {
    !cli.json && output::interactive()
}

/// The answer for every command in `review`, or `None` when the user cancels.
/// Enter alone runs nothing and saves nothing.
fn ask(review: &Review, without: &str) -> Result<Option<Decision>> {
    let failed = |error: std::io::Error| Error::new("prompt", error.to_string());
    writeln!(std::io::stdout().lock(), "{}\n", review.text()).map_err(failed)?;
    let answer = select(
        QUESTION,
        vec!["Cancel".into(), without.into(), RUN.into()],
        Some(0),
    )
    .map_err(failed)?;
    Ok(match answer {
        Selection::Selected(1) => Some(Decision::Declined),
        Selection::Selected(2) => Some(Decision::Approved),
        _ => None,
    })
}

pub(crate) fn human(data: &Value) -> String {
    match data["outcome"].as_str() {
        Some("approved") => "New checkouts run this project's checkout hook commands.",
        Some("declined") => {
            "New checkouts skip the checkout hook commands you declined. Run hub hook approve again to change that."
        }
        Some("allowed_locally") => {
            "hooks.allow_commands in hub.local.yml already approves every command hook."
        }
        _ => "This project's checkout hooks run no commands.",
    }
    .into()
}
