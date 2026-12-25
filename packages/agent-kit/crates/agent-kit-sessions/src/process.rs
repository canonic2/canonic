//! A native child's private pipes and bounded, application-framed exchanges.
#[cfg(all(test, unix))]
mod tests;
use crate::Error;
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    task::JoinSet,
    time::{Instant, timeout_at},
};

/// Per-exchange bounds, including delimiters and any trailing output.
#[derive(Clone, Copy)]
pub struct Limits {
    pub record_bytes: u64,
    pub output_bytes: u64,
    /// Use `None` when the host manages execution time or parks for human input.
    pub timeout: Option<Duration>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            record_bytes: 4 * 1024 * 1024,
            output_bytes: 16 * 1024 * 1024,
            timeout: Some(Duration::from_secs(540)),
        }
    }
}

/// Whether to signal EOF after the initial write or keep the pipes open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Once,
    Interactive,
}

/// One application-owned CLI. Drop to cancel. No implicit pooling or routing.
pub struct NativeProcess {
    child: Child,
    stdout: BufReader<ChildStdout>,
    pub(crate) prompt: Option<tempfile::NamedTempFile>,
    pub(crate) directory: Option<tempfile::TempDir>,
}

impl Drop for NativeProcess {
    fn drop(&mut self) {
        // Tokio clears the ID when a wait reaps the leader. Never signal a recycled ID.
        #[cfg(unix)]
        if let Some(pid) = self.child.id().and_then(|id| i32::try_from(id).ok()) {
            use nix::{
                sys::signal::{Signal, killpg},
                unistd::Pid,
            };
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
        let _ = self.child.start_kill();
    }
}

impl NativeProcess {
    /// Capture a single private reply, including a nonzero exit code. Use
    /// this for CLIs with meaningful exit states or non-JSON output.
    /// The whole reply must fit the exchange output budget.
    ///
    /// # Errors
    /// Refuses invalid limits, overflow, timeout and failed pipe operations.
    pub async fn capture(
        self,
        input: Vec<u8>,
        limits: Limits,
    ) -> Result<(std::process::ExitStatus, Vec<u8>), Error> {
        let mut exchange = self.exchange(input, InputMode::Once, limits)?;
        let mut process = exchange.process.take().ok_or(Error::Process)?;
        bounded(exchange.deadline, async {
            let mut output = Vec::new();
            (&mut process.stdout)
                .take(exchange.remaining + 1)
                .read_to_end(&mut output)
                .await
                .map_err(|_| Error::Process)?;
            if output.len() as u64 > exchange.remaining {
                return Err(Error::Limit);
            }
            exchange.flush(&mut process).await?;
            let status = process.child.wait().await.map_err(|_| Error::Process)?;
            Ok((status, output))
        })
        .await
    }

    /// Start a trusted, fully configured command. Set its environment explicitly
    /// with `env_clear` and `envs`. The process owns stdin/stdout and ignores stderr.
    ///
    /// # Errors
    /// Requires an absolute program and working directory and successful spawn.
    pub fn spawn(mut command: Command) -> Result<Self, Error> {
        let cmd = command.as_std();
        if !std::path::Path::new(cmd.get_program()).is_absolute()
            || !cmd
                .get_current_dir()
                .is_some_and(std::path::Path::is_absolute)
        {
            return Err(Error::Configuration);
        }
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Process)?;
        let stdout = BufReader::new(child.stdout.take().ok_or(Error::Process)?);
        Ok(Self {
            child,
            stdout,
            prompt: None,
            directory: None,
        })
    }

    /// Check for an exited child before attempting to reuse it.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Write exactly these bytes concurrently with reading. Supply any framing.
    ///
    /// # Errors
    /// Rejects invalid bounds or missing stdin. A failure discards the child.
    pub fn exchange(
        mut self,
        input: Vec<u8>,
        mode: InputMode,
        limits: Limits,
    ) -> Result<Exchange, Error> {
        if limits.record_bytes == 0 || !(1..u64::MAX).contains(&limits.output_bytes) {
            return Err(Error::Configuration);
        }
        let deadline = limits
            .timeout
            .map(|duration| {
                Instant::now()
                    .checked_add(duration)
                    .ok_or(Error::Configuration)
            })
            .transpose()?;
        let mut stdin = self.child.stdin.take().ok_or(Error::Process)?;
        let mut writer = JoinSet::new();
        writer.spawn(async move {
            stdin.write_all(&input).await.map_err(|_| Error::Process)?;
            Ok((mode == InputMode::Interactive).then_some(stdin))
        });
        Ok(Exchange {
            process: Some(self),
            writer,
            remaining: limits.output_bytes,
            record_bytes: limits.record_bytes,
            deadline,
        })
    }
}

/// Exclusive use of a child until a caller-validated protocol boundary.
/// Dropping an unfinished exchange cancels it.
pub struct Exchange {
    process: Option<NativeProcess>,
    writer: JoinSet<Result<Option<ChildStdin>, Error>>,
    remaining: u64,
    record_bytes: u64,
    deadline: Option<Instant>,
}

async fn bounded<T>(
    deadline: Option<Instant>,
    operation: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    if let Some(at) = deadline {
        if at <= Instant::now() {
            return Err(Error::Timeout);
        }
        timeout_at(at, operation)
            .await
            .map_err(|_| Error::Timeout)?
    } else {
        operation.await
    }
}

impl Exchange {
    /// Read one complete, unfiltered JSON record, including control and child events.
    /// The record can contain private data. Only forward explicitly admitted fields.
    ///
    /// # Errors
    /// EOF, malformed data, expired deadlines and oversized records end the exchange.
    pub async fn next_record(&mut self) -> Result<Value, Error> {
        // A cancelled read can consume a partial line. Never reuse that process.
        let mut process = self.process.take().ok_or(Error::Process)?;
        let limit = self.remaining.min(self.record_bytes);
        let mut line = Vec::new();
        let len = bounded(self.deadline, async {
            (&mut process.stdout)
                .take(limit + 1)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|_| Error::Process)
        })
        .await? as u64;
        if len > limit {
            return Err(Error::Limit);
        }
        self.remaining -= len;
        let record = serde_json::from_slice(&line).map_err(|_| Error::Response)?;
        self.process = Some(process);
        Ok(record)
    }

    async fn flush(&mut self, process: &mut NativeProcess) -> Result<(), Error> {
        if let Some(result) = self.writer.join_next().await {
            process.child.stdin = result.map_err(|_| Error::Process)??;
        }
        Ok(())
    }

    /// Write an additional frame on interactive stdin, in order.
    ///
    /// # Errors
    /// Failure, cancellation or timeout discards the process, preventing a retry
    /// after a potentially partial write.
    pub async fn send(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let mut process = self.process.take().ok_or(Error::Process)?;
        bounded(self.deadline, async {
            self.flush(&mut process).await?;
            process
                .child
                .stdin
                .as_mut()
                .ok_or(Error::Process)?
                .write_all(bytes)
                .await
                .map_err(|_| Error::Process)
        })
        .await?;
        self.process = Some(process);
        Ok(())
    }

    /// After validating the terminal record, recover an interactive child or
    /// drain a one-shot child and check its exit status.
    ///
    /// # Errors
    /// A failed write, timeout, cleanup failure, overflow or failed exit is terminal.
    pub async fn finish(mut self) -> Result<Option<NativeProcess>, Error> {
        let mut process = self.process.take().ok_or(Error::Process)?;
        bounded(self.deadline, async {
            self.flush(&mut process).await?;
            if let Some(prompt) = process.prompt.take() {
                prompt.close().map_err(|_| Error::Process)?;
            }
            if process.child.stdin.is_some() {
                return Ok(Some(process));
            }
            let tail = tokio::io::copy(
                &mut (&mut process.stdout).take(self.remaining + 1),
                &mut tokio::io::sink(),
            )
            .await
            .map_err(|_| Error::Process)?;
            if tail > self.remaining {
                return Err(Error::Limit);
            }
            if !process
                .child
                .wait()
                .await
                .map_err(|_| Error::Process)?
                .success()
            {
                return Err(Error::Response);
            }
            Ok(None)
        })
        .await
    }
}
