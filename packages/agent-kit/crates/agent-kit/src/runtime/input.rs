//! Readiness and submission decisions over one snapshot of a retained terminal.
use crate::terminal::{
    Layout, Observation, Provider, Rendered, TerminalBusy,
    stream::{NOT_OBSERVABLE, Screen, Tracker},
};
use std::time::{Duration, Instant};

/// A redraw or previous submission may still be in progress.
pub const QUIET: Duration = Duration::from_secs(1);
/// Largest message sent as a single paste.
pub const MESSAGE_BYTES: usize = 32 * 1024;

/// Why a live terminal's observed output does not show it idle and settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotReady {
    /// The terminal itself is not observable now: a state name and its
    /// explanation.
    Terminal(&'static str, &'static str),
    /// Output arrived, or a message was delivered, within `QUIET`.
    Changing(&'static str),
    /// The settled screen shows the agent busy.
    Screen(TerminalBusy),
}

impl NotReady {
    #[must_use]
    pub fn state(self) -> &'static str {
        match self {
            Self::Terminal(state, _) => state,
            Self::Changing(_) => "output_active",
            Self::Screen(busy) => busy.state(),
        }
    }
}

/// A single consistent read of a terminal, after excluding private attachment data.
pub struct Input<'a> {
    pub provider: Provider,
    pub tracker: &'a Tracker,
    pub output: &'a [u8],
    pub base: u64,
    pub changed: Option<Instant>,
    pub delivering: bool,
    /// The screen that `output` leaves, when the caller renders it. Only
    /// providers with a [`Provider::screen`] read it.
    pub rendered: Option<Rendered>,
    pub unavailable: Option<NotReady>,
}

impl Input<'_> {
    /// Absolute end of the last observed status, for confirming input against
    /// a fresh provider report. Screen-based providers use the output cursor.
    #[must_use]
    pub fn observed_to(&self) -> u64 {
        match self.provider.integration().observation {
            Observation::Codex => self.tracker.codex_reported_to(),
            Observation::Screen(_) | Observation::None => self.base + self.output.len() as u64,
        }
    }

    /// What the terminal shows, whether or not its screen has settled.
    ///
    /// # Errors
    /// The terminal shows anything but an idle agent.
    pub fn shown(&self, now: Instant) -> Result<(), TerminalBusy> {
        match self.provider.integration().observation {
            // Codex has not reported on the last message yet, so it runs.
            Observation::Codex => self
                .tracker
                .codex_input_ready(now)
                .unwrap_or(Err(TerminalBusy::Working)),
            Observation::Screen(codec) => {
                codec.shown(self.output, self.tracker.running(), self.rendered.as_ref())
            }
            Observation::None => Err(TerminalBusy::Unknown),
        }
    }

    /// # Errors
    /// A busy, unknown or private terminal must not receive an ordinary message.
    pub fn ready(&self, now: Instant) -> Result<(), NotReady> {
        if let Some(reason) = self.unavailable {
            return Err(reason);
        }
        if self.delivering {
            return Err(NotReady::Changing("other input is still being delivered"));
        }
        match self.provider.integration().observation {
            Observation::Codex => self
                .tracker
                .codex_input_ready(now)
                .ok_or(NotReady::Changing(
                    "Codex has not reported on the last message yet",
                ))?
                .map_err(NotReady::Screen),
            Observation::Screen(_) => {
                let ready = self.shown(now);
                let changed = match ready {
                    // A spinner can redraw continuously while a turn runs.
                    Err(TerminalBusy::Working | TerminalBusy::Running) => None,
                    // Claude Code blinks the tool call above an open dialog.
                    Err(TerminalBusy::Prompt) => self.tracker.dialog_since().or(self.changed),
                    _ => self.changed,
                };
                if changed.is_some_and(|at| now.duration_since(at) < QUIET) {
                    return Err(NotReady::Changing("the terminal screen is still changing"));
                }
                ready.map_err(NotReady::Screen)
            }
            Observation::None => Err(NotReady::Screen(TerminalBusy::Unknown)),
        }
    }

    /// A changing screen yields no new classification. A rendered question
    /// carries its ID, which tells consecutive questions apart.
    #[must_use]
    pub fn screen(&self, now: Instant) -> Option<Screen> {
        let codec = match self.provider.integration().observation {
            Observation::None => return Some(Screen::Unknown(NOT_OBSERVABLE)),
            Observation::Codex => {
                if let Some(reason) = self.unavailable {
                    return Some(Screen::Unknown(reason.state()));
                }
                return self.tracker.codex_screen(self.output, self.base, now);
            }
            Observation::Screen(codec) => codec,
        };
        let rendered = self.rendered.as_ref();
        let layout = rendered.and_then(|screen| codec.layout(screen));
        Some(match self.ready(now) {
            Ok(()) => Screen::Idle {
                interrupted: match layout {
                    Some(Layout::InputBox { interrupted, .. }) => interrupted,
                    _ => codec.interrupted(self.output),
                },
            },
            Err(NotReady::Screen(TerminalBusy::Prompt)) => {
                let question = rendered.and_then(|screen| codec.question(&screen.text));
                // The latest output can hold a part of the dialog or none of
                // it. A kind that changes with it would announce the same
                // prompt again.
                let prompt = match &layout {
                    Some(Layout::Dialog(text)) => text.as_bytes(),
                    _ => self.output,
                };
                Screen::Attention {
                    kind: question
                        .as_ref()
                        .map_or_else(|| codec.prompt_kind(prompt), |_| "question"),
                    id: question.map(|question| question.id()),
                    excerpt: codec.excerpt(prompt),
                }
            }
            Err(NotReady::Screen(TerminalBusy::Working)) => Screen::Working,
            Err(NotReady::Screen(TerminalBusy::Running)) => Screen::Running,
            Err(NotReady::Changing(_)) => return None,
            Err(NotReady::Screen(TerminalBusy::Unknown)) => Screen::Unknown("unrecognized_screen"),
            Err(NotReady::Terminal(name, _)) => Screen::Unknown(name),
        })
    }
}

impl Provider {
    /// Codex ignores a paste at a choice prompt and Enter could approve the
    /// highlighted option. Only screen adapters supporting text may opt in.
    #[must_use]
    pub fn allows_prompt_text(self) -> bool {
        matches!(self.integration().observation, Observation::Screen(_))
    }

    /// Give status-report terminals one quiet period to report after startup or reattachment.
    #[must_use]
    pub fn report_grace(self, now: Instant) -> Option<Instant> {
        matches!(self.integration().observation, Observation::Codex).then(|| now + QUIET)
    }

    /// Suppress stale readiness after a message was submitted.
    pub fn submitted(self, tracker: &mut Tracker, now: Instant) {
        tracker.input_sent(now);
        if let Some(until) = self.report_grace(now) {
            tracker.codex_submitted(until);
        }
    }
}
