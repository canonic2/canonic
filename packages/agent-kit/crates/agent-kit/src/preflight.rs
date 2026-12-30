//! Bounded execution of the consumer's trusted read-only catalog check.
use crate::{Context, Error, Result, storage};
use std::{
    io::{Read, Seek, SeekFrom},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(30);
const STDERR_LIMIT: u64 = 8 * 1024;

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.stop();
    }
}

impl OwnedChild {
    fn stop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Validate the trusted installed catalog with the shared deadline and output bound.
///
/// # Errors
/// Returns `CatalogCheck` on spawn, timeout, output, exit or JSON validation failure.
pub fn check(context: &Context) -> Result<()> {
    let mut command = Command::new(&context.program);
    command
        .args(&context.arguments)
        .args(&context.check_arguments)
        .current_dir(&context.root);
    run(&mut command, TIMEOUT)
        .map_err(|error| Error::CatalogCheck(format!("{error}; no agent configuration changed")))
}

/// Bounded catalog inspection for applications with their own validators.
/// Both streams are capped at the package ceiling. Diagnostics are opt-in.
#[derive(Clone, Copy)]
pub struct Probe {
    pub timeout: Duration,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
}

impl Default for Probe {
    fn default() -> Self {
        Self {
            timeout: TIMEOUT,
            stdout_bytes: storage::LIMIT,
            stderr_bytes: 0,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("Invalid catalog probe configuration")]
    Configuration,
    #[error("Installed MCP catalog check could not run")]
    Spawn,
    #[error("Installed MCP catalog check timed out after {0} ms")]
    Timeout(u128),
    #[error("Installed MCP catalog check exceeded its output limit")]
    Limit,
    #[error("Cannot read the catalog check result")]
    Io,
    #[error("Installed MCP catalog check failed")]
    Exit,
    #[error("Invalid catalog JSON")]
    Json,
    #[error("Catalog rejected by the host")]
    Rejected,
}

impl From<std::io::Error> for ProbeError {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

/// Private output, including optional raw diagnostics. Never forward directly.
pub struct ProbeOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub truncated: bool,
}

impl ProbeOutput {
    #[must_use]
    pub fn status(&self) -> std::process::ExitStatus {
        self.status
    }

    #[must_use]
    pub fn stdout(&self) -> &[u8] {
        &self.stdout
    }

    /// Parse the successful result and then apply host requirements.
    ///
    /// # Errors
    /// Failed exits and malformed JSON never reach the validator.
    pub fn validate(
        &self,
        accept: impl FnOnce(&serde_json::Value) -> bool,
    ) -> std::result::Result<serde_json::Value, ProbeError> {
        if !self.status.success() {
            return Err(ProbeError::Exit);
        }
        let value = serde_json::from_slice(&self.stdout).map_err(|_| ProbeError::Json)?;
        if !accept(&value) {
            return Err(ProbeError::Rejected);
        }
        Ok(value)
    }
}

impl Probe {
    /// Execute a host-selected read-only check. Supply an absolute executable
    /// and cwd, literal arguments and a reviewed environment. Use a trusted
    /// command that does not spawn detached children.
    ///
    /// # Errors
    /// Invalid bounds, spawn failure, timeout, overflow and I/O errors are
    /// terminal. Inspect status or use validate before accepting stdout.
    pub fn execute(&self, command: &mut Command) -> std::result::Result<ProbeOutput, ProbeError> {
        if !std::path::Path::new(command.get_program()).is_absolute()
            || !command
                .get_current_dir()
                .is_some_and(std::path::Path::is_absolute)
        {
            return Err(ProbeError::Configuration);
        }
        self.capture(command)
    }

    fn capture(&self, command: &mut Command) -> std::result::Result<ProbeOutput, ProbeError> {
        if self.timeout.is_zero()
            || self.timeout > TIMEOUT
            || !(1..=storage::LIMIT).contains(&self.stdout_bytes)
            || self.stderr_bytes > self.stdout_bytes
        {
            return Err(ProbeError::Configuration);
        }
        // Private files avoid reader threads blocked by inherited child pipes.
        let mut stdout = tempfile::tempfile()?;
        let mut stderr = tempfile::tempfile()?;
        let deadline = Instant::now() + self.timeout;
        let mut child = OwnedChild(
            command
                .stdin(Stdio::null())
                .stdout(stdout.try_clone()?)
                .stderr(stderr.try_clone()?)
                .spawn()
                .map_err(|_| ProbeError::Spawn)?,
        );
        let status = loop {
            if stdout.metadata()?.len() > self.stdout_bytes
                || stderr.metadata()?.len() > storage::LIMIT
            {
                return Err(ProbeError::Limit);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ProbeError::Timeout(self.timeout.as_millis()));
            }
            if let Some(status) = child.0.try_wait()? {
                break status;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        };
        stdout.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        stdout.take(self.stdout_bytes + 1).read_to_end(&mut bytes)?;
        let error_size = stderr.metadata()?.len();
        if bytes.len() as u64 > self.stdout_bytes || error_size > storage::LIMIT {
            return Err(ProbeError::Limit);
        }
        let mut diagnostics = Vec::new();
        stderr.seek(SeekFrom::Start(0))?;
        stderr
            .take(self.stderr_bytes)
            .read_to_end(&mut diagnostics)?;
        Ok(ProbeOutput {
            status,
            stdout: bytes,
            stderr: diagnostics,
            truncated: error_size > self.stderr_bytes,
        })
    }
}

fn run(command: &mut Command, timeout: Duration) -> std::result::Result<(), String> {
    let result = Probe {
        timeout,
        stderr_bytes: STDERR_LIMIT,
        ..Probe::default()
    }
    .capture(command)
    .map_err(|e| e.to_string())?;
    if !result.status.success() {
        let detail = String::from_utf8_lossy(&result.stderr);
        let detail = detail.trim();
        if !detail.is_empty() {
            return Err(format!(
                "Installed MCP catalog check failed ({}): {detail}",
                result.status
            ));
        }
    }
    result
        .validate(|_| true)
        .map(|_| ())
        .map_err(|_| "Installed MCP catalog check failed or returned invalid JSON".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_deadline_kills_and_reaps_the_owned_child() {
        const CHILD: &str = "CANONIC_AGENT_KIT_PROBE_FIXTURE";
        if std::env::var_os(CHILD).is_some() {
            loop {
                std::thread::park();
            }
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "preflight::tests::catalog_deadline_kills_and_reaps_the_owned_child",
                "--nocapture",
            ])
            .env(CHILD, "1");
        let error = run(&mut command, Duration::from_millis(100)).unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        let mut child = OwnedChild(command.spawn().unwrap());
        child.stop();
        assert!(child.0.try_wait().unwrap().is_some());
    }

    #[test]
    fn catalog_stdout_limit_refuses_excessive_output() {
        const CHILD: &str = "CANONIC_AGENT_KIT_OUTPUT_FIXTURE";
        if std::env::var_os(CHILD).is_some() {
            use std::io::Write;
            std::io::stdout()
                .lock()
                .write_all(&vec![b'x'; usize::try_from(storage::LIMIT).unwrap() + 1])
                .unwrap();
            return;
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "preflight::tests::catalog_stdout_limit_refuses_excessive_output",
                "--nocapture",
            ])
            .env(CHILD, "1");
        let error = run(&mut command, TIMEOUT).unwrap_err();
        assert!(error.contains("output limit"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn catalog_accepts_json_and_refuses_invalid_output_and_exit_failure() {
        let mut valid = Command::new("/usr/bin/printf");
        valid.arg("{}");
        run(&mut valid, TIMEOUT).unwrap();
        let mut invalid = Command::new("/usr/bin/printf");
        invalid.arg("invalid JSON");
        assert!(run(&mut invalid, TIMEOUT).is_err());
        let mut failure = Command::new("/usr/bin/false");
        assert!(run(&mut failure, TIMEOUT).is_err());
        let mut failing_with_stderr = Command::new("/bin/sh");
        failing_with_stderr.args(["-c", "printf 'bad catalog: missing skill\\n' >&2; exit 1"]);
        let error = run(&mut failing_with_stderr, TIMEOUT).unwrap_err();
        assert!(error.contains("bad catalog: missing skill"), "{error}");
        assert!(error.contains("exit status: 1"), "{error}");
    }
}
