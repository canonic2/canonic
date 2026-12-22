//! Owns native MCP preflight, callback selection and OAuth handoff.

use anyhow::{Context, Result, bail, ensure};
use canonic_agent_kit::native_mcp::login_command;
pub(crate) use canonic_agent_kit::native_mcp::{callback, preflight};
use std::{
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

pub(crate) fn login(executable: &Path, project: &Path, key: &str, no_browser: bool) -> Result<()> {
    let mut command = login_command(executable, project, key, no_browser);
    let mut owned = ChildGuard {
        child: command.spawn().context("Start native MCP authorization")?,
        #[cfg(unix)]
        grouped: false,
    };
    let deadline = Instant::now() + Duration::from_mins(3);
    loop {
        if let Some(status) = owned.child.try_wait()? {
            ensure!(
                status.success(),
                "Native OAuth did not complete; rerun app creation to resume the same app"
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("Native OAuth exceeded three minutes; the app and checkpoint are retained");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn open_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = Command::new("xdg-open");
    let mut owned = ChildGuard {
        child: command
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?,
        #[cfg(unix)]
        grouped: false,
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = owned.child.try_wait()? {
            ensure!(
                status.success(),
                "Browser launch failed; open the displayed address manually"
            );
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Browser launch timed out; open the displayed address manually"
        );
        thread::sleep(Duration::from_millis(20));
    }
}
