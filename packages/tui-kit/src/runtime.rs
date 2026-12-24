//! Owns one interactive terminal lease and restores its modes on drop or unwinding.

mod inline;
mod input;
pub mod profile;
pub mod prompts;
pub use inline::{Capabilities, InlineOptions, InlineSession, PausedInline};

#[cfg(unix)]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::{
    cursor::{Hide, Show},
    event::{DisableBracketedPaste, EnableBracketedPaste, Event},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{Frame, Terminal, backend::CrosstermBackend};
use std::{
    io::{self, IsTerminal, Stdout},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// Read terminal dimensions without taking a terminal lease.
/// # Errors
/// Returns the platform error when dimensions are unavailable.
pub fn terminal_size() -> io::Result<(u16, u16)> {
    terminal::size()
}

/// Whether the environment allows cursor control. Windows consoles normally have no
/// TERM and expose cursor operations natively; acquiring a lease checks the console.
pub(crate) fn cursor_capable() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    term != "dumb" && (cfg!(windows) || !term.is_empty())
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The sole owner of raw mode, alternate screen and bracketed paste in this process.
pub struct TerminalSession {
    terminal: Option<Terminal<CrosstermBackend<Stdout>>>,
    raw: bool,
    screen: bool,
    paste: bool,
    held: Option<()>,
    #[cfg(unix)]
    keyboard: Option<KeyboardEnhancementFlags>,
    #[cfg(unix)]
    original: Option<rustix::termios::Termios>,
    #[cfg(windows)]
    original: Option<(u32, u32)>,
}

impl TerminalSession {
    /// Release terminal modes, run a foreground host operation, then reacquire them.
    /// Both results are returned so an operation error cannot hide a restoration error.
    /// Terminal modes are restored before the callback, including on callback unwind.
    pub fn handoff<T>(
        self,
        operation: impl FnOnce() -> io::Result<T>,
    ) -> (io::Result<Self>, io::Result<T>) {
        let screen = self.screen;
        #[cfg(unix)]
        let original = self.original.clone();
        #[cfg(windows)]
        let original = self.original;
        if let Err(error) = self.close() {
            return (
                Err(error),
                Err(io::Error::other(
                    "Terminal release failed; operation was not started",
                )),
            );
        }
        let result = operation();
        let terminal = if screen {
            Self::open()
        } else {
            Self::open_input()
        };
        #[cfg(any(unix, windows))]
        let terminal = terminal.map(|mut terminal| {
            terminal.original = original;
            terminal
        });
        (terminal, result)
    }
    /// Acquire an interactive terminal without changing noninteractive output.
    ///
    /// # Errors
    /// Returns an error for piped input/output, an existing lease, or terminal I/O failure.
    pub fn open() -> io::Result<Self> {
        let mut session = Self::acquire_modes(true)?;
        session.terminal = Some(Terminal::new(CrosstermBackend::new(io::stdout()))?);
        Ok(session)
    }

    /// Acquire raw input and paste modes on the normal screen for a streaming host.
    /// Views acquire their own region only during an explicit `handoff`.
    /// # Errors
    /// Returns noninteractive, conflicting-lease and terminal acquisition errors.
    pub fn open_input() -> io::Result<Self> {
        Self::acquire_modes(false)
    }

    fn acquire_modes(screen: bool) -> io::Result<Self> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(io::Error::other("The TUI requires an interactive terminal"));
        }
        if ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(io::Error::other("A terminal session is already active"));
        }
        let mut session = Self {
            terminal: None,
            raw: false,
            screen: false,
            paste: false,
            held: Some(()),
            #[cfg(unix)]
            keyboard: None,
            #[cfg(any(unix, windows))]
            original: None,
        };
        #[cfg(unix)]
        {
            session.original = Some(rustix::termios::tcgetattr(io::stdin())?);
        }
        #[cfg(windows)]
        {
            let input = winapi_util::console::mode(io::stdin())?;
            let output = winapi_util::console::mode(io::stdout())?;
            session.original = Some((input, output));
            // Crossterm caches ANSI support for the process. Enable VT on each
            // lease, including after a handoff restored a non-VT baseline.
            winapi_util::console::set_mode(io::stdout(), output | 0x0004)?;
            input::forget_held_keys();
        }
        terminal::enable_raw_mode()?;
        session.raw = true;
        session.screen = screen;
        if screen {
            execute!(io::stdout(), EnterAlternateScreen, Hide)?;
        } else {
            execute!(io::stdout(), Hide)?;
        }
        session.paste = true;
        execute!(io::stdout(), EnableBracketedPaste)?;
        #[cfg(unix)]
        {
            let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES;
            session.keyboard = Some(flags);
            execute!(io::stdout(), PushKeyboardEnhancementFlags(flags))?;
        }
        Ok(session)
    }

    /// Draw using the caller's application state.
    ///
    /// # Errors
    /// Returns terminal rendering errors.
    pub fn draw(&mut self, render: impl FnOnce(&mut Frame<'_>)) -> io::Result<()> {
        self.terminal
            .as_mut()
            .ok_or_else(|| io::Error::other("Terminal is closed"))?
            .draw(render)?;
        Ok(())
    }

    /// Poll input, permitting the host to advance independent activity between events.
    ///
    /// # Errors
    /// Returns terminal input errors.
    pub fn poll(&self, timeout: Duration) -> io::Result<Option<Event>> {
        if self.held.is_none() {
            return Err(io::Error::other("Terminal is closed"));
        }
        input::poll(timeout)
    }
    /// Explicitly restore the lease, reporting mode and output errors.
    /// # Errors
    /// Returns all observed terminal restoration failures; drop remains a fallback.
    pub fn close(mut self) -> io::Result<()> {
        self.restore()
    }
    fn restore(&mut self) -> io::Result<()> {
        self.terminal = None;
        let mut errors = Vec::new();
        let mut record = |result: io::Result<()>| {
            if let Err(error) = result {
                errors.push(error.to_string());
            }
        };
        #[cfg(unix)]
        if self.keyboard.take().is_some() {
            record(execute!(io::stdout(), PopKeyboardEnhancementFlags));
        }
        if std::mem::take(&mut self.paste) {
            record(execute!(io::stdout(), DisableBracketedPaste));
        }
        if std::mem::take(&mut self.screen) {
            record(execute!(io::stdout(), Show, LeaveAlternateScreen));
        } else if self.held.is_some() {
            record(execute!(io::stdout(), Show));
        }
        if std::mem::take(&mut self.raw) {
            record(terminal::disable_raw_mode());
        }
        #[cfg(unix)]
        if let Some(original) = self.original.take() {
            record(
                rustix::termios::tcsetattr(
                    io::stdin(),
                    rustix::termios::OptionalActions::Now,
                    &original,
                )
                .map_err(Into::into),
            );
        }
        #[cfg(windows)]
        if let Some((input, output)) = self.original.take() {
            record(winapi_util::console::set_mode(io::stdin(), input));
            record(winapi_util::console::set_mode(io::stdout(), output));
        }
        if self.held.take().is_some() {
            ACTIVE.store(false, Ordering::Release);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(errors.join("; ")))
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}
