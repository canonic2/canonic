//! Linux process scopes tied to a single owner pipe.

use std::{
    io,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    time::{self, Instant},
};

/// Whether this user has a systemd user manager to create scopes in: its
/// `systemd-run` and session bus are present and cgroup v2 is mounted.
pub(super) fn available() -> bool {
    // SAFETY: geteuid takes no parameters and the result names this user.
    let uid = unsafe { libc::geteuid() };
    Path::new("/usr/bin/systemd-run").is_file()
        && Path::new(&format!("/run/user/{uid}/bus")).exists()
        && Path::new("/sys/fs/cgroup/cgroup.controllers").is_file()
}

pub(super) struct Scope {
    anchor: Child,
    anchor_unit: String,
    work_unit: String,
    bus: String,
    verbatim: bool,
    events: PathBuf,
}

impl Scope {
    pub(super) async fn start(deadline: Instant) -> io::Result<Self> {
        // SAFETY: geteuid takes no parameters and the result names this user.
        let uid = unsafe { libc::geteuid() };
        let bus = format!("unix:path=/run/user/{uid}/bus");
        let verbatim = expansion_switch().await;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let anchor_unit = format!("testrun-browser-{id}-owner.scope");
        let work_unit = format!("testrun-browser-{id}.scope");
        let mut anchor = scope_command(&anchor_unit, &bus, verbatim)
            .arg("--")
            .arg("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let pid = anchor.id().ok_or_else(unavailable)?;
        let membership = format!("/proc/{pid}/cgroup");
        let events = loop {
            if let Ok(group) = tokio::fs::read_to_string(&membership).await
                && let Some(events) = work_events(&group, &anchor_unit, &work_unit)
            {
                break events;
            }
            if anchor.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(unavailable());
            }
            time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(10))).await;
        };
        Ok(Self {
            anchor,
            anchor_unit,
            work_unit,
            bus,
            verbatim,
            events,
        })
    }

    pub(super) fn command(&self, executable: &Path) -> Command {
        let mut command = scope_command(&self.work_unit, &self.bus, self.verbatim);
        command
            .arg(format!("--property=BindsTo={}", self.anchor_unit))
            .arg(format!("--property=After={}", self.anchor_unit))
            // Graceful protocol shutdown precedes owner release. Any process
            // left in this private scope must exit within the cleanup budget.
            .arg("--property=KillSignal=SIGKILL")
            .args(["--", "/usr/bin/env", "-u", "DBUS_SESSION_BUS_ADDRESS"])
            .arg(executable);
        command
    }

    pub(super) fn end(&mut self) {
        // Only the capsule retains this pipe's writer. Kernel EOF also ends
        // the anchor when the owning Testrun process exits unexpectedly.
        self.anchor.stdin.take();
    }

    pub(super) async fn release(&mut self, deadline: Instant) -> io::Result<()> {
        self.end();
        time::timeout_at(deadline, self.anchor.wait()).await??;
        // The workload launcher has been reaped. The scope can no longer
        // receive its initial process, and the closing anchor stops survivors.
        loop {
            match tokio::fs::read_to_string(&self.events).await {
                Ok(events) if events.lines().any(|line| line == "populated 0") => return Ok(()),
                Ok(events) if events.lines().any(|line| line == "populated 1") => {}
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Invalid browser scope membership",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                // kernfs can deactivate an already opened cgroup.events file.
                // Reopen the path to confirm removal or read its current state.
                Err(error) if error.raw_os_error() == Some(libc::ENODEV) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Browser scope is still populated",
                ));
            }
            time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(10))).await;
        }
    }
}

fn scope_command(unit: &str, bus: &str, verbatim: bool) -> Command {
    let mut command = Command::new("/usr/bin/systemd-run");
    command
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", bus)
        .args(["--user", "--scope", "--quiet", "--slice=app.slice"]);
    if verbatim {
        command.arg("--expand-environment=no");
    }
    command.arg(format!("--unit={unit}"));
    command
}

/// Whether `systemd-run` needs `--expand-environment=no` to pass the command
/// line verbatim. systemd 254 added the switch, and 258 expands scope command
/// lines by default; older versions reject it and never expand.
async fn expansion_switch() -> bool {
    static SWITCH: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
    *SWITCH
        .get_or_init(|| async {
            Command::new("/usr/bin/systemd-run")
                .arg("--version")
                .env_clear()
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .await
                .ok()
                .and_then(|output| systemd_version(&String::from_utf8_lossy(&output.stdout)))
                .is_some_and(|version| version >= 254)
        })
        .await
}

/// The major version from `systemd-run --version`, such as 249 from
/// `systemd 249 (249.11-0ubuntu3.12)`.
fn systemd_version(output: &str) -> Option<u32> {
    output
        .lines()
        .next()?
        .strip_prefix("systemd ")?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn work_events(membership: &str, anchor: &str, work: &str) -> Option<PathBuf> {
    let relative = Path::new(
        membership
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))?,
    );
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        || relative.file_name()? != anchor
        || relative.parent()?.file_name()? != "app.slice"
    {
        return None;
    }
    Some(
        Path::new("/sys/fs/cgroup")
            .join(relative.parent()?)
            .join(work)
            .join("cgroup.events"),
    )
}

fn unavailable() -> io::Error {
    io::Error::other("The systemd user manager could not establish a browser scope")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systemd_versions_are_read_from_the_first_line() {
        for (output, version) in [
            ("systemd 249 (249.11-0ubuntu3.12)\n+PAM +AUDIT\n", Some(249)),
            ("systemd 252 (252.33-1~deb12u1)\n", Some(252)),
            ("systemd 259 (259.9-0ubuntu0.1)\n", Some(259)),
            ("", None),
            ("systemd-run: unrecognized option\n", None),
        ] {
            assert_eq!(systemd_version(output), version, "{output:?}");
        }
    }

    #[test]
    fn expansion_switch_is_passed_only_where_systemd_supports_it() {
        for verbatim in [false, true] {
            let command = scope_command("acme.scope", "unix:path=/acme/bus", verbatim);
            let args = command
                .as_std()
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(args.contains(&"--expand-environment=no"), verbatim);
            assert!(args.contains(&"--unit=acme.scope"));
        }
    }

    #[cfg(feature = "acceptance-browser-driver")]
    #[tokio::test]
    async fn browser_scope_releases_a_separate_session_after_the_launcher_exits() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut scope = Scope::start(deadline).await.unwrap();
        let mut child = scope
            .command(Path::new("/usr/bin/setsid"))
            .args([
                "--fork",
                "/bin/sh",
                "-c",
                "trap '' TERM; printf '%s\\n' \"$$\"; exec /bin/sleep 60",
            ])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
        let pid = time::timeout_at(deadline, output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .parse::<u32>()
            .unwrap();
        assert!(
            time::timeout_at(deadline, child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
        let membership = tokio::fs::read_to_string(format!("/proc/{pid}/cgroup"))
            .await
            .unwrap();
        assert!(
            membership
                .lines()
                .any(|line| line.ends_with(&scope.work_unit))
        );
        assert!(
            tokio::fs::read_to_string(&scope.events)
                .await
                .unwrap()
                .lines()
                .any(|line| line == "populated 1")
        );

        scope.release(deadline).await.unwrap();
        assert!(
            super::super::linux::info(pid)
                .unwrap()
                .is_none_or(|info| info.zombie)
        );
    }
}
