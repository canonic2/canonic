//! Standalone foreground turn. The caller polls and decides requests.
use super::{Agent, Owned, error};
use crate::{
    relay::{Client, DeferredQuestion, Inbox, Launch, LaunchOptions, Requests, Resume, Turn},
    runtime::{Frames, Result, Transport, drive, send},
    usage::{Coverage, Outcome, Tokens},
};
use serde_json::Value;
use std::{
    io::{BufReader, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::Stdio,
    time::Duration,
};

/// A completed turn's native continuation bound to the original launch settings.
pub struct Continuation {
    agent: Agent,
    resume: Resume,
    inbox: Inbox,
}

impl Continuation {
    /// Inspect pending and settled messages after the turn. Only pending
    /// messages carry over to the next turn.
    #[must_use]
    pub fn async_questions(&self) -> &[DeferredQuestion] {
        self.inbox.messages()
    }

    /// Forget a pending message without starting another turn.
    pub fn dismiss_question(&mut self, key: &str) -> bool {
        self.inbox.dismiss(key)
    }

    /// Start a new turn on this thread with exactly the supplied answer.
    /// Use this only after checking the pending key on the completed turn.
    ///
    /// # Errors
    /// Rejects unknown, settled or already attempted messages and launch
    /// failures. Like a regular follow-up, this consumes the continuation.
    pub fn answer_question(mut self, key: &str, answer: impl Into<String>) -> Result<Run> {
        if !self.inbox.dismiss(key) {
            return Err(error(
                "agent_async_question",
                "No pending question with this key",
            ));
        }
        self.run(answer)
    }

    /// Replace the ACP setup before resuming. A default setup clears
    /// explicit requests. Recheck provider-side persistence separately.
    ///
    /// # Errors
    /// Requires an ACP continuation.
    pub fn acp_setup(
        mut self,
        setup: impl Into<std::sync::Arc<crate::acp::Setup>>,
    ) -> Result<Self> {
        self.agent = self.agent.acp_setup(setup)?;
        Ok(self)
    }

    /// Replace the next turn's access settings and skill inputs.
    ///
    /// # Errors
    /// Requires a Codex continuation and skills from this checkout.
    pub fn codex_workspace(mut self, controls: crate::codex::workspace::Controls) -> Result<Self> {
        self.agent = self.agent.codex_workspace(controls)?;
        Ok(self)
    }

    /// Change a Codex model on a follow-up without changing the account,
    /// checkout or thread. The host must authorize the new route.
    ///
    /// # Errors
    /// Rejects a non-Codex continuation.
    pub fn codex_model(mut self, selection: crate::codex::models::Selection) -> Result<Self> {
        self.agent = self.agent.codex_model(selection)?;
        self.agent.model = None;
        Ok(self)
    }

    /// # Errors
    /// Fails if the next turn cannot start in the original checkout and profile.
    pub fn run(self, prompt: impl Into<String>) -> Result<Run> {
        let mut run = self.agent.launch(prompt.into(), Some(self.resume))?;
        run.turn.inbox = self.inbox.continued();
        Ok(run)
    }
}

/// Provider result, usage evidence and optional one-shot follow-up.
pub struct RunResult {
    pub outcome: Outcome,
    pub text: String,
    /// More text was received than the host chose to keep.
    pub text_truncated: bool,
    pub tokens: Tokens,
    pub coverage: Coverage,
    pub model: Option<String>,
    pub continuation: Option<Continuation>,
}

/// Poll one foreground turn. Dropping it terminates its process group.
pub struct Run {
    agent: Agent,
    turn: Turn,
    pipes: Option<Pipes>,
    completed: Option<RunResult>,
}

struct Pipes {
    _child: Owned,
    input: UnixStream,
    output: UnixStream,
    frames: Frames,
}

impl Transport for Pipes {
    fn frames(&self) -> &Frames {
        &self.frames
    }

    fn write(&mut self, line: &[u8]) -> Result<()> {
        self.input.write_all(line)?;
        Ok(())
    }
}

impl Drop for Pipes {
    fn drop(&mut self) {
        // Unblock even if a descendant inherited the other end.
        let _ = self.output.shutdown(Shutdown::Both);
        let _ = self.input.shutdown(Shutdown::Both);
        self.frames.join();
    }
}

impl Agent {
    /// Start a foreground turn using the selected provider's native protocol.
    ///
    /// # Errors
    /// Fails on invalid input or if launch, reader startup or initialization fails.
    pub fn run(&self, prompt: impl Into<String>) -> Result<Run> {
        self.launch(prompt.into(), None)
    }

    fn launch(&self, prompt: String, resume: Option<Resume>) -> Result<Run> {
        let launch = Launch::new(
            self.provider,
            prompt,
            LaunchOptions {
                model: self.model.clone(),
                resume,
                measure: true,
                codex_base_instructions: self.codex_instructions.clone(),
            },
        )?
        .text_limit(self.text_limit);
        let launch = match &self.acp_setup {
            Some(setup) => launch.acp_setup(setup.clone())?,
            None => launch,
        };
        let launch = match self.claude_inputs {
            Some(inputs) => launch.claude_inputs(inputs)?,
            None => launch,
        };
        let launch = match self.codex_inputs {
            Some(inputs) => launch.codex_inputs(inputs)?,
            None => launch,
        };
        let launch = match &self.codex_scopes {
            Some(scopes) => launch.codex_approvals(scopes)?,
            None => launch,
        };
        let launch = match &self.codex_model {
            Some(selection) => launch.codex_model(selection.clone())?,
            None => launch,
        };
        let launch = match &self.codex_workspace {
            Some(controls) => launch.codex_workspace(controls.clone())?,
            None => launch,
        };
        let mut command = self.command()?;
        command.args(launch.arguments()).args(&self.arguments);
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| error("agent_relay_setup", "Cannot create execution identity"))?;
        let client = Client {
            name: "canonic-agent-kit",
            version: env!("CARGO_PKG_VERSION"),
        };
        let execution = format!("{:032x}", u128::from_be_bytes(nonce));
        let (turn, reader, init) = launch.start(&client, execution, self.checkout.clone());
        let reader = match &self.monitor {
            Some(monitor) => reader.monitor(monitor.clone()),
            None => reader,
        };
        // Separate endpoints so closing stdout signals EOF even if stdin stays open.
        let (input, stdin) = UnixStream::pair()?;
        let (output, stdout) = UnixStream::pair()?;
        input.set_write_timeout(Some(super::WRITE_STALL))?;
        let reader_output = BufReader::new(output.try_clone()?);
        command
            .process_group(0)
            .stdin(OwnedFd::from(stdin))
            .stdout(OwnedFd::from(stdout))
            .stderr(Stdio::null());
        let child = Owned::new(command.spawn()?);
        drop(command);
        let mut pipes = Pipes {
            _child: child,
            input,
            output,
            frames: Frames::start(reader, reader_output)?,
        };
        send(&mut pipes, &init)?;
        Ok(Run {
            agent: self.clone(),
            turn,
            pipes: Some(pipes),
            completed: None,
        })
    }
}

impl Run {
    /// Current stage of the native turn.
    #[must_use]
    pub fn progress(&self) -> &'static str {
        self.turn.progress()
    }

    /// Snapshot of pending approvals and questions with single-use keys.
    #[must_use]
    pub fn questions(&self) -> Option<Requests> {
        self.turn.questions()
    }

    /// Inspect the provider state, including declines, without modifying the protocol.
    #[must_use]
    pub fn turn(&self) -> &Turn {
        &self.turn
    }

    /// Process available events. Wait at most `wait` for the first frame.
    /// Inspect [`Self::questions`] between polls. A result is returned once.
    ///
    /// # Errors
    /// Terminal failure or a call after the result has been taken.
    pub fn poll(&mut self, wait: Duration) -> Result<Option<RunResult>> {
        self.advance(wait)?;
        Ok(self.completed.take())
    }

    fn advance(&mut self, wait: Duration) -> Result<()> {
        if self.completed.is_some() {
            return Ok(());
        }
        let Some(pipes) = self.pipes.as_mut() else {
            return Err(error("agent_closed", "This turn has ended"));
        };
        let outcome = match drive(&mut self.turn, pipes, wait, |_, _| {}) {
            Ok(None) => return Ok(()),
            Ok(Some(outcome)) => outcome,
            Err(cause) => {
                self.close();
                return Err(cause);
            }
        };
        self.pipes.take();
        let (tokens, coverage, model) = self.turn.finish_usage(outcome);
        self.completed = Some(RunResult {
            outcome,
            tokens,
            coverage,
            model,
            text: self.turn.text().into(),
            text_truncated: self.turn.text_truncated(),
            continuation: self.turn.resumable().map(|resume| {
                let mut agent = self.agent.clone();
                agent.codex_workspace = agent
                    .codex_workspace
                    .map(|controls| crate::codex::workspace::Controls::new(controls.access));
                agent.codex_model = agent
                    .codex_model
                    .map(crate::codex::models::Selection::continued);
                Continuation {
                    agent,
                    resume,
                    inbox: std::mem::take(&mut self.turn.inbox),
                }
            }),
        });
        Ok(())
    }

    /// Dismiss a nonblocking question locally. Inspect the continuation
    /// after completion.
    pub fn dismiss_question(&mut self, key: &str) -> bool {
        self.turn.dismiss_question(key)
    }

    /// Send one answer to an active Codex turn. A true result means written,
    /// with delivery status available through the turn or its continuation.
    /// If completion won the race, poll for the continuation instead.
    ///
    /// # Errors
    /// Rejects invalid text. A transport failure retires this run.
    pub fn steer_question(&mut self, key: &str, answer: &str) -> Result<bool> {
        if self.pipes.is_none() {
            return Ok(false);
        }
        self.advance(Duration::ZERO)?;
        let Some(frame) = self.turn.steer_question(key, answer)? else {
            return Ok(false);
        };
        let Some(pipes) = &mut self.pipes else {
            return Ok(false);
        };
        if let Err(cause) = send(pipes, &frame) {
            self.close();
            return Err(cause);
        }
        Ok(true)
    }

    /// Validate one MCP elicitation response and deliver it at most once.
    /// A withdrawn, unknown or already answered key returns `false`.
    ///
    /// # Errors
    /// Invalid answers leave the question pending. Protocol and write failures close the turn.
    pub fn answer(&mut self, key: &str, answer: &Value) -> Result<bool> {
        self.advance(Duration::ZERO)?;
        let Some(requests) = self.turn.questions() else {
            return Ok(false);
        };
        let mut responses = requests
            .answers(&serde_json::json!({(key):answer}))
            .map_err(|_| error("invalid_answer", "Invalid elicitation response"))?;
        let Some(response) = responses.remove(key) else {
            return Ok(false);
        };
        let Some(reply) = self.turn.settle(key, &response) else {
            return Ok(false);
        };
        let Some(pipes) = &mut self.pipes else {
            return Ok(false);
        };
        if let Err(cause) = send(pipes, &reply) {
            self.close();
            return Err(cause);
        }
        Ok(true)
    }

    fn close(&mut self) {
        self.pipes.take();
        let _ = self.turn.on_disconnect();
    }

    /// Withdraw all questions, end the process group and reap the direct child.
    pub fn cancel(self) {
        drop(self);
    }
}
