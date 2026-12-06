//! Command hooks are part of the exact confirmed removal inventory.

use super::{Engine, Error, Inventory, Operation, Outcome, Phase, Result, Workspace, lock, owned};
use crate::execution::hooks::{Command, Context, run, workspace_sandbox};
use crate::features::configuration::{self, hooks::Event};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    commands: Vec<Command>,
    sandbox: Option<crate::execution::process::model::Sandbox>,
}

pub(super) fn decorate(result: &mut Value, inventory: &Inventory) {
    if let Some(plan) = &inventory.before_remove {
        result["hooks"]["before_remove"] = json!(plan.commands);
    }
}

impl Engine {
    pub(super) fn removal_hooks(workspace: &Workspace, root: &Path) -> Result<Option<Plan>> {
        if workspace.removal.is_some()
            || workspace.data_receipt.is_none()
            || (workspace.git_receipt.is_none() && workspace.gate_receipt.is_none())
            || !workspace.checkout.path.is_dir()
        {
            return Ok(None);
        }
        let project = super::super::project::root_of(root);
        // An invalid current config must not prevent abandonment of an owned
        // checkout. Only a readable, approved hook plan joins the inventory.
        let Ok(config) = configuration::load(project, &BTreeMap::new()) else {
            return Ok(None);
        };
        let commands = Command::select(&config.recipe, Event::BeforeRemove, None);
        if commands.is_empty() {
            return Ok(None);
        }
        let data = root.join("workspaces").join(&workspace.data_id);
        let sandbox = workspace_sandbox(&config.recipe, workspace, &data)?;
        Ok(Some(Plan { commands, sandbox }))
    }

    pub(super) fn run_removal_hooks(
        &self,
        op: &Operation,
        workspace: &Workspace,
        plan: &Plan,
    ) -> Result<bool> {
        let root = lock(&self.store)?.root.clone();
        if Self::removal_hooks(workspace, &root)?.as_ref() != Some(plan) {
            self.finish_cleanup(
                op,
                Phase::Failed,
                Some("cleanup_inventory_changed"),
                None,
                |_| {},
            )?;
            return Ok(false);
        }
        let data = root.join("workspaces").join(&workspace.data_id);
        let check = || {
            let store = lock(&self.store)?;
            owned(&store.state, op, &self.manager_id)?;
            if store.state.operations[&op.id].cancellation_requested {
                return Err(Error::new("hook_cancelled", "removal was cancelled"));
            }
            Ok(())
        };
        let context = Context {
            checkout: &workspace.checkout,
            event: Event::BeforeRemove,
            target: None,
            data: &data,
            sandbox: plan.sandbox.as_ref(),
            ports: None,
            report: None,
        };
        for action in &plan.commands {
            let key = format!("hook/{}", action.id);
            let prior = lock(&self.store)?.state.operations[&op.id]
                .cleanup
                .as_ref()
                .expect("owned cleanup")
                .results
                .get(&key)
                .cloned();
            if let Some(prior) = prior {
                if prior.kept.as_deref() == Some("completed") {
                    continue;
                }
                let mut interrupted = op.clone();
                interrupted.message = Some(format!(
                    "Removal hook {} has an unknown outcome. Inspect the checkout before starting a new removal.",
                    action.id
                ));
                self.finish_cleanup(
                    &interrupted,
                    Phase::Failed,
                    Some("hook_interrupted"),
                    None,
                    |_| {},
                )?;
                return Ok(false);
            }
            if let Err(error) = check() {
                if error.code == "hook_cancelled" {
                    self.finish_cleanup(op, Phase::Cancelled, None, None, |_| {})?;
                    return Ok(false);
                }
                return Err(error);
            }
            let record =
                |outcome| self.record_results(op, &BTreeMap::from([(key.clone(), outcome)]), None);
            record(Outcome {
                kept: Some("running".into()),
                ..Outcome::default()
            })?;
            let outcome = run(action, &context, &check);
            let success = outcome.is_ok();
            let outcome = match outcome {
                Ok(()) => Outcome {
                    kept: Some("completed".into()),
                    ..Outcome::default()
                },
                Err(error) => Outcome {
                    failed: vec![format!("{}: {}", error.code, error.message)],
                    ..Outcome::default()
                },
            };
            record(outcome)?;
            if !success {
                let cancelled = self.cleanup_cancelled(&op.id)?;
                self.finish_cleanup(
                    op,
                    if cancelled {
                        Phase::Cancelled
                    } else {
                        Phase::Failed
                    },
                    (!cancelled).then_some("workspace_hook"),
                    None,
                    |_| {},
                )?;
                return Ok(false);
            }
        }
        Ok(true)
    }
}
