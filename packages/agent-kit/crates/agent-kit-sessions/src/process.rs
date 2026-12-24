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

/// Private single-use output. Keep both streams out of logs and errors.
pub struct Captured {
    pub status: std::process::ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
    /// A failed launcher can close its input early. Neither value
    /// establishes whether the provider accepted a prompt.
    pub input_written: bool,
}

async fn drain(
    mut input: tokio::process::ChildStderr,
    limit: usize,
) -> Result<(Vec<u8>, bool), Error> {
    let mut bytes = std::collections::VecDeque::<u8>::new();
    let mut truncated = false;
    let mut chunk = vec![0; 8192];
    loop {
        let n = input.read(&mut chunk).await.map_err(|_| Error::Process)?;
        if n == 0 {
            return Ok((bytes.into(), truncated));
        }
        let discard = (bytes.len() + n).saturating_sub(limit);
        truncated |= discard > 0;
        bytes.drain(..discard.min(bytes.len()));
        bytes.extend(&chunk[n.saturating_sub(limit)..n]);
    }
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
        let result = self.collect(input, limits, 0).await?;
        Ok((result.status, result.stdout))
    }

    /// Start one trusted command and drain both output streams concurrently.
    /// Retain only the last `stderr_bytes` diagnostic bytes, independent of
    /// the stdout budget. Check `input_written` even on a normal exit.
    /// The caller owns all launch settings and classification of outcomes.
    ///
    /// # Errors
    /// Rejects a zero tail budget, invalid commands and limits, timeout,
    /// failed reads and excessive stdout. An early input closure returns
    /// the actual exit and output with `input_written` false.
    pub async fn capture_with_tail(
        command: Command,
        input: Vec<u8>,
        limits: Limits,
        stderr_bytes: usize,
    ) -> Result<Captured, Error> {
        if stderr_bytes == 0 {
            return Err(Error::Configuration);
        }
        Self::launch(command, Stdio::piped())?
            .collect(input, limits, stderr_bytes)
            .await
    }

    async fn collect(
        self,
        input: Vec<u8>,
        limits: Limits,
        stderr_bytes: usize,
    ) -> Result<Captured, Error> {
        let mut exchange = self.exchange(input, InputMode::Once, limits)?;
        let mut process = exchange.process.take().ok_or(Error::Process)?;
        bounded(exchange.deadline, async {
            let mut diagnostics = JoinSet::new();
            if stderr_bytes > 0 {
                let pipe = process.child.stderr.take().ok_or(Error::Process)?;
                diagnostics.spawn(drain(pipe, stderr_bytes));
            }
            let mut output = Vec::new();
            (&mut process.stdout)
                .take(exchange.remaining + 1)
                .read_to_end(&mut output)
                .await
                .map_err(|_| Error::Process)?;
            if output.len() as u64 > exchange.remaining {
                return Err(Error::Limit);
            }
            let written = exchange.flush(&mut process).await;
            let input_written = written.is_ok();
            if stderr_bytes == 0 {
                written?;
            }
            let (stderr, truncated) = match diagnostics.join_next().await {
                Some(result) => result.map_err(|_| Error::Process)??,
                None => (Vec::new(), false),
            };
            let status = process.child.wait().await.map_err(|_| Error::Process)?;
            Ok(Captured {
                status,
                stdout: output,
                stderr,
                truncated,
                input_written,
            })
        })
        .await
    }

    /// Start a trusted, fully configured command. Set its environment explicitly
    /// with `env_clear` and `envs`. The process owns stdin/stdout and ignores stderr.
    ///
    /// # Errors
    /// Requires an absolute program and working directory and successful spawn.
    pub fn spawn(command: Command) -> Result<Self, Error> {
        Self::launch(command, Stdio::null())
    }

    /// Route raw child diagnostics to an already open, private file.
    /// The application owns access, size limits and retention. The output
    /// may contain private messages or credentials. It never enters the
    /// protocol stream or library errors.
    ///
    /// # Errors
    /// As for [`Self::spawn`], including failure to attach the file.
    pub fn spawn_with_stderr(command: Command, file: std::fs::File) -> Result<Self, Error> {
        Self::launch(command, file.into())
    }

    fn launch(mut command: Command, stderr: Stdio) -> Result<Self, Error> {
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
            .stderr(stderr)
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
            partial: Vec::new(),
            remaining: limits.output_bytes,
            record_bytes: limits.record_bytes,
            timeout: limits.timeout,
            deadline,
        })
    }
}

/// A native event takes precedence if both futures are ready. A caller
/// waiting across events can pass a mutable reference to a pinned future.
pub enum Wait<T, E = Value> {
    Agent(E),
    Input(T),
}

/// Exclusive use of a child until a caller-validated protocol boundary.
/// Dropping an unfinished exchange cancels it.
pub struct Exchange {
    process: Option<NativeProcess>,
    writer: JoinSet<Result<Option<ChildStdin>, Error>>,
    partial: Vec<u8>,
    remaining: u64,
    record_bytes: u64,
    timeout: Option<Duration>,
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
    /// Start another interval of the originally selected duration after
    /// validating protocol progress. Leaves partial records and cumulative
    /// byte limits intact. An unbounded exchange stays unbounded.
    ///
    /// # Errors
    /// A retired exchange, expired deadline or clock overflow is terminal.
    pub fn renew_timeout(&mut self) -> Result<(), Error> {
        let process = self.process.take().ok_or(Error::Process)?;
        let now = Instant::now();
        if self.deadline.is_some_and(|deadline| deadline <= now) {
            return Err(Error::Timeout);
        }
        self.deadline = self
            .timeout
            .map(|duration| now.checked_add(duration).ok_or(Error::Configuration))
            .transpose()?;
        self.process = Some(process);
        Ok(())
    }

    /// Read one complete, unfiltered JSON record, including control and child events.
    /// The record can contain private data. Only forward explicitly admitted fields.
    ///
    /// # Errors
    /// EOF, malformed data, expired deadlines and oversized records end the exchange.
    pub async fn next_record(&mut self) -> Result<Value, Error> {
        self.next_record_or_eof().await?.ok_or(Error::Response)
    }

    /// Read one private record, returning `None` only for EOF with no
    /// remaining bytes. EOF retires the child and says nothing about exit
    /// status, delivery of earlier writes or permission to replay them.
    ///
    /// # Errors
    /// Malformed or oversized data, timeout and I/O errors retire the child.
    pub async fn next_record_or_eof(&mut self) -> Result<Option<Value>, Error> {
        // A cancelled read can consume a partial line. Never reuse that process.
        let mut process = self.process.take().ok_or(Error::Process)?;
        let record = bounded(self.deadline, self.read_optional(&mut process)).await?;
        if record.is_some() {
            self.process = Some(process);
        }
        Ok(record)
    }

    /// Poll for one provider record within a shorter observation window.
    /// A quiet interval preserves partial data and returns none. The
    /// execution deadline and byte budget continue to apply.
    ///
    /// # Errors
    /// An expired exchange, malformed record, EOF or I/O error retires the
    /// child. Canceling the whole future also retires it.
    pub async fn next_record_within(&mut self, window: Duration) -> Result<Option<Value>, Error> {
        let until = Instant::now()
            .checked_add(window)
            .ok_or(Error::Configuration)?;
        if self.deadline.is_some_and(|end| end <= until) {
            return self.next_record().await.map(Some);
        }
        let mut process = self.process.take().ok_or(Error::Process)?;
        let record = timeout_at(until, self.read(&mut process))
            .await
            .ok()
            .transpose()?;
        self.process = Some(process);
        Ok(record)
    }

    /// Wait on a live human question and continue listening to the child.
    /// The caller must check the request is still live before each wait and
    /// authorize the exact answer separately. Only the time spent waiting is
    /// excluded from the execution budget. Output limits stay in force.
    /// If input arrives partway through a record, resume that same record
    /// on the next read. Dropping the whole wait cancels the exchange.
    ///
    /// # Errors
    /// Refuses one-shot pipes, an expired budget and child I/O or framing errors.
    pub async fn wait_for_input<T>(
        &mut self,
        input: impl Future<Output = T>,
    ) -> Result<Wait<T>, Error> {
        use std::{future::poll_fn, pin::pin, task::Poll};

        let mut process = self.process.take().ok_or(Error::Process)?;
        bounded(self.deadline, self.flush(&mut process)).await?;
        if process.child.stdin.is_none() {
            return Err(Error::Configuration);
        }
        let started = Instant::now();
        let budget = self
            .deadline
            .map(|at| at.saturating_duration_since(started));
        if budget == Some(Duration::ZERO) {
            return Err(Error::Timeout);
        }
        let result = {
            let mut read = pin!(self.read(&mut process));
            let mut input = pin!(input);
            poll_fn(|cx| {
                if let Poll::Ready(record) = read.as_mut().poll(cx) {
                    return Poll::Ready(record.map(Wait::Agent));
                }
                input.as_mut().poll(cx).map(|value| Ok(Wait::Input(value)))
            })
            .await?
        };
        self.deadline = budget
            .map(|time| Instant::now().checked_add(time).ok_or(Error::Configuration))
            .transpose()?;
        self.process = Some(process);
        Ok(result)
    }

    async fn read(&mut self, process: &mut NativeProcess) -> Result<Value, Error> {
        self.read_optional(process).await?.ok_or(Error::Response)
    }

    async fn read_optional(&mut self, process: &mut NativeProcess) -> Result<Option<Value>, Error> {
        let limit = self.remaining.min(self.record_bytes);
        // read_until appends every consumed byte to the supplied buffer
        // even if its future is dropped after a partial read.
        (&mut process.stdout)
            .take(limit + 1 - self.partial.len() as u64)
            .read_until(b'\n', &mut self.partial)
            .await
            .map_err(|_| Error::Process)?;
        let len = self.partial.len() as u64;
        if len == 0 {
            return Ok(None);
        }
        if len > limit {
            return Err(Error::Limit);
        }
        self.remaining -= len;
        let record = serde_json::from_slice(&self.partial).map_err(|_| Error::Response)?;
        self.partial.clear();
        Ok(Some(record))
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
        if !self.partial.is_empty() {
            return Err(Error::Response);
        }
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
