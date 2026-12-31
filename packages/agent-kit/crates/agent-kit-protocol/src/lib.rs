//! Shared wire limits, frame observations and identity for coding-agent protocols.
use canonic_agent_kit_terminal::terminal;
pub use canonic_mcp_kit::elicitation::Request;
use serde_json::Value;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::Instant,
};

pub const FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: String,
    pub message: String,
}
pub type Result<T> = std::result::Result<T, Error>;
#[must_use]
pub fn error(code: &str, message: &str) -> Error {
    Error {
        code: code.into(),
        message: message.into(),
    }
}
impl From<crate::terminal::Error> for Error {
    fn from(value: crate::terminal::Error) -> Self {
        Self {
            code: value.code.into(),
            message: value.message,
        }
    }
}
impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        error("io_error", &value.to_string())
    }
}

pub struct Client<'a> {
    pub name: &'a str,
    pub version: &'a str,
}
/// Host-specific launch and display parameters for an ACP-speaking CLI.
#[derive(Clone, Copy)]
pub struct AcpConfig {
    /// Application-selected continuation identity.
    pub id: &'static str,
    /// Trusted display name for permissions and diagnostics.
    pub name: &'static str,
    pub launch_args: &'static [&'static str],
    /// Advertise support for form elicitation during initialization.
    pub elicitation_form: bool,
}

pub const ANTIGRAVITY: AcpConfig = AcpConfig {
    id: canonic_agent_kit_core::HostIdentity::AGY.id,
    name: canonic_agent_kit_core::HostIdentity::AGY.name,
    launch_args: &["acp"],
    elicitation_form: false,
};

pub struct Received {
    pub frame: Value,
    pub at: Instant,
}

/// Opt-in copies of private native frames before protocol filtering, including
/// history, tool arguments, thoughts, questions and child updates. Keep a
/// separate channel per trust boundary. Slow observers never block approvals.
#[derive(Clone)]
pub struct Monitor {
    sender: SyncSender<Received>,
    dropped: Arc<AtomicU64>,
}

impl Monitor {
    /// Choose how many complete frames the application will buffer.
    #[must_use]
    pub fn channel(capacity: usize) -> (Self, Receiver<Received>) {
        let (sender, receiver) = mpsc::sync_channel(capacity);
        (
            Self {
                sender,
                dropped: Arc::default(),
            },
            receiver,
        )
    }

    /// Records lost to a full or disconnected observation channel.
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn record(&self, frame: &Value) {
        if self
            .sender
            .try_send(Received {
                frame: frame.clone(),
                at: Instant::now(),
            })
            .is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}
