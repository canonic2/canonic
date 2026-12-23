//! Poll-driven PTY sessions. Bound each drain so an active spinner cannot starve a stop.
use super::{Agent, Owned, error};
use crate::{
    runtime::{Input, MESSAGE_BYTES, NotReady, Provider, Result},
    terminal::{
        TerminalBusy,
        stream::{Screen, Tracker},
        submission, terminal_invocation,
    },
};
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, OFlag, fcntl},
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use pty_process::blocking::{self, Pty};
use std::{
    io::{self, Read, Write},
    os::fd::AsFd,
    time::{Duration, Instant},
};

const HISTORY: usize = 64 * 1024;

/// A local terminal with exclusive input. Poll regularly to drain the PTY.
/// Dropping the terminal ends its process group.
pub struct Terminal {
    provider: Provider,
    _settings: Option<std::sync::Arc<crate::claude::workspace::LaunchSettings>>,
    // Close the master before waiting for the child, even with unread output.
    master: Pty,
    child: Option<Owned>,
    tracker: Tracker,
    bytes: Vec<u8>,
    base: u64,
    changed: Option<Instant>,
    awaiting_output: bool,
}

impl Agent {
    /// Start an observable interactive coding CLI with a private PTY.
    /// Send the first prompt with [`Terminal::message`] once idle.
    ///
    /// # Errors
    /// Refuses providers without a readiness signal. Returns launch and PTY errors.
    pub fn start(&self) -> Result<Terminal> {
        if !self.provider.observable() {
            return Err(error(
                "agent_capability",
                "This provider needs a foreground turn",
            ));
        }
        let mut command = self.command()?;
        let args = terminal_invocation(
            self.provider.id(),
            self.model.as_deref(),
            None,
            MESSAGE_BYTES,
        )?;
        let (master, slave) = blocking::open().map_err(io::Error::other)?;
        master
            .resize(pty_process::Size::new(40, 120))
            .map_err(io::Error::other)?;
        fcntl(&master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
        // The PTY child must lead its own session. Setting a process group
        // before setsid would prevent acquiring the slave as its controlling tty.
        command.args(&args.argv[1..]);
        let child = Owned(
            blocking::Command::from(command)
                .spawn(slave)
                .map_err(io::Error::other)?,
        );
        Ok(Terminal {
            provider: self.provider,
            child: Some(child),
            _settings: self.settings.clone(),
            master,
            tracker: Tracker::new(self.provider.report_grace(Instant::now())),
            bytes: Vec::new(),
            base: 0,
            changed: None,
            awaiting_output: false,
        })
    }
}

impl Terminal {
    /// Retained output and its absolute start offset. Treat output as untrusted.
    #[must_use]
    pub fn output(&self) -> (u64, &[u8]) {
        (self.base, &self.bytes)
    }

    fn input(&self) -> Input<'_> {
        Input {
            provider: self.provider,
            tracker: &self.tracker,
            output: &self.bytes,
            base: self.base,
            changed: self.changed,
            delivering: false,
            question: false,
            unavailable: None,
        }
    }

    fn drain(&mut self) -> Result<bool> {
        if self.child.is_none() {
            return Err(error("agent_closed", "The terminal has closed"));
        }
        let mut block = [0u8; 8192];
        for _ in 0..16 {
            match self.master.read(&mut block) {
                Ok(0) => return self.closed(),
                Ok(n) => {
                    let before = self.bytes.len();
                    self.bytes.extend_from_slice(&block[..n]);
                    self.tracker
                        .observe(self.provider, &self.bytes, self.base, before);
                    self.changed = Some(Instant::now());
                    self.awaiting_output = false;
                    let discard = self.bytes.len().saturating_sub(HISTORY);
                    self.bytes.drain(..discard);
                    self.base += discard as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(true),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.raw_os_error() == Some(Errno::EIO as i32) => return self.closed(),
                Err(e) => {
                    self.child.take();
                    return Err(e.into());
                }
            }
        }
        Ok(false)
    }

    fn closed(&mut self) -> Result<bool> {
        self.child.take();
        Err(error("agent_closed", "The terminal has closed"))
    }

    fn wait_for_io(&self, flags: PollFlags, wait: Duration) -> Result<()> {
        let mut fds = [PollFd::new(self.master.as_fd(), flags)];
        let timeout = PollTimeout::try_from(wait).unwrap_or(PollTimeout::MAX);
        match poll(&mut fds, timeout) {
            Ok(_) | Err(Errno::EINTR) => Ok(()),
            Err(e) => Err(io::Error::from(e).into()),
        }
    }

    /// Latest settled screen. `None` means a redraw or submission is pending.
    ///
    /// # Errors
    /// Returns an error on terminal closure or failed reads.
    pub fn poll(&mut self) -> Result<Option<Screen>> {
        if !self.drain()? || self.awaiting_output {
            return Ok(None);
        }
        Ok(self.input().screen(Instant::now()))
    }

    /// Wait until idle or attention is required. On timeout return the current screen.
    ///
    /// # Errors
    /// Returns an error on terminal closure or failed reads.
    pub fn wait(&mut self, timeout: Duration) -> Result<Option<Screen>> {
        let start = Instant::now();
        loop {
            let screen = self.poll()?;
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero()
                || matches!(screen, Some(Screen::Idle { .. } | Screen::Attention { .. }))
            {
                return Ok(screen);
            }
            self.wait_for_io(PollFlags::POLLIN, remaining.min(Duration::from_millis(50)))?;
        }
    }

    /// Send one ordinary turn only at a confirmed idle prompt.
    ///
    /// # Errors
    /// Refuses unsafe text, busy and unknown screens, and incomplete delivery.
    pub fn message(&mut self, prompt: &str) -> Result<()> {
        if prompt.len() > MESSAGE_BYTES {
            return Err(error("invalid_arguments", "Terminal message is too large"));
        }
        let bytes = submission(prompt)
            .ok_or_else(|| error("invalid_arguments", "Invalid terminal text"))?;
        self.require_fresh_output()?;
        self.input()
            .ready(Instant::now())
            .map_err(|reason| error("agent_busy", reason.state()))?;
        self.deliver(&bytes)
    }

    /// Send Escape to a visibly working turn. Never answer a prompt with a control key.
    ///
    /// # Errors
    /// Refuses an ambiguous screen or failed delivery.
    pub fn interrupt(&mut self) -> Result<bool> {
        self.require_fresh_output()?;
        match self.input().ready(Instant::now()) {
            Ok(()) => Ok(false),
            Err(NotReady::Screen(TerminalBusy::Working)) => {
                self.deliver(b"\x1b")?;
                Ok(true)
            }
            Err(reason) => Err(error("agent_busy", reason.state())),
        }
    }

    fn require_fresh_output(&mut self) -> Result<()> {
        if !self.drain()? || self.awaiting_output {
            return Err(error("agent_busy", "Terminal input is pending"));
        }
        Ok(())
    }

    fn write_paste(&mut self, mut remaining: &[u8]) -> Result<()> {
        let mut progress = Instant::now();
        while !remaining.is_empty() {
            let budget = super::WRITE_STALL.saturating_sub(progress.elapsed());
            if budget.is_zero() {
                return Err(io::Error::from(io::ErrorKind::TimedOut).into());
            }
            match self.master.write(remaining) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero).into()),
                Ok(n) => {
                    remaining = &remaining[n..];
                    progress = Instant::now();
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    // A full output queue can keep the CLI from reading input.
                    self.wait_for_io(PollFlags::POLLIN | PollFlags::POLLOUT, budget)?;
                    // Never finish a partial paste with Enter at a choice
                    // that appeared while the CLI was draining its input.
                    while !self.drain()? {
                        if progress.elapsed() >= super::WRITE_STALL {
                            return Err(io::Error::from(io::ErrorKind::TimedOut).into());
                        }
                    }
                    if matches!(
                        self.input().ready(Instant::now()),
                        Err(NotReady::Screen(TerminalBusy::Prompt))
                    ) {
                        return Err(error("agent_busy", "A choice appeared during input"));
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn deliver(&mut self, bytes: &[u8]) -> Result<()> {
        if self.write_paste(bytes).is_err() {
            self.child.take();
            return Err(error(
                "agent_delivery_unknown",
                "The terminal write may be partial",
            ));
        }
        let now = Instant::now();
        self.provider.submitted(&mut self.tracker, now);
        self.changed = Some(now);
        self.awaiting_output = true;
        Ok(())
    }

    /// End the process group and reap its direct child.
    pub fn stop(self) {
        drop(self);
    }
}
