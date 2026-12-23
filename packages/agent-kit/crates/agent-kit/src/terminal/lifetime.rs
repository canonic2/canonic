//! Optional terminal shutdown after a verified completion report and a settled turn.
//! The host supplies report timestamps, reserves input and stops the process.

/// A verified report from the agent running in this terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Done,
    NeedsInput,
}

/// Whether the host should keep a terminal available for another turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// A done report never ends the terminal.
    #[default]
    Reusable,
    /// Asked to end on done, but the host can't see when this kind's turns settle.
    Unobservable,
    /// No done report to act on, and why an earlier one didn't end it.
    Waiting(Option<&'static str>),
    /// The agent reported done; its turn may still be running.
    Settling,
    Ending,
}

/// Tracks reports for one execution. Use the same clock for reports and takeovers.
#[derive(Debug, Default)]
pub struct Lifetime {
    phase: Phase,
    /// When someone last took the terminal over. Reports up to then belong to
    /// an earlier turn.
    taken_over: Option<u64>,
    last_report: Option<(u64, Report)>,
}

impl Lifetime {
    #[must_use]
    pub fn new(end_on_done: bool, turn_observable: bool) -> Self {
        Self {
            phase: match (end_on_done, turn_observable) {
                (false, _) => Phase::Reusable,
                (true, false) => Phase::Unobservable,
                (true, true) => Phase::Waiting(None),
            },
            taken_over: None,
            last_report: None,
        }
    }

    /// Someone else decides what happens next, so only a later done report
    /// can end the terminal.
    pub fn take_over(&mut self, at: u64, why: &'static str) {
        self.taken_over = Some(at);
        self.last_report = None;
        if self.phase == Phase::Settling {
            self.phase = Phase::Waiting(Some(why));
        }
    }

    #[must_use]
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Apply a verified report, with the reason observation is unavailable, if any.
    pub fn report(&mut self, report: Report, at: u64, unavailable: Option<&'static str>) {
        if !matches!(self.phase, Phase::Waiting(_) | Phase::Settling) {
            return;
        }
        // Reports can share a clock tick. Preserve arrival order within that
        // tick, but ignore duplicates and older reports, even after a failed stop.
        if self
            .last_report
            .is_some_and(|(previous, kind)| at < previous || (at == previous && kind == report))
        {
            return;
        }
        self.last_report = Some((at, report));
        match report {
            Report::Done => {
                self.phase = if let Some(reason) = unavailable {
                    Phase::Waiting(Some(reason))
                } else if self.taken_over.is_some_and(|taken| at <= taken) {
                    Phase::Waiting(Some("newer_turn"))
                } else {
                    Phase::Settling
                };
            }
            Report::NeedsInput if self.phase == Phase::Settling => {
                self.phase = Phase::Waiting(Some("newer_report"));
            }
            Report::NeedsInput => {}
        }
    }

    /// Call under exclusive input after confirming a settled idle screen.
    /// Returns true once per shutdown attempt.
    #[must_use]
    pub fn begin_end(&mut self) -> bool {
        if self.phase != Phase::Settling {
            return false;
        }
        self.phase = Phase::Ending;
        true
    }

    /// Allow another attempt only after a fresh completion report.
    pub fn stop_failed(&mut self) {
        if self.phase == Phase::Ending {
            self.phase = Phase::Waiting(Some("stop_failed"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_current_completion_can_end_a_turn_once() {
        let mut lifetime = Lifetime::new(true, true);
        lifetime.take_over(5, "input");
        lifetime.report(Report::Done, 5, None);
        assert!(!lifetime.begin_end());
        lifetime.report(Report::Done, 6, None);
        lifetime.report(Report::NeedsInput, 7, None);
        lifetime.report(Report::Done, 6, None);
        assert!(!lifetime.begin_end());
        lifetime.report(Report::Done, 8, None);
        assert!(lifetime.begin_end());
        assert!(!lifetime.begin_end());
        lifetime.stop_failed();
        lifetime.report(Report::Done, 8, None);
        assert!(!lifetime.begin_end());
        lifetime.report(Report::Done, 9, None);
        assert!(lifetime.begin_end());
    }
}
