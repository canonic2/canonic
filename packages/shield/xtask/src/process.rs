//! Child processes for release tasks: checked runs, captured output and
//! bounded line-delimited JSON replies from a started server.
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::Result;

const MAX_REPLY_BYTES: usize = 1024 * 1024;

pub fn describe(command: &Command) -> String {
    std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs `command` with inherited output and fails unless it succeeds.
pub fn run(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .map_err(|error| format!("cannot start {}: {error}", describe(command)))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} failed with {status}", describe(command)))
    }
}

/// Runs `command` with inherited output, stopping and reaping it once
/// `timeout` passes, so a stalled download or build cannot hang a release.
pub fn run_within(command: &mut Command, timeout: Duration) -> Result<()> {
    let name = describe(command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start {name}: {error}"))?;
    let status = wait_until(&mut child, Instant::now() + timeout, &name)?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{name} failed with {status}"))
    }
}

/// Runs `command` and returns its trimmed UTF-8 standard output.
pub fn output(command: &mut Command) -> Result<String> {
    let result = command
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("cannot start {}: {error}", describe(command)))?;
    if !result.status.success() {
        return Err(format!(
            "{} failed with {}",
            describe(command),
            result.status
        ));
    }
    String::from_utf8(result.stdout)
        .map(|text| text.trim().to_owned())
        .map_err(|_| format!("{} printed non-UTF-8 output", describe(command)))
}

/// Waits for `child` until `deadline`, then kills it.
pub fn wait_until(
    child: &mut Child,
    deadline: Instant,
    name: &str,
) -> Result<std::process::ExitStatus> {
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("cannot wait for {name}: {error}"))?
        {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            stop(child);
            return Err(format!("{name} did not finish in time"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs `command` with `input` on standard input, then end of input, and
/// returns its standard output once it exits successfully.
pub fn run_with_input(command: &mut Command, input: &str, timeout: Duration) -> Result<String> {
    let name = describe(command);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| format!("cannot start {name}: {error}"))?;
    let mut stdin = child.stdin.take().expect("piped standard input");
    let mut stdout = child.stdout.take().expect("piped standard output");
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        stdout.read_to_end(&mut text).map(|_| text)
    });
    let written = stdin.write_all(input.as_bytes());
    drop(stdin);
    let status = wait_until(&mut child, Instant::now() + timeout, &name)?;
    written.map_err(|error| format!("cannot write to {name}: {error}"))?;
    let text = reader
        .join()
        .map_err(|_| format!("reading {name} panicked"))?
        .map_err(|error| format!("cannot read {name}: {error}"))?;
    if !status.success() {
        return Err(format!("{name} failed with {status}"));
    }
    String::from_utf8(text).map_err(|_| format!("{name} printed non-UTF-8 output"))
}

/// Ends a started child and its process group.
pub fn stop(child: &mut Child) {
    #[cfg(unix)]
    let group = rustix::process::Pid::from_child(child);
    #[cfg(unix)]
    if rustix::process::kill_process_group(group, rustix::process::Signal::TERM).is_ok() {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// A server started in its own process group with piped standard streams,
/// stopped with its group when dropped.
pub struct Server {
    child: Child,
    replies: mpsc::Receiver<std::io::Result<String>>,
}

impl Server {
    pub fn start(program: &Path, arguments: &[&str], cwd: &Path) -> Result<Self> {
        let mut command = Command::new(program);
        command
            .args(arguments)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", describe(&command)))?;
        let stdout = child.stdout.take().expect("piped standard output");
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout.take(MAX_REPLY_BYTES as u64));
            loop {
                let mut line = String::new();
                let read = reader.read_line(&mut line);
                // Exhausting the byte budget ends the read early: report the
                // limit instead of passing on a truncated line or treating the
                // still-running server as exited.
                let limited = reader.get_ref().limit() == 0 && !line.ends_with('\n');
                let message = match read {
                    Ok(_) if limited => Err(std::io::Error::other(format!(
                        "the output limit of {MAX_REPLY_BYTES} bytes was reached"
                    ))),
                    Ok(0) => break,
                    Ok(_) => Ok(line.trim_end_matches(['\n', '\r']).to_owned()),
                    Err(error) => Err(error),
                };
                let failed = message.is_err();
                if sender.send(message).is_err() || failed {
                    break;
                }
            }
        });
        Ok(Self { child, replies })
    }

    pub fn send(&mut self, message: &Value) -> Result<()> {
        let stdin = self.child.stdin.as_mut().expect("piped standard input");
        writeln!(stdin, "{message}")
            .and_then(|()| stdin.flush())
            .map_err(|error| format!("cannot write the startup request: {error}"))
    }

    /// The first JSON object reply that satisfies `wanted`, within 20 seconds.
    pub fn receive(&mut self, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.replies.recv_timeout(left) {
                Ok(Ok(line)) => {
                    let message: Value = serde_json::from_str(&line)
                        .map_err(|error| format!("the executable printed invalid JSON: {error}"))?;
                    if message.is_object() && wanted(&message) {
                        return Ok(message);
                    }
                }
                Ok(Err(error)) => return Err(format!("cannot read the startup reply: {error}")),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("Executable exited before its startup reply".into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err("Startup reply did not arrive within 20 seconds".into());
                }
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_stalled_step_is_stopped_at_its_deadline() {
        let started = Instant::now();
        let error = run_within(
            Command::new("sleep").arg("30"),
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(error.contains("did not finish in time"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        run_within(&mut Command::new("true"), Duration::from_secs(10)).unwrap();
        let error = run_within(&mut Command::new("false"), Duration::from_secs(10)).unwrap_err();
        assert!(error.contains("failed with"), "{error}");
    }

    #[test]
    fn an_oversized_reply_reports_the_output_limit() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let script = root.path().join("flood");
        std::fs::write(
            &script,
            "#!/bin/sh\nhead -c 1100000 /dev/zero | tr '\\0' a\nexec sleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut server = Server::start(&script, &[], root.path()).unwrap();
        let error = server.receive(|_| true).unwrap_err();
        assert!(error.contains("output limit"), "{error}");
    }
}
