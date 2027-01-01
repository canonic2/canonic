//! Isolated command-line, PTY/vt100 terminal and MCP target drivers.
pub use canonic_driver_kit_core::error;
pub use canonic_driver_kit_host::{artifacts, schema, tls};

pub mod capture;
pub mod command;
pub mod isolation;
pub mod keys;
pub mod mcp;
pub mod terminal;
pub mod transcript;
pub use command::Process;
pub use mcp::Client as McpClient;
pub use terminal::Terminal;

use isolation::Violation;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use transcript::Transcript;

/// The last `limit` bytes of `text`, starting on a character boundary.
#[must_use]
pub fn tail(text: &str, limit: usize) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(limit))..]
}

/// The kinds of program target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Command,
    Terminal,
    Mcp,
}

impl Kind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Terminal => "terminal",
            Self::Mcp => "mcp",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "command" => Some(Self::Command),
            "terminal" => Some(Self::Terminal),
            "mcp" => Some(Self::Mcp),
            _ => None,
        }
    }
}

/// Parses a signal name such as `INT`, `SIGTERM` or `15`.
pub fn signal_number(name: &str) -> std::result::Result<i32, String> {
    let upper = name.to_ascii_uppercase();
    let bare = upper.strip_prefix("SIG").unwrap_or(&upper);
    #[cfg(unix)]
    let table: &[(&str, i32)] = &[
        ("HUP", libc::SIGHUP),
        ("INT", libc::SIGINT),
        ("QUIT", libc::SIGQUIT),
        ("KILL", libc::SIGKILL),
        ("TERM", libc::SIGTERM),
        ("USR1", libc::SIGUSR1),
        ("USR2", libc::SIGUSR2),
        ("WINCH", libc::SIGWINCH),
        ("CONT", libc::SIGCONT),
        ("STOP", libc::SIGSTOP),
        ("TSTP", libc::SIGTSTP),
    ];
    #[cfg(windows)]
    let table: &[(&str, i32)] = &[("INT", 2), ("TERM", 15), ("KILL", 9)];
    if let Ok(number) = bare.parse::<i32>()
        && table.iter().any(|(_, n)| *n == number)
    {
        return Ok(number);
    }
    table
        .iter()
        .find(|(n, _)| *n == bare)
        .map(|(_, number)| *number)
        .ok_or_else(|| {
            format!(
                "unknown signal `{name}`; use one of {}",
                table.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
            )
        })
}

/// How a program ended.
#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// The host stopped the program (disconnect, deadline or kill).
    pub killed: bool,
    pub violations: Vec<Violation>,
    pub leftovers: Vec<isolation::group::Leftover>,
    pub duration_ms: u64,
}

impl Exit {
    #[must_use]
    pub fn describe_status(&self) -> String {
        match (self.code, self.signal) {
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(signal)) => format!("signal {signal}"),
            _ => "an unknown status".into(),
        }
    }
}

/// State every program kind shares: output, exit and change notification.
pub struct Shared {
    pub state: Mutex<State>,
    changed: tokio::sync::watch::Sender<u64>,
}

pub struct State {
    pub transcript: Transcript,
    /// The position after the newest output any result returned.
    pub returned: u64,
    pub exit: Option<Exit>,
    pub last_output: Instant,
}

impl State {
    /// Reads output that a result returns.
    pub fn read_for_result(&mut self, after: u64, limit: usize) -> transcript::Read {
        let read = self.transcript.read(after, limit);
        self.returned = self.returned.max(read.next);
        read
    }
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                transcript: Transcript::default(),
                returned: 1,
                exit: None,
                last_output: Instant::now(),
            }),
            changed: tokio::sync::watch::channel(0).0,
        })
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records output and wakes waiters.
    pub fn output(&self, source: transcript::Source, bytes: &[u8]) {
        {
            let mut state = self.lock();
            state.transcript.push(source, bytes);
            state.last_output = Instant::now();
        }
        self.notify();
    }

    pub fn exited(&self, exit: Exit) {
        self.lock().exit = Some(exit);
        self.notify();
    }

    /// Records that the host is ending the program; the exit monitor keeps
    /// the flag when it records the real exit.
    pub fn mark_killed(&self) {
        let mut state = self.lock();
        if state.exit.is_none() {
            state.exit = Some(Exit {
                killed: true,
                ..Exit::default()
            });
        }
    }

    pub fn notify(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Waits until `check` returns a value or `deadline` passes.
    pub async fn until<T>(
        &self,
        deadline: Instant,
        mut check: impl FnMut(&State) -> Option<T>,
    ) -> Option<T> {
        let mut changes = self.subscribe();
        loop {
            changes.borrow_and_update();
            if let Some(value) = check(&self.lock()) {
                return Some(value);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            if !matches!(
                tokio::time::timeout(remaining, changes.changed()).await,
                Ok(Ok(()))
            ) {
                return check(&self.lock());
            }
        }
    }
}
