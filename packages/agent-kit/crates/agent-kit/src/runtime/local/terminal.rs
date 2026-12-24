//! Poll-driven PTY sessions. Bound each drain so an active spinner cannot starve a stop.
use super::{Agent, Owned, error};
use crate::{
    claude::session::Conversation,
    runtime::{Input, MESSAGE_BYTES, NotReady, Provider, Result},
    terminal::{
        AnswerKey, Question, ScreenWatch, TerminalBusy, Transition,
        display::Display,
        output::Window,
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
    num::NonZeroU16,
    os::fd::AsFd,
    time::{Duration, Instant},
};

const ROWS: u16 = 40;
const COLUMNS: u16 = 120;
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
    display: Option<Display>,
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
        self.open(None)
    }

    /// Start or resume a named Claude Code terminal. The caller authorizes
    /// the session, selects its profile and checkout and excludes concurrent use.
    ///
    /// # Errors
    /// Refuses another provider or a malformed ID. Returns launch and PTY errors.
    pub fn start_claude_session(&self, conversation: Conversation<'_>) -> Result<Terminal> {
        if !matches!(self.provider, super::Integration::Builtin(Provider::Claude)) {
            return Err(error("agent_capability", "Expected a Claude Code terminal"));
        }
        let args = conversation
            .arguments()
            .ok_or_else(|| error("invocation", "Invalid Claude Code session ID"))?;
        self.open(Some(args))
    }

    fn open(&self, conversation: Option<[String; 2]>) -> Result<Terminal> {
        let super::Integration::Builtin(provider) = self.provider else {
            return Err(error(
                "agent_capability",
                "Custom ACP agents require a foreground turn",
            ));
        };
        if self.codex_instructions.is_some()
            || self.acp_setup.is_some()
            || self.claude_inputs.is_some()
            || self.codex_inputs.is_some()
            || self.codex_scopes.is_some()
            || self.codex_model.is_some()
            || self.codex_workspace.is_some()
            || !provider.observable()
        {
            return Err(error(
                "agent_capability",
                "This provider needs a foreground turn",
            ));
        }
        let mut command = self.command()?;
        let args = terminal_invocation(provider.id(), self.model.as_deref(), None, MESSAGE_BYTES)?;
        let (master, slave) = blocking::open().map_err(io::Error::other)?;
        master
            .resize(pty_process::Size::new(ROWS, COLUMNS))
            .map_err(io::Error::other)?;
        fcntl(&master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).map_err(io::Error::from)?;
        // The PTY child must lead its own session. Setting a process group
        // before setsid would prevent acquiring the slave as its controlling tty.
        command.args(&args.argv[1..]).args(&self.arguments);
        if let Some(arguments) = conversation {
            command.args(arguments);
        }
        let child = Owned::new(
            blocking::Command::from(command)
                .spawn(slave)
                .map_err(io::Error::other)?,
        );
        Ok(Terminal {
            provider,
            child: Some(child),
            _settings: self.settings.clone(),
            master,
            tracker: Tracker::new(provider.report_grace(Instant::now())),
            display: provider
                .screen()
                .map(|_| Display::new(NonZeroU16::new(ROWS), NonZeroU16::new(COLUMNS), 0)),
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

    /// Page observed bytes by absolute offset. Scope the cursor to this
    /// instance and poll before reading a live terminal.
    #[must_use]
    pub fn window(&self) -> Window<'_> {
        Window {
            start: self.base,
            bytes: &self.bytes,
            closed: self.child.is_none(),
        }
    }

    fn input(&self) -> Input<'_> {
        Input {
            provider: self.provider,
            tracker: &self.tracker,
            output: &self.bytes,
            base: self.base,
            changed: self.changed,
            delivering: false,
            rendered: self.display.as_ref().map(Display::rendered),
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
                    if let Some(display) = &mut self.display {
                        display.process(&block[..n]);
                    }
                    let before = self.bytes.len();
                    self.bytes.extend_from_slice(&block[..n]);
                    self.tracker
                        .observe(self.provider, &self.bytes, self.base, before, || {
                            self.display.as_ref().map(Display::rendered)
                        });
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

    /// Drain changes since the last observation, including fast status reports
    /// between polls. Keep the same watch for this terminal's lifetime.
    ///
    /// # Errors
    /// Returns an error on terminal closure or failed reads.
    pub fn observe(&mut self, watch: &mut ScreenWatch) -> Result<Vec<Transition>> {
        let current = self.poll()?;
        Ok(self
            .tracker
            .collect(self.provider, current, false)
            .into_iter()
            .flat_map(|screen| watch.update(screen))
            .collect())
    }

    /// Latest rendered choice question. Poll first. This snapshot never authorizes input.
    #[must_use]
    pub fn question(&self) -> Option<Question> {
        self.provider
            .screen()?
            .question(&self.display.as_ref()?.rendered().text)
    }

    /// Submit one named choice. Only sends Enter on a settled, matching highlight.
    /// Success reports delivery. Observe subsequent screens to establish the outcome.
    ///
    /// # Errors
    /// Refuses missing, changing or ambiguous choices. Stops on a failed write or redraw.
    pub fn answer(&mut self, id: &str, label: &str) -> Result<()> {
        let mut shown = self.current_question()?;
        let mut answer = shown
            .answer(id, label)
            .map_err(|reason| error("agent_question", &reason.to_string()))?;
        loop {
            match answer.step(&shown) {
                Some(AnswerKey::Submit(key)) => return self.deliver(key),
                Some(AnswerKey::Move(key)) => self.deliver(key)?,
                None => {
                    return Err(error(
                        "agent_answer_unconfirmed",
                        "The choice was not confirmed",
                    ));
                }
            }
            self.wait(crate::runtime::QUIET * 3)?;
            shown = self.current_question()?;
        }
    }

    fn current_question(&mut self) -> Result<Question> {
        if let Some(Screen::Attention { .. }) = self.poll()?
            && let Some(shown) = self.question()
        {
            return Ok(shown);
        }
        Err(error(
            "agent_question_missing",
            "No settled choice question",
        ))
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
                let key = self
                    .provider
                    .interrupt_key()
                    .ok_or_else(|| error("agent_capability", "Interrupt unavailable"))?;
                let end = self.base + self.bytes.len() as u64;
                self.deliver(key)?;
                self.tracker.interrupt_sent(end, Instant::now());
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
                    if self.tracker.dialog_since().is_some()
                        || matches!(
                            self.input().ready(Instant::now()),
                            Err(NotReady::Screen(TerminalBusy::Prompt))
                        )
                    {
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
