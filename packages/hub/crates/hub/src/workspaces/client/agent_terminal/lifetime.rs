//! How long an agent terminal lives. It stays open for more turns by default.
//! One started with `end_on_done` ends once the agent's own `done` report is
//! saved and the turn that made it has settled.

use super::{Instant, NotReady, Terminal, Value, json, model::now};
use crate::features::agents::milestones::Event;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// A done report never ends the terminal.
    #[default]
    Reusable,
    /// Asked to end on done, but Hub can't see when this kind's turns settle.
    Unobservable,
    /// No done report to act on, and why an earlier one didn't end it.
    Waiting(Option<&'static str>),
    /// The agent reported done; its turn may still be running.
    Settling,
    Ending,
}

#[derive(Debug, Default)]
pub(super) struct Lifetime {
    phase: Phase,
    /// When someone last took the terminal over. Reports up to then belong to
    /// an earlier turn.
    taken_over: u64,
}

impl Lifetime {
    pub(super) fn new(end_on_done: bool, turn_observable: bool) -> Self {
        Self {
            phase: match (end_on_done, turn_observable) {
                (false, _) => Phase::Reusable,
                (true, false) => Phase::Unobservable,
                (true, true) => Phase::Waiting(None),
            },
            taken_over: 0,
        }
    }

    /// Someone else decides what happens next, so only a later done report
    /// can end the terminal.
    pub(super) fn take_over(&mut self, why: &'static str) {
        self.taken_over = now();
        if self.phase == Phase::Settling {
            self.phase = Phase::Waiting(Some(why));
        }
    }

    /// Follows one of this execution's verified reports. `unavailable` says
    /// why Hub can't observe the terminal now, if it can't.
    pub(super) fn report(&mut self, event: &Event, unavailable: Option<&NotReady>) {
        if !matches!(self.phase, Phase::Waiting(_) | Phase::Settling)
            || event.kind != "agent.report"
        {
            return;
        }
        match event.fields["kind"].as_str() {
            Some("done") => {
                self.phase = if let Some(reason) = unavailable {
                    Phase::Waiting(Some(reason.state()))
                } else if event.occurred_at <= self.taken_over {
                    Phase::Waiting(Some("newer_turn"))
                } else {
                    Phase::Settling
                };
            }
            // The agent wants something after all.
            Some("question" | "blocked") if self.phase == Phase::Settling => {
                self.phase = Phase::Waiting(Some("newer_report"));
            }
            _ => {}
        }
    }

    pub(super) fn describe(&self, report: &mut Value) {
        let (state, reason) = match self.phase {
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
        match self.phase {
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
            if state.lifetime.phase != Phase::Settling
                || state.closed
                || state.is_changing(now)
                || self.input_ready(&state, now) != Some(Ok(()))
            {
                return;
            }
            state.lifetime.phase = Phase::Ending;
            state.delivering = true;
            state.journal.execution().to_owned()
        };
        if !stop(&execution) {
            let mut state = self.state();
            state.delivering = false;
            state.lifetime.phase = Phase::Waiting(Some("stop_failed"));
        }
    }
}

#[cfg(test)]
mod tests;
