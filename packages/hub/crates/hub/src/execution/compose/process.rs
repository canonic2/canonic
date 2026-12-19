//! Bounded Docker subprocesses with controlled environment and cancellable effects.

use super::{Command, Error, Result};
use std::{
    borrow::Cow,
    io::Read,
    process::{Command as Process, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub(super) fn run(
    command: &Command,
    endpoint: &str,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
) -> Result<Vec<u8>> {
    execute(command, endpoint, args, timeout, cancelled, None).map(|(stdout, _)| stdout)
}

/// Captures output for a private, pre-admission failure response.
pub(super) fn run_for_admission(
    command: &Command,
    endpoint: &str,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
    show_private: bool,
) -> Result<Vec<u8>> {
    if !show_private {
        return run(command, endpoint, args, timeout, cancelled);
    }
    let started = Instant::now();
    let (stdout, stderr, status) = exited(command, endpoint, args, timeout, cancelled)?;
    if status.success() {
        return Ok(stdout);
    }
    let mut error = failed(args, started.elapsed(), timeout, status, &stderr);
    // The manager error frame is bounded. Escaped binary data can require
    // multiple serialized bytes per input byte.
    let output = |bytes: &[u8]| {
        const LIMIT: usize = 48 * 1024;
        serde_json::json!({
            "text": String::from_utf8_lossy(&bytes[..bytes.len().min(LIMIT)]),
            "truncated": bytes.len() > LIMIT,
        })
    };
    error.context.insert(
        "private_output".into(),
        serde_json::json!({
            "stdout": output(&stdout), "stderr": output(&stderr),
        }),
    );
    Err(error)
}

/// Separately bounded application stdout/stderr for explicit live log reads.
#[cfg(unix)]
pub(super) fn streams(
    command: &Command,
    endpoint: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<(Vec<u8>, Vec<u8>)> {
    execute(command, endpoint, args, timeout, &|| false, None)
}

/// Like [`run`], but the outer `Err` is a refusal before Docker was spawned,
/// so the call had no effect; the inner result belongs to a launched call
/// whose effect may have reached the daemon.
#[cfg(unix)]
pub(super) fn launched(
    command: &Command,
    endpoint: &str,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
) -> Result<Result<Vec<u8>>> {
    let (child, traced) = launch(command, endpoint, args, timeout, cancelled)?;
    Ok(finish(child, traced, args, timeout, cancelled, None, false).map(|(stdout, _, _)| stdout))
}

#[cfg(unix)]
pub(super) fn logged(
    command: &Command,
    endpoint: &str,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
    directory: &std::path::Path,
) -> Result<Vec<u8>> {
    super::verify_directory(directory)?;
    execute(
        command,
        endpoint,
        args,
        timeout,
        cancelled,
        Some((directory, None)),
    )
    .map(|(stdout, _)| stdout)
}

/// Append a bounded container snapshot without replacing lifecycle output.
#[cfg(unix)]
pub(super) fn capture_logs(
    command: &Command,
    endpoint: &str,
    id: &str,
    timeout: Duration,
    directory: &std::path::Path,
    header: &str,
) -> Result<()> {
    execute(
        command,
        endpoint,
        &["container", "logs", "--timestamps", "--tail", "200", id],
        timeout,
        &|| false,
        Some((directory, Some(header))),
    )
    .map(|_| ())
}

fn execute(
    command: &Command,
    endpoint: &str,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
    log: Option<(&std::path::Path, Option<&str>)>,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let (child, traced) = launch(command, endpoint, args, timeout, cancelled)?;
    finish(child, traced, args, timeout, cancelled, log, false)
        .map(|(stdout, stderr, _)| (stdout, stderr))
}

/// Like [`run`], but a nonzero exit returns its status and output instead of failing.
pub(super) fn exited(
    command: &Command,
    endpoint: &str,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
) -> Result<(Vec<u8>, Vec<u8>, ExitStatus)> {
    let (child, traced) = launch(command, endpoint, args, timeout, cancelled)?;
    finish(child, traced, args, timeout, cancelled, None, true)
}

/// The timeout of a Docker call that ends only when it exits, is stopped or
/// is cancelled, such as an image build or pull.
pub(super) const NO_DEADLINE: Duration = Duration::MAX;

fn deadline_ms(timeout: Duration) -> String {
    if timeout == NO_DEADLINE {
        "none".into()
    } else {
        timeout.as_millis().to_string()
    }
}

/// Keep the diagnosis small enough for operation receipts and status views.
pub(super) fn failed(
    args: &[&str],
    elapsed: Duration,
    timeout: Duration,
    status: ExitStatus,
    stderr: &[u8],
) -> Error {
    let diagnostic = diagnostic(stderr)
        .unwrap_or_else(|| "see the execution's private stderr log when available".into());
    Error::new(
        "compose_failed",
        format!(
            "Docker {} failed; elapsed_ms={}, deadline_ms={}, exit_code={:?}, signal={:?}. {diagnostic}",
            operation(args),
            elapsed.as_millis(),
            deadline_ms(timeout),
            status.code(),
            signal(status)
        ),
    )
}

/// The name in Compose's `required variable NAME is missing a value: MESSAGE`.
/// The message after it is the project's own text and stays private. Compose
/// accepts more names than Hub's own variables, such as lowercase ones.
fn missing_variable(text: &str) -> Option<&str> {
    text.split("required variable ").skip(1).find_map(|rest| {
        let (name, _) = rest.split_once(" is missing a value")?;
        (name.len() <= 128
            && name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        .then_some(name)
    })
}

fn diagnostic(stderr: &[u8]) -> Option<Cow<'static, str>> {
    const LIMIT: usize = 8192;
    let tail = stderr.len().saturating_sub(LIMIT);
    let head = (tail > 0).then(|| &stderr[..LIMIT]);
    let patterns = [
        (
            "address already in use",
            "Docker could not bind an address because it is already in use",
        ),
        (
            "port is already allocated",
            "Docker reports the host port is already allocated",
        ),
        (
            "conflict. the container name",
            "Docker reports a container-name conflict",
        ),
        ("permission denied", "Docker reports permission denied"),
        (
            "read-only file system",
            "Docker reports a read-only file system",
        ),
        (
            "cannot connect to the docker daemon",
            "Docker could not connect to the selected daemon",
        ),
        (
            "pull access denied",
            "Docker reports image pull access denied",
        ),
        (
            "error getting credentials",
            "Docker could not retrieve registry credentials",
        ),
        (
            "manifest unknown",
            "Docker reports the image manifest is unavailable",
        ),
        (
            "no such file or directory",
            "Docker reports a missing file or executable",
        ),
        (
            "required variable",
            "Compose reports a required interpolation variable is unset",
        ),
        (
            "additional property",
            "Compose reports an unsupported configuration property",
        ),
        ("unhealthy", "Docker reports an unhealthy container"),
    ];
    std::iter::once(&stderr[tail..])
        .chain(head)
        .find_map(|part| {
            let text = String::from_utf8_lossy(part);
            if let Some(name) = missing_variable(&text) {
                return Some(
                    format!("Compose reports that the required variable {name} is unset").into(),
                );
            }
            let text = text.to_ascii_lowercase();
            patterns
                .iter()
                .find_map(|&(pattern, message)| text.contains(pattern).then_some(message.into()))
        })
}

/// Every refusal here precedes the spawn, so Docker received nothing.
fn launch(
    command: &Command,
    endpoint: &str,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
) -> Result<(std::process::Child, crate::interface::trace::Span)> {
    if cancelled() {
        return Err(Error::new(
            "compose_cancelled",
            format!("Docker {} cancelled before launch", operation(args)),
        ));
    }
    if timeout.is_zero() {
        return Err(Error::new(
            "compose_timeout",
            format!("Docker {} deadline passed before launch", operation(args)),
        ));
    }
    let executable = super::super::process::plan::executable_receipt(&command.executable.path)?;
    if executable.device != command.executable.device
        || executable.inode != command.executable.inode
    {
        return Err(Error::new(
            "compose_executable_changed",
            "Docker executable identity changed",
        ));
    }
    let mut process = Process::new(&command.executable.path);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::arg0(&mut process, command.program());
    environment(&mut process, command);
    process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !endpoint.is_empty() {
        process.args(["--host", endpoint]);
    }
    let traced = crate::interface::trace::spawn(process.get_program());
    let child = process.args(args).spawn().map_err(|error| {
        Error::new(
            "compose_unavailable",
            format!(
                "cannot launch installed Docker {} in {}: {error}",
                command.executable.path.display(),
                command.cwd.path.display()
            ),
        )
    })?;
    Ok((child, traced))
}

fn finish(
    mut child: std::process::Child,
    _traced: crate::interface::trace::Span,
    args: &[&str],
    timeout: Duration,
    cancelled: &impl Fn() -> bool,
    log: Option<(&std::path::Path, Option<&str>)>,
    return_exit: bool,
) -> Result<(Vec<u8>, Vec<u8>, ExitStatus)> {
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    let output = std::thread::spawn(move || read(stdout));
    let errors = std::thread::spawn(move || read(stderr));
    let started = Instant::now();
    let mut interrupted = None;
    let anchor = crate::execution::process::native::identity(child.id())?;
    let mut members = std::collections::BTreeMap::new();
    let status = loop {
        if let Some(anchor) = &anchor
            && crate::execution::process::native::matches(anchor)?
        {
            let mut pending = vec![anchor.clone()];
            pending.extend(members.values().cloned());
            while let Some(parent) = pending.pop() {
                for member in crate::execution::process::native::children(&parent)? {
                    if !members.contains_key(&member.pid) {
                        pending.push(member.clone());
                    }
                    members.insert(member.pid, member);
                }
                if members.len() > 4096 {
                    return Err(Error::new(
                        "compose_process_capacity",
                        "Docker tool descendant inventory exceeds 4096",
                    ));
                }
            }
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancelled() || started.elapsed() >= timeout {
            interrupted = Some(if started.elapsed() >= timeout {
                "compose_timeout"
            } else {
                "compose_cancelled"
            });
            child.kill()?;
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    for member in members.values() {
        if crate::execution::process::native::running(member)? {
            crate::execution::process::native::signal(member, true, false)?;
        }
    }
    let drain_deadline = Instant::now() + Duration::from_secs(1);
    while !output.is_finished() || !errors.is_finished() {
        if Instant::now() >= drain_deadline {
            return Err(Error::new(
                "compose_output_holder",
                "Docker output remained open after tool exit; ownership requires recovery",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let stdout = output
        .join()
        .map_err(|_| Error::new("compose_io", "Docker output reader failed"))??;
    let stderr = errors
        .join()
        .map_err(|_| Error::new("compose_io", "Docker error reader failed"))??;
    let mut truncated = false;
    if let Some((directory, header)) = log {
        super::verify_directory(directory)?;
        for (stream, bytes) in [("stdout", &stdout), ("stderr", &stderr)] {
            let path = directory.join(format!("{stream}.log"));
            if let Some(header) = header {
                truncated |= append_snapshot(&path, header, bytes)?;
            } else {
                super::storage::atomic(&path, bytes)?;
            }
        }
    }
    if truncated || stdout.len() > 4 * 1024 * 1024 || stderr.len() > 4 * 1024 * 1024 {
        return Err(Error::new(
            "compose_output_limit",
            "Docker output exceeds 4 MiB",
        ));
    }
    if let Some(code) = interrupted {
        return Err(Error::new(
            code,
            format!(
                "Docker {} interrupted; elapsed_ms={}, deadline_ms={}, exit_code={:?}, signal={:?}; reconcile effects",
                operation(args),
                started.elapsed().as_millis(),
                deadline_ms(timeout),
                status.code(),
                signal(status)
            ),
        ));
    }
    if !status.success() && !return_exit {
        return Err(failed(args, started.elapsed(), timeout, status, &stderr));
    }
    Ok((stdout, stderr, status))
}

pub(super) fn append_snapshot(path: &std::path::Path, header: &str, bytes: &[u8]) -> Result<bool> {
    use std::io::Write;
    let exists = match std::fs::symlink_metadata(path) {
        Ok(_) => {
            super::storage::regular(path)?;
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let mut file = super::storage::options()
        .create_new(!exists)
        .append(true)
        .open(path)?;
    // Retain lifecycle output and cap the complete stream, including long lines.
    let remaining =
        usize::try_from((4 * 1024 * 1024_u64).saturating_sub(file.metadata()?.len())).unwrap_or(0);
    let header = format!("\n--- {header} ---\n");
    file.write_all(&header.as_bytes()[..header.len().min(remaining)])?;
    file.write_all(&bytes[..bytes.len().min(remaining.saturating_sub(header.len()))])?;
    super::storage::sync(&file)?;
    Ok(header.len() + bytes.len() > remaining)
}

fn signal(status: std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        std::os::unix::process::ExitStatusExt::signal(&status)
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

pub(super) fn environment(process: &mut Process, command: &Command) {
    process
        .env_clear()
        .envs(
            command
                .environment
                .iter()
                .filter(|(key, _)| !key.starts_with("COMPOSE_") && !key.starts_with("DOCKER_")),
        )
        .env("COMPOSE_DISABLE_ENV_FILE", "1")
        .env("COMPOSE_ANSI", "never")
        .current_dir(&command.cwd.path);
}

fn operation(args: &[&str]) -> String {
    // What follows `exec` is the container's own command line.
    let end = args
        .iter()
        .position(|value| *value == "exec")
        .map_or(args.len(), |at| at + 1);
    args[..end]
        .iter()
        .filter(|value| {
            [
                "compose",
                "context",
                "info",
                "image",
                "container",
                "network",
                "volume",
                "inspect",
                "logs",
                "ls",
                "version",
                "config",
                "build",
                "pull",
                "up",
                "stop",
                "rm",
                "exec",
                "restart",
                "pause",
                "unpause",
            ]
            .contains(value)
        })
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

fn read(mut stream: impl Read) -> std::io::Result<Vec<u8>> {
    let mut saved = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Ok(saved);
        }
        let remaining = (4 * 1024 * 1024 + 1_usize).saturating_sub(saved.len());
        saved.extend_from_slice(&buffer[..count.min(remaining)]);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
