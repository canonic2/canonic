//! Incremental observation of a retained terminal buffer. Callers control
//! capture and must reset at private attachment boundaries.
use super::{Layout, Observation, Provider, Rendered, TerminalBusy, codex};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const CODEX_PENDING_MAX: usize = 64;
pub const NOT_OBSERVABLE: &str = "not_observable";

/// What was visible on an interactive terminal's settled screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Screen {
    /// Idle input. A provider notice or a recent interrupt recorded by the
    /// tracker can mark a collected transition as interrupted.
    Idle { interrupted: bool },
    /// A prompt only the user answers: `kind` is `approval`, `question` or
    /// `unknown`, with the visible text around it.
    Attention {
        kind: &'static str,
        id: Option<String>,
        excerpt: String,
    },
    /// A turn is running or the screen is still changing.
    Working,
    /// A turn is running by the terminal's progress report alone. It shows
    /// nothing about a prompt drawn earlier in the turn, so a pending prompt
    /// stays pending.
    Running,
    /// Screen data is unavailable for the given reason.
    Unknown(&'static str),
}

/// The dialog open on a rendered screen.
struct Dialog {
    text: String,
    /// When the text last changed or took input.
    since: Instant,
    /// Absolute offset of the update that opened it.
    start: u64,
}

/// Remembers provider progress across chunks and bounded buffer eviction.
#[derive(Default)]
pub struct Tracker {
    /// Whether the latest observed terminal progress report shows a running
    /// turn; it outlives the retained bytes during a long turn.
    running: bool,
    /// Whether a Claude screen update since the last poll positively
    /// showed a running turn (`Busy::Working`), so fast spinner ticks never
    /// hide a transition that resolves a pending prompt or marks a turn.
    claude_worked: bool,
    dialog: Option<Dialog>,
    /// Latest Codex OSC 7501 status report; outlives the retained bytes during
    /// a long turn and clears on private attachment or `state=clear`.
    codex_status: Option<codex::Status>,
    codex_submission_until: Option<Instant>,
    /// Exclude output belonging to a previous turn or a completed prompt.
    codex_frame: u64,
    /// Newly arrived Codex OSC 7501 transitions waiting for the next poll, so fast turns and back-to-back prompts within one
    /// chunk or poll interval are never dropped.
    codex_pending: VecDeque<(u64, Screen)>,
    /// Output position and time of the latest delivered interrupt key.
    interrupt: Option<(u64, Instant)>,
    /// Absolute byte offset after the last Codex OSC 7501 report already
    /// processed, preventing duplicate handling across chunk rescans.
    codex_scanned_to: u64,
    /// Deadline until which a Codex terminal with no OSC 7501 report yet stays
    /// in startup grace (`output_active`) instead of emitting `not_observable`.
    pub codex_grace_until: Option<Instant>,
}
impl Tracker {
    #[must_use]
    pub fn new(codex_grace_until: Option<Instant>) -> Self {
        Self {
            codex_grace_until,
            ..Self::default()
        }
    }
    #[must_use]
    pub fn running(&self) -> bool {
        self.running
    }
    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.codex_pending.is_empty()
    }
    pub fn drain_pending(&mut self) -> impl Iterator<Item = Screen> + '_ {
        let interrupt = &mut self.interrupt;
        self.codex_pending.drain(..).map(move |(end, mut screen)| {
            if interrupt.is_some_and(|(before, _)| end > before) {
                apply_interrupt(interrupt, &mut screen);
            }
            screen
        })
    }

    /// Attribute the next prompt return to a delivered interrupt for up to
    /// ten seconds. Earlier queued reports cannot consume the interrupt.
    pub fn interrupt_sent(&mut self, output_end: u64, at: Instant) {
        self.interrupt = Some((output_end, at));
    }
    /// Record input sent to the terminal. It can answer the open dialog, which
    /// then has to settle again.
    pub fn input_sent(&mut self, at: Instant) {
        if let Some(dialog) = &mut self.dialog {
            dialog.since = at;
        }
    }
    /// When the open dialog last changed or took input.
    #[must_use]
    pub fn dialog_since(&self) -> Option<Instant> {
        self.dialog.as_ref().map(|dialog| dialog.since)
    }
    /// Absolute offset of the update that opened the dialog on screen.
    #[must_use]
    pub fn dialog_start(&self) -> Option<u64> {
        self.dialog.as_ref().map(|dialog| dialog.start)
    }
    /// Absolute offset after the last Codex status report, to tell a report
    /// that follows some event from the one before it.
    #[must_use]
    pub fn codex_reported_to(&self) -> u64 {
        self.codex_scanned_to
    }
    /// Absolute start of the latest Codex frame, relative to the retained buffer.
    #[must_use]
    pub fn frame_offset(&self, base: u64) -> usize {
        usize::try_from(self.codex_frame.saturating_sub(base)).unwrap_or(usize::MAX)
    }
    /// Pass only observed bytes, their absolute base offset, and the number
    /// of bytes already present before the latest append. `rendered` gives the
    /// screen they leave, or `None` when the caller doesn't render it.
    pub fn observe(
        &mut self,
        provider: Provider,
        output: &[u8],
        base: u64,
        before: usize,
        rendered: impl FnOnce() -> Option<Rendered>,
    ) {
        let before = before.min(output.len());
        // Rescan the observed bytes that could start a report split across
        // the chunk boundary.
        if let Some(observer) = provider.screen() {
            let start = before.saturating_sub(observer.progress_report_max());
            if let Some(running) = observer.progress(&output[start..]) {
                self.running = running;
            }
            let screen = rendered();
            match screen.as_ref().and_then(|screen| observer.layout(screen)) {
                Some(Layout::Dialog(text)) => match &mut self.dialog {
                    Some(dialog) if dialog.text == text => {}
                    Some(dialog) => {
                        dialog.text = text;
                        dialog.since = Instant::now();
                    }
                    None => {
                        self.dialog = Some(Dialog {
                            text,
                            since: Instant::now(),
                            start: base + observer.frame_start(output) as u64,
                        });
                    }
                },
                _ => self.dialog = None,
            }
            // Once a poll interval has seen a working frame, later chunks
            // cannot unset it, so skip reparsing the frame on every chunk.
            if !self.claude_worked {
                self.claude_worked = observer.shown(output, self.running, screen.as_ref())
                    == Err(TerminalBusy::Working);
            }
        } else if matches!(provider.integration().observation, Observation::Codex) {
            let start = before.saturating_sub(codex::STATUS_REPORT_MAX);
            for (end, report) in codex::reports(&output[start..]) {
                let abs_end = base.saturating_add((start + end) as u64);
                if abs_end <= self.codex_scanned_to {
                    continue;
                }
                let previous = self.codex_scanned_to;
                self.codex_scanned_to = abs_end;
                self.codex_grace_until = None;
                self.codex_submission_until = None;
                let screen = match report {
                    codex::Report::Status(status) => {
                        if !matches!(status, codex::Status::Blocked { .. }) {
                            self.codex_frame = abs_end;
                        } else if matches!(self.codex_status, Some(codex::Status::Blocked { .. }))
                            && self.codex_status.as_ref() != Some(&status)
                        {
                            self.codex_frame = previous;
                        }
                        let screen = codex_status_screen(
                            &status,
                            &output[self.frame_offset(base).min(start + end)..start + end],
                        );
                        self.codex_status = Some(status);
                        screen
                    }
                    codex::Report::Clear => {
                        self.codex_frame = abs_end;
                        self.codex_status = None;
                        Screen::Unknown(NOT_OBSERVABLE)
                    }
                };
                if self.codex_pending.len() >= CODEX_PENDING_MAX {
                    self.codex_pending.pop_front();
                }
                self.codex_pending.push_back((abs_end, screen));
            }
        }
    }

    /// Discard observations from before a privacy boundary.
    pub fn reset(&mut self, end: u64, grace_until: Option<Instant>) {
        *self = Self::new(grace_until);
        self.codex_scanned_to = end;
    }

    /// Ignore the previous idle report until Codex responds or the quiet period expires.
    pub fn codex_submitted(&mut self, until: Instant) {
        self.codex_submission_until = Some(until);
    }

    fn codex_submission_pending(&self, now: Instant) -> bool {
        self.codex_submission_until.is_some_and(|until| now < until)
    }

    /// Returns `None` while waiting for a fresh report after a submission.
    #[must_use]
    pub fn codex_input_ready(&self, now: Instant) -> Option<Result<(), TerminalBusy>> {
        match &self.codex_status {
            Some(codex::Status::Idle) if self.codex_submission_pending(now) => None,
            Some(codex::Status::Idle) => Some(Ok(())),
            Some(codex::Status::Working) => Some(Err(TerminalBusy::Working)),
            Some(codex::Status::Blocked { .. }) => Some(Err(TerminalBusy::Prompt)),
            None => Some(Err(TerminalBusy::Unknown)),
        }
    }

    #[must_use]
    pub fn codex_screen(&self, output: &[u8], base: u64, now: Instant) -> Option<Screen> {
        match &self.codex_status {
            Some(codex::Status::Idle) if self.codex_submission_pending(now) => None,
            Some(status) => Some(codex_status_screen(
                status,
                &output[self.frame_offset(base).min(output.len())..],
            )),
            None if self.codex_grace_until.is_some_and(|until| now < until) => None,
            None => Some(Screen::Unknown(NOT_OBSERVABLE)),
        }
    }

    /// Drain fast transitions, refreshing only a still-visible prompt.
    pub fn collect(
        &mut self,
        provider: Provider,
        current: Option<Screen>,
        closed: bool,
    ) -> Vec<Screen> {
        let mut screens_to_apply = Vec::new();
        if matches!(provider.integration().observation, Observation::Codex) {
            screens_to_apply.extend(self.drain_pending());
            if let Some(last @ Screen::Attention { .. }) = screens_to_apply.last_mut()
                && let Some(live @ Screen::Attention { .. }) = current.as_ref()
            {
                *last = live.clone();
            }
        } else if provider.screen().is_some() && !closed {
            let saw_working = std::mem::take(&mut self.claude_worked);
            // Preserve any observed Working frame before Idle, Attention, or
            // Unknown so prompt resolution and turn start are never lost if a
            // later redraw arrives before the poll.
            if saw_working {
                screens_to_apply.push(Screen::Working);
            }
            if let Some(mut screen) = current
                && !(saw_working && matches!(screen, Screen::Working | Screen::Running))
            {
                apply_interrupt(&mut self.interrupt, &mut screen);
                screens_to_apply.push(screen);
            }
            return screens_to_apply;
        }
        if screens_to_apply.is_empty()
            && !closed
            && let Some(screen) = current
        {
            screens_to_apply.push(screen);
        }
        screens_to_apply
    }
}

fn apply_interrupt(sent: &mut Option<(u64, Instant)>, screen: &mut Screen) {
    if let Screen::Idle { interrupted } = screen
        && let Some((_, at)) = sent.take()
    {
        *interrupted |= at.elapsed() < Duration::from_secs(10);
    }
}

fn codex_status_screen(status: &codex::Status, observed: &[u8]) -> Screen {
    match status {
        codex::Status::Working => Screen::Working,
        codex::Status::Idle => Screen::Idle { interrupted: false },
        codex::Status::Blocked { kind, id } => Screen::Attention {
            kind,
            id: id.clone(),
            excerpt: {
                let text = codex::excerpt(observed, id.as_deref());
                if *kind == "approval"
                    && (text.is_empty()
                        || Some(text.as_str()) == id.as_deref()
                        || !text.lines().any(|line| {
                            line.contains('?')
                                || line.trim_start().starts_with("1.")
                                || line.trim_start().starts_with('$')
                        }))
                {
                    "Approval prompt unknown. Attach to the terminal to inspect and answer it."
                        .into()
                } else {
                    text
                }
            },
        },
    }
}
