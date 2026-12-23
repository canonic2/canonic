//! How long an agent terminal lives. It stays open for more turns by default.
//! One started with `end_on_done` ends once the agent's own `done` report is
//! saved and the turn that made it has settled.

use super::{Instant, NotReady, Terminal, Value, json, model::now};
use crate::features::agents::milestones::Event;

use canonic_agent_kit::terminal::lifetime::{self, Phase, Report};

#[derive(Debug, Default)]
pub(super) struct Lifetime(lifetime::Lifetime);

impl Lifetime {
    pub(super) fn new(end_on_done: bool, turn_observable: bool) -> Self {
        Self(lifetime::Lifetime::new(end_on_done, turn_observable))
    }

    pub(super) fn take_over(&mut self, why: &'static str) {
        self.0.take_over(now(), why);
    }

    pub(super) fn report(&mut self, event: &Event, unavailable: Option<&NotReady>) {
        if event.kind != "agent.report" {
            return;
        }
        let report = match event.fields["kind"].as_str() {
            Some("done") => Report::Done,
            Some("question" | "blocked") => Report::NeedsInput,
            _ => return,
        };
        self.0.report(
            report,
            event.occurred_at,
            unavailable.map(|reason| reason.state()),
        );
    }

    pub(super) fn describe(&self, report: &mut Value) {
        let (state, reason) = match self.0.phase() {
            Phase::Reusable => {
                report["lifetime"] = json!("reusable");
                return;
            }
            Phase::Unobservable => ("waiting", Some("turn_not_observable")),
            Phase::Waiting(reason) => ("waiting", reason),
            Phase::Settling => ("settling", None),
            Phase::Ending => ("ending", None),
        };
        report["lifetime"] = json!("until_done");
        report["lifetime_state"] = json!(state);
        if let Some(reason) = reason {
            report["lifetime_reason"] = json!(reason);
        }
    }

    /// The lifetime in words, for the start result.
    pub(super) fn detail(&self) -> &'static str {
        match self.0.phase() {
            Phase::Reusable => {
                "The terminal stays open for more turns after a done report. Stop it when you no longer need it."
            }
            Phase::Unobservable => {
                "Hub cannot tell when this agent's turn settles, so the terminal stays open after a done report. Stop it when you no longer need it."
            }
            Phase::Waiting(_) | Phase::Settling | Phase::Ending => {
                "Hub ends the terminal after the agent's own done report, once that turn settles."
            }
        }
    }
}

impl Terminal {
    /// Ends the terminal with `stop` if its agent reported done and is now
    /// idle. Input is reserved first, so no new turn or attachment begins
    /// meanwhile.
    pub(super) fn end_if_done(&self, stop: impl FnOnce(&str) -> bool) {
        let execution = {
            let mut state = self.state();
            let now = Instant::now();
            // Codex can report idle before it has drawn its last output.
            if state.lifetime.0.phase() != Phase::Settling
                || state.closed
                || state.is_changing(now)
                || self.input_ready(&state, now) != Some(Ok(()))
                || !state.lifetime.0.begin_end()
            {
                return;
            }
            state.delivering = true;
            state.journal.execution().to_owned()
        };
        if !stop(&execution) {
            let mut state = self.state();
            state.delivering = false;
            state.lifetime.0.stop_failed();
        }
    }
}

#[cfg(test)]
mod tests;
