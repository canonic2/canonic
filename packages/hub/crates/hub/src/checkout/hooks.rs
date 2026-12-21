//! Ordered checkout setup effects with durable progress on the owning registration.

use crate::execution::hooks as commands;
use crate::features::configuration::{
    self,
    hooks::{Event, Hook},
    secrets,
};
use crate::workspaces::{
    engine::{Engine, lock},
    model::{Error, Operation, Phase, Result, Workspace},
    storage::Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

const BLOCKED: &str = "workspace_hook";
const CANCELLED: &str = "workspace_hook_cancelled";
const INTERRUPTED: &str = "workspace_hook_interrupted";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Progress {
    steps: Vec<Step>,
    completed: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    command_started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sandbox: Option<crate::execution::process::model::Sandbox>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    SecretsSync {
        id: String,
        target: String,
        file: String,
        delivery: secrets::File,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        suggestions: secrets::Suggestions,
    },
    Command {
        invocation: commands::Command,
    },
    SkippedCommand {
        id: String,
    },
}

impl Progress {
    /// Whether steps remain to run.
    pub(crate) fn unfinished(&self) -> bool {
        self.completed < self.steps.len()
    }

    pub(crate) fn view(&self, failed: bool, cancelled: bool) -> Value {
        json!(self.steps.iter().enumerate().map(|(index, step)| {
            let status = if index < self.completed { "completed" }
                else if cancelled { "cancelled" }
                else if failed && index == self.completed { "blocked" }
                else if index == self.completed && self.command_started { "running" }
                else { "pending" };
            match step {
                Step::SecretsSync { id, target, file, .. } =>
                    json!({"id":id,"action":"secrets_sync","target":target,"file":file,"status":status}),
                Step::Command { invocation } =>
                    json!({"id":invocation.id,"action":"command","status":status}),
                Step::SkippedCommand { id } =>
                    json!({"id":id,"action":"command","status":"skipped"}),
            }
        }).collect::<Vec<_>>())
    }
}

pub(crate) fn blocked(error: &Error) -> bool {
    matches!(error.code.as_str(), BLOCKED | INTERRUPTED)
}

pub(crate) fn retryable(operation: &Operation) -> bool {
    operation.phase == Phase::Failed
        && operation.detail.as_deref() == Some(BLOCKED)
        && !interrupted(operation)
}

pub(crate) fn interrupted(operation: &Operation) -> bool {
    operation.detail.as_deref() == Some(INTERRUPTED)
        || (operation.detail.as_deref() == Some(BLOCKED)
            && operation
                .failure_context
                .get("cause")
                .and_then(Value::as_str)
                == Some("hook_interrupted"))
        || (operation.phase == Phase::RecoveryRequired
            && operation
                .checkout_hooks
                .as_ref()
                .is_some_and(|progress| progress.command_started))
}

fn blocked_error(id: Option<&str>, error: &Error) -> Error {
    let mut blocked = Error::new(
        BLOCKED,
        id.map_or_else(
            || format!("Checkout hooks: {}", error.message),
            |id| format!("Checkout hook {id}: {}", error.message),
        ),
    );
    if let Some(id) = id {
        blocked.context.insert("hook".into(), json!(id));
    }
    blocked.context.insert("cause".into(), json!(error.code));
    blocked
}

fn plan(project: &Path) -> Result<Option<Progress>> {
    if !configuration::location::present(project) {
        return Ok(None);
    }
    let config_error =
        |error: configuration::Error| Error::new("hook_configuration", error.to_string());
    let config = configuration::load(project, &BTreeMap::new()).map_err(config_error)?;
    let steps: Vec<_> = config
        .recipe
        .hooks
        .after_checkout
        .iter()
        .map(|hook| match hook {
            Hook::SecretsSync { id, target, file } => {
                let delivery = secrets::sync_file(&config.recipe, target, file)
                    .expect("validated hook target");
                let suggestions = delivery
                    .inputs()
                    .values()
                    .filter_map(|source| {
                        let secrets::Source::Grant(name) = secrets::Source::parse(source)? else {
                            return None;
                        };
                        Some((
                            name.to_owned(),
                            config.recipe.secret_grants.get(name)?.clone(),
                        ))
                    })
                    .collect();
                Step::SecretsSync {
                    id: id.clone(),
                    target: target.clone(),
                    file: file.clone(),
                    delivery: delivery.clone(),
                    suggestions,
                }
            }
            Hook::Command { .. } if config.recipe.hooks.allow_commands => Step::Command {
                invocation: commands::Command::from_hook(&config.recipe, hook, None)
                    .expect("workspace command hook"),
            },
            Hook::Command { id, .. } => Step::SkippedCommand { id: id.clone() },
        })
        .collect();
    if steps.is_empty() {
        return Ok(None);
    }
    Ok(Some(Progress {
        steps,
        completed: 0,
        command_started: false,
        sandbox: None,
    }))
}

impl Engine {
    pub(crate) fn run_checkout_hooks(
        &self,
        operation: &Operation,
        workspace: &Workspace,
        data: &Path,
    ) -> Result<bool> {
        let project = &operation.attach().project.path;
        let check = || {
            let store = lock(&self.store)?;
            let owner = active(&store.state, operation)?;
            if owner.cancellation_requested {
                return Err(Error::new(CANCELLED, "checkout hook cancelled"));
            }
            Ok(())
        };
        match check() {
            Err(error) if error.code == CANCELLED => return Ok(false),
            result => result?,
        }
        let mut progress = if let Some(progress) = &operation.checkout_hooks {
            progress.clone()
        } else if let Some(progress) = plan(project).map_err(|error| blocked_error(None, &error))? {
            self.save_checkout_hooks(operation, &progress)?;
            progress
        } else {
            return Ok(true);
        };

        while let Some(step) = progress.steps.get(progress.completed).cloned() {
            let (id, result) = match step {
                Step::SecretsSync {
                    id,
                    target,
                    file,
                    delivery,
                    suggestions,
                } => {
                    let sync = crate::execution::secrets::sync_declared_file(
                        (project, &workspace.project_id),
                        &workspace.checkout,
                        &target,
                        &file,
                        &delivery,
                        &suggestions,
                        &check,
                    )
                    .map(|_| ());
                    (id, sync)
                }
                Step::Command { invocation: action } => {
                    if progress.command_started {
                        let mut error = blocked_error(
                            Some(&action.id),
                            &Error::new(
                                "hook_interrupted",
                                "an interrupted command has an unknown outcome; inspect its effects and remove the incomplete workspace before creating a replacement",
                            ),
                        );
                        error.code = INTERRUPTED.into();
                        return Err(error);
                    }
                    let config = configuration::load(project, &BTreeMap::new())
                        .ok()
                        .filter(|config| config.recipe.hooks.allow_commands)
                        .ok_or_else(|| {
                            blocked_error(
                                Some(&action.id),
                                &Error::new(
                                    "hook_approval_required",
                                    "restore local command hook approval to resume this step",
                                ),
                            )
                        })?;
                    let sandbox = commands::workspace_sandbox(&config.recipe, workspace, data)
                        .map_err(|error| blocked_error(Some(&action.id), &error))?;
                    progress.command_started = true;
                    self.save_checkout_hooks(operation, &progress)?;
                    let context = commands::Context {
                        checkout: &workspace.checkout,
                        event: Event::AfterCheckout,
                        target: None,
                        data,
                        sandbox: sandbox.as_ref(),
                        ports: None,
                        report: None,
                    };
                    let result = commands::run(&action, &context, &check);
                    progress.command_started = false;
                    if result.is_err() {
                        self.save_checkout_hooks(operation, &progress)?;
                    }
                    (action.id, result)
                }
                Step::SkippedCommand { id } => (id, check()),
            };
            match result {
                Err(error) if error.code == CANCELLED => return Ok(false),
                Err(error) => return Err(blocked_error(Some(&id), &error)),
                Ok(()) => {}
            }
            progress.completed += 1;
            self.save_checkout_hooks(operation, &progress)?;
        }
        Ok(true)
    }

    fn save_checkout_hooks(&self, operation: &Operation, progress: &Progress) -> Result<()> {
        Store::commit_released(lock(&self.store)?, |state| {
            active(state, operation)?;
            state
                .operations
                .get_mut(&operation.id)
                .expect("active operation")
                .checkout_hooks = Some(progress.clone());
            Ok(())
        })
    }
}

fn active<'a>(
    state: &'a crate::workspaces::model::Registry,
    operation: &Operation,
) -> Result<&'a Operation> {
    state
        .operations
        .get(&operation.id)
        .filter(|current| {
            current.phase == Phase::EffectPending
                && current.generation_id == operation.generation_id
                && state
                    .workspaces
                    .get(&operation.workspace_id)
                    .is_some_and(|workspace| workspace.operation_id == operation.id)
        })
        .ok_or_else(|| {
            Error::new(
                "stale_generation",
                "checkout hook no longer owns its registration",
            )
        })
}
