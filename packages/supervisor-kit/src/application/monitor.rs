//! Per-application monitor. No callback runs under the publication lock.
use super::{
    Context, Controller, Failure, Launch, Observation, Phase, Policy, Result, Session, Shared,
    native::Tree, profile::Directory,
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(100);

impl<T> Shared<T> {
    fn transition(&self, phase: Phase, cause: Option<Failure>, current: Option<Arc<Session<T>>>) {
        let mut state = self.lock();
        if !state.stop {
            let previous = std::mem::replace(&mut state.current, current);
            state.publish(phase, cause);
            self.changed.notify_all();
            drop(state);
            drop(previous);
        }
    }

    fn pause(&self, duration: Duration) -> Result<()> {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.lock(), duration, |state| !state.stop)
            .expect("application wait");
        if state.stop {
            Err(Failure::Stopped)
        } else {
            Ok(())
        }
    }
}

#[derive(Default)]
struct Attempt {
    directory: Option<Directory>,
    tree: Option<Tree>,
    ready_since: Option<Instant>,
    stable: bool,
}

impl Attempt {
    fn end_healthy_period(&mut self, reset_after: Duration) {
        self.stable |= self
            .ready_since
            .take()
            .is_some_and(|start| start.elapsed() >= reset_after);
    }

    fn check<T>(&self, shared: &Shared<T>, deadline: Instant) -> Result<()> {
        if shared.stopping() {
            return Err(Failure::Stopped);
        }
        if let Some(tree) = &self.tree
            && tree.exited()?
        {
            return Err(Failure::Exited);
        }
        if Instant::now() >= deadline {
            return Err(Failure::Timeout);
        }
        Ok(())
    }

    fn with_context<T, R>(
        &self,
        shared: &Shared<T>,
        deadline: Instant,
        action: impl FnOnce(&Context<'_>) -> R,
    ) -> R {
        let (output, marker_seen) = self.tree.as_ref().map_or_default(Tree::snapshot);
        action(&Context {
            deadline,
            profile: self.directory.as_ref().map(Directory::path),
            pid: self.tree.as_ref().map(Tree::id),
            output: &output,
            marker_seen,
            cancelled: &|| shared.stopping(),
        })
    }

    fn start<C: Controller>(
        &mut self,
        shared: &Shared<C::Connection>,
        controller: &C,
        policy: &Policy,
    ) -> Result<Arc<Session<C::Connection>>> {
        let deadline = Instant::now() + policy.startup;
        self.directory = policy
            .profile
            .as_ref()
            .map(super::Profile::open)
            .transpose()?;
        self.check(shared, deadline)?;
        let launch = self.with_context(shared, deadline, |context| controller.launch(context))?;
        self.check(shared, deadline)?;
        match launch {
            Launch::Owned(command) => {
                let capture = shared.lock().output.clone();
                self.tree = Some(Tree::spawn(
                    capture,
                    *command,
                    policy.output_bytes,
                    controller.marker(),
                )?);
            }
            Launch::Attached if self.directory.is_some() => return Err(Failure::Invalid),
            Launch::Attached => {}
        }
        let mut phase = Phase::Initializing;
        shared.transition(phase, None, None);
        let mut delay = Duration::from_millis(5);
        loop {
            self.check(shared, deadline)?;
            let probe_deadline = deadline.min(Instant::now() + policy.health_timeout);
            let observation =
                self.with_context(shared, probe_deadline, |ctx| controller.observe(ctx))?;
            self.check(shared, deadline)?;
            let next = match observation {
                Observation::Pending => Phase::Initializing,
                Observation::WaitingForUser => Phase::WaitingForUser,
                Observation::Ready(connection) => {
                    let generation = shared.lock().generation;
                    return Ok(Arc::new(Session {
                        generation,
                        pid: self.tree.as_ref().map(Tree::id),
                        connection,
                    }));
                }
            };
            if phase != next {
                phase = next;
                shared.transition(phase, None, None);
            }
            shared.pause(delay.min(deadline.saturating_duration_since(Instant::now())))?;
            delay = (delay * 2).min(TICK);
        }
    }

    fn watch<C: Controller>(
        &mut self,
        shared: &Shared<C::Connection>,
        controller: &C,
        policy: &Policy,
    ) -> Result<std::convert::Infallible> {
        let session = self.start(shared, controller, policy)?;
        self.ready_since = Some(Instant::now());
        shared.transition(Phase::Ready, None, Some(session.clone()));
        let mut failures = 0;
        loop {
            let next = Instant::now() + policy.health_interval;
            while Instant::now() < next {
                let remaining = next.saturating_duration_since(Instant::now());
                shared.pause(if self.tree.is_some() {
                    remaining.min(TICK)
                } else {
                    remaining
                })?;
                if let Some(tree) = &self.tree
                    && tree.exited()?
                {
                    return Err(Failure::Exited);
                }
            }
            let deadline = Instant::now() + policy.health_timeout;
            let healthy = self.with_context(shared, deadline, |context| {
                controller.healthy(context, &session.connection)
            });
            if let Some(tree) = &self.tree
                && tree.exited()?
            {
                return Err(Failure::Exited);
            }
            if matches!(healthy, Ok(true)) && Instant::now() < deadline {
                if failures > 0 {
                    self.ready_since = Some(Instant::now());
                    shared.transition(Phase::Ready, None, Some(session.clone()));
                    failures = 0;
                }
            } else {
                if failures == 0 {
                    self.end_healthy_period(policy.restart.reset_after);
                    shared.transition(Phase::Degraded, Some(Failure::Unhealthy), None);
                }
                failures += 1;
                if failures >= policy.failures {
                    return Err(Failure::Unhealthy);
                }
            }
        }
    }

    fn close<C: Controller>(
        &mut self,
        shared: &Shared<C::Connection>,
        controller: &C,
        policy: &Policy,
    ) -> Result<()> {
        let deadline = Instant::now() + policy.grace;
        let requested = self
            .tree
            .as_ref()
            .is_some_and(|tree| matches!(tree.exited(), Ok(false)))
            && catch_unwind(AssertUnwindSafe(|| {
                self.with_context(shared, deadline, |ctx| controller.request_stop(ctx))
            }))
            .unwrap_or(false);
        if let Some(tree) = &mut self.tree
            && tree.finish(requested, deadline).is_err()
        {
            // Keep the process handle and profile lease until cleanup succeeds.
            shared.transition(Phase::Stopping, Some(Failure::Cleanup), None);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                if tree.finish(false, Instant::now()).is_ok() {
                    break;
                }
            }
        }
        if let Some(directory) = &mut self.directory {
            directory.cleanup()?;
        }
        Ok(())
    }
}

pub(super) fn run<C: Controller>(shared: &Shared<C::Connection>, controller: &C, policy: &Policy) {
    let restart = policy.restart;
    let mut retries = 0;
    let mut delay = restart.initial;
    let failure = loop {
        {
            let mut state = shared.lock();
            if state.stop {
                break Failure::Stopped;
            }
            state.generation += 1;
            state.output = Arc::default();
            state.publish(Phase::Starting, None);
        }
        let mut attempt = Attempt::default();
        let result = catch_unwind(AssertUnwindSafe(|| {
            attempt.watch(shared, controller, policy)
        }));
        let Err(failure) = result.unwrap_or(Err(Failure::Controller));
        attempt.end_healthy_period(restart.reset_after);
        shared.transition(Phase::Stopping, Some(failure), None);
        if attempt.close(shared, controller, policy).is_err() {
            break Failure::Cleanup;
        }
        if attempt.stable {
            retries = 0;
            delay = restart.initial;
        }
        drop(attempt);
        if retries >= restart.retries || matches!(failure, Failure::Invalid | Failure::Stopped) {
            break failure;
        }
        retries += 1;
        shared.transition(Phase::Restarting, Some(failure), None);
        if shared.pause(delay).is_err() {
            break Failure::Stopped;
        }
        delay = (delay * 2).min(restart.maximum);
    };
    let mut state = shared.lock();
    let outcome = if state.stop && failure != Failure::Cleanup {
        state.publish(Phase::Stopped, None);
        Failure::Stopped
    } else {
        state.publish(Phase::Failed, Some(failure));
        failure
    };
    let _ = state.run.set(outcome);
    shared.changed.notify_all();
}
