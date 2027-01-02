//! Async execution for an admitted Workflow Kit run.
//!
//! The host binds resources, chooses which actions can overlap, and keeps
//! authority over their effects. The runner owns time, tickets and cleanup.
#![forbid(unsafe_code)]

#[cfg(feature = "desktop")]
pub mod desktop;
#[cfg(feature = "durable")]
pub mod durable;
pub mod schedule;

#[cfg(feature = "agents")]
pub mod agents;
#[cfg(feature = "programs")]
pub mod artifacts;
#[cfg(feature = "connections")]
pub mod connections;
#[cfg(feature = "drivers")]
pub mod drivers;
#[cfg(feature = "programs")]
pub mod programs;

use canonic_workflow_kit_engine::{
    Action, Completion, Dispatch, Event, Failure, FailureKind, Run, RunError, Value,
};
use futures_util::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use std::{collections::BTreeSet, time::Duration};
use tokio::{sync::watch, time::Instant};

/// How a host handles a single dispatch.
pub enum Work<T> {
    Complete(Completion),
    /// An owned operation, polled alongside other independent steps.
    /// On cancellation, stop the work and return its final evidence.
    Pending(BoxFuture<'static, T>),
    /// End the run without granting a pending approval.
    Stop,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Complete(Value),
    Stopped,
}

#[derive(Debug, thiserror::Error)]
pub enum Error<E> {
    #[error("{0}")]
    Step(Failure),
    #[error("{0}")]
    Engine(#[from] RunError),
    #[error("host refused or failed to execute a step: {0}")]
    Host(E),
    #[error("a runner can only drive one workflow")]
    AlreadyStarted,
}

/// Output-free observation. No arguments, headers, descriptions or results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trace {
    pub ticket: u64,
    pub line: usize,
    pub elapsed_ms: u64,
    pub phase: Phase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Dispatch { attempt: u32 },
    Receipt,
    Failure(FailureKind),
    Stopped,
}

/// Adapter for one run. Prepare independent work in `dispatch` and return it
/// as `Work::Pending`. Use inline, cancellation-safe futures for exclusive I/O.
pub trait Host {
    type Job: Send + 'static;
    type Error;

    /// Receive dispatch and settlement events. Dropped jobs have no receipt.
    fn observe(&mut self, _trace: Trace) {}

    /// Run alone with respect to other jobs. Pending approvals hold no resources.
    fn exclusive(&self, _action: &Action) -> bool {
        true
    }

    /// Recheck grants and bind arguments. Only approvals lack a deadline.
    /// A long-lived approval should return pending work so other lanes run.
    fn dispatch(
        &mut self,
        request: Dispatch,
        deadline: Option<Instant>,
        cancelled: watch::Receiver<bool>,
    ) -> impl Future<Output = Result<Work<Self::Job>, Self::Error>> + Send;

    /// Collect a job's evidence and produce a receipt.
    ///
    /// # Errors
    /// Return the host error if the job cannot be settled safely.
    fn finish(&mut self, line: usize, job: Self::Job) -> Result<Completion, Self::Error>;

    /// Retain cleanup evidence without replacing the primary failure.
    fn cancelled(&mut self, line: usize, job: Self::Job) {
        let _ = self.finish(line, job);
    }
}

struct Finished<T> {
    ticket: u64,
    line: usize,
    job: T,
}

/// One run's outstanding work. Retain this object outside an enclosing
/// timeout so that even after dropping the run future, jobs can be drained.
pub struct Runner<T> {
    active: FuturesUnordered<BoxFuture<'static, Finished<T>>>,
    cancel: watch::Sender<bool>,
    started: bool,
}

impl<T> Default for Runner<T> {
    fn default() -> Self {
        Self {
            active: FuturesUnordered::new(),
            cancel: watch::Sender::new(false),
            started: false,
        }
    }
}

impl<T: Send + 'static> Runner<T> {
    /// Run a freshly started workflow. Requires a Tokio runtime with time enabled.
    /// On failure or a host stop, cancel outstanding jobs and collect their
    /// evidence before returning the original result.
    ///
    /// # Errors
    /// Reports engine, step or host failures, or a second use of this runner.
    pub async fn run<H: Host<Job = T>>(
        &mut self,
        run: Run<'_>,
        host: &mut H,
    ) -> Result<Outcome, Error<H::Error>> {
        let outcome = self.drive(run, host).await;
        if !matches!(outcome, Ok(Outcome::Complete(_))) {
            self.cancel(|line, job| host.cancelled(line, job)).await;
        }
        outcome
    }

    /// Stop and settle outstanding jobs after external cancellation of `run`.
    pub async fn cancel(&mut self, mut collect: impl FnMut(usize, T)) {
        if !self.active.is_empty() {
            self.cancel.send_replace(true);
            while let Some(done) = self.active.next().await {
                collect(done.line, done.job);
            }
        }
    }

    /// Drive a workflow under an outer timeout. Save the result first, then
    /// always call [`Self::cancel`] outside the timeout to drain outstanding work.
    /// Prefer [`Self::run`] when there is no outer deadline.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::run`], before cleanup.
    pub async fn drive<H: Host<Job = T>>(
        &mut self,
        mut run: Run<'_>,
        host: &mut H,
    ) -> Result<Outcome, Error<H::Error>> {
        if self.started {
            return Err(Error::AlreadyStarted);
        }
        self.started = true;
        let mut busy = BTreeSet::new();
        let mut queued = None;
        let mut exclusive = false;
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        'drive: loop {
            match run.poll(elapsed(start))? {
                Event::Complete(value) => return Ok(Outcome::Complete(value)),
                Event::Failed(error) => return Err(step_error(error, queued)),
                Event::Waiting { until_ms } => {
                    tokio::select! {
                        Some(done) = self.active.next() => {
                            busy.remove(&done.ticket);
                            finish(&mut run, host, start, done)?;
                        }
                        () = wait(until_ms.map(at)) => {}
                    }
                }
                Event::Dispatch(request) => {
                    let deadline = request.deadline_ms.map(at);
                    let line = request.line;
                    let ticket = request.ticket;
                    // A different branch may expire before this step does.
                    // Poll the engine again on expiry to get the exact failure.
                    let approval = matches!(request.action, Action::Approve(_));
                    let alone = host.exclusive(&request.action);
                    if alone || (exclusive && !approval) {
                        while !busy.is_empty() {
                            let Some(Some(done)) =
                                within(run.next_deadline_ms().map(at), self.active.next()).await
                            else {
                                queued = Some((line, request.step));
                                continue 'drive;
                            };
                            busy.remove(&done.ticket);
                            finish(&mut run, host, start, done)?;
                        }
                    }
                    let due = run.next_deadline_ms().map(at);
                    if due.is_some_and(|end| end <= Instant::now()) {
                        queued = Some((line, request.step));
                        continue;
                    }
                    host.observe(Trace {
                        ticket,
                        line,
                        elapsed_ms: elapsed(start),
                        phase: Phase::Dispatch {
                            attempt: request.attempt,
                        },
                    });
                    let Some(work) = within(
                        due,
                        host.dispatch(request, deadline, self.cancel.subscribe()),
                    )
                    .await
                    else {
                        continue;
                    };
                    match work.map_err(Error::Host)? {
                        Work::Complete(receipt) => {
                            complete(&mut run, host, line, ticket, start, receipt)?;
                        }
                        Work::Stop => {
                            host.observe(Trace {
                                ticket,
                                line,
                                elapsed_ms: elapsed(start),
                                phase: Phase::Stopped,
                            });
                            return Ok(Outcome::Stopped);
                        }
                        Work::Pending(job) => {
                            if !approval {
                                busy.insert(ticket);
                                exclusive = alone;
                            }
                            self.active.push(Box::pin(async move {
                                Finished {
                                    ticket,
                                    line,
                                    job: job.await,
                                }
                            }));
                        }
                    }
                }
            }
        }
    }
}

fn step_error<E>(mut failure: Failure, queued: Option<(usize, String)>) -> Error<E> {
    if failure.kind == FailureKind::TimedOut {
        failure.message =
            if queued.is_some_and(|(line, step)| failure.line == line && failure.step == step) {
                "Step deadline reached before dispatch".into()
            } else {
                "Step timed out. Its effect may have occurred.".into()
            };
    }
    Error::Step(failure)
}

async fn within<F: Future>(deadline: Option<Instant>, operation: F) -> Option<F::Output> {
    if deadline.is_some_and(|end| end <= Instant::now()) {
        return None;
    }
    tokio::select! {
        biased;
        () = wait(deadline) => None,
        value = operation => Some(value),
    }
}

async fn wait(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
    } else {
        std::future::pending::<()>().await;
    }
}

fn elapsed(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn finish<H: Host>(
    run: &mut Run<'_>,
    host: &mut H,
    start: Instant,
    done: Finished<H::Job>,
) -> Result<(), Error<H::Error>> {
    let receipt = host.finish(done.line, done.job).map_err(Error::Host)?;
    complete(run, host, done.line, done.ticket, start, receipt)
}

fn complete<H: Host>(
    run: &mut Run<'_>,
    host: &mut H,
    line: usize,
    ticket: u64,
    start: Instant,
    receipt: Completion,
) -> Result<(), Error<H::Error>> {
    let elapsed_ms = elapsed(start);
    let phase = match &receipt {
        Completion::Failure(kind, _) => Phase::Failure(*kind),
        _ => Phase::Receipt,
    };
    host.observe(Trace {
        ticket,
        line,
        elapsed_ms,
        phase,
    });
    let result = run.complete(ticket, elapsed_ms, receipt);
    if let Some(failure) = run.failure() {
        return Err(step_error(failure.clone(), None));
    }
    result.map_err(Error::Engine)
}
