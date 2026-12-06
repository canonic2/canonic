//! Dispatch for one occurrence of a hook on a frozen target generation.

use super::{Engine, Error, Plan, Result, Run, launch_allowed, lock, storage};
use crate::execution::hooks::{Context, Outcome, run as run_command};
use crate::features::configuration::hooks::Event;

impl Engine {
    pub(super) fn target_hook(
        &self,
        event: Event,
        plan: &Plan,
        run: &Run,
        name: &str,
    ) -> Result<bool> {
        let service = &plan.services[name];
        let Some(actions) = service.hooks.get(&event) else {
            return Ok(true);
        };
        let previous = self
            .run_snapshot(&run.id)?
            .hooks
            .remove(&event)
            .unwrap_or_default();
        if previous
            .iter()
            .any(|outcome| !matches!(outcome, Outcome::Completed { .. }))
        {
            return Ok(false);
        }
        let data = run
            .plan_path
            .ancestors()
            .nth(3)
            .expect("workspace data directory");
        let context = Context {
            checkout: &plan.checkout,
            event,
            target: Some(name),
            data,
            sandbox: service
                .hook_sandbox
                .as_ref()
                .or(service.command.sandbox.as_ref()),
            ports: (event != Event::AfterStop).then_some(&run.ports),
            report: (event == Event::AfterCompletion)
                .then(|| run.services[name].report.as_ref())
                .flatten(),
        };
        let check = || {
            let store = lock(&self.store)?;
            let current = &store.state.runs[&run.id];
            let cancelled = event != Event::AfterStop && !launch_allowed(&store.state, &run.id)?;
            if current.manager_id != self.manager_id || cancelled {
                return Err(Error::new(
                    "hook_cancelled",
                    "target hook owner was stopped or replaced",
                ));
            }
            Ok(())
        };
        for action in actions.iter().skip(previous.len()) {
            if let Err(error) = check() {
                self.save_hook_outcome(
                    run,
                    event,
                    false,
                    Outcome::Failed {
                        id: action.id.clone(),
                        code: error.code,
                        message: error.message,
                    },
                )?;
                return Ok(false);
            }
            self.save_hook_outcome(
                run,
                event,
                false,
                Outcome::Running {
                    id: action.id.clone(),
                },
            )?;
            let outcome = run_command(action, &context, &check);
            let success = outcome.is_ok();
            let outcome = match outcome {
                Ok(()) => Outcome::Completed {
                    id: action.id.clone(),
                },
                Err(error) => Outcome::Failed {
                    id: action.id.clone(),
                    code: error.code,
                    message: error.message,
                },
            };
            self.save_hook_outcome(run, event, true, outcome)?;
            if !success {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn save_hook_outcome(
        &self,
        run: &Run,
        event: Event,
        replace: bool,
        outcome: Outcome,
    ) -> Result<()> {
        storage::Store::commit_released(lock(&self.store)?, |state| {
            let saved = state
                .runs
                .get_mut(&run.id)
                .ok_or_else(|| Error::new("runtime_missing", "hook generation is absent"))?;
            if saved.manager_id != self.manager_id {
                return Err(Error::new(
                    "stale_generation",
                    "hook no longer owns the generation",
                ));
            }
            let outcomes = saved.hooks.entry(event).or_default();
            if replace {
                *outcomes.last_mut().expect("hook start committed") = outcome;
            } else {
                outcomes.push(outcome);
            }
            Ok(())
        })?;
        self.run_changes.notify();
        Ok(())
    }
}
