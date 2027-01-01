//! Holds that keep the project's manager alive while Hub owns work, on the
//! background runtime's admission, plus the owner's empty-grace exit policy.

use crate::workspaces::model::{Error, Result};
use canonic_supervisor_kit::core::{Admission, Hold};
#[cfg(unix)]
use canonic_supervisor_kit::{
    Error as RuntimeError,
    core::{ExitPolicy, Permit},
    endpoint::{Lease, Root},
};
#[cfg(unix)]
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError, atomic::AtomicU64},
};
#[cfg(unix)]
use std::{
    path::Path,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

/// One kind of owned work that keeps the manager alive until it settles.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix workspace manager pins owned work")
)]
pub(crate) enum Pin {
    /// Committed unfinished operations and live generations this owner owns.
    State,
    /// A workspace's execution scheduler.
    Worker(String),
    /// A durable workspace closure coordinator.
    Closure(String),
    /// A running cleanup attempt (unique per worker spawn) and its
    /// post-removal forget persistence.
    Cleanup(u64),
    /// A target generation's runtime worker.
    Node(String),
    /// A generation's runtime recovery worker.
    Recovery(String),
    /// The owner's automatic reconciliation of unsettled records.
    Reconcile,
    /// A foreground execution's owner channel.
    Owner(String),
    /// A drain recording stops for this owner's executions.
    Drain,
    /// An admitted request that may change state, while it is dispatched.
    Request(u64),
    Handover,
}

/// The owner's admission and one hold per [`Pin`].
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix workspace manager admits requests")
)]
pub(crate) struct Pins {
    admission: Admission,
    held: Mutex<BTreeMap<Pin, Hold>>,
    requests: AtomicU64,
    cleanups: AtomicU64,
}

/// An admitted request's obligation, held in [`Pins`] until dropped.
#[cfg(unix)]
pub(crate) struct RequestPin<'a> {
    pins: &'a Pins,
    pin: Pin,
}

#[cfg(unix)]
impl Drop for RequestPin<'_> {
    fn drop(&mut self) {
        self.pins.unpin(&self.pin);
    }
}

/// An owned hold in [`Pins`] that unpins when dropped, including across threads.
pub(crate) struct OwnedPin {
    pins: Arc<Pins>,
    pin: Pin,
}

impl Drop for OwnedPin {
    fn drop(&mut self) {
        self.pins.unpin(&self.pin);
    }
}

impl Pins {
    pub(crate) fn new(admission: Admission) -> Arc<Self> {
        Arc::new(Self {
            admission,
            held: Mutex::new(BTreeMap::new()),
            requests: AtomicU64::new(0),
            cleanups: AtomicU64::new(0),
        })
    }

    /// Moves an admitted request's obligation into a hold for its dispatch,
    /// so work it commits while a drain closes admission can still be pinned.
    /// Pass only requests that may change state: a hold renews the idle grace.
    #[cfg(unix)]
    pub(crate) fn admit(&self, permit: &Permit) -> Result<RequestPin<'_>> {
        let hold = permit.hold().map_err(|error| runtime_error(&error))?;
        let pin = Pin::Request(self.requests.fetch_add(1, Ordering::Relaxed));
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pin.clone(), hold);
        Ok(RequestPin { pins: self, pin })
    }

    #[cfg(unix)]
    pub(crate) fn admission(&self) -> &Admission {
        &self.admission
    }

    #[cfg(unix)]
    pub(crate) fn handover_blocked(&self, schedulers: &std::collections::BTreeSet<String>) -> bool {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .any(|pin| match pin {
                Pin::State | Pin::Node(_) | Pin::Owner(_) | Pin::Handover => false,
                Pin::Worker(workspace) => !schedulers.contains(workspace),
                _ => true,
            })
    }

    /// Holds the owner for `pin` until [`Pins::unpin`]. After a drain closes
    /// admission, work started by existing work or an admitted request splits
    /// one of its holds; with neither left, nothing can start.
    pub(crate) fn pin(&self, pin: Pin) -> Result<()> {
        let mut pinned = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if pinned.contains_key(&pin) {
            return Ok(());
        }
        let hold = match self.admission.hold() {
            Ok(hold) => hold,
            Err(_) => pinned.values().next().map(Hold::split).ok_or_else(|| {
                Error::new(
                    "manager_draining",
                    "manager is draining and owns no work to continue this",
                )
            })?,
        };
        pinned.insert(pin, hold);
        Ok(())
    }

    /// Allocates a unique monotonic cleanup attempt ID and holds a pin for it
    /// until dropped, so a retry of the same operation/generation never shares
    /// its pin key with an exiting earlier attempt.
    pub(crate) fn next_cleanup_attempt(&self) -> u64 {
        self.cleanups
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
    }

    pub(crate) fn cleanup_guard(self: &Arc<Self>, attempt: u64) -> Result<OwnedPin> {
        self.guard(Pin::Cleanup(attempt))
    }

    pub(crate) fn guard(self: &Arc<Self>, pin: Pin) -> Result<OwnedPin> {
        self.pin(pin.clone())?;
        Ok(OwnedPin {
            pins: Arc::clone(self),
            pin,
        })
    }

    pub(crate) fn unpin(&self, pin: &Pin) {
        let hold = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(pin);
        drop(hold);
    }

    pub(crate) fn set(&self, pin: Pin, held: bool) -> Result<()> {
        if held {
            self.pin(pin)
        } else {
            self.unpin(&pin);
            Ok(())
        }
    }

    /// Whether any request, reply or owned work is outstanding.
    #[cfg(unix)]
    pub(crate) fn busy(&self) -> bool {
        let snapshot = self.admission.snapshot();
        snapshot.work > 0 || snapshot.held > 0
    }
}

/// The owner-private folder holding the manager endpoints of project state
/// `root`, created when missing.
#[cfg(unix)]
pub(crate) fn endpoint_root(root: &Path) -> Result<Root> {
    let endpoints = crate::workspaces::project::endpoints(root)?;
    let root = explicit_root(&endpoints)?;
    root.prepare().map_err(|error| runtime_error(&error))?;
    Ok(root)
}

/// The runtime root at `endpoints`, without creating it.
#[cfg(unix)]
pub(crate) fn explicit_root(endpoints: &Path) -> Result<Root> {
    Root::explicit(endpoints).map_err(|error| match error {
        // The runtime measures the path with its links resolved.
        RuntimeError::PathTooLong => {
            let resolved = super::transport::prospective_root(endpoints)
                .unwrap_or_else(|_| endpoints.to_owned());
            crate::workspaces::project::socket_too_long(&resolved.join("manager.sock"))
        }
        other => runtime_error(&other),
    })
}

/// Takes the kernel lease of project state `root` without waiting; another
/// owner holding it is `manager_busy`.
#[cfg(unix)]
pub(crate) fn acquire(root: &Path) -> Result<Lease> {
    let root = endpoint_root(root)?;
    Lease::acquire(&root, Duration::ZERO).map_err(|error| match error {
        RuntimeError::AlreadyRunning => {
            Error::new("manager_busy", "another manager owns this project's state")
        }
        other => runtime_error(&other),
    })
}

/// Hub's error for a runtime failure outside a request exchange.
#[cfg(unix)]
pub(crate) fn runtime_error(error: &RuntimeError) -> Error {
    let (code, message) = match error {
        RuntimeError::Absent | RuntimeError::Starting => (
            "manager_unavailable",
            format!("manager is not reachable: {error}"),
        ),
        RuntimeError::Draining => (
            "manager_draining",
            "manager is retiring; request was not admitted".into(),
        ),
        RuntimeError::Capacity => ("manager_capacity", "request capacity reached".into()),
        RuntimeError::Incompatible => (
            "protocol_version",
            "a manager on another IPC protocol is running; run hub manager drain, then retry"
                .into(),
        ),
        RuntimeError::Peer => (
            "peer_identity",
            "IPC peer identity could not be verified as the project's manager".into(),
        ),
        RuntimeError::PrivatePath => (
            "private_endpoint",
            "manager endpoint or project state is not owner-private".into(),
        ),
        RuntimeError::PathTooLong => (
            "socket_path",
            "the account's Hub directory is too long for portable Unix IPC".into(),
        ),
        RuntimeError::FrameTooLarge => (
            "protocol_limit",
            "message exceeds 1 MiB; narrow the requested inventory".into(),
        ),
        RuntimeError::Unsupported => (
            "unsupported_platform",
            "workspace management requires a Unix host".into(),
        ),
        // A bare OS cause doesn't say that the manager was involved; the
        // caller describes a permission denial itself.
        RuntimeError::Io(cause)
            if cause.raw_os_error().is_some()
                && cause.kind() != std::io::ErrorKind::PermissionDenied =>
        {
            (
                "io_error",
                format!("could not reach or start the project's manager: {cause}"),
            )
        }
        RuntimeError::Io(cause) => ("io_error", cause.to_string()),
        other => ("manager_protocol", other.to_string()),
    };
    let mut error = Error::new(code, message);
    error.context.insert("request_sent".into(), json!(false));
    error
}

/// The default empty grace before an owner with no work exits.
#[cfg(unix)]
pub(crate) const EMPTY_GRACE: Duration = Duration::from_secs(30);

/// Exits after an empty grace. It records the current idle deadline for
/// manager status, and lets `observe` persist lifecycle evidence as the
/// driver evaluates the policy.
#[cfg(unix)]
pub(crate) struct Grace<F: Fn() + Send + Sync> {
    pub(crate) period: Duration,
    pub(crate) deadline: Arc<Mutex<Option<Instant>>>,
    pub(crate) observe: F,
    /// The project state this manager opened, and its runtime identity when
    /// opened. A project moved or deleted while its manager is idle leaves
    /// nothing at this path, or other state such as a copy: the manager exits
    /// at once, and the next command from either location starts its own.
    pub(crate) state: std::path::PathBuf,
    pub(crate) opened: crate::workspaces::model::Identity,
}

#[cfg(unix)]
impl<F: Fn() + Send + Sync> Grace<F> {
    fn left(&self) -> bool {
        !self.state.join("format.json").exists()
            || !crate::workspaces::storage::identity(&self.state)
                .is_ok_and(|current| current.matches(&self.opened))
    }
}

#[cfg(unix)]
impl<F: Fn() + Send + Sync> ExitPolicy for Grace<F> {
    fn exit(&self, idle: Duration) -> bool {
        (self.observe)();
        idle >= self.period || self.left()
    }

    fn next_check(&self, idle: Duration) -> Option<Duration> {
        if self.left() {
            return Some(Duration::ZERO);
        }
        let remaining = self.period.saturating_sub(idle);
        *self.deadline.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Instant::now() + remaining);
        (self.observe)();
        Some(remaining)
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn pins_hold_the_owner_and_split_existing_work_after_drain() {
        let admission = Admission::new();
        admission.ready();
        let pins = Pins::new(admission.clone());
        assert!(!pins.busy());
        pins.pin(Pin::Worker("acme".into())).unwrap();
        pins.pin(Pin::Worker("acme".into())).unwrap();
        assert_eq!(admission.snapshot().held, 1);
        assert!(admission.drain());
        // Cleanup started by existing work stays pinned after drain.
        pins.pin(Pin::Recovery("generation".into())).unwrap();
        pins.unpin(&Pin::Worker("acme".into()));
        assert!(pins.busy());
        pins.unpin(&Pin::Recovery("generation".into()));
        assert!(!pins.busy());
        // With nothing owned, a drained owner refuses new work.
        assert_eq!(pins.pin(Pin::State).unwrap_err().code, "manager_draining");
    }

    #[test]
    fn work_committed_by_a_request_admitted_before_drain_stays_pinned() {
        let admission = Admission::new();
        admission.ready();
        let pins = Pins::new(admission.clone());
        let permit = admission.enter(false).unwrap();
        let request = pins.admit(&permit).unwrap();
        assert!(admission.drain());
        // The drain and the request's committed work both split its hold.
        pins.pin(Pin::Drain).unwrap();
        pins.pin(Pin::State).unwrap();
        pins.pin(Pin::Worker("acme".into())).unwrap();
        pins.unpin(&Pin::Drain);
        drop(request);
        drop(permit);
        pins.unpin(&Pin::State);
        assert!(pins.busy());
        pins.unpin(&Pin::Worker("acme".into()));
        assert!(!pins.busy());
        assert_eq!(pins.pin(Pin::State).unwrap_err().code, "manager_draining");
    }

    #[test]
    fn cleanup_pin_guards_track_distinct_generations_independently() {
        let admission = Admission::new();
        admission.ready();
        let pins = Pins::new(admission.clone());
        let first_attempt = pins.next_cleanup_attempt();
        let second_attempt = pins.next_cleanup_attempt();
        assert_ne!(first_attempt, second_attempt);
        let first = pins.cleanup_guard(first_attempt).unwrap();
        let second = pins.cleanup_guard(second_attempt).unwrap();
        assert_eq!(admission.snapshot().held, 2);
        drop(first);
        assert!(pins.busy());
        assert_eq!(admission.snapshot().held, 1);
        drop(second);
        assert!(!pins.busy());
    }

    #[test]
    fn grace_reports_its_deadline_and_exits_only_after_the_grace() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("format.json"), "{}").unwrap();
        let deadline = Arc::new(Mutex::new(None));
        let observed = std::sync::atomic::AtomicUsize::new(0);
        let policy = Grace {
            period: Duration::from_secs(30),
            deadline: Arc::clone(&deadline),
            observe: || {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            },
            state: temp.path().to_owned(),
            opened: crate::workspaces::storage::identity(temp.path()).unwrap(),
        };
        assert_eq!(
            policy.next_check(Duration::from_secs(10)),
            Some(Duration::from_secs(20))
        );
        assert!(deadline.lock().unwrap().is_some());
        assert!(!policy.exit(Duration::from_secs(29)));
        assert!(policy.exit(Duration::from_secs(30)));
        assert_eq!(observed.load(std::sync::atomic::Ordering::SeqCst), 3);
        // A project moved away while its manager is idle ends the grace now.
        let moved = temp.path().with_extension("moved");
        std::fs::rename(temp.path(), &moved).unwrap();
        assert_eq!(policy.next_check(Duration::ZERO), Some(Duration::ZERO));
        assert!(policy.exit(Duration::ZERO));
        // So does a copy of the state put at the old path.
        std::fs::create_dir(temp.path()).unwrap();
        std::fs::write(temp.path().join("format.json"), "{}").unwrap();
        assert_eq!(policy.next_check(Duration::ZERO), Some(Duration::ZERO));
        assert!(policy.exit(Duration::ZERO));
        std::fs::remove_dir_all(temp.path()).unwrap();
        // The opened state back at its path keeps the grace.
        std::fs::rename(&moved, temp.path()).unwrap();
        assert!(!policy.exit(Duration::ZERO));
    }
}
