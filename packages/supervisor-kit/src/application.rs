//! One supervised application, started on demand and shared by concurrent callers.
//! Controller callbacks run on the supervisor thread, outside the status lock.
mod activation;
mod group;
mod monitor;
mod native;
mod probe;
mod profile;
mod program;
mod queue;

pub use activation::{Activated, Manager};
pub use group::Group;
pub use probe::Probe;
pub use profile::Profile;
pub use program::{Presentation, Program};
pub use queue::{Queue, Ticket};

use std::{
    collections::VecDeque,
    path::Path,
    process::Command,
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant},
};

/// A fresh command or a connection to an independently owned service.
/// Only an owned command is signalled on exit.
pub enum Launch {
    Owned(Box<Command>),
    Attached,
}

impl Launch {
    /// Give the supervisor ownership of the command and its process tree.
    #[must_use]
    pub fn owned(command: Command) -> Self {
        Self::Owned(Box::new(command))
    }
}

/// Information for one controller callback. Use the remaining budget for I/O.
pub struct Context<'a> {
    pub deadline: Instant,
    pub profile: Option<&'a Path>,
    pub pid: Option<u32>,
    pub output: &'a [u8],
    pub marker_seen: bool,
    pub cancelled: &'a dyn Fn() -> bool,
}

pub enum Observation<T> {
    Pending,
    WaitingForUser,
    Ready(T),
}

/// A product supplies the application's identity check and interpretation of UI
/// or protocol state. Implementations must honor deadlines and cancellation.
/// Never call blocking methods on the same application from these callbacks.
pub trait Controller: Send + Sync + 'static {
    type Connection: Send + Sync + 'static;

    /// Match a startup banner across pipe reads even when capture is disabled.
    fn marker(&self) -> Option<&[u8]> {
        None
    }

    /// Prepare data and start a new instance or verify an existing one.
    /// # Errors
    /// Return a launch or verification failure before publishing a connection.
    fn launch(&self, context: &Context<'_>) -> Result<Launch>;

    /// Check application readiness. May interact with an application dialog.
    /// # Errors
    /// Return a terminal startup failure, or Pending for a retryable check.
    fn observe(&self, context: &Context<'_>) -> Result<Observation<Self::Connection>>;

    /// Check an already published connection.
    /// # Errors
    /// Any error counts as a failed health check.
    fn healthy(&self, _: &Context<'_>, _: &Self::Connection) -> Result<bool> {
        Ok(true)
    }

    /// Ask an owned application to exit via its own protocol before escalation.
    /// Return true if the request was sent. Never called on borrowed services.
    fn request_stop(&self, _: &Context<'_>) -> bool {
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    #[error("invalid supervision policy")]
    Invalid,
    #[error("application I/O failed ({0:?})")]
    Io(std::io::ErrorKind),
    #[error("profile unavailable or already owned")]
    Profile,
    #[error("application exited")]
    Exited,
    #[error("deadline elapsed")]
    Timeout,
    #[error("application health check failed")]
    Unhealthy,
    #[error("controller failed")]
    Controller,
    #[error("application stopped")]
    Stopped,
    #[error("application work queue full")]
    Capacity,
    #[error("caller cancelled")]
    Cancelled,
    #[error("cleanup incomplete")]
    Cleanup,
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.kind())
    }
}

pub type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone, Copy, Debug)]
pub struct Restart {
    /// Maximum consecutive retries. Zero disables automatic restarts.
    pub retries: u32,
    pub initial: Duration,
    pub maximum: Duration,
    pub reset_after: Duration,
}

impl Default for Restart {
    fn default() -> Self {
        Self {
            retries: 0,
            initial: Duration::from_millis(100),
            maximum: Duration::from_secs(10),
            reset_after: Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub startup: Duration,
    pub health_interval: Duration,
    pub health_timeout: Duration,
    pub failures: u32,
    pub grace: Duration,
    pub restart: Restart,
    /// Retained combined stdout/stderr bytes. Zero disables capture.
    pub output_bytes: usize,
    pub profile: Option<Profile>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            startup: Duration::from_secs(30),
            health_interval: Duration::from_secs(5),
            health_timeout: Duration::from_secs(2),
            failures: 3,
            grace: Duration::from_secs(5),
            restart: Restart::default(),
            output_bytes: 0,
            profile: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Stopped,
    Starting,
    Initializing,
    WaitingForUser,
    Ready,
    Degraded,
    Restarting,
    Stopping,
    Failed,
}

#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub generation: u64,
    pub phase: Phase,
    pub cause: Option<Failure>,
    pub at: Instant,
}

/// Immutable connection details tied to exactly one launch.
#[derive(Debug)]
pub struct Session<T> {
    pub generation: u64,
    pub pid: Option<u32>,
    pub connection: T,
}

// Each caller follows one monitor, even if another start wins the wakeup race.
type Run = Arc<OnceLock<Failure>>;

struct State<T> {
    run: Run,
    stop: bool,
    generation: u64,
    current: Option<Arc<Session<T>>>,
    events: VecDeque<Event>,
    output: Arc<Mutex<native::Capture>>,
}

impl<T> State<T> {
    fn publish(&mut self, phase: Phase, cause: Option<Failure>) {
        if self.events.len() == 64 {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            generation: self.generation,
            phase,
            cause,
            at: Instant::now(),
        });
    }
}

struct Shared<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().expect("application state")
    }

    fn stopping(&self) -> bool {
        self.lock().stop
    }

    fn cancel(&self) -> Run {
        let mut state = self.lock();
        let run = state.run.clone();
        if run.get().is_none() && !state.stop {
            state.stop = true;
            let previous = state.current.take();
            state.publish(Phase::Stopping, None);
            self.changed.notify_all();
            drop(state);
            drop(previous);
        }
        run
    }
}

/// Share with Arc. The last owner requests asynchronous cleanup on drop.
/// Call stop to wait for completion.
pub struct Application<C: Controller> {
    controller: Arc<C>,
    policy: Policy,
    shared: Arc<Shared<C::Connection>>,
}

impl<C: Controller> Drop for Application<C> {
    fn drop(&mut self) {
        self.shared.cancel();
    }
}

impl<C: Controller> Application<C> {
    /// Construct without launching or touching the filesystem.
    /// # Errors
    /// Invalid bounds are refused before startup.
    pub fn new(controller: C, policy: Policy) -> Result<Self> {
        let restart = policy.restart;
        if policy.output_bytes > 1024 * 1024
            || policy.failures == 0
            || restart.initial > restart.maximum
            || [
                policy.startup,
                policy.health_interval,
                policy.health_timeout,
                policy.grace,
                restart.initial,
                restart.maximum,
                restart.reset_after,
            ]
            .iter()
            .any(|duration| duration.is_zero() || *duration > Duration::from_hours(8_760))
        {
            return Err(Failure::Invalid);
        }
        let mut state = State {
            run: Arc::new(OnceLock::from(Failure::Stopped)),
            stop: false,
            generation: 0,
            current: None,
            events: VecDeque::new(),
            output: Arc::default(),
        };
        state.publish(Phase::Stopped, None);
        Ok(Self {
            controller: Arc::new(controller),
            policy,
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                changed: Condvar::new(),
            }),
        })
    }

    /// Start if absent. Concurrent calls share the same launch.
    /// # Errors
    /// Returns a thread creation failure or a stop in progress.
    pub fn start(&self) -> Result<()> {
        self.begin().map(drop)
    }

    fn begin(&self) -> Result<Run> {
        let mut state = self.shared.lock();
        if state.run.get().is_none() {
            return if state.stop {
                Err(Failure::Stopped)
            } else {
                Ok(state.run.clone())
            };
        }
        state.stop = false;
        state.run = Arc::default();
        state.output = Arc::default();
        let controller = self.controller.clone();
        let shared = self.shared.clone();
        let policy = self.policy.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("application-supervisor".into())
            .spawn(move || monitor::run(&shared, &*controller, &policy))
        {
            let failure = Failure::from(error);
            let _ = state.run.set(failure);
            state.publish(Phase::Failed, Some(failure));
            return Err(failure);
        }
        Ok(state.run.clone())
    }

    /// Wait for the current or next healthy connection, starting if absent.
    /// # Errors
    /// As start, plus terminal failure, cancellation or caller timeout.
    /// The caller's timeout never cancels another caller's startup.
    pub fn ensure_running(&self, deadline: Instant) -> Result<Arc<Session<C::Connection>>> {
        self.ensure_until(deadline, || false)
    }

    /// Like `ensure_running` with cooperative caller cancellation.
    /// # Errors
    /// As `ensure_running`, with Cancelled when the predicate returns true.
    pub fn ensure_until(
        &self,
        deadline: Instant,
        cancelled: impl Fn() -> bool,
    ) -> Result<Arc<Session<C::Connection>>> {
        if cancelled() {
            return Err(Failure::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Failure::Timeout);
        }
        let run = self.begin()?;
        loop {
            if cancelled() {
                return Err(Failure::Cancelled);
            }
            let state = self.shared.lock();
            if let Some(&failure) = run.get() {
                return Err(failure);
            }
            if state.stop {
                return Err(Failure::Stopped);
            }
            if let Some(current) = &state.current {
                return Ok(current.clone());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Failure::Timeout);
            }
            drop(
                self.shared
                    .changed
                    .wait_timeout(state, remaining.min(Duration::from_millis(50))),
            );
        }
    }

    /// Read the current connection without starting anything.
    #[must_use]
    pub fn current(&self) -> Option<Arc<Session<C::Connection>>> {
        self.shared.lock().current.clone()
    }

    /// The last 64 transitions in time order.
    #[must_use]
    pub fn events(&self) -> Vec<Event> {
        self.shared.lock().events.iter().copied().collect()
    }

    /// Last captured bytes, potentially sensitive. Never included in events.
    /// # Panics
    /// Panics if the output reader poisoned the capture lock.
    #[must_use]
    pub fn output(&self) -> Vec<u8> {
        let capture = self.shared.lock().output.clone();
        capture.lock().expect("output").snapshot().0
    }

    /// Cancel startup, backoff or monitoring and wait for owned cleanup.
    /// # Errors
    /// A timeout leaves the stop request active.
    /// # Panics
    /// Panics if a thread poisoned the application state lock.
    pub fn stop(&self, deadline: Instant) -> Result<()> {
        let run = self.shared.cancel();
        let mut state = self.shared.lock();
        while run.get().is_none() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Failure::Timeout);
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, remaining)
                .expect("stop wait")
                .0;
        }
        if run.get() == Some(&Failure::Cleanup) {
            return Err(Failure::Cleanup);
        }
        Ok(())
    }
}
