//! Run commands and scripts through a host-approved Driver Kit launch.
//! The host chooses the executable, environment, working directory and isolation.

use canonic_driver_kit_program::{command, error, isolation::Prepared};
use canonic_workflow_kit_engine::{Action, Completion, FailureKind, Source};
use canonic_workflow_kit_scripts as script;
use serde_json::json;
use std::{collections::BTreeMap, io::Write, path::Path};
use tokio::{sync::watch, time::Instant};

struct Script {
    prepared: script::Prepared,
    _file: tempfile::TempPath,
}

/// Literal argv for review and the private script and input held until completion.
pub struct Program {
    argv: Vec<String>,
    expect_exit: i32,
    stdin: Option<Vec<u8>>,
    script: Option<Script>,
}

/// Collect logs and violations before accepting the workflow result.
pub struct Report {
    pub argv: Vec<String>,
    pub outcome: command::Outcome,
    pub completion: Completion,
}

impl Program {
    /// Prepare a command or script inside a private, host-owned directory.
    /// Supply the snapshot of any external sources checked during admission.
    ///
    /// # Errors
    /// Rejects unrelated actions, missing sources and script preparation failures.
    pub fn prepare(
        action: Action,
        root: &Path,
        sources: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        match action {
            Action::Run {
                argv,
                stdin,
                expect_exit,
            } => Ok(Self {
                argv,
                expect_exit,
                stdin: stdin.map(String::into_bytes),
                script: None,
            }),
            Action::Script {
                language,
                source,
                interpreter,
                input,
            } => {
                let source = match &source {
                    Source::Inline(text) => text,
                    Source::File(path) => sources.get(path).ok_or("Script unavailable")?,
                };
                let mut prepared =
                    script::Prepared::new(language, source, &input, uuid::Uuid::new_v4().as_u128())
                        .map_err(|e| e.to_string())?;
                let fail = |_: std::io::Error| "Cannot prepare the script in the run root";
                let mut file = tempfile::Builder::new()
                    .prefix("workflow-")
                    .suffix(&format!(".{}", prepared.extension))
                    .tempfile_in(root)
                    .map_err(fail)?;
                file.write_all(prepared.source.as_bytes()).map_err(fail)?;
                let file = file.into_temp_path();
                let path = file.to_str().ok_or("Expected a UTF-8 script path")?;
                Ok(Self {
                    argv: vec![interpreter, path.to_owned()],
                    stdin: Some(std::mem::take(&mut prepared.stdin)),
                    script: Some(Script {
                        prepared,
                        _file: file,
                    }),
                    expect_exit: 0,
                })
            }
            _ => Err("Expected a command or script".into()),
        }
    }

    #[must_use]
    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    /// Execute the launch prepared for this argv. Cancellation stops the process
    /// group and collects its last output before returning.
    ///
    /// # Errors
    /// Reports Driver Kit launch errors or cancellation before launch.
    pub async fn execute(
        mut self,
        mut launch: Prepared,
        deadline: Instant,
        mut cancelled: watch::Receiver<bool>,
    ) -> error::Result<Report> {
        let timeout = deadline.saturating_duration_since(Instant::now());
        if *cancelled.borrow() {
            launch.settle().await;
            return Err(error::Error::new(
                "CANCELLED",
                "Command cancelled before launch",
            ));
        }
        let mut outcome = if timeout.is_zero() {
            launch.settle().await;
            command::Outcome {
                timed_out: true,
                ..command::Outcome::default()
            }
        } else {
            command::run_until_cancelled(launch, self.stdin.take(), timeout, async {
                let _ = cancelled.changed().await;
            })
            .await?
        };
        let completion = self.decode(&mut outcome);
        Ok(Report {
            argv: self.argv,
            outcome,
            completion,
        })
    }

    fn decode(&self, outcome: &mut command::Outcome) -> Completion {
        if outcome.timed_out {
            return Completion::Failure(FailureKind::TimedOut, "Command timed out".into());
        }
        if outcome.code != Some(self.expect_exit) {
            let kind = if outcome.code.is_some() {
                FailureKind::Failed
            } else {
                FailureKind::Unknown
            };
            return Completion::Failure(
                kind,
                format!(
                    "The command ended with {}, expected exit {}",
                    outcome.describe_status(),
                    self.expect_exit
                ),
            );
        }
        if outcome.truncated {
            return Completion::Failure(
                FailureKind::Invalid,
                "Command output exceeded the capture limit".into(),
            );
        }
        if let Some(script) = &self.script {
            return match script.prepared.decode(std::mem::take(&mut outcome.stdout)) {
                Ok(output) => {
                    outcome.stdout = output.stdout;
                    Completion::Success(output.result)
                }
                Err(error) => Completion::Failure(FailureKind::Invalid, error.to_string()),
            };
        }
        Completion::Success(json!({
            "code":outcome.code,
            "stdout":String::from_utf8_lossy(&outcome.stdout),
            "stderr":String::from_utf8_lossy(&outcome.stderr),
        }))
    }
}
