//! Regain control of an application that a separate helper process kept.
//!
//! A helper launches an application and retains its native handle. A worker
//! controls the helper through one connection. When the worker is lost, the
//! helper keeps the application for a bounded window, and the next worker to
//! hold the root's lease can rejoin it. Records, process IDs and open ports
//! only locate the helper: control comes from the live helper alone.
#![doc = include_str!("../docs/rejoin.md")]

mod helper;
mod platform;
mod record;
mod registration;
mod wire;

pub use helper::{Custody, Helper, Options, Reason};
pub use registration::{Inspection, Pending, Registration, Session, State};
pub use wire::Code;

use crate::Error;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io, time::Duration};

/// Longest [`Target`] key, which is part of a socket path.
pub const KEY_LIMIT: usize = 32;
/// Largest encoded [`Custody::evidence`] value.
pub const EVIDENCE_LIMIT: usize = 4 * 1024;

/// One helper slot beneath a root, and the policy its application runs under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    key: String,
    policy: String,
}

impl Target {
    /// Name a slot. Both ends must supply the same key and policy. Change the
    /// policy identifier whenever an application launched under the old one
    /// must not be adopted.
    ///
    /// # Errors
    /// Returns `Target` unless the key is 1–32 lowercase ASCII letters, digits
    /// or hyphens and the policy is 1–128 ASCII letters, digits, hyphens or
    /// underscores.
    pub fn new(key: impl Into<String>, policy: impl Into<String>) -> Result<Self> {
        let (key, policy) = (key.into(), policy.into());
        // Lowercase only: keys name files, and some filesystems ignore case.
        let valid = (1..=KEY_LIMIT).contains(&key.len())
            && key
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            && crate::protocol::valid_id(&policy);
        if !valid {
            return Err(Failure::Target);
        }
        Ok(Self { key, policy })
    }

    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    #[must_use]
    pub fn policy(&self) -> &str {
        &self.policy
    }
}

/// One process incarnation: its ID and the kernel's record of when it started.
/// A reused ID has a different start, so the pair never matches a later process.
/// It is evidence to compare, not authority to signal the process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    pid: u32,
    started: String,
}

impl Process {
    /// Identify a live process of this user, or `None` once it has exited.
    /// Observe a process while you hold its native handle, so that the ID
    /// cannot be reused in between.
    ///
    /// # Errors
    /// Returns `Peer` for another user's process, `Unsupported` where the
    /// kernel identity is unavailable, or a query error.
    pub fn observe(pid: u32) -> Result<Option<Self>> {
        Ok(platform::started(pid)?.map(|started| Self { pid, started }))
    }

    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether this same incarnation is still running.
    ///
    /// # Errors
    /// As [`Process::observe`]; an ID reused by another user is not an error.
    pub fn alive(&self) -> Result<bool> {
        match Self::observe(self.pid) {
            Ok(process) => Ok(process.as_ref() == Some(self)),
            Err(Failure::Kit(Error::Peer)) => Ok(false),
            Err(failure) => Err(failure),
        }
    }
}

/// The two processes a registration pinned while their handles were live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Processes {
    pub helper: Process,
    pub application: Process,
}

/// What a product checks before it takes control of a retained application.
#[derive(Clone, Debug)]
pub struct Evidence {
    pub processes: Processes,
    /// The controller generation this rejoin would receive.
    pub generation: u64,
    /// Fresh product evidence, read by the helper through its native handle.
    pub detail: Value,
}

/// What happened to a registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The first worker armed the helper.
    Registered,
    /// The helper has no controller and keeps the application for a successor.
    Waiting,
    /// A successor took control under a new generation.
    Rejoined,
    /// No successor arrived in time, and the helper confirmed its cleanup.
    TimedOut,
    /// The application was stopped on request, and the helper confirmed it.
    Stopped,
    /// The application exited by itself.
    Exited,
    /// The launch was never armed, and the helper confirmed its cleanup.
    Aborted,
    /// Nobody confirmed that the application stopped. It may still be running.
    Unverified,
}

/// A telemetry-safe event: no process IDs, paths, output or credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    pub outcome: Outcome,
    /// The controller generation, or zero before the helper was armed.
    pub generation: u64,
    /// For a helper, the time since its previous report. For a worker, the
    /// time the call took.
    pub elapsed: Duration,
}

/// The first thing that did not match when a registration or peer was checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Mismatch {
    #[error("record is damaged, not private or not a file")]
    Record,
    #[error("root directory was copied or replaced")]
    Root,
    #[error("key")]
    Key,
    #[error("policy")]
    Policy,
    #[error("helper process or its lifetime lock")]
    Helper,
    #[error("application process")]
    Application,
    #[error("launch proof")]
    Proof,
}

/// Why a rejoin operation did not succeed. Messages never contain payloads.
#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("invalid rejoin key or policy")]
    Target,
    #[error("invalid rejoin options")]
    Options,
    #[error("no application is registered")]
    Absent,
    /// The helper exited without confirming cleanup. Nothing can restore its
    /// native handle, and the application may still be running.
    #[error("the helper is gone and its control channel is unavailable")]
    Stale,
    #[error("the registration uses an unsupported version")]
    Incompatible,
    #[error("the registration does not match: {0}")]
    Mismatch(Mismatch),
    /// A registration already occupies this key.
    #[error("the key is already registered")]
    Occupied,
    /// The registered helper or application is still running.
    #[error("the registered helper or application is still running")]
    Running,
    /// The caller's validator declined the evidence.
    #[error("the product refused the retained application")]
    Rejected,
    /// The helper refused and performed nothing.
    #[error("the helper refused: {0:?}")]
    Refused(Code),
    #[error("deadline elapsed")]
    Timeout,
    #[error("caller cancelled")]
    Cancelled,
    /// The connection closed. This session controls nothing any more.
    #[error("the control channel closed")]
    Lost,
    #[error(transparent)]
    Kit(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        match error {
            Error::Io(error) => error.into(),
            #[cfg(unix)]
            Error::Unix(error) => io::Error::from(error).into(),
            error => Self::Kit(error),
        }
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected => Self::Lost,
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Self::Timeout,
            _ => Self::Kit(Error::Io(error)),
        }
    }
}

/// Result returned by rejoin operations.
pub type Result<T> = std::result::Result<T, Failure>;

/// Whether this platform can identify process incarnations.
fn supported() -> Result<()> {
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        Ok(())
    } else {
        Err(Error::Unsupported.into())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::endpoint::{Lease, Root};

    #[test]
    fn an_unsupported_platform_refuses_every_entry_point() {
        fn unsupported<T>(result: &Result<T>) -> bool {
            matches!(result, Err(Failure::Kit(Error::Unsupported)))
        }
        let temp = tempfile::Builder::new().prefix("acme-").tempdir().unwrap();
        let root = Root::explicit(temp.path().join("run")).unwrap();
        let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
        let target = Target::new("acme", "policy").unwrap();
        assert!(unsupported(&Registration::new(&lease, target.clone())));
        assert!(unsupported(&Helper::start(
            &root,
            target,
            Options::default()
        )));
        assert!(unsupported(&Process::observe(std::process::id())));
    }
}
