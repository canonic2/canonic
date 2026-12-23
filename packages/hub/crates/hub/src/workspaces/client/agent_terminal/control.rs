//! Controls for a running turn: `agent interrupt` ends it and `agent answer`
//! chooses an option of the question it asks. Each presses only the keys that
//! do so, then reports what the terminal shows once it settles.

use super::{
    DATA, NotReady, QUIET, Result, State, Terminal, block_on_prompt, busy, deliver, ended,
    input_outcome_unknown, owner_unavailable, socket_path,
};
use crate::{
    features::agents::{
        TerminalBusy, attach_command,
        milestones::{Event, Source},
    },
    interface::hash::digest,
    workspaces::Error,
};
use canonic_agent_kit::terminal::{Choice, Provider, Question};
use serde_json::{Value, json};
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

/// A request to end the running turn, answered with one JSON frame.
pub(super) const INTERRUPT: u8 = 24;
/// A request to choose an option of a question, answered with one JSON frame.
pub(super) const ANSWER: u8 = 25;

/// How long a screen that is still changing gets before Hub acts on it.
const LOOK: Duration = Duration::from_secs(2);
/// How long the agent gets to show the effect of the keys.
const SETTLE: Duration = Duration::from_secs(5);
/// How long the highlight gets to follow one arrow key.
const MOVE: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(25);
/// How soon after an interrupt a turn has to end to count as interrupted.
pub(super) const INTERRUPTED_WITHIN: Duration = Duration::from_secs(10);

const ENTER: &[u8] = b"\r";
const UP: &[u8] = b"\x1b[A";
const DOWN: &[u8] = b"\x1b[B";

const TEXT_CHARS: usize = 1000;
const LABEL_CHARS: usize = 200;
const OPTIONS: usize = 32;

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

fn label(option: &Choice) -> String {
    cut(&option.label, LABEL_CHARS)
}

/// The options a caller can choose by label.
fn choices(question: &Question) -> impl Iterator<Item = &Choice> {
    question
        .options
        .iter()
        .filter(|option| !option.free_text)
        .take(OPTIONS)
}

/// A question as milestones, waits and `agent answer` report it.
pub(super) fn describe(question: &Question) -> Value {
    json!({
        "id": identity(question),
        "text": cut(&question.text, TEXT_CHARS),
        "multi_select": question.multi_select,
        "options": choices(question)
            .map(|option| json!({
                "label": label(option),
                "description": cut(&option.description, LABEL_CHARS),
            }))
            .collect::<Vec<_>>(),
    })
}

/// Identifies a question by its text and labels, wherever the highlight is.
/// An answer names it, so one meant for an earlier question never reaches a
/// later one that offers the same label.
pub(super) fn identity(question: &Question) -> String {
    let labels: Vec<_> = question
        .options
        .iter()
        .map(|option| &option.label)
        .collect();
    let mut id = digest(json!([question.text, labels]).to_string().as_bytes());
    id.truncate(16);
    id
}

/// Exclusive input until dropped: no attachment, message or other control
/// comes between the keys. Dropping it takes the terminal lock.
pub(super) struct Keyboard<'a>(&'a Terminal);

impl<'a> Keyboard<'a> {
    pub(super) fn take(terminal: &'a Terminal, state: &mut State) -> Self {
        state.delivering = true;
        Self(terminal)
    }

    fn press(&self, key: &[u8]) -> Result<()> {
        self.0.send(DATA, key).map_err(|_| input_outcome_unknown())
    }
}

impl Drop for Keyboard<'_> {
    fn drop(&mut self) {
        self.0.state().delivering = false;
    }
}

impl Terminal {
    /// The question on the current screen.
    pub(super) fn question(&self, state: &State) -> Option<Question> {
        self.screen_observer()?.question(&state.display.screen())
    }

    /// Polls until `done` or the timeout; returns whether it was `done`.
    fn poll(&self, timeout: Duration, mut done: impl FnMut(&State) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let state = self.state();
                if state.closed || done(&state) {
                    return true;
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(TICK);
        }
    }

    fn is_changing(&self, state: &State) -> bool {
        matches!(
            self.input_ready(state, Instant::now()),
            Some(Err(NotReady::Changing(_)))
        )
    }

    /// Takes exclusive input unless someone else holds it or the screen is
    /// not observed.
    fn reserve(&self, state: &mut State) -> Result<Keyboard<'_>> {
        if state.closed {
            return Err(ended());
        }
        if let Some(reason) = state.capture_unavailable() {
            busy(Err(reason), state, true)?;
        }
        if state.delivering {
            busy(Err(NotReady::Changing(super::DELIVERING)), state, true)?;
        }
        Ok(Keyboard::take(self, state))
    }

    /// Ends the running turn with the agent's own interrupt key and keeps the
    /// session. An idle agent is left alone: the same key edits its input.
    pub(super) fn interrupt(&self, root: &Path, id: &str) -> Result<Value> {
        self.try_interrupt(id)
            .map_err(|error| with_attach(root, id, error))
    }

    fn try_interrupt(&self, id: &str) -> Result<Value> {
        let key = Provider::from_id(&self.kind)
            .and_then(Provider::interrupt_key)
            .ok_or_else(|| {
                Error::new(
                    "agent_capability",
                    format!(
                        "Hub cannot tell what a {} terminal does with an interrupt; attach to it, or stop it",
                        self.kind
                    ),
                )
            })?;
        self.poll(LOOK, |state| !self.is_changing(state));
        let blocked = block_on_prompt(&self.checkout, self.config.as_deref());
        let input = self.reserve(&mut self.state())?;
        let (shown, changing, sent_at, prompt) = {
            let (state, now) = (self.state(), Instant::now());
            (
                self.shown(&state, now),
                state.is_changing(now),
                state.end(),
                state.journal.pending().cloned(),
            )
        };
        if shown.is_ok() {
            drop(input);
            return self.outcome(id, "already_idle");
        }
        // The setting, and an error in it, concerns only prompts. A screen in
        // the middle of a redraw can hide one, unless it shows a running turn.
        let refusal = match shown {
            Err(TerminalBusy::Prompt) => Some(NotReady::Screen(TerminalBusy::Prompt)),
            Err(TerminalBusy::Working) => None,
            _ => changing.then_some(NotReady::Changing("the terminal is still redrawing")),
        };
        if let Some(reason) = refusal
            && blocked?
        {
            busy(Err(reason), &self.state(), true)?;
        }
        input.press(key)?;
        {
            let mut state = self.state();
            state.interrupted = Some(Instant::now());
            state.lifetime.take_over("interrupted");
            state
                .journal
                .push(Event::new("agent.interrupted", Source::Terminal, json!({})));
        }
        drop(input);
        // Only what the agent showed after the key can tell what it did. Codex
        // keeps its last report, so there it takes a new one.
        self.poll(SETTLE, |state| {
            let shown_to = if self.kind == "codex" {
                state.tracker.codex_reported_to()
            } else {
                state.end()
            };
            shown_to > sent_at
                && matches!(
                    self.input_ready(state, Instant::now()),
                    Some(Ok(()) | Err(NotReady::Screen(TerminalBusy::Prompt)))
                )
        });
        self.await_resolved(prompt.as_ref());
        self.outcome(id, "interrupt_sent")
    }

    /// Waits until the journal has seen that `prompt` is gone, so a follower
    /// that starts after this control is not handed it again.
    fn await_resolved(&self, prompt: Option<&Value>) {
        if prompt.is_some() {
            self.poll(QUIET, |state| state.journal.pending() != prompt);
        }
    }

    /// Chooses the option labelled `chosen` of the question `asked`, while the
    /// screen shows it. Enter is pressed only once that option is highlighted.
    pub(super) fn answer(&self, root: &Path, id: &str, asked: &str, chosen: &str) -> Result<Value> {
        self.try_answer(id, asked, chosen)
            .map_err(|error| with_attach(root, id, error))
    }

    fn try_answer(&self, id: &str, asked: &str, chosen: &str) -> Result<Value> {
        if self.screen_observer().is_none() {
            return Err(Error::new(
                "agent_capability",
                format!(
                    "Hub cannot read the questions of a {} terminal; attach to it to answer",
                    self.kind
                ),
            ));
        }
        self.poll(LOOK, |state| !self.is_changing(state));
        let blocked = block_on_prompt(&self.checkout, self.config.as_deref())?;
        let input = self.reserve(&mut self.state())?;
        let (shown, prompt) = {
            let state = self.state();
            (self.question(&state), state.journal.pending().cloned())
        };
        let question = shown.ok_or_else(no_question)?;
        let target = target(&question, asked, chosen)?;
        if blocked {
            busy(
                Err(NotReady::Screen(TerminalBusy::Prompt)),
                &self.state(),
                true,
            )?;
        }
        self.highlight(&input, asked, question.options.len(), target)?;
        self.state().lifetime.take_over("newer_turn");
        input.press(ENTER)?;
        let gone = |state: &State| {
            self.question(state)
                .is_none_or(|shown| identity(&shown) != asked)
        };
        let left = self.poll(SETTLE, gone);
        drop(input);
        if left {
            self.poll(QUIET * 2, |state| !self.is_changing(state));
        }
        // A redraw can hide the question for a moment, and a terminal that
        // closed shows nothing about the answer.
        let answered = {
            let state = self.state();
            left && !state.closed && gone(&state)
        };
        if !answered {
            return self.outcome(id, "unconfirmed");
        }
        self.await_resolved(prompt.as_ref());
        self.outcome(id, "answered")
    }

    /// Moves the highlight to `target` one key at a time, watching each move.
    fn highlight(
        &self,
        input: &Keyboard<'_>,
        asked: &str,
        options: usize,
        target: usize,
    ) -> Result<()> {
        let position = |state: &State| {
            self.question(state)
                .filter(|shown| identity(shown) == asked)
                .map(|shown| shown.highlighted)
        };
        // Each key moves one option, so more keys than options go nowhere.
        for _ in 0..=options {
            let Some(at) = position(&self.state()) else {
                break;
            };
            if at == target {
                return Ok(());
            }
            input.press(if at < target { DOWN } else { UP })?;
            if !self.poll(MOVE, |state| position(state).is_some_and(|now| now != at)) {
                break;
            }
        }
        if self.state().closed {
            return Err(ended());
        }
        Err(Error::new(
            "agent_answer_unconfirmed",
            "the terminal did not highlight that option, so nothing was submitted; read it with agent_terminal_read and rendered, then try again or attach",
        ))
    }

    /// What the terminal shows now, as the result of a control.
    fn outcome(&self, id: &str, outcome: &str) -> Result<Value> {
        let observed = self.observation(&json!({}), Instant::now())?;
        let mut result = json!({
            "outcome": outcome,
            "state": crate::features::agents::wait::current(&observed),
            "kind": self.kind,
            "workspace_id": self.workspace,
            "execution": id,
        });
        for field in ["reason", "excerpt", "question", "terminal_cursor"] {
            if !observed[field].is_null() {
                result[field] = observed[field].clone();
            }
        }
        Ok(result)
    }
}

fn no_question() -> Error {
    Error::new(
        "agent_question_missing",
        "the terminal shows no question with options that Hub can read; nothing was sent. Read it with agent_terminal_read and rendered",
    )
}

/// The index of the option labelled `chosen`, if `question` is the one the
/// caller was `asked`.
fn target(question: &Question, asked: &str, chosen: &str) -> Result<usize> {
    const OTHER: &str = "To answer in your own words, end the question with agent_interrupt, then use agent_message";
    let refuse = |code: &str, message: String| {
        let mut error = Error::new(code, message);
        error.context.insert("question".into(), describe(question));
        Err(error)
    };
    if identity(question) != asked {
        return refuse(
            "agent_question_changed",
            "the terminal shows another question; nothing was sent. Review the one returned here and answer it by its id".into(),
        );
    }
    if question.multi_select {
        return refuse(
            "agent_question_unsupported",
            format!(
                "this question takes several options, which Hub cannot submit; attach to answer it. {OTHER}"
            ),
        );
    }
    let mut matching = question
        .options
        .iter()
        .enumerate()
        .filter(|(_, option)| !option.free_text && label(option) == chosen.trim());
    match (matching.next(), matching.next()) {
        (Some((index, _)), None) => Ok(index),
        (Some(_), Some(_)) => refuse(
            "agent_question_unsupported",
            "several options read alike on this screen; attach to answer it".into(),
        ),
        (None, _) => refuse(
            "invalid_arguments",
            format!(
                "option must be the exact label of one of the question's options; nothing was sent. {OTHER}"
            ),
        ),
    }
}

fn with_attach(root: &Path, id: &str, mut error: Error) -> Error {
    if error.code != "agent_stopped" {
        error
            .context
            .insert("attach_command".into(), json!(attach_command(root, id)));
    }
    error
}

/// Interrupts the terminal `id` through its owner's local endpoint.
pub(crate) fn interrupt(root: &Path, id: &str) -> Result<Value> {
    request(root, id, INTERRUPT, &json!({}))
}

/// Answers a question of the terminal `id` through its owner's local
/// endpoint. A repeat after a lost reply is safe: the owner refuses once the
/// terminal shows another question.
pub(crate) fn answer(root: &Path, id: &str, question: &str, option: &str) -> Result<Value> {
    request(
        root,
        id,
        ANSWER,
        &json!({"question": question, "option": option}),
    )
}

fn request(root: &Path, id: &str, frame: u8, request: &Value) -> Result<Value> {
    deliver(
        &socket_path(root, id)?,
        frame,
        &serde_json::to_vec(request)?,
        "this agent terminal's owner predates agent interrupt and agent answer; attach to it, or restart the agent with this Hub version",
    )
    .map_err(|error| {
        if matches!(
            error.code.as_str(),
            "agent_outcome_unknown" | "agent_terminal_owner"
        ) {
            with_attach(root, id, error)
        } else {
            owner_unavailable(root, id, error)
        }
    })
}

#[cfg(test)]
mod tests;
