//! A host can require evidence before accepting a text response. No
//! continuation, prompt, reminder wording or external effect is implicit.
use super::{Allowance, Batch, Call, Error, Generation, Mode, Request, Reservation, Step, Stop};
use std::time::{Duration, Instant};

/// One application-owned deadline across all requests in an admitted turn.
#[derive(Default)]
pub struct Schedule {
    deadline: Option<Instant>,
    thresholds: Vec<Duration>,
}

/// Timing at dispatch. The application decides whether and how to
/// communicate crossed thresholds. The request has no automatic additions.
pub struct Timing {
    pub remaining: Option<Duration>,
    pub reminders: Vec<Duration>,
}

impl Schedule {
    /// Thresholds are time remaining. Duplicates fire only once.
    #[must_use]
    pub fn until(deadline: Instant, thresholds: impl IntoIterator<Item = Duration>) -> Self {
        let mut thresholds: Vec<_> = thresholds.into_iter().collect();
        thresholds.sort_unstable();
        thresholds.dedup();
        Self {
            deadline: Some(deadline),
            thresholds,
        }
    }

    /// Inspect the budget without consuming any due reminders.
    ///
    /// # Errors
    /// Rejects a reached or expired deadline.
    pub fn remaining(&self, now: Instant) -> Result<Option<Duration>, Error> {
        self.deadline
            .map(|at| {
                at.checked_duration_since(now)
                    .filter(|d| !d.is_zero())
                    .ok_or(Error::Expired)
            })
            .transpose()
    }

    fn check(&self) -> Result<(), Error> {
        self.remaining(Instant::now()).map(|_| ())
    }

    /// Call once per admitted generation. Reuse the result on transport
    /// retries. Supply monotonic observations from the same clock.
    ///
    /// # Errors
    /// Refuses dispatch at or after the deadline.
    pub fn tick(&mut self, now: Instant) -> Result<Timing, Error> {
        let remaining = self.remaining(now)?;
        let mut reminders = Vec::new();
        if let Some(time) = remaining {
            while let Some(&due) = self.thresholds.last() {
                if time > due {
                    break;
                }
                self.thresholds.pop();
                reminders.push(due);
            }
        }
        Ok(Timing {
            remaining,
            reminders,
        })
    }
}

/// Only a provider text result reaches the verifier. Keep external tool
/// batches at the proxy boundary and review local calls as usual.
pub enum Checkpoint {
    Candidate(Candidate),
    Client(Step),
    Review(Batch),
}

/// A provider result and the unused part of its original step allowance.
pub struct Candidate {
    allowance: Allowance,
    step: Step,
}

impl Candidate {
    #[must_use]
    pub fn step(&self) -> &Step {
        &self.step
    }

    #[must_use]
    pub fn into_step(self) -> Step {
        self.step
    }

    /// Reserve another step for a complete, newly approved request.
    /// Include only the history and verification feedback the host chooses.
    ///
    /// # Errors
    /// Rejects an exhausted turn or an oversized continuation.
    pub fn resume(self, request: Request) -> Result<Generation, Error> {
        Reservation::new(self.allowance)?.bind(request)
    }
}

/// Application result after inspecting the finish reason and evidence.
pub enum Verdict<E> {
    Verified(E),
    Stop,
    Continue(Box<Request>),
}

pub struct Outcome<E> {
    pub stop: Stop,
    pub evidence: Option<E>,
}

impl Reservation {
    pub(super) fn checkpoint(self, step: Step) -> Checkpoint {
        if step.calls().is_empty() {
            Checkpoint::Candidate(Candidate {
                allowance: self.allowance,
                step,
            })
        } else if step.calls().iter().any(|c| !step.host_tool(&c.name)) {
            Checkpoint::Client(step)
        } else {
            Checkpoint::Review(Batch::new(self.allowance, step))
        }
    }
}

impl Generation {
    /// Run a verification loop with an optional shared deadline. Only the
    /// host may decide that a provider response is sufficient, send an
    /// approved continuation, or stop without evidence. An external tool
    /// call always returns to the client before any execution.
    ///
    /// Check the deadline inside blocking callbacks too. This driver can
    /// only stop work between callbacks. Record tool receipts before returning.
    ///
    /// # Errors
    /// Stops on expiration, exhausted allowance, rejection, malformed
    /// output, uncertain effects or a host callback error. No automatic retry.
    pub fn run_verified<H, E>(
        mut self,
        schedule: &mut Schedule,
        mut send: impl FnMut(Timing, Mode, &Request) -> Result<Vec<u8>, Error>,
        mut observe: impl FnMut(&Step) -> Result<(), Error>,
        mut review: impl FnMut(&Call) -> Result<H, Error>,
        mut execute: impl FnMut(H) -> Result<String, Error>,
        mut verify: impl FnMut(&Step) -> Result<Verdict<E>, Error>,
    ) -> Result<Outcome<E>, Error> {
        loop {
            let timing = schedule.tick(Instant::now())?;
            let bytes = send(timing, self.mode(), self.request())?;
            let next = self.receive_for_review(&bytes)?;
            observe(match &next {
                Checkpoint::Candidate(answer) => answer.step(),
                Checkpoint::Client(step) => step,
                Checkpoint::Review(batch) => batch.step(),
            })?;
            schedule.check()?;
            match next {
                Checkpoint::Client(step) => {
                    return Ok(Outcome {
                        stop: Stop::Client(step),
                        evidence: None,
                    });
                }
                Checkpoint::Candidate(answer) => {
                    let verdict = verify(answer.step())?;
                    schedule.check()?;
                    let evidence = match verdict {
                        Verdict::Verified(evidence) => Some(evidence),
                        Verdict::Stop => None,
                        Verdict::Continue(request) => {
                            self = answer.resume(*request)?;
                            continue;
                        }
                    };
                    return Ok(Outcome {
                        stop: Stop::Provider(answer.into_step()),
                        evidence,
                    });
                }
                Checkpoint::Review(batch) => {
                    let (mut pending, permits) = batch.review(|call| {
                        schedule.check()?;
                        review(call)
                    })?;
                    for (ticket, permit) in permits {
                        schedule.check()?;
                        pending.accept(ticket, execute(permit)?)?;
                    }
                    self = pending.resume()?;
                }
            }
        }
    }
}
