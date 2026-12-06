//! The existing target worker cleans its old guard before admitting a new birth.

use super::{
    BTreeMap, Engine, Error, Event, Guard, Observation, Phase, Plan, Result, Run, RuntimeState,
    observe_cleanup,
};

impl Engine {
    pub(super) fn stop_for_restart(
        &self,
        plan: &Plan,
        run: &mut Run,
        guards: &mut BTreeMap<String, Guard>,
    ) -> Result<()> {
        let name = plan.services.keys().next().expect("one target");
        observe_cleanup(run, guards)?;
        let observation = run.services.get_mut(name).expect("planned target");
        observation.phase = "restarting".into();
        for status in run.endpoints.values_mut() {
            *status = "pending".into();
        }
        self.sync_routes(plan, run, false);
        if !self.publish_run(run, None, None)? {
            return Ok(());
        }
        if let Some(guard) = guards.get_mut(name) {
            guard.stop()?;
            if !guard.exited()? {
                return Ok(());
            }
            observe_cleanup(run, guards)?;
            if !run.services[name]
                .report
                .as_ref()
                .is_some_and(|report| report.cleaned)
            {
                self.publish_run(run, None, None)?;
                return Err(Error::new(
                    "process_cleanup_unverified",
                    "old service guard did not verify cleanup",
                ));
            }
        }
        if run.services[name]
            .report
            .as_ref()
            .is_some_and(|report| report.application.is_some())
            && !self.target_hook(Event::AfterStop, plan, run, name)?
        {
            run.state = RuntimeState::Degraded;
            run.failure = Some(format!("{name}: after_stop hook failed"));
            self.publish_run_with_restart(run, None, None, Some(Phase::Failed))?;
            return Ok(());
        }
        let mut replacement = run.clone();
        replacement
            .services
            .insert(name.clone(), Observation::default());
        replacement.failure = None;
        replacement.failure_code = None;
        // Keep serving the same generation and leases. Commit the empty guard
        // slot before a replacement may write its own exact birth receipt.
        if self.publish_run_with_restart(&replacement, None, None, Some(Phase::EffectPending))? {
            guards.remove(name);
            *run = replacement;
        }
        Ok(())
    }
}

pub(super) fn replacement_outcome(run: &Run) -> Option<Phase> {
    let observed = run.services.values().next().expect("one target");
    match observed.phase.as_str() {
        "ready" | "running" => Some(Phase::Succeeded),
        "unhealthy" | "failed" | "exited" => Some(Phase::Failed),
        _ => None,
    }
}
