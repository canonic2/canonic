//! Bounded local vendor CLI execution with a clean environment and private output.

use super::{RESPONSE_LIMIT, error, parse_json};
use crate::workspaces::Result;
use serde_json::Value;
use std::{
    io::Read,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(super) fn json(
    executable: &Path,
    arguments: &[&str],
    home: Option<&Path>,
    environment: &[(&str, &str)],
    deadline: Instant,
) -> Result<Value> {
    let deadline = deadline.min(Instant::now() + Duration::from_secs(8));
    super::super::check_deadline(deadline)?;
    let executable = executable
        .is_absolute()
        .then(|| executable.canonicalize().ok())
        .flatten()
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            error(
                "secret_provider_config",
                "point the host grant to an absolute vendor CLI executable",
            )
        })?;
    let directory = tempfile::tempdir().map_err(|_| unavailable())?;
    let working = directory.path().canonicalize().map_err(|_| unavailable())?;
    let home = home.unwrap_or(&working);
    let mut command = Command::new(executable);
    command
        .current_dir(&working)
        .args(arguments)
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        command.env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin");
    }
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    let mut child = OwnedChild(Some(command.spawn().map_err(|_| unavailable())?));
    let running = child.0.as_mut().expect("spawned vendor CLI");
    let stdout = running.stdout.take().expect("vendor CLI stdout");
    let reader = thread::spawn(move || {
        let mut bytes = Zeroizing::new(Vec::new());
        stdout
            .take((RESPONSE_LIMIT + 1) as u64)
            .read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    });
    while !reader.is_finished() {
        wait(deadline)?;
    }
    let bytes = reader
        .join()
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    if bytes.len() > RESPONSE_LIMIT {
        return Err(error(
            "secret_provider_unavailable",
            "vendor CLI output exceeded its size limit",
        ));
    }
    loop {
        if let Some(status) = running.try_wait().map_err(|_| unavailable())? {
            child.0 = None;
            if !status.success() {
                return Err(unavailable());
            }
            return parse_json(&bytes);
        }
        wait(deadline)?;
    }
}

fn wait(deadline: Instant) -> Result<()> {
    super::super::check_deadline(deadline)?;
    thread::sleep(Duration::from_millis(10));
    Ok(())
}

fn unavailable() -> crate::workspaces::Error {
    error(
        "secret_provider_unavailable",
        "vendor CLI failed; verify the host executable and its authentication",
    )
}

struct OwnedChild(Option<Child>);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            // The leader has never been reaped on this path, so its PID
            // cannot yet identify another command.
            #[cfg(unix)]
            if let Ok(pid) = i32::try_from(child.id()) {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn vendor_cli_captures_only_selected_output_and_redacts_failures() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = json(
            Path::new("/bin/sh"),
            &[
                "-c",
                r#"test "$PWD" = "$HOME" && printf '{"value":"%s"}' "$FIXTURE_TOKEN""#,
            ],
            None,
            &[("FIXTURE_TOKEN", "fixture")],
            deadline,
        )
        .unwrap();
        assert_eq!(result["value"], "fixture");
        let failure = json(
            Path::new("/bin/sh"),
            &["-c", "printf '%s' \"$FIXTURE_TOKEN\" >&2; exit 7"],
            None,
            &[("FIXTURE_TOKEN", "private-fixture")],
            deadline,
        )
        .unwrap_err();
        assert_eq!(failure.code, "secret_provider_unavailable");
        assert!(!failure.message.contains("private-fixture"));
    }

    #[test]
    fn vendor_cli_respects_the_resolution_deadline() {
        let deadline = Instant::now() + Duration::from_millis(150);
        let failure = json(
            Path::new("/bin/sh"),
            &["-c", "/bin/sleep 10"],
            None,
            &[],
            deadline,
        )
        .unwrap_err();
        assert_eq!(failure.code, "secret_provider_timeout");
        assert!(Instant::now().saturating_duration_since(deadline) < Duration::from_secs(2));
    }
}
