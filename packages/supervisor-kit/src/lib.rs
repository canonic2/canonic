//! Application supervision and per-user managers with private synchronous IPC.
//!
//! Products own requests, durable outcomes, resource cleanup and exit policy.
//! One-shot calls never replay; opt-in recovery requires product authority.
#![doc = include_str!("../docs/getting-started.md")]
#![cfg_attr(
    all(windows, feature = "owned-command"),
    feature(windows_process_extensions_raw_attribute)
)]

#[cfg(any(unix, windows))]
pub mod application;
#[cfg(any(unix, windows))]
pub mod client;
#[cfg(any(unix, windows))]
pub mod connection;
pub mod core;
#[cfg(any(unix, windows))]
pub mod endpoint;
#[cfg(not(any(unix, windows)))]
#[path = "unsupported.rs"]
pub mod endpoint;
pub mod frame;
pub mod generations;
pub mod launch;
#[cfg(any(unix, windows))]
pub mod net;
#[cfg(any(unix, windows))]
pub mod owner;
#[cfg(windows)]
pub mod pipe;
pub mod protocol;
#[cfg(any(unix, windows))]
pub mod recovery;
#[cfg(all(feature = "rejoin", any(unix, windows)))]
pub mod rejoin;
#[cfg(any(unix, windows))]
pub mod server;
#[cfg(any(unix, windows))]
pub mod transfer;
pub mod version;
#[cfg(unix)]
mod wakeup;
#[cfg(windows)]
mod windows;
#[cfg(any(unix, windows))]
pub mod worker;

/// A typed failure at the manager boundary. Messages never contain payloads.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A platform adapter has not been implemented.
    #[error("manager adapter unsupported on this platform")]
    Unsupported,
    /// A filesystem or stream operation failed.
    #[error("manager I/O: {0}")]
    Io(#[from] std::io::Error),
    /// A Unix system call failed.
    #[cfg(unix)]
    #[error("manager system call: {0}")]
    Unix(#[from] nix::errno::Errno),
    /// The peer is not the effective user.
    #[error("manager peer belongs to another user")]
    Peer,
    /// A path is not private, is a symlink, or has changed identity.
    #[error("manager path must be private, owned and stable")]
    PrivatePath,
    /// The socket path cannot fit the platform address.
    #[error("manager socket path is too long")]
    PathTooLong,
    /// Another process still holds the exclusive lease at the deadline.
    #[error("another manager holds the lease")]
    AlreadyRunning,
    /// This lease already has a live listener for the requested lane.
    #[error("manager endpoint is already bound by this lease")]
    EndpointBound,
    /// A bounded frame would be exceeded.
    #[error("manager frame exceeds limit")]
    FrameTooLarge,
    /// The envelope is malformed.
    #[error("invalid manager envelope")]
    Envelope,
    /// A bound or timeout is zero or internally inconsistent.
    #[error("invalid manager options")]
    Options,
    /// Another preparation owns the fence, it has ended, or a transfer channel failed.
    #[error("handover preparation or transfer channel is not active")]
    HandoverState,
    /// Existing mutations or product obligations must settle before handover commit.
    #[error("handover still owns work or resources")]
    HandoverBusy,
    /// An inspection control tried to create resource ownership.
    #[error("inspection controls cannot create resource holds")]
    ReadOnly,
    /// The manager replied without accepting a connection handoff.
    #[error("manager refused connection handoff")]
    HandoffRefused(Box<protocol::Reply>),
    /// The manager completely refused a submitted request; nothing was admitted.
    #[error("manager refused the request")]
    Refused(Box<protocol::Reply>),
    /// A bounded connection or worker lane is full.
    #[error("manager capacity reached")]
    Capacity,
    /// No endpoint and no live lease holder exist.
    #[error("manager is absent")]
    Absent,
    /// Readiness is unavailable for a lease holder, or an authorized startup
    /// wait expired. A refused leased endpoint can also be congested on macOS.
    #[error("manager is starting")]
    Starting,
    /// The process this readiness wait launched exited unsuccessfully before
    /// it became ready, and no other process holds the lease.
    #[error("manager exited before it was ready ({0})")]
    Exited(std::process::ExitStatus),
    /// Admission is closed.
    #[error("manager is draining")]
    Draining,
    /// Version or capabilities do not meet the request's requirements.
    #[error("manager is incompatible")]
    Incompatible,
    /// A control targeted an incarnation that has since been replaced.
    #[error("manager incarnation changed; inspect again before requesting retirement")]
    StaleManager,
    /// A release label cannot be safely ordered as a bounded semantic version.
    #[error("manager version must be a semantic version of at most 128 bytes")]
    InvalidVersion,
    /// A transport failure after sending cannot establish non-admission.
    #[error("manager outcome unknown for request {0}")]
    OutcomeUnknown(String),
    /// A runtime worker or adapter callback failed. A supervisor retains
    /// unresolved obligations until explicit cleanup; inspect its phase.
    #[error("manager worker failed")]
    Worker,
    /// Replacement failed and subsequent cleanup also failed. Both causes are
    /// retained; inspect the supervisor phase and retry unresolved cleanup.
    #[error("worker replacement failed: {cause}; cleanup failed: {cleanup}")]
    WorkerCleanup {
        #[source]
        cause: Box<Error>,
        cleanup: Box<Error>,
    },
}

/// Result returned by fallible manager APIs.
pub type Result<T> = std::result::Result<T, Error>;

/// Verify availability before selecting platform-specific adapters.
///
/// # Errors
/// Returns [`Error::Unsupported`] outside macOS, Linux and Windows.
pub const fn supported() -> Result<()> {
    if cfg!(any(target_os = "macos", target_os = "linux", windows)) {
        Ok(())
    } else {
        Err(Error::Unsupported)
    }
}
