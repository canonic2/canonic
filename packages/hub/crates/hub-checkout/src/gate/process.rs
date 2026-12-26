//! Bounded, noninteractive calls to the installed Gate CLI; no Gate library or metadata access.

use canonic_hub_foundation::{Error, Result};
use serde_json::Value;
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
/// Bounds a hung Gate call, never ordinary waiting: writers queue for the
/// main worktree's lease, so one call can wait out several concurrent
/// workspace creations, removals and fetches before it starts.
pub(super) const DEADLINE: u64 = 60 * 60;
const RUNTIME_STATUS: &[&str] = &["--json", "worktree", "status", "--runtime"];

#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
thread_local! { static FIXTURE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) }; }

#[cfg(any(test, feature = "test-support"))]
#[cfg(unix)]
#[allow(
    clippy::must_use_candidate,
    reason = "restoring a fixture override intentionally discards the replaced value"
)]
pub fn test_executable(executable: Option<PathBuf>) -> Option<PathBuf> {
    FIXTURE.with(|fixture| fixture.replace(executable))
}

pub(super) fn executable() -> Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    #[cfg(unix)]
    if let Some(executable) = FIXTURE.with(|fixture| fixture.borrow().clone()) {
        return Ok(executable);
    }
    let name = format!("gate{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|directory| directory.join(&name))
        .find(|path| {
            let Ok(metadata) = std::fs::metadata(path) else {
                return false;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                metadata.is_file()
            }
        })
        .ok_or_else(|| Error::new("gate_unavailable", "installed Gate was not found on PATH"))?
        .canonicalize()
        .map_err(Into::into)
}

pub(super) fn version(executable: &Path, root: &Path) -> Result<String> {
    let output = execute(executable, root, &["--version"], None, DEADLINE)?;
    let version = std::str::from_utf8(&output)
        .map_err(|_| Error::new("gate_encoding", "Gate version is not UTF-8"))?
        .trim();
    if !version.starts_with("gate ") || version.contains(['\n', '\r', '\0']) {
        return Err(Error::new(
            "gate_capability",
            "installed executable did not report a Gate version",
        ));
    }
    Ok(version.into())
}

/// Local prerelease builds can share a version while advertising different layouts.
pub(super) fn supports_nested_worktrees(executable: &Path, root: &Path) -> Result<bool> {
    let output = execute(
        executable,
        root,
        &["worktree", "add", "--help"],
        None,
        DEADLINE,
    )?;
    Ok(String::from_utf8_lossy(&output).contains(".gate/worktrees/"))
}

pub(super) fn json(
    executable: &Path,
    root: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    seconds: u64,
) -> Result<Value> {
    let mut arguments = vec!["--json"];
    arguments.extend_from_slice(args);
    let output = execute(executable, root, &arguments, input, seconds)?;
    decode(&output)
}

pub(super) fn worktree_status(executable: &Path, root: &Path, runtime: bool) -> Result<Value> {
    if runtime {
        match json(executable, root, &RUNTIME_STATUS[1..], None, DEADLINE) {
            Err(error) if error.code == "gate_runtime_status_unsupported" => {}
            result => return result,
        }
    }
    json(executable, root, &["worktree", "status"], None, DEADLINE)
}

fn decode(output: &[u8]) -> Result<Value> {
    let envelope: Value = serde_json::from_slice(output).map_err(|_| {
        Error::new(
            "gate_protocol",
            "Gate did not return a JSON result envelope",
        )
    })?;
    if !matches!(envelope["version"].as_u64(), Some(1 | 2)) {
        return Err(Error::new(
            "gate_capability",
            "unsupported Gate result envelope version",
        ));
    }
    if envelope["ok"] == false {
        return Err(refusal(&envelope));
    }
    if envelope["ok"] != true || !envelope["data"].is_object() {
        return Err(Error::new(
            "gate_protocol",
            "Gate result lacks a successful data object",
        ));
    }
    Ok(envelope["data"].clone())
}

fn refusal(envelope: &Value) -> Error {
    let failure = &envelope["error"];
    let message = failure["message"]
        .as_str()
        .or_else(|| failure["context"]["message"].as_str())
        .unwrap_or("Gate refused the operation; inspect the worktree with Gate");
    let mut error = Error::new(
        "gate_refused",
        canonic_hub_foundation::one_line(
            message,
            canonic_hub_foundation::MAX_FAILURE_MESSAGE_CHARS,
        ),
    );
    if let Some(context) = failure["context"].as_object() {
        error.context = context
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
    }
    if error.context.get("category").and_then(Value::as_str) == Some("source_busy") {
        error.code = super::SOURCE_BUSY.into();
    }
    error
}

/// A refused creation without Gate's own recovery route. Hub owns the attempt
/// and offers its own actions; Gate's would run the creation outside Hub or
/// list worktrees that don't include it. Gate repeats its first action in front
/// of the message, so that prefix goes too and the message starts with the cause.
pub(super) fn without_recovery(mut error: Error) -> Error {
    let actions = error.context.remove("next_actions");
    let resume = error.context.remove("recovery_command");
    if let Some(preparation) = error
        .context
        .get_mut("preparation")
        .and_then(Value::as_object_mut)
    {
        preparation.remove("next_actions");
    }
    let resumed = resume
        .as_ref()
        .and_then(Value::as_str)
        .map(|command| format!("resume with {command}: "));
    let listed = actions.as_ref().and_then(|actions| {
        let first = &actions[0];
        Some(format!(
            "{} {}: ",
            first["prerequisites"].as_str()?,
            first["command"].as_str()?
        ))
    });
    if let Some(cause) = [resumed, listed]
        .into_iter()
        .flatten()
        .find_map(|prefix| error.message.strip_prefix(&prefix).map(str::to_owned))
    {
        error.message = cause;
    }
    error
}

/// Return a fixed label. Argument values may resemble command words or flags.
fn operation(args: &[&str]) -> &'static str {
    match args {
        ["--version"] => "--version",
        ["worktree", "add", "--help"] => "worktree add --help",
        ["--json", "worktree", "remove", _, "--confirm", _]
        | [
            "--json",
            "worktree",
            "remove",
            _,
            "--discard-changes",
            "--confirm",
            _,
        ] => "worktree remove confirmation",
        ["--json", "worktree", "remove", _]
        | ["--json", "worktree", "remove", _, "--discard-changes"] => "worktree remove preview",
        ["--json", "worktree", "add", ..] => "worktree add",
        ["--json", "worktree", "list"] => "worktree list",
        RUNTIME_STATUS => "worktree status --runtime",
        ["--json", "worktree", "status"] => "worktree status",
        ["--json", "status", "--all-repos", "--entries-only"] => {
            "status --all-repos --entries-only"
        }
        ["--json", "status"] => "status",
        ["--json", "remote", "show", "-r", _, _] => "remote show -r",
        ["--json", "explain", "--stdin"] => "explain --stdin",
        _ => "CLI command",
    }
}

pub(super) fn timeout_error(args: &[&str], elapsed: Duration, seconds: u64) -> Error {
    let operation = operation(args);
    let recovery = match operation {
        "worktree remove confirmation" => {
            " Gate may have partially removed the checkout. Inspect the saved Hub operation before retrying."
        }
        "worktree add" => {
            " Gate may have partially created the checkout. Inspect the retained worktree before recovery."
        }
        "remote show -r" => " This step only reads the remote's settings, so it is safe to retry.",
        _ => "",
    };
    let repository = match args {
        ["--json", "remote", "show", "-r", repository, _] => Some(*repository),
        _ => None,
    };
    let subject = repository.map_or_else(String::new, |id| format!(" for repository {id}"));
    let mut error = Error::new(
        "gate_timeout",
        format!(
            "Gate {operation}{subject} timed out after {} ms (deadline: {seconds} s).{recovery}",
            elapsed.as_millis()
        ),
    );
    if let Some(repository) = repository {
        error.context.insert("repository".into(), repository.into());
    }
    error
}

#[expect(
    clippy::too_many_lines,
    reason = "One owned subprocess lifecycle settles stdin, both output streams and its process group before returning"
)]
fn execute(
    executable: &Path,
    root: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    seconds: u64,
) -> Result<Vec<u8>> {
    let mut command = Command::new(executable);
    command
        .current_dir(root)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The CLI selects repositories from its own root, never a caller's Git overrides.
    for (key, _) in std::env::vars_os().filter(|(key, _)| key.to_string_lossy().starts_with("GIT_"))
    {
        command.env_remove(key);
    }
    command.env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let _traced = canonic_hub_foundation::trace::spawn(executable.as_os_str());
    let mut child = command
        .spawn()
        .map_err(|error| Error::new("gate_unavailable", error.to_string()))?;
    let stdout = child.stdout.take().expect("Gate stdout pipe");
    let stderr = child.stderr.take().expect("Gate stderr pipe");
    let output = std::thread::spawn(move || read(stdout));
    let errors = std::thread::spawn(move || read(stderr));
    let input = input.map(<[u8]>::to_vec);
    let writer = child
        .stdin
        .take()
        .map(|mut stdin| std::thread::spawn(move || stdin.write_all(&input.unwrap_or_default())));
    let started = Instant::now();
    let deadline = started + Duration::from_secs(seconds);
    let mut wait_error = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status))
                if output.is_finished()
                    && errors.is_finished()
                    && writer
                        .as_ref()
                        .is_none_or(std::thread::JoinHandle::is_finished) =>
            {
                break Ok(status);
            }
            Ok(_) => {}
            Err(error) => {
                wait_error = Some(error);
            }
        }
        if wait_error.is_some() || Instant::now() >= deadline {
            let elapsed = started.elapsed();
            #[cfg(unix)]
            {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(i32::try_from(child.id()).map_err(|_| {
                        Error::new("gate_process", "Gate PID exceeds platform bounds")
                    })?),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            // Also attempt the direct child if group signalling failed. Waits
            // and pipe readers settle before any error leaves this call.
            let _ = child.kill();
            if let Err(error) = child.wait() {
                wait_error.get_or_insert(error);
            }
            break Err(elapsed);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let stdout = output
        .join()
        .map_err(|_| Error::new("gate_io", "Gate output reader failed"));
    let stderr = errors
        .join()
        .map_err(|_| Error::new("gate_io", "Gate error reader failed"));
    let written = writer
        .map(|writer| {
            writer
                .join()
                .map_err(|_| std::io::Error::other("Gate input writer failed"))
                .and_then(|result| result)
        })
        .transpose();
    let stdout = stdout??;
    let stderr = stderr??;
    if let Some(error) = wait_error {
        return Err(Error::new("gate_process", error.to_string()));
    }
    if stdout.len() > OUTPUT_LIMIT || stderr.len() > OUTPUT_LIMIT {
        return Err(Error::new(
            "gate_output_limit",
            "Gate output exceeded 4 MiB; inspect before recovery",
        ));
    }
    match status {
        Err(elapsed) => Err(timeout_error(args, elapsed, seconds)),
        Ok(status) if !status.success() => {
            if let Ok(envelope) = serde_json::from_slice::<Value>(&stdout)
                && matches!(envelope["version"].as_u64(), Some(1 | 2))
                && envelope["ok"] == false
            {
                return Err(refusal(&envelope));
            }
            // Older Gate releases fail in clap before discovery. A provider
            // refusal or a malformed report must never trigger this fallback.
            if args == RUNTIME_STATUS
                && status.code() == Some(2)
                && stdout.is_empty()
                && stderr.starts_with(b"error: unexpected argument '--runtime' found\n")
            {
                return Err(Error::new(
                    "gate_runtime_status_unsupported",
                    "installed Gate does not support runtime status",
                ));
            }
            Err(Error::new(
                "gate_failed",
                format!(
                    "Gate exited with {}: {}",
                    status
                        .code()
                        .map_or_else(|| "signal".into(), |code| code.to_string()),
                    canonic_hub_foundation::one_line(&String::from_utf8_lossy(&stderr), 1024)
                ),
            ))
        }
        Ok(_) => {
            written?;
            Ok(stdout)
        }
    }
}

fn read(mut stream: impl Read) -> std::io::Result<Vec<u8>> {
    let mut saved = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Ok(saved);
        }
        let remaining = (OUTPUT_LIMIT + 1).saturating_sub(saved.len());
        saved.extend_from_slice(&buffer[..count.min(remaining)]);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn removal_timeout_operation_distinguishes_phases_without_exposing_arguments() {
        let preview = ["--json", "worktree", "remove", "--confirm"];
        for discard in [false, true] {
            let mut args = preview.to_vec();
            if discard {
                args.push("--discard-changes");
            }
            assert_eq!(operation(&args), "worktree remove preview");
            args.extend(["--confirm", "--private-digest"]);
            assert_eq!(operation(&args), "worktree remove confirmation");
        }
        assert_eq!(
            operation(&["--json", "remote", "show", "-r", "public", "--private"]),
            "remote show -r"
        );
    }

    #[test]
    fn a_remote_check_timeout_names_its_repository_and_says_a_retry_is_safe() {
        let args = ["--json", "remote", "show", "-r", "public", "--private"];
        let error = timeout_error(&args, Duration::from_millis(1500), 1);
        assert_eq!(
            error.message,
            "Gate remote show -r for repository public timed out after 1500 ms (deadline: 1 s). This step only reads the remote's settings, so it is safe to retry."
        );
        assert_eq!(error.context["repository"], "public");
    }

    #[test]
    fn the_deadline_covers_pipes_retained_after_the_cli_exits() {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
        let directory = assert_fs::TempDir::new().unwrap();
        let pid_file = directory.path().join("child.pid");
        let error = execute(
            Path::new("/usr/bin/env"),
            directory.path(),
            &[
                "python3",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/gate_pipe.py"),
                pid_file.to_str().unwrap(),
            ],
            None,
            1,
        )
        .unwrap_err();
        assert_eq!(error.code, "gate_timeout");
        let (elapsed, _) = error
            .message
            .strip_prefix("Gate CLI command timed out after ")
            .and_then(|message| message.split_once(" ms (deadline: 1 s)"))
            .expect("timeout reports the measured elapsed time and deadline");
        assert!(elapsed.parse::<u128>().unwrap() >= 1000);
        let pid: i32 = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while kill(Pid::from_raw(pid), None) != Err(Errno::ESRCH) {
            assert!(
                Instant::now() < deadline,
                "owned pipe descendant survived cleanup"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
