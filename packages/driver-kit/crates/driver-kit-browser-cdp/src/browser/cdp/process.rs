//! Private Chrome process capsule retained across bootstrap and cleanup failures.

use super::{Connection, Events};
use crate::browser::{
    contract::{ContextProxy, Mode},
    preparation::ChromeBundle,
    processes::LaunchScope,
};
#[cfg(unix)]
use crate::browser::{driver::OwnedChild, processes::Tracker};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
#[cfg(unix)]
use tokio::{io::AsyncReadExt, task::JoinHandle};
use tokio::{process::Command, time::Instant};

#[cfg(target_os = "linux")]
mod linux;
pub(super) mod media_fixtures;
#[cfg(windows)]
mod windows;

pub(super) struct Process {
    #[cfg(unix)]
    owned: OwnedChild,
    profile: PathBuf,
    preserve_profile: bool,
    #[cfg(unix)]
    stderr: Option<JoinHandle<()>>,
    #[cfg(unix)]
    witnesses: Tracker,
    #[cfg(unix)]
    reaped: bool,
    #[cfg(unix)]
    inspection_failed: bool,
    #[cfg(unix)]
    pipe: Option<tokio::net::UnixStream>,
    #[cfg(windows)]
    owned: windows::Child,
}

type Result<T> = std::result::Result<T, &'static str>;

impl Process {
    #[cfg(all(test, feature = "acceptance-browser-lifecycle"))]
    pub(super) fn pid(&self) -> Option<u32> {
        #[cfg(unix)]
        return self.owned.child.id();
        #[cfg(windows)]
        return Some(self.owned.id());
    }

    pub(super) fn profile_path(directory: &Path) -> PathBuf {
        directory.join("chrome-profile")
    }

    #[cfg(unix)]
    pub(super) async fn remove_profile(profile: &Path, _: Instant) -> Result<()> {
        match tokio::fs::remove_dir_all(profile).await {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("CLEANUP_PENDING"),
        }
    }

    #[cfg(windows)]
    pub(super) async fn remove_profile(profile: &Path, deadline: Instant) -> Result<()> {
        crate::artifacts::windows::remove_tree(profile, deadline)
            .await
            .map_err(|_| "CLEANUP_PENDING")
    }

    /// Once Chrome spawns, return its capsule without an await boundary.
    /// The prepared profile transfers to the process for verified cleanup.
    pub(super) fn spawn(
        bundle: ChromeBundle,
        profile: PathBuf,
        mode: Mode,
        proxy: Option<&ContextProxy>,
        fixtures: media_fixtures::Staged,
        preserve_profile: bool,
        scope: LaunchScope,
    ) -> Result<Self> {
        let mut command = launch_command(bundle.executable(), &profile, mode, proxy, &scope)?;
        #[cfg(windows)]
        windows::environment(&mut command, &profile, bundle.installed().is_some())?;
        #[cfg(target_os = "linux")]
        if bundle.installed().is_none()
            && let Some(helper) = linux::private_chrome_sandbox()
        {
            command.env("CHROME_DEVEL_SANDBOX", helper);
        }
        fixtures.configure(&mut command)?;
        #[cfg(windows)]
        {
            let owned = windows::Child::spawn(command).map_err(|_| "BROWSER_LAUNCH_FAILED")?;
            Ok(Self {
                owned,
                profile,
                preserve_profile,
            })
        }
        #[cfg(unix)]
        {
            let pipe = Some(
                super::connection::pipe::configure(&mut command)
                    .map_err(|_| "BROWSER_LAUNCH_FAILED")?,
            );
            let mut owned = OwnedChild::spawn_scoped(&mut command, scope)
                .map_err(|_| "BROWSER_LAUNCH_FAILED")?;
            let mut errors = owned.child.stderr.take().ok_or("BROWSER_LAUNCH_FAILED")?;
            // Drain continuously without exposing endpoint/profile data or retaining
            // an unbounded stderr log. Process status supplies public failure codes.
            let stderr = Some(tokio::spawn(async move {
                let mut bytes = [0; 4096];
                while matches!(errors.read(&mut bytes).await, Ok(n) if n > 0) {}
            }));
            Ok(Self {
                owned,
                profile,
                preserve_profile,
                stderr,
                witnesses: Tracker::default(),
                reaped: false,
                inspection_failed: false,
                pipe,
            })
        }
    }

    #[cfg(unix)]
    pub(super) async fn connect(&mut self, _: Instant) -> Result<(Connection, Events)> {
        let pipe = self.pipe.take().ok_or("BROWSER_ENDPOINT_UNAVAILABLE")?;
        self.observe().await?;
        let (reader, writer) = tokio::io::split(pipe);
        Ok(super::connection::pipe::open(reader, writer))
    }

    #[cfg(windows)]
    pub(super) async fn connect(&mut self, _: Instant) -> Result<(Connection, Events)> {
        let (reader, writer) = self
            .owned
            .take_pipe()
            .ok_or("BROWSER_ENDPOINT_UNAVAILABLE")?;
        Ok(super::connection::pipe::open(reader, writer))
    }

    #[cfg(all(test, unix))]
    fn test_process(owned: OwnedChild, profile: PathBuf, stderr: JoinHandle<()>) -> Self {
        Self {
            owned,
            profile,
            preserve_profile: false,
            stderr: Some(stderr),
            witnesses: Tracker::default(),
            reaped: false,
            inspection_failed: false,
            pipe: None,
        }
    }

    #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
    pub(super) fn spawn_test_shell(profile: PathBuf, script: &str) -> (Self, u32) {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut owned = OwnedChild::spawn(&mut command).expect("Test shell child");
        let pid = owned.child.id().expect("Test shell PID");
        let mut stderr = owned.child.stderr.take().expect("Test shell stderr");
        let stderr = tokio::spawn(async move {
            let mut bytes = [0; 1024];
            while matches!(stderr.read(&mut bytes).await, Ok(n) if n > 0) {}
        });
        (Self::test_process(owned, profile, stderr), pid)
    }

    /// Inspects the owned browser process's exit or signal status without
    /// reaping it, preserving process-group identity for `shutdown()`.
    pub(super) fn observe_exit(&self) -> Option<crate::browser::lifecycle::ProcessExit> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            if self.reaped {
                return None;
            }
            let pid = self.owned.child.id()?;
            let id: libc::id_t = pid;
            // SAFETY: `siginfo_t` is a C POD struct whose fields are populated
            // by `waitid` when an exited child is ready, and zero-initializing
            // ensures `si_pid == 0` when `WNOHANG` reports a still-running child.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: `P_PID` with `WEXITED | WNOHANG | WNOWAIT` peeks at this
            // unreaped direct child without consuming its zombie or PID.
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    id,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc != 0 {
                return None;
            }
            #[cfg(target_os = "macos")]
            let (si_pid, si_code, si_status) = (info.si_pid, info.si_code, info.si_status);
            #[cfg(target_os = "linux")]
            let (si_pid, si_code, si_status) = (
                // SAFETY: `waitid` populated `siginfo_t` for an exited child or
                // left it zeroed when still running.
                unsafe { info.si_pid() },
                info.si_code,
                // SAFETY: `si_status()` is valid when `si_pid != 0` after `waitid`.
                unsafe { info.si_status() },
            );
            if si_pid == 0 {
                return Some(crate::browser::lifecycle::ProcessExit::Running);
            }
            match si_code {
                libc::CLD_EXITED => Some(crate::browser::lifecycle::ProcessExit::Exited {
                    exit_code: si_status,
                }),
                libc::CLD_KILLED | libc::CLD_DUMPED => {
                    Some(crate::browser::lifecycle::ProcessExit::signaled(si_status))
                }
                _ => None,
            }
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
        {
            None
        }
        #[cfg(windows)]
        {
            match self.owned.try_wait() {
                Ok(Some(status)) => status
                    .code()
                    .map(|exit_code| crate::browser::lifecycle::ProcessExit::Exited { exit_code }),
                Ok(None) => Some(crate::browser::lifecycle::ProcessExit::Running),
                Err(_) => None,
            }
        }
    }

    #[cfg(unix)]
    pub(super) async fn observe(&mut self) -> Result<()> {
        if self.reaped {
            return Ok(());
        }
        let root = self.owned.child.id().ok_or("CLEANUP_PENDING")?;
        let mut tracker = self.witnesses.clone();
        match tokio::task::spawn_blocking(move || {
            tracker.observe(root)?;
            Ok::<_, std::io::Error>(tracker)
        })
        .await
        {
            Ok(Ok(tracker)) => {
                self.witnesses = tracker;
                Ok(())
            }
            _ => {
                self.inspection_failed = true;
                Err("CLEANUP_PENDING")
            }
        }
    }

    /// Forced group cleanup is limited to this retained, unreaped Child. An
    /// escaped descendant remains a release obligation, never a stale-PID kill.
    #[cfg(unix)]
    pub(super) async fn shutdown(
        &mut self,
        connection: Option<&Connection>,
        deadline: Instant,
    ) -> Result<()> {
        if !self.reaped {
            let _ = self.observe().await;
            let live = connection.filter(|connection| connection.status().open);
            if let Some(connection) = live {
                let graceful = deadline.min(Instant::now() + std::time::Duration::from_secs(2));
                let _ = connection
                    .call(
                        None,
                        "Browser.close",
                        serde_json::json!({}),
                        super::Lane::Control,
                        graceful,
                    )
                    .await;
                let _ = connection.close(graceful).await;
            }
            // With a lost transport there is no graceful close to wait for.
            // Signal before wait can reap the leader and give up group identity.
            let exited = if live.is_some() {
                let graceful = deadline.min(Instant::now() + std::time::Duration::from_secs(2));
                matches!(
                    tokio::time::timeout_at(graceful, self.owned.child.wait()).await,
                    Ok(Ok(_))
                )
            } else {
                false
            };
            if !exited {
                // macOS can refuse a signal to a group whose leader is an
                // unreaped zombie and whose other members have already exited.
                let signal_failed = self.owned.signal().is_err();
                match tokio::time::timeout_at(deadline, self.owned.child.wait()).await {
                    Ok(Ok(_)) => {}
                    _ if signal_failed => return Err("process_signal"),
                    _ => return Err("process_exit"),
                }
            }
            self.reaped = true;
        }
        let scope_released = self
            .owned
            .scope
            .release(deadline)
            .await
            .map_err(|_| "process_scope")?;
        if let Some(reader) = self.stderr.as_mut() {
            let _ = tokio::time::timeout_at(deadline, reader)
                .await
                .map_err(|_| "process_streams")?;
            self.stderr = None;
        }
        if self.inspection_failed && !scope_released {
            return Err("process_inspection");
        }
        while !scope_released
            && !self
                .witnesses
                .released()
                .map_err(|_| "process_inspection")?
        {
            if Instant::now() >= deadline {
                return Err("process_descendants");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        if self.preserve_profile {
            Ok(())
        } else {
            Self::remove_profile(&self.profile, deadline)
                .await
                .map_err(|_| "temporary_profile")
        }
    }

    #[cfg(windows)]
    pub(super) async fn shutdown(
        &mut self,
        connection: Option<&Connection>,
        deadline: Instant,
    ) -> Result<()> {
        self.owned
            .shutdown(connection, deadline)
            .await
            .map_err(|_| "process_tree")?;
        if self.preserve_profile {
            Ok(())
        } else {
            Self::remove_profile(&self.profile, deadline)
                .await
                .map_err(|_| "temporary_profile")
        }
    }
}

#[cfg(unix)]
impl Drop for Process {
    fn drop(&mut self) {
        if let Some(task) = self.stderr.take() {
            task.abort();
        }
    }
}

// This policy is only for disposable owned profiles. Mock keychain access keeps
// Chrome from consulting the login keychain when HOME points at its private root.
fn launch_command(
    executable: &Path,
    profile: &Path,
    mode: Mode,
    proxy: Option<&ContextProxy>,
    scope: &LaunchScope,
) -> Result<Command> {
    let mut command = scope.command(executable);
    #[cfg(unix)]
    command
        .env("HOME", profile)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(profile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    command
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            // The session creates its own first page through CDP.
            "--no-startup-window",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
            "--disable-renderer-backgrounding",
            "--disable-component-update",
            "--disable-sync",
            "--metrics-recording-only",
            "--force-color-profile=srgb",
            "--enable-features=WebMCP",
            "--password-store=basic",
            "--use-mock-keychain",
        ]);
    if mode == Mode::Headless {
        command.arg("--headless=new");
    }
    #[cfg(target_os = "linux")]
    if mode == Mode::Headed {
        crate::browser::driver::display_environment(&mut command);
    }
    if let Some(proxy) = proxy {
        let proxy = proxy.normalized()?;
        if proxy.server.starts_with("socks5://") {
            let url = url::Url::parse(&proxy.server).map_err(|_| "HTTP_PROXY_INVALID")?;
            command.arg(format!(
                "--host-resolver-rules=\"MAP * ~NOTFOUND , EXCLUDE {}\"",
                url.host_str().ok_or("HTTP_PROXY_INVALID")?
            ));
        }
        command.arg(format!("--proxy-server={}", proxy.server));
        let mut bypass = proxy
            .bypass
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .split(',')
                    .map(|rule| {
                        if rule.starts_with('.') {
                            format!("*{rule}")
                        } else {
                            rule.to_owned()
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if proxy.proxies_loopback() {
            bypass.push("<-loopback>".into());
        }
        if !bypass.is_empty() {
            command.arg(format!("--proxy-bypass-list={}", bypass.join(";")));
        }
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_reaps_process_group_after_backend_loss() {
        assert_reaped_after_backend_loss(true).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn disconnect_reaps_an_already_exited_browser_after_backend_loss() {
        assert_reaped_after_backend_loss(false).await;
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[tokio::test]
    async fn observe_exit_reports_exit_code_and_signal_without_reaping_process_group() {
        for signaled in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let profile = Process::profile_path(root.path());
            std::fs::create_dir(&profile).unwrap();
            let mut command = Command::new("/bin/sh");
            command.args([
                "-c",
                if signaled {
                    "read line; sleep 30"
                } else {
                    "read line; exit 42"
                },
            ]);
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut owned = OwnedChild::spawn(&mut command).unwrap();
            let mut stderr = owned.child.stderr.take().unwrap();
            let mut process = Process::test_process(
                owned,
                profile.clone(),
                tokio::spawn(async move {
                    tokio::io::copy(&mut stderr, &mut tokio::io::sink())
                        .await
                        .unwrap();
                }),
            );
            process.observe().await.unwrap();
            assert_eq!(
                process.observe_exit(),
                Some(crate::browser::lifecycle::ProcessExit::Running)
            );
            if signaled {
                let pid = libc::pid_t::try_from(process.owned.child.id().unwrap()).unwrap();
                // SAFETY: Sends SIGKILL to this test's own unreaped direct child.
                assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
            } else {
                drop(process.owned.child.stdin.take());
            }
            let exit = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                loop {
                    if let Some(exit) = process.observe_exit()
                        && !matches!(exit, crate::browser::lifecycle::ProcessExit::Running)
                    {
                        break exit;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            if signaled {
                assert_eq!(
                    exit,
                    crate::browser::lifecycle::ProcessExit::Signaled {
                        signal: libc::SIGKILL,
                        signal_name: Some("SIGKILL"),
                    }
                );
            } else {
                assert_eq!(
                    exit,
                    crate::browser::lifecycle::ProcessExit::Exited { exit_code: 42 }
                );
            }
            // Non-reaping observation must leave the child ID intact for shutdown().
            assert!(process.owned.child.id().is_some());
            let deadline = Instant::now() + std::time::Duration::from_secs(2);
            process.shutdown(None, deadline).await.unwrap();
            assert!(!profile.exists());
            assert!(process.observe_exit().is_none());
        }
    }

    #[cfg(unix)]
    async fn assert_reaped_after_backend_loss(descendant_survives: bool) {
        let root = tempfile::tempdir().unwrap();
        let profile = Process::profile_path(root.path());
        std::fs::create_dir(&profile).unwrap();
        let mut command = Command::new("/bin/sh");
        // The descendant holds stderr open after the process group leader exits.
        let script = if descendant_survives {
            "read line; sleep 5 >/dev/null & exit 0"
        } else {
            "read line; exit 0"
        };
        command.args(["-c", script]);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut owned = OwnedChild::spawn(&mut command).unwrap();
        let mut stdout = owned.child.stdout.take().unwrap();
        let mut stderr = owned.child.stderr.take().unwrap();
        let mut process = Process::test_process(
            owned,
            profile.clone(),
            tokio::spawn(async move {
                tokio::io::copy(&mut stderr, &mut tokio::io::sink())
                    .await
                    .unwrap();
            }),
        );
        process.observe().await.unwrap();
        drop(process.owned.child.stdin.take());
        assert_eq!(stdout.read(&mut [0]).await.unwrap(), 0);
        if !descendant_survives {
            // Observe exit without waiting on the Child, which would reap it.
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while !process.witnesses.released().unwrap() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(process.owned.child.id().is_some());
        }
        let (local, remote) = tokio::io::duplex(64);
        let (reader, writer) = tokio::io::split(local);
        let (connection, mut events) = super::super::connection::pipe::open(reader, writer);
        drop(remote);
        assert!(events.next().await.is_none());
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        process.shutdown(Some(&connection), deadline).await.unwrap();
        assert!(!profile.exists());
        process.shutdown(Some(&connection), deadline).await.unwrap();
    }
    #[test]
    fn browser_socks_native_launch_owns_the_pinned_dns_rule_without_credentials() {
        for scheme in ["socks4", "socks5"] {
            let proxy:ContextProxy=serde_json::from_value(serde_json::json!({"server":format!("{scheme}://AcmeIgnored:example@127.0.0.1:1080/ignored"),"bypass":" .example.com "})).unwrap();
            let command = launch_command(
                Path::new("/private/Acme/chrome"),
                Path::new("/private/Acme/profile"),
                Mode::Headless,
                Some(&proxy),
                &LaunchScope::default(),
            )
            .unwrap();
            let args = command
                .as_std()
                .get_args()
                .map(|value| value.to_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                args.iter()
                    .filter(|value| value.starts_with("--host-resolver-rules="))
                    .copied()
                    .collect::<Vec<_>>(),
                if scheme == "socks5" {
                    vec!["--host-resolver-rules=\"MAP * ~NOTFOUND , EXCLUDE 127.0.0.1\""]
                } else {
                    vec![]
                }
            );
            assert!(args.contains(&format!("--proxy-server={scheme}://127.0.0.1:1080").as_str()));
            assert!(args.contains(&"--proxy-bypass-list=*.example.com;<-loopback>"));
            assert!(!args.iter().any(|value| value.contains("AcmeIgnored")
                || value.contains("example@")
                || value.contains("ignored")));
        }
    }
    #[test]
    fn launch_proxy_native_flags_normalize_authority_without_exposing_credentials() {
        for (bypass, expected) in [
            (None, "<-loopback>"),
            (Some(" localhost , 127.0.0.1 "), "localhost;127.0.0.1"),
            (
                Some(" .example.com , acme.test "),
                "*.example.com;acme.test;<-loopback>",
            ),
        ] {
            let proxy:ContextProxy=serde_json::from_value(serde_json::json!({"server":"http://AcmeIgnored:private@127.0.0.1:8080/ignored?Acme=1","bypass":bypass,"username":"Acme global","password":"global example"})).unwrap();
            for mode in [Mode::Headless, Mode::Headed] {
                let command = launch_command(
                    Path::new("/private/Acme/chrome"),
                    Path::new("/private/Acme/profile"),
                    mode,
                    Some(&proxy),
                    &LaunchScope::default(),
                )
                .unwrap();
                let args = command
                    .as_std()
                    .get_args()
                    .map(|value| value.to_str().unwrap())
                    .collect::<Vec<_>>();
                assert!(args.contains(&"--proxy-server=http://127.0.0.1:8080"));
                assert!(args.contains(&format!("--proxy-bypass-list={expected}").as_str()));
                for private in [
                    "AcmeIgnored",
                    "private@",
                    "Acme global",
                    "global example",
                    "ignored?",
                    "Acme=1",
                ] {
                    assert!(!args.iter().any(|arg| arg.contains(private)));
                }
            }
        }
    }
    #[test]
    fn chrome_launch_leaves_the_first_page_to_cdp() {
        for mode in [Mode::Headed, Mode::Headless] {
            let command = launch_command(
                Path::new("/private/Acme/chrome"),
                Path::new("/private/Acme/profile"),
                mode,
                None,
                &LaunchScope::default(),
            )
            .unwrap();
            let args = command.as_std().get_args().collect::<Vec<_>>();
            assert!(args.contains(&std::ffi::OsStr::new("--no-startup-window")));
            assert!(
                args.iter()
                    .all(|arg| arg.as_encoded_bytes().starts_with(b"--"))
            );
        }
    }

    #[cfg(feature = "acceptance-browser-lifecycle")]
    #[tokio::test]
    async fn native_http_state_hidden_target_identity_diagnostic() {
        use futures_util::FutureExt;
        use serde_json::json;
        use std::time::Duration;
        assert!(std::env::var_os("TESTRUN_BROWSER_ROOT").is_some());
        for mode in [Mode::Headless, Mode::Headed] {
            let root = tempfile::tempdir().unwrap();
            let bundle = crate::browser::preparation::prepare_chrome(|_| {})
                .await
                .unwrap();
            let profile = Process::profile_path(root.path());
            crate::artifacts::directory(&profile).unwrap();
            let mut process = Process::spawn(
                bundle,
                profile,
                mode,
                None,
                media_fixtures::Staged::default(),
                false,
                LaunchScope::default(),
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            let (connection, mut events) = process.connect(deadline).await.unwrap();
            let result = std::panic::AssertUnwindSafe(async {
                super::super::Bootstrap::initialize(&connection, crate::browser::preparation::CHROME_VERSION, deadline).await.unwrap();
                let context = connection.call(None,"Target.createBrowserContext",json!({}),super::super::Lane::Ordinary,deadline).await.unwrap();
                connection.call(None,"Target.setAutoAttach",json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true,"filter":[{"type":"page"},{"exclude":true}]}),super::super::Lane::Ordinary,deadline).await.unwrap();
                while events.try_next().is_some() {}
                let created = connection.call(None,"Target.createTarget",json!({"url":"about:blank#testrun-storage-probe","browserContextId":context["browserContextId"],"hidden":true,"background":true}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let mut observed = Vec::new();
                while let Some(item) = events.try_next() {
                    if let super::super::EventItem::Event(event) = item
                        && event.method.starts_with("Target.") {
                        observed.push(json!({"method":event.method,"params":event.params}));
                    }
                }
                let info = connection.call(None,"Target.getTargetInfo",json!({"targetId":created["targetId"]}),super::super::Lane::Ordinary,deadline).await.unwrap();
                eprintln!("{mode:?} hidden-target reply={created}; pre-reply events={observed:?}; info={info}");
                assert!(created["targetId"].is_string());
                assert_eq!(info["targetInfo"]["targetId"],created["targetId"]);
                assert_eq!(info["targetInfo"]["browserContextId"],context["browserContextId"]);
                assert_eq!(info["targetInfo"]["type"],"other");
                assert_eq!(info["targetInfo"]["attached"],false);
                let attached = connection.call(None,"Target.attachToTarget",json!({"targetId":created["targetId"],"flatten":true}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let attached = attached["sessionId"].as_str().unwrap();
                connection.call(Some(attached),"Page.enable",json!({}),super::super::Lane::Ordinary,deadline).await.unwrap();
                connection.call(Some(attached),"Runtime.enable",json!({}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let close_started = Instant::now();
                let close = connection.call(None,"Target.closeTarget",json!({"targetId":created["targetId"]}),super::super::Lane::Ordinary,deadline).await;
                let after = connection.call(None,"Target.getTargets",json!({}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let present = after["targetInfos"].as_array().unwrap().iter().any(|info|info["targetId"]==created["targetId"]);
                eprintln!("{mode:?} root-created hidden close={close:?}; stillPresent={present}");
                let observation_end = deadline.min(Instant::now()+Duration::from_secs(2));
                let destroyed = loop {
                    match tokio::time::timeout_at(observation_end,events.next()).await {
                        Ok(Some(super::super::EventItem::Event(event))) if event.method=="Target.targetDestroyed" && event.params["targetId"]==created["targetId"] => break true,
                        Ok(Some(_))=>{},
                        _=>break false,
                    }
                };
                let after_wait = connection.call(None,"Target.getTargets",json!({}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let still_present = after_wait["targetInfos"].as_array().unwrap().iter().any(|info|info["targetId"]==created["targetId"]);
                eprintln!("{mode:?} attached root hidden destroyedEvent={destroyed}; stillPresentAfterObservation={still_present}; elapsedMs={}",close_started.elapsed().as_millis());
                let owner = connection.call(None,"Target.attachToBrowserTarget",json!({}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let owner = owner["sessionId"].as_str().unwrap();
                let owned = connection.call(Some(owner),"Target.createTarget",json!({"url":"about:blank","browserContextId":context["browserContextId"],"hidden":true,"background":true}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let close = connection.call(None,"Target.closeTarget",json!({"targetId":owned["targetId"]}),super::super::Lane::Ordinary,deadline).await;
                let before_detach = connection.call(None,"Target.getTargets",json!({}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let present_before = before_detach["targetInfos"].as_array().unwrap().iter().any(|info|info["targetId"]==owned["targetId"]);
                let detached = connection.call(None,"Target.detachFromTarget",json!({"sessionId":owner}),super::super::Lane::Control,deadline).await;
                let after = connection.call(None,"Target.getTargets",json!({}),super::super::Lane::Ordinary,deadline).await.unwrap();
                let present_after = after["targetInfos"].as_array().unwrap().iter().any(|info|info["targetId"]==owned["targetId"]);
                eprintln!("{mode:?} session-created hidden close={close:?}; presentBeforeDetach={present_before}; detach={detached:?}; presentAfterDetach={present_after}");
                assert!(detached.is_ok());
                assert!(!present_after,"Creator-session release must close its hidden target");
            }).catch_unwind().await;
            let closed = process
                .shutdown(Some(&connection), Instant::now() + Duration::from_secs(30))
                .await;
            assert!(closed.is_ok(), "{closed:?}");
            if let Err(panic) = result {
                std::panic::resume_unwind(panic);
            }
        }
    }
    #[test]
    fn both_launch_modes_keep_credentials_inside_the_disposable_profile() {
        let profile = Path::new("/private/acme/chrome-profile");
        let executable = Path::new("/private/acme/Chrome for Testing");
        for mode in [Mode::Headless, Mode::Headed] {
            let command =
                launch_command(executable, profile, mode, None, &LaunchScope::default()).unwrap();
            let command = command.as_std();
            assert_eq!(command.get_program(), executable);
            assert_eq!(command.get_current_dir(), Some(profile));
            let args = command.get_args().collect::<Vec<_>>();
            assert!(args.contains(&std::ffi::OsStr::new("--use-mock-keychain")));
            assert!(args.contains(&std::ffi::OsStr::new("--password-store=basic")));
            assert!(args.contains(&std::ffi::OsStr::new("--force-color-profile=srgb")));
            assert!(args.contains(&std::ffi::OsStr::new("--enable-features=WebMCP")));
            for flag in [
                "--disable-background-timer-throttling",
                "--disable-backgrounding-occluded-windows",
                "--disable-renderer-backgrounding",
            ] {
                assert!(args.contains(&std::ffi::OsStr::new(flag)));
            }
            assert!(args.contains(&std::ffi::OsStr::new(
                "--user-data-dir=/private/acme/chrome-profile"
            )));
            assert_eq!(
                args.contains(&std::ffi::OsStr::new("--headless=new")),
                mode == Mode::Headless
            );
            let environment = command
                .get_envs()
                .collect::<std::collections::BTreeMap<_, _>>();
            assert_eq!(
                environment.get(std::ffi::OsStr::new("HOME")),
                Some(&Some(profile.as_os_str()))
            );
            #[cfg(target_os = "linux")]
            for key in [
                "DISPLAY",
                "WAYLAND_DISPLAY",
                "XAUTHORITY",
                "XDG_RUNTIME_DIR",
            ] {
                let expected = if mode == Mode::Headed {
                    std::env::var_os(key)
                } else {
                    None
                };
                let value = environment.get(std::ffi::OsStr::new(key)).and_then(|v| *v);
                assert_eq!(value, expected.as_deref());
            }
        }
    }
}
