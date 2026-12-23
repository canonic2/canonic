//! Readiness and submission decisions over one snapshot of a retained terminal.
use crate::terminal::{
    Observation, Provider, Question, TerminalBusy,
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
    /// The rendered screen shows a question that the provider's
    /// [`TerminalScreen::question`](crate::terminal::TerminalScreen::question)
    /// can read. Without a rendered screen, `false`.
    pub question: bool,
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
                let ready = codec.input_ready(self.output, self.tracker.running());
                // Moving a question's highlight redraws only that, so its
                // latest update shows no marker while it is still on screen.
                if self.question
                    && matches!(ready, Err(TerminalBusy::Running | TerminalBusy::Unknown))
                {
                    return Err(TerminalBusy::Prompt);
                }
                ready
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
                // A spinner can redraw continuously while a turn runs.
                if !matches!(ready, Err(TerminalBusy::Working | TerminalBusy::Running))
                    && self
                        .changed
                        .is_some_and(|at| now.duration_since(at) < QUIET)
                {
                    return Err(NotReady::Changing("the terminal screen is still changing"));
                }
                ready.map_err(NotReady::Screen)
            }
            Observation::None => Err(NotReady::Screen(TerminalBusy::Unknown)),
        }
    }

    /// Classify the screen using a rendered question in place of the input's
    /// question flag. This distinguishes consecutive questions across redraws.
    #[must_use]
    pub fn screen_with_question(
        mut self,
        now: Instant,
        question: Option<&Question>,
    ) -> Option<Screen> {
        self.question = question.is_some();
        let mut screen = self.screen(now)?;
        if let (Screen::Attention { kind, id, .. }, Some(question)) = (&mut screen, question) {
            *kind = "question";
            *id = Some(question.id());
        }
        Some(screen)
    }

    /// A changing screen yields no new classification.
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
        Some(match self.ready(now) {
            Ok(()) => Screen::Idle {
                interrupted: codec.interrupted(self.output),
            },
            Err(NotReady::Screen(TerminalBusy::Prompt)) => Screen::Attention {
                kind: codec.prompt_kind(self.output),
                id: None,
                excerpt: codec.excerpt(self.output),
            },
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
        if let Some(until) = self.report_grace(now) {
            tracker.codex_submitted(until);
        }
    }
}
