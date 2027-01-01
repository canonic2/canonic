//! Independent programs and agents in parallel branches can run together.
//! Every program launch still goes through the project's binary resolver and
//! isolation. An agent shares no state with the goal.
use super::super::{Failure, Runner, command};
use crate::goal::workflow::{Prepared, Question};
use canonic_workflow_kit::{Action, Completion, Dispatch, FailureKind, Source, script};
use futures_util::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::io::Write;
use std::time::Instant;
use tokio::sync::watch;

/// Keep the running work outside the goal timeout. A failed branch or
/// the overall deadline must stop and settle the others before evidence is read.
pub(in crate::goal::run) struct Programs {
    pub(super) active: FuturesUnordered<BoxFuture<'static, Finished>>,
    cancelled: watch::Sender<bool>,
}

impl Programs {
    pub(in crate::goal::run) fn new() -> Self {
        Self {
            active: FuturesUnordered::new(),
            cancelled: watch::Sender::new(false),
        }
    }

    pub(super) fn push(&self, job: Job) {
        self.active
            .push(Box::pin(job.execute(self.cancelled.subscribe())));
    }

    pub(super) fn ask(&self, question: Question, ticket: u64, line: usize, deadline: Instant) {
        let mut cancelled = self.cancelled.subscribe();
        self.active.push(Box::pin(async move {
            let stopped = async {
                let _ = cancelled.wait_for(|stop| *stop).await;
            };
            let completion = tokio::select! {
                biased;
                () = stopped => {
                    Completion::Failure(FailureKind::Failed, "Agent cancelled".into())
                }
                completion = question.answer(deadline) => completion,
            };
            Finished {
                ticket,
                line,
                work: Work::Agent(completion),
            }
        }));
    }

    pub(in crate::goal::run) async fn stop(&mut self, runner: &mut Runner<'_>) {
        if self.active.is_empty() {
            return;
        }
        self.cancelled.send_replace(true);
        while let Some(done) = self.active.next().await {
            // Keep the first failure. A cancelled sibling still contributes
            // its output, violations and leftover process information.
            let _ = runner.receipt(done);
        }
    }
}

struct Script {
    prepared: script::Prepared,
    file: tempfile::TempPath,
}

pub(super) struct Job {
    ticket: u64,
    line: usize,
    deadline: Instant,
    prepared: crate::isolation::Prepared,
    argv: Vec<String>,
    expect_exit: i32,
    stdin: Option<Vec<u8>>,
    script: Option<Script>,
}

pub(super) struct Finished {
    pub(super) ticket: u64,
    line: usize,
    work: Work,
}

enum Work {
    Program {
        argv: Vec<String>,
        expect_exit: i32,
        outcome: crate::error::Result<command::Outcome>,
        script: Option<Script>,
    },
    Agent(Completion),
}

impl Job {
    async fn execute(self, mut cancelled: watch::Receiver<bool>) -> Finished {
        let timeout = self.deadline.saturating_duration_since(Instant::now());
        let outcome = if *cancelled.borrow() {
            Err(crate::error::Error::new(
                "CANCELLED",
                "Command cancelled before launch",
            ))
        } else if timeout.is_zero() {
            Ok(command::Outcome {
                timed_out: true,
                ..command::Outcome::default()
            })
        } else {
            command::run_until_cancelled(self.prepared, self.stdin, timeout, async {
                let _ = cancelled.changed().await;
            })
            .await
        };
        Finished {
            ticket: self.ticket,
            line: self.line,
            work: Work::Program {
                argv: self.argv,
                expect_exit: self.expect_exit,
                outcome,
                script: self.script,
            },
        }
    }
}

impl Runner<'_> {
    pub(super) async fn job(
        &mut self,
        plan: &Prepared,
        request: Dispatch,
        deadline: Instant,
    ) -> Result<Job, Box<Failure>> {
        let line = request.line;
        let (argv, stdin, expect_exit, script) = match request.action {
            Action::Run {
                argv,
                stdin,
                expect_exit,
            } => (argv, stdin.map(String::into_bytes), expect_exit, None),
            Action::Script {
                language,
                source,
                interpreter,
                input,
            } => {
                let source = match &source {
                    Source::Inline(text) => text.as_str(),
                    Source::File(path) => plan
                        .scripts
                        .get(path)
                        .ok_or_else(|| self.failure(line, "Script unavailable"))?
                        .as_str(),
                };
                let prepared =
                    script::Prepared::new(language, source, &input, uuid::Uuid::new_v4().as_u128())
                        .map_err(|e| self.failure(line, e.to_string()))?;
                // Keep input off disk and the command line. A private, randomly
                // named file disappears on completion, cancellation and timeout.
                let fail = |_: std::io::Error| {
                    self.failure(line, "Cannot prepare the script in the run root")
                };
                let mut file = tempfile::Builder::new()
                    .prefix("workflow-")
                    .suffix(&format!(".{}", prepared.extension))
                    .tempfile_in(&self.context().root_path)
                    .map_err(fail)?;
                file.write_all(prepared.source.as_bytes()).map_err(fail)?;
                let mut script = Script {
                    prepared,
                    file: file.into_temp_path(),
                };
                let argv = vec![interpreter, script.file.to_string_lossy().into_owned()];
                let stdin = std::mem::take(&mut script.prepared.stdin);
                (argv, Some(stdin), 0, Some(script))
            }
            _ => unreachable!("only independent program actions"),
        };
        let prepared = self.prepare_command(line, &argv, request.env).await?;
        Ok(Job {
            ticket: request.ticket,
            line,
            deadline,
            prepared,
            argv,
            expect_exit,
            stdin,
            script,
        })
    }

    pub(super) fn receipt(&mut self, finished: Finished) -> Result<Completion, Box<Failure>> {
        let line = finished.line;
        self.line = line;
        let (argv, expect_exit, outcome, script) = match finished.work {
            Work::Agent(completion) => return Ok(completion),
            Work::Program {
                argv,
                expect_exit,
                outcome,
                script,
            } => (argv, expect_exit, outcome, script),
        };
        let mut outcome = outcome.map_err(|e| self.failure(line, e.message))?;
        let code = outcome.code;
        self.leftovers.append(&mut outcome.leftovers);
        let result = if code != Some(expect_exit) || outcome.timed_out {
            let message = format!(
                "The command ended with {}, expected exit {expect_exit}",
                outcome.describe_status()
            );
            let kind = if code.is_some() {
                FailureKind::Failed
            } else {
                FailureKind::Unknown
            };
            Completion::Failure(kind, message)
        } else if outcome.truncated {
            Completion::Failure(
                FailureKind::Invalid,
                "Command output exceeded the capture limit".into(),
            )
        } else if let Some(script) = script {
            match script.prepared.decode(std::mem::take(&mut outcome.stdout)) {
                Ok(output) => {
                    outcome.stdout = output.stdout;
                    Completion::Success(output.result)
                }
                Err(error) => Completion::Failure(FailureKind::Invalid, error.to_string()),
            }
        } else {
            Completion::Success(json!({
                "code":code,
                "stdout":String::from_utf8_lossy(&outcome.stdout),
                "stderr":String::from_utf8_lossy(&outcome.stderr),
            }))
        };
        self.finish_command(line, &argv, outcome)?;
        self.exit_checked = true;
        self.check_violations()?;
        Ok(result)
    }

    pub(super) fn write_file(&self, path: &str, contents: &str) -> Result<Value, Box<Failure>> {
        let fail = |_: std::io::Error| {
            self.failure(self.line, "Expected a new file under the working directory")
        };
        let mut output = super::files::open(&self.context().work(), path, true).map_err(fail)?;
        output.write_all(contents.as_bytes()).map_err(fail)?;
        Ok(Value::Null)
    }
}
