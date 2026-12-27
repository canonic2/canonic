//! `command` targets: one process over pipes, run to completion. The result
//! carries exit status, stdout, stderr, guard violations and processes left
//! behind; goals add the file-tree diff.

use super::{Exit, Shared, transcript::Source};
use crate::error::{Error, Result};
use crate::isolation::{Prepared, group::Group};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A running command.
pub(crate) struct Process {
    stdin: tokio::sync::Mutex<Option<tokio::process::ChildStdin>>,
    group: Arc<crate::isolation::group::Group>,
    done: tokio::sync::watch::Receiver<bool>,
    shared: Arc<Shared>,
}

impl Process {
    /// Starts the prepared command. `stdin` is written and closed when given;
    /// otherwise stdin stays open for `type` actions.
    pub(crate) async fn spawn(
        prepared: Prepared,
        stdin: Option<Vec<u8>>,
        shared: Arc<Shared>,
    ) -> Result<Self> {
        let (mut child, group, started) = spawn_piped(&prepared)?;
        // Output is read before any input is written, and the input is
        // written from its own task: a program that echoes while it reads
        // (`cat`, `jq`) stops reading once its unread stdout pipe fills, so
        // writing first, or waiting for the write here, deadlocks outside
        // every timeout. The writer ends when the program exits or is killed.
        let readers = [
            child
                .stdout
                .take()
                .map(|pipe| tokio::spawn(pump(pipe, Source::Stdout, shared.clone()))),
            child
                .stderr
                .take()
                .map(|pipe| tokio::spawn(pump(pipe, Source::Stderr, shared.clone()))),
        ];
        let mut input = child.stdin.take();
        if let Some(bytes) = stdin
            && let Some(mut pipe) = input.take()
        {
            tokio::spawn(async move {
                // Ignore a closed pipe: the program may exit without reading.
                // Dropping the pipe afterwards closes the program's stdin.
                let _ = pipe.write_all(&bytes).await;
            });
        }
        let (done_tx, done) = tokio::sync::watch::channel(false);
        monitor(
            child,
            readers,
            group.clone(),
            prepared,
            shared.clone(),
            started,
            done_tx,
        );
        Ok(Self {
            stdin: tokio::sync::Mutex::new(input),
            group,
            done,
            shared,
        })
    }

    pub(crate) async fn write(&self, bytes: &[u8]) -> Result<serde_json::Value> {
        let mut stdin = self.stdin.lock().await;
        let pipe = stdin
            .as_mut()
            .ok_or_else(|| Error::new("STDIN_CLOSED", "The program's stdin is closed"))?;
        pipe.write_all(bytes).await.map_err(|error| {
            Error::new("STDIN_CLOSED", format!("Cannot write to stdin: {error}"))
        })?;
        let _ = pipe.flush().await;
        Ok(serde_json::json!({"written":bytes.len()}))
    }

    pub(crate) async fn close_stdin(&self) -> Result<serde_json::Value> {
        self.stdin.lock().await.take();
        Ok(serde_json::json!({"stdin":"closed"}))
    }

    pub(crate) fn signal(&self, signal: i32) -> Result<serde_json::Value> {
        #[cfg(unix)]
        {
            if !self.group.signal(signal) {
                return Err(Error::new(
                    "PROGRAM_EXITED",
                    "The program is no longer running",
                ));
            }
            Ok(serde_json::json!({"signal":signal}))
        }
        #[cfg(windows)]
        {
            let _ = signal;
            self.shared.mark_killed();
            self.group.kill();
            Ok(serde_json::json!({"signal":"terminated"}))
        }
    }

    /// Waits for the process to finish.
    pub(crate) async fn finished(&self) {
        let mut done = self.done.clone();
        let _ = done.wait_for(|done| *done).await;
    }

    /// Stops the process group if it still runs and waits for settlement.
    pub(crate) async fn stop(&self) {
        if !*self.done.borrow() {
            self.stdin.lock().await.take();
            self.shared.mark_killed();
            self.group.kill();
            let _ = tokio::time::timeout(Duration::from_secs(10), self.finished()).await;
        }
    }
}

/// Starts `prepared` with piped stdio in its own process group or job
/// object, and returns when it started.
pub(super) fn spawn_piped(
    prepared: &Prepared,
) -> Result<(tokio::process::Child, Arc<Group>, Instant)> {
    let mut command = tokio::process::Command::new(&prepared.argv[0]);
    command
        .args(&prepared.argv[1..])
        .env_clear()
        .envs(&prepared.env)
        .current_dir(&prepared.cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let started = Instant::now();
    let child = command.spawn().map_err(|error| {
        Error::new(
            "PROGRAM_START",
            format!("Cannot start {}: {error}", prepared.argv[0]),
        )
        .details(serde_json::json!({"argv":prepared.argv}))
    })?;
    let group = Arc::new(Group::of(child.id().unwrap_or(0))?);
    Ok((child, group, started))
}

/// Waits for `child` to exit, lets its output `readers` drain, stops the
/// processes it left behind, settles guard findings and records the exit,
/// then sends `done`.
pub(super) fn monitor(
    mut child: tokio::process::Child,
    readers: [Option<tokio::task::JoinHandle<()>>; 2],
    group: Arc<Group>,
    mut prepared: Prepared,
    shared: Arc<Shared>,
    started: Instant,
    done: tokio::sync::watch::Sender<bool>,
) {
    tokio::spawn(async move {
        let status = child.wait().await;
        // Leftovers are found and stopped before the output drains: one that
        // inherited stdout or stderr keeps the pipes open, so draining first
        // would wait out the drain deadline on every such run.
        let leftovers = group.leftovers();
        if !leftovers.is_empty() {
            group.kill();
        }
        // Output a program wrote before exiting arrives before its exit. Both
        // readers share one deadline; a reader still blocked after it (a
        // process that left the group holds a pipe) is aborted so no output
        // is appended after the exit is recorded.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        for mut reader in readers.into_iter().flatten() {
            if tokio::time::timeout_at(deadline, &mut reader)
                .await
                .is_err()
            {
                reader.abort();
            }
        }
        prepared.settle().await;
        let killed = shared.lock().exit.as_ref().is_some_and(|e| e.killed);
        let (code, signal) = status_parts(status.ok());
        shared.exited(Exit {
            code,
            signal,
            killed,
            violations: prepared.findings.snapshot(),
            leftovers,
            duration_ms: started.elapsed().as_millis() as u64,
        });
        let _ = done.send(true);
    });
}

pub(super) async fn pump(
    mut pipe: impl tokio::io::AsyncRead + Unpin,
    source: Source,
    shared: Arc<Shared>,
) {
    let mut buffer = vec![0u8; 16 * 1024];
    loop {
        match pipe.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => shared.output(source, &buffer[..read]),
        }
    }
}

fn status_parts(status: Option<std::process::ExitStatus>) -> (Option<i32>, Option<i32>) {
    let Some(status) = status else {
        return (None, None);
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        (status.code(), status.signal())
    }
    #[cfg(not(unix))]
    {
        (status.code(), None)
    }
}

/// The outcome of a command run to completion.
#[derive(Clone, Debug, Default)]
pub(crate) struct Outcome {
    pub(crate) code: Option<i32>,
    pub(crate) signal: Option<i32>,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
    pub(crate) violations: Vec<crate::isolation::Violation>,
    pub(crate) leftovers: Vec<crate::isolation::group::Leftover>,
    pub(crate) timed_out: bool,
    pub(crate) truncated: bool,
    pub(crate) pipe_overflow: [Vec<u8>; 2],
}

impl Outcome {
    pub(crate) fn describe_status(&self) -> String {
        if self.timed_out {
            return "a timeout".into();
        }
        Exit {
            code: self.code,
            signal: self.signal,
            ..Exit::default()
        }
        .describe_status()
    }
}

/// The monitor owns the child. Cancelling its caller must still terminate
/// the group so it cannot keep writing after its run has been discarded.
struct Running(Process);

impl Drop for Running {
    fn drop(&mut self) {
        if !*self.0.done.borrow() {
            self.0.shared.mark_killed();
            self.0.group.kill();
        }
    }
}

/// Runs a prepared command to completion within `timeout`.
pub(crate) async fn run_once(
    prepared: Prepared,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<Outcome> {
    run_until_cancelled(prepared, stdin, timeout, std::future::pending()).await
}

/// Stop the group on cancellation and collect the monitor's final evidence,
/// just as on timeout. Dropping this future still stops the group.
pub(crate) async fn run_until_cancelled(
    prepared: Prepared,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    cancelled: impl Future<Output = ()>,
) -> Result<Outcome> {
    let shared = Shared::new();
    let guard =
        Running(Process::spawn(prepared, Some(stdin.unwrap_or_default()), shared.clone()).await?);
    let process = &guard.0;
    let timed_out = tokio::select! {
        () = process.finished() => false,
        () = tokio::time::sleep(timeout) => {
            process.stop().await;
            true
        }
        () = cancelled => {
            process.stop().await;
            false
        }
    };
    let state = shared.lock();
    let exit = state.exit.clone().unwrap_or_default();
    Ok(Outcome {
        code: exit.code,
        signal: exit.signal,
        stdout: state.transcript.stdout.clone(),
        stderr: state.transcript.stderr.clone(),
        violations: exit.violations,
        leftovers: exit.leftovers,
        timed_out,
        truncated: state.transcript.truncated,
        pipe_overflow: state.transcript.pipe_overflow.clone(),
    })
}

/// Runs one fixture setup command in `root`'s working directory, isolated
/// like the goals that will use the fixture.
pub(crate) async fn run_setup(
    project: &super::config::CliProject,
    root: &crate::isolation::RunRoot,
    command: &super::config::SetupCommand,
    extra: &std::collections::BTreeMap<String, String>,
    binaries: &super::binary::Binaries,
) -> Result<Outcome> {
    let mut argv = command.command.clone();
    argv[0] = binaries
        .setup(project, &argv[0])
        .await?
        .path
        .to_string_lossy()
        .into_owned();
    let prepared = crate::isolation::prepare(crate::isolation::Request {
        argv,
        root,
        spec: &project.config.environment,
        profile: crate::isolation::Profile::Command,
        extra,
        writable: project.writable(),
        ports: Vec::new(),
        binary_dirs: Vec::new(),
        cwd: root.work(),
    })
    .await?;
    run_once(prepared, None, Duration::from_millis(command.timeout_ms)).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn prepared(argv: &[&str], cwd: &std::path::Path) -> Prepared {
        Prepared {
            argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
            env: [("PATH".to_owned(), "/usr/bin:/bin".to_owned())].into(),
            cwd: cwd.to_path_buf(),
            applied: crate::isolation::Applied {
                tier: "environment",
                write_guard: "off",
                violation_reporting: false,
                network: "unrestricted",
                reason: None,
            },
            findings: crate::isolation::Findings::default(),
            monitor: None,
            proxy: None,
            container: None,
        }
    }

    /// A program that writes output while reading input stops reading once
    /// its unread stdout pipe fills; stdin larger than the pipe buffers must
    /// still complete, and the step timeout must bound the run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn large_stdin_to_an_echoing_program_completes() {
        let dir = tempfile::tempdir().unwrap();
        let input = vec![b'a'; 1024 * 1024];
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            run_once(
                prepared(&["/bin/cat"], dir.path()),
                Some(input.clone()),
                Duration::from_secs(20),
            ),
        )
        .await
        .expect("run_once with a large stdin must not hang")
        .unwrap();
        assert!(!outcome.timed_out);
        assert_eq!(outcome.code, Some(0));
        assert_eq!(outcome.stdout.len(), input.len());
    }

    /// The step timeout bounds a program that never reads its stdin.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn timeout_bounds_a_program_that_ignores_large_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            run_once(
                prepared(&["/bin/sleep", "60"], dir.path()),
                Some(vec![b'a'; 1024 * 1024]),
                Duration::from_millis(500),
            ),
        )
        .await
        .expect("the step timeout must fire while stdin is being written")
        .unwrap();
        assert!(outcome.timed_out);
    }

    /// A background process that inherited stdout keeps the pipes open; the
    /// exit is still recorded promptly, the process is reported, then stopped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn leftovers_holding_output_pipes_do_not_delay_the_exit() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let outcome = run_once(
            prepared(
                &["/bin/sh", "-c", "sleep 30 & echo started; exit 0"],
                dir.path(),
            ),
            None,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        let elapsed = started.elapsed();
        assert!(!outcome.timed_out);
        assert_eq!(outcome.code, Some(0));
        assert_eq!(String::from_utf8_lossy(&outcome.stdout), "started\n");
        let sleeper = outcome
            .leftovers
            .iter()
            .find(|l| l.command.contains("sleep"))
            .expect("leftover reported");
        assert!(
            elapsed < Duration::from_secs(4),
            "exit recorded after {elapsed:?}"
        );
        let pid = i32::try_from(sleeper.pid).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only checks whether the process still exists.
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // SAFETY: as above.
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "the leftover was stopped");
    }
}
