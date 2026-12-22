//! Owns native MCP preflight, callback selection and OAuth handoff.

use super::Client;
use anyhow::{Context, Result, ensure};
use std::{
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct ChildGuard {
    child: Child,
    #[cfg(unix)]
    grouped: bool,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.grouped
            && let Ok(pid) = i32::try_from(self.child.id())
        {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Check native CLI support for the OAuth callback and interactive login.
///
/// # Errors
/// Returns an error for an unsupported client, version or capability, or when a probe fails or exceeds its limits.
pub fn preflight(client: Client, executable: &Path) -> Result<()> {
    ensure!(
        client == Client::Claude,
        "Codex app provisioning is unavailable until its callback and credential isolation contracts are accepted"
    );
    let version = capture(executable, &["--version"])?;
    let version = version
        .split_whitespace()
        .next()
        .context("Missing native version")?;
    let parts: Vec<u32> = version
        .split('.')
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .context("Unsupported Claude version format")?;
    ensure!(
        parts.len() == 3 && parts.as_slice() >= [2, 1, 231].as_slice(),
        "Claude Code 2.1.231 or later is required for the localhost OAuth callback contract"
    );
    let add = capture(executable, &["mcp", "add", "--help"])?;
    ensure!(
        add.contains("--client-id") && add.contains("--callback-port"),
        "Native client lacks public OAuth client settings"
    );
    let login = capture(executable, &["mcp", "login", "--help"])?;
    ensure!(
        login.contains("--no-browser"),
        "Native client lacks the supported OAuth login route"
    );
    Ok(())
}

fn capture(executable: &Path, args: &[&str]) -> Result<String> {
    use std::io::Read;
    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut owned = ChildGuard {
        child: command
            .spawn()
            .context("Start native client for capability preflight")?,
        #[cfg(unix)]
        grouped: true,
    };
    let stdout = owned
        .child
        .stdout
        .take()
        .context("Missing native output pipe")?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(65_537).read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = owned.child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    drop(owned);
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("Native capability reader failed"))??;
    ensure!(
        status.is_some_and(|status| status.success()) && bytes.len() <= 65_536,
        "Native capability preflight failed or exceeded its deadline/output limit"
    );
    String::from_utf8(bytes).context("Invalid native capability output")
}

/// Probe a callback port and release it before native login.
///
/// # Errors
/// Returns an error if the client has no supported callback or the loopback port cannot be bound.
pub fn callback(client: Client, port: Option<u16>) -> Result<(String, u16)> {
    ensure!(
        client == Client::Claude,
        "No accepted callback contract for selected client"
    );
    let listener = TcpListener::bind(("127.0.0.1", port.unwrap_or(0)))
        .context("Callback port is busy; free the registered port before resuming")?;
    let port = listener.local_addr()?.port();
    // Release the probe before native OAuth binds. The registered value persists;
    // a later collision requires recovery rather than an unregistered random port.
    Ok((format!("http://localhost:{port}/callback"), port))
}

/// Build Claude Code's interactive OAuth handoff. The caller owns the process and timeout.
#[must_use]
pub fn login_command(executable: &Path, project: &Path, key: &str, no_browser: bool) -> Command {
    let mut command = Command::new(executable);
    command.current_dir(project).args(["mcp", "login", key]);
    if no_browser {
        command.arg("--no-browser");
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_callback_keeps_the_registered_port_and_recovers_after_release() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(callback(Client::Claude, Some(port)).is_err());
        drop(listener);
        let (url, resumed) = callback(Client::Claude, Some(port)).unwrap();
        assert_eq!(resumed, port);
        assert_eq!(url, format!("http://localhost:{port}/callback"));
    }

    #[test]
    fn unsupported_target_refuses_before_launching_a_native_process() {
        let error = preflight(Client::Codex, Path::new("/missing/native-client")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Codex app provisioning is unavailable")
        );
    }
}
