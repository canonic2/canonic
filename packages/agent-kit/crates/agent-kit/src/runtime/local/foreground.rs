//! Standalone foreground turn. The caller polls and decides requests.
use super::{Agent, Owned, error};
use crate::{
    relay::{self, Client, ProtocolStart, Requests, Resume, Turn},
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
}

impl Continuation {
    /// # Errors
    /// Fails if the next turn cannot start in the original checkout and profile.
    pub fn run(self, prompt: impl Into<String>) -> Result<Run> {
        self.agent.launch(prompt.into(), Some(self.resume))
    }
}

/// Provider result, usage evidence and optional one-shot follow-up.
pub struct RunResult {
    pub outcome: Outcome,
    pub text: String,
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
        crate::terminal::validate(self.model.as_deref(), Some(&prompt))?;
        let mut command = self.command()?;
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| error("agent_relay_setup", "Cannot create execution identity"))?;
        let (resume, preceding) = resume.map_or((None, None), |r| (Some(r.session), r.preceding));
        let (turn, reader, init) = Turn::start(
            self.provider,
            &Client {
                name: "canonic-agent-kit",
                version: env!("CARGO_PKG_VERSION"),
            },
            format!("{:032x}", u128::from_be_bytes(nonce)),
            ProtocolStart {
                prompt,
                model: self.model.clone(),
                resume,
                preceding,
                checkout: self.checkout.clone(),
                measure: true,
            },
        );
        // Separate endpoints so closing stdout signals EOF even if stdin stays open.
        let (input, stdin) = UnixStream::pair()?;
        let (output, stdout) = UnixStream::pair()?;
        input.set_write_timeout(Some(super::WRITE_STALL))?;
        let reader_output = BufReader::new(output.try_clone()?);
        command
            .args(relay::launch_arguments(
                self.provider,
                self.model.as_deref(),
            ))
            .process_group(0)
            .stdin(OwnedFd::from(stdin))
            .stdout(OwnedFd::from(stdout))
            .stderr(Stdio::null());
        let child = Owned(command.spawn()?);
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
            continuation: self.turn.resumable().map(|resume| Continuation {
                agent: self.agent.clone(),
                resume,
            }),
        });
        Ok(())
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
