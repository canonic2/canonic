//! The write guard: Seatbelt on macOS, Landlock or bubblewrap on Linux.
//!
//! The guard confines writes to the run root (plus declared writable paths
//! and terminal devices) and denies outbound network except loopback, where
//! the allowlist proxy listens. On macOS one process-wide `log stream`
//! monitor receives the kernel's denial messages; each run tags its profile
//! so its denials route back to it as findings. After the program exits a
//! sentinel denial acts as a barrier: once it arrives, every earlier denial
//! of the run has been delivered.

use super::Findings;
#[cfg(any(target_os = "macos", test))]
use super::Violation;
use crate::error::{Error, Result};
use std::path::PathBuf;
use std::sync::OnceLock;

/// The guard implementation a host provides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "Landlock and bubblewrap are Linux guards")
)]
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "Seatbelt is the macOS guard")
)]
pub(crate) enum GuardKind {
    Seatbelt,
    Landlock,
    Bubblewrap,
    None,
}

impl GuardKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Seatbelt => "seatbelt",
            Self::Landlock => "landlock",
            Self::Bubblewrap => "bubblewrap",
            Self::None => "off",
        }
    }
}

/// Whether and how this host can guard writes.
#[derive(Clone, Debug)]
pub(crate) struct Availability {
    pub(crate) kind: GuardKind,
    pub(crate) available: bool,
    /// Whether the guard also enforces the network allowlist.
    pub(crate) network: bool,
    pub(crate) reason: Option<String>,
}

/// The host's guard, probed once per process.
pub(crate) fn availability() -> &'static Availability {
    static PROBE: OnceLock<Availability> = OnceLock::new();
    PROBE.get_or_init(probe)
}

fn probe() -> Availability {
    let unavailable = |reason: &str| Availability {
        kind: GuardKind::None,
        available: false,
        network: false,
        reason: Some(reason.to_owned()),
    };
    if cfg!(target_os = "macos") {
        return if std::path::Path::new(SANDBOX_EXEC).exists() {
            Availability {
                kind: GuardKind::Seatbelt,
                available: true,
                network: true,
                reason: None,
            }
        } else {
            unavailable("sandbox-exec is missing")
        };
    }
    #[cfg(target_os = "linux")]
    {
        let abi = super::landlock::abi();
        if abi >= 1 && super::landlock::helper().is_some() {
            return Availability {
                kind: GuardKind::Landlock,
                available: true,
                network: abi >= 4,
                reason: (abi < 4)
                    .then(|| "Landlock before ABI 4 cannot restrict network".to_owned()),
            };
        }
        if which("bwrap").is_some() {
            return Availability {
                kind: GuardKind::Bubblewrap,
                available: true,
                network: false,
                reason: Some("bubblewrap does not enforce the network allowlist".to_owned()),
            };
        }
        return unavailable("Landlock is unavailable and bubblewrap is not installed");
    }
    #[allow(unreachable_code, reason = "other platforms fall through")]
    if cfg!(windows) {
        unavailable(
            "Windows has no unprivileged write guard; it requires an explicit elevated setup",
        )
    } else {
        unavailable("this platform has no supported write guard")
    }
}

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Finds a program on the host PATH.
pub(crate) fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())
}

/// Wraps `argv` so it runs under the guard.
pub(crate) fn wrap(
    kind: GuardKind,
    argv: Vec<String>,
    writable: &[PathBuf],
    ports: &[u16],
    tag: &str,
) -> Result<Vec<String>> {
    let mut wrapped = Vec::new();
    match kind {
        GuardKind::Seatbelt => {
            wrapped.extend([
                SANDBOX_EXEC.to_owned(),
                "-p".into(),
                seatbelt_profile(writable, ports, tag)?,
                "--".into(),
            ]);
        }
        GuardKind::Landlock => {
            #[cfg(target_os = "linux")]
            {
                let helper = super::landlock::helper().ok_or_else(|| {
                    Error::new(
                        "WRITE_GUARD_UNAVAILABLE",
                        "The Landlock helper is unavailable",
                    )
                })?;
                wrapped.push(helper.to_string_lossy().into_owned());
                wrapped.push("guard-exec".into());
                for path in writable {
                    wrapped.extend(["--write".into(), path.to_string_lossy().into_owned()]);
                }
                for port in ports {
                    wrapped.extend(["--port".into(), port.to_string()]);
                }
                wrapped.push("--".into());
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = ports;
                return Err(Error::new(
                    "WRITE_GUARD_UNAVAILABLE",
                    "Landlock exists only on Linux",
                ));
            }
        }
        GuardKind::Bubblewrap => {
            wrapped.extend(
                [
                    "bwrap",
                    "--ro-bind",
                    "/",
                    "/",
                    "--dev-bind",
                    "/dev",
                    "/dev",
                    "--proc",
                    "/proc",
                    "--die-with-parent",
                ]
                .map(String::from),
            );
            for path in writable {
                let path = path.to_string_lossy().into_owned();
                wrapped.extend(["--bind".into(), path.clone(), path]);
            }
            wrapped.push("--".into());
        }
        GuardKind::None => return Ok(argv),
    }
    wrapped.extend(argv);
    Ok(wrapped)
}

fn sbpl_string(value: &str) -> Result<String> {
    if value.contains('\0') || value.contains('\n') {
        return Err(Error::invalid(
            "A guarded path cannot contain NUL or newline",
        ));
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// Keychain services. A program reaching them would read or change the
/// host user's real keychains, outside the run root and HOME.
const KEYCHAIN_SERVICES: &[&str] = &[
    "com.apple.SecurityServer",
    "com.apple.securityd",
    "com.apple.securityd.xpc",
];

/// System Unix sockets ordinary programs need: name resolution and syslog.
/// Both spellings, since `/var` is a symlink to `/private/var`.
const SYSTEM_SOCKETS: &[&str] = &[
    "/private/var/run/mDNSResponder",
    "/var/run/mDNSResponder",
    "/private/var/run/syslog",
    "/var/run/syslog",
];

/// The Seatbelt profile: allow everything, then deny writes and outbound
/// network outside the allowed set and the keychain services, tagging each
/// denial with `tag`.
pub(crate) fn seatbelt_profile(writable: &[PathBuf], ports: &[u16], tag: &str) -> Result<String> {
    let tag = sbpl_string(tag)?;
    let mut allowed = String::new();
    let mut sockets = String::new();
    for path in writable {
        let mut forms = vec![path.clone()];
        if let Ok(real) = path.canonicalize()
            && real != *path
        {
            forms.push(real);
        }
        for form in forms {
            let quoted = sbpl_string(&form.to_string_lossy())?;
            allowed.push_str(&format!(" (subpath {quoted})"));
            sockets.push_str(&format!(" (remote unix-socket (subpath {quoted}))"));
        }
    }
    // Unix sockets are an allowlist, not open: a connect to a host daemon's
    // socket (docker.sock, ssh-agent, Testrun's own manager) would let the
    // daemon change host state for the program with no finding. Sockets the
    // program creates inside its allowed paths and the system sockets stay
    // reachable; every other connect is a tagged `network` denial.
    for path in SYSTEM_SOCKETS {
        sockets.push_str(&format!(" (remote unix-socket (path-literal \"{path}\"))"));
    }
    // Loopback TCP only to the proxy and declared service ports, as Landlock
    // does on Linux: any port would reach host daemons (databases, Docker's
    // TCP API, debuggers) and make goals pass on macOS that fail on Linux.
    let loopback: String = ports
        .iter()
        .map(|port| format!(" (remote ip \"localhost:{port}\")"))
        .collect();
    let keychain: String = KEYCHAIN_SERVICES
        .iter()
        .map(|name| format!(" (global-name \"{name}\")"))
        .collect();
    Ok(format!(
        "(version 1)(allow default)\
         (deny mach-lookup{keychain} (with message {tag}))\
         (deny file-write* (with message {tag}))\
         (allow file-write*{allowed} (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\") \
         (literal \"/dev/ptmx\") (literal \"/dev/dtracehelper\") (regex #\"^/dev/ttys[0-9]+$\") (regex #\"^/dev/fd/[0-9]+$\"))\
         (deny network-outbound (with message {tag}))\
         (allow network-outbound{loopback}{sockets})"
    ))
}

/// A run's registration with the violation monitor.
pub(crate) struct Watch {
    #[cfg(target_os = "macos")]
    inner: macos::Registration,
}

impl Watch {
    /// Waits for the run's denials to arrive, then unregisters.
    pub(crate) async fn finish(self) {
        #[cfg(target_os = "macos")]
        self.inner.finish().await;
    }
}

/// Registers `tag` with the host's violation monitor; `None` when the host
/// cannot report denials.
pub(crate) async fn watch(tag: &str, findings: Findings) -> Option<Watch> {
    #[cfg(target_os = "macos")]
    {
        let registration = macos::register(tag, findings).await?;
        Some(Watch {
            inner: registration,
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (tag, findings);
        None
    }
}

/// Parses one kernel denial message into a violation and its tag.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_denial(message: &str) -> Option<(String, Violation)> {
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    static DENIAL: OnceLock<regex::Regex> = OnceLock::new();
    let tag = TAG.get_or_init(|| regex::Regex::new(r"_testrun_[0-9a-f]{32}").unwrap());
    let denial = DENIAL.get_or_init(|| {
        regex::Regex::new(r"Sandbox: (?P<process>.+?)\((?P<pid>\d+)\) deny\(\d+\) (?P<operation>\S+)\s*(?P<target>.*)$")
            .unwrap()
    });
    // The profile's message follows the denial, after a newline; a target
    // path may contain a tag too, so the last one is the route.
    let found = tag.find_iter(message).last()?;
    let stripped = format!("{}{}", &message[..found.start()], &message[found.end()..]);
    let line = stripped.trim().lines().next().unwrap_or_default();
    let captures = denial.captures(line)?;
    let detail = captures["operation"].to_owned();
    let operation = if detail.starts_with("file-write") {
        "write"
    } else if detail.starts_with("network") {
        "network"
    } else if detail == "mach-lookup"
        && KEYCHAIN_SERVICES
            .iter()
            .any(|name| captures["target"].contains(name))
    {
        "keychain"
    } else {
        detail.as_str()
    }
    .to_owned();
    Some((
        found.as_str().to_owned(),
        Violation {
            operation,
            target: captures["target"].trim().to_owned(),
            detail,
            process: Some(format!("{}({})", &captures["process"], &captures["pid"])),
        },
    ))
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{Findings, parse_denial};
    use std::collections::HashMap;
    use std::io::BufRead;
    use std::sync::{Arc, Mutex, Weak};
    use std::time::Duration;

    struct Route {
        findings: Findings,
        sentinel: Option<(String, tokio::sync::oneshot::Sender<()>)>,
    }

    struct Monitor {
        routes: Mutex<HashMap<String, Route>>,
        child: Mutex<std::process::Child>,
        alive: std::sync::atomic::AtomicBool,
    }

    impl Drop for Monitor {
        fn drop(&mut self) {
            let mut child = self
                .child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    static MONITOR: Mutex<Weak<Monitor>> = Mutex::new(Weak::new());

    /// One start attempt at a time: concurrent runs wait for it instead of
    /// each spawning its own `log stream` and probe.
    static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// How long a failed start suppresses retries. A start that fails costs
    /// up to 20 s (header plus probe); without this every later guarded run
    /// would pay it again only to report `violationReporting: false`.
    const RETRY_AFTER: Duration = Duration::from_secs(300);

    static BACKOFF: Backoff = Backoff::new();

    /// Remembers a failed monitor start so later runs skip the attempt
    /// until the back-off period passes.
    pub(super) struct Backoff {
        failed_at: Mutex<Option<std::time::Instant>>,
    }

    impl Backoff {
        pub(super) const fn new() -> Self {
            Self {
                failed_at: Mutex::new(None),
            }
        }

        pub(super) fn blocked(&self, now: std::time::Instant, period: Duration) -> bool {
            self.failed_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some_and(|failed| now.saturating_duration_since(failed) < period)
        }

        pub(super) fn record(&self, now: std::time::Instant, started: bool) {
            *self
                .failed_at
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = (!started).then_some(now);
        }
    }

    fn live_monitor() -> Option<Arc<Monitor>> {
        MONITOR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade()
            .filter(|m| m.alive.load(std::sync::atomic::Ordering::Acquire))
    }

    pub(super) struct Registration {
        monitor: Arc<Monitor>,
        tag: String,
    }

    /// The live monitor, started when none is running. Runs share it while
    /// any holds a registration; the last one to finish stops it.
    async fn monitor() -> Option<Arc<Monitor>> {
        if let Some(monitor) = live_monitor() {
            return Some(monitor);
        }
        let _starting = STARTING.lock().await;
        if let Some(monitor) = live_monitor() {
            return Some(monitor);
        }
        if BACKOFF.blocked(std::time::Instant::now(), RETRY_AFTER) {
            return None;
        }
        let started = start_live().await;
        BACKOFF.record(std::time::Instant::now(), started.is_some());
        let started = started?;
        *MONITOR
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&started);
        Some(started)
    }

    /// Starts `log stream` and proves with a probe denial that it delivers.
    async fn start_live() -> Option<Arc<Monitor>> {
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let started = tokio::task::spawn_blocking(move || start(ready_tx))
            .await
            .ok()??;
        if tokio::time::timeout(Duration::from_secs(10), ready_rx)
            .await
            .is_err()
        {
            return None;
        }
        // The header arrives before the subscription is live; a tagged
        // probe denial coming back proves later denials will be seen.
        let probe = format!("_testrun_{}", uuid::Uuid::new_v4().simple());
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
        let path = sentinel_path(&probe);
        started
            .routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                probe.clone(),
                Route {
                    findings: Findings::default(),
                    sentinel: Some((path.clone(), done_tx)),
                },
            );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut attempt = 0u32;
        let live = loop {
            // The sandbox suppresses repeated identical reports, so each
            // attempt denies a new path under the routed prefix.
            attempt += 1;
            touch_sentinel(&format!("{path}-{attempt}"), &probe).await;
            match tokio::time::timeout(Duration::from_millis(250), &mut done_rx).await {
                Ok(_) => break true,
                Err(_) if tokio::time::Instant::now() >= deadline => break false,
                Err(_) => {}
            }
        };
        started
            .routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&probe);
        live.then_some(started)
    }

    fn start(ready: tokio::sync::oneshot::Sender<()>) -> Option<Arc<Monitor>> {
        let mut child = std::process::Command::new("/usr/bin/log")
            .args([
                "stream",
                "--style",
                "ndjson",
                "--predicate",
                "eventMessage CONTAINS \"_testrun_\"",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let monitor = Arc::new(Monitor {
            routes: Mutex::default(),
            child: Mutex::new(child),
            alive: std::sync::atomic::AtomicBool::new(true),
        });
        let weak = Arc::downgrade(&monitor);
        std::thread::Builder::new()
            .name("testrun-guard-monitor".into())
            .spawn(move || {
                let mut ready = Some(ready);
                for line in std::io::BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    // The first line is the stream's own header.
                    if let Some(ready) = ready.take() {
                        let _ = ready.send(());
                    }
                    let Some(monitor) = weak.upgrade() else { break };
                    let message = serde_json::from_str::<serde_json::Value>(&line)
                        .ok()
                        .and_then(|event| event["eventMessage"].as_str().map(str::to_owned));
                    if let Some((tag, violation)) = message.as_deref().and_then(parse_denial) {
                        let mut routes = monitor
                            .routes
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(route) = routes.get_mut(&tag) {
                            let sentinel = route
                                .sentinel
                                .as_ref()
                                .is_some_and(|(path, _)| violation.target.contains(path.as_str()));
                            if sentinel {
                                if let Some((_, done)) = route.sentinel.take() {
                                    let _ = done.send(());
                                }
                            } else {
                                route.findings.push(violation);
                            }
                        }
                    }
                }
                if let Some(monitor) = weak.upgrade() {
                    monitor
                        .alive
                        .store(false, std::sync::atomic::Ordering::Release);
                }
            })
            .ok()?;
        Some(monitor)
    }

    fn sentinel_path(tag: &str) -> String {
        let directory = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        directory
            .join(format!("testrun-sentinel{tag}"))
            .to_string_lossy()
            .into_owned()
    }

    /// Makes a denied write tagged `tag`, which the monitor routes as a barrier.
    async fn touch_sentinel(path: &str, tag: &str) -> bool {
        let profile = format!(
            "(version 1)(allow default)(deny file-write* (literal \"{path}\") (with message \"{tag}\"))"
        );
        tokio::process::Command::new(super::SANDBOX_EXEC)
            .args(["-p", &profile, "/usr/bin/touch", path])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .is_ok()
    }

    pub(super) async fn register(tag: &str, findings: Findings) -> Option<Registration> {
        let monitor = monitor().await?;
        monitor
            .routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                tag.to_owned(),
                Route {
                    findings,
                    sentinel: None,
                },
            );
        Some(Registration {
            monitor,
            tag: tag.to_owned(),
        })
    }

    impl Registration {
        pub(super) async fn finish(self) {
            let path = sentinel_path(&self.tag);
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            if let Some(route) = self
                .monitor
                .routes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(&self.tag)
            {
                route.sentinel = Some((path.clone(), done_tx));
            }
            // The log delivers in order, so the sentinel arriving means the
            // run's own denials arrived before it.
            if touch_sentinel(&path, &self.tag).await {
                let _ = tokio::time::timeout(Duration::from_secs(3), done_rx).await;
            }
            self.monitor
                .routes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&self.tag);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tagged_denials() {
        let tag = format!("_testrun_{}", "a".repeat(32));
        let (found, violation) = parse_denial(&format!(
            "Sandbox: touch(4242) deny(1) file-write-create /private/tmp/acme.txt {tag}"
        ))
        .unwrap();
        assert_eq!(found, tag);
        assert_eq!(violation.operation, "write");
        assert_eq!(violation.target, "/private/tmp/acme.txt");
        assert_eq!(violation.process.as_deref(), Some("touch(4242)"));
        let (_, network) = parse_denial(&format!(
            "{tag} Sandbox: curl(7) deny(1) network-outbound 93.184.215.14:443"
        ))
        .unwrap();
        assert_eq!(network.operation, "network");
        assert!(parse_denial("Sandbox: touch(1) deny(1) file-write-create /x").is_none());
        let (_, keychain) = parse_denial(&format!(
            "Sandbox: security(8) deny(1) mach-lookup com.apple.SecurityServer\n{tag}"
        ))
        .unwrap();
        assert_eq!(keychain.operation, "keychain");
        assert_eq!(keychain.target, "com.apple.SecurityServer");
        // The kernel puts the message on its own line; paths may hold a tag.
        let (found, sentinel) = parse_denial(&format!(
            "Sandbox: touch(9) deny(1) file-write-create /tmp/sentinel{tag}-1\n{tag}"
        ))
        .unwrap();
        assert_eq!(found, tag);
        assert_eq!(sentinel.target, format!("/tmp/sentinel{tag}-1"));
    }

    #[test]
    fn profile_quotes_paths() {
        let profile =
            seatbelt_profile(&[PathBuf::from("/tmp/acme \"root\"")], &[], "_testrun_x").unwrap();
        assert!(profile.contains("(subpath \"/tmp/acme \\\"root\\\"\")"));
        assert!(seatbelt_profile(&[PathBuf::from("/tmp/a\nb")], &[], "t").is_err());
    }

    /// A loopback port is reachable only when it is the proxy's or a
    /// declared service's.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn seatbelt_allows_only_declared_loopback_ports() {
        let root = tempfile::tempdir().unwrap();
        let declared = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let declared_port = declared.local_addr().unwrap().port();
        let tag = format!("_testrun_{}", uuid::Uuid::new_v4().simple());
        let connect = |port: u16| {
            let argv = wrap(
                GuardKind::Seatbelt,
                vec![
                    "/usr/bin/perl".into(),
                    "-MIO::Socket::INET".into(),
                    "-e".into(),
                    "exit(IO::Socket::INET->new(PeerAddr => '127.0.0.1', PeerPort => $ARGV[0]) ? 0 : 1)".into(),
                    port.to_string(),
                ],
                &[root.path().to_owned()],
                &[declared_port],
                &tag,
            )
            .unwrap();
            std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .status()
                .unwrap()
                .success()
        };
        assert!(connect(declared_port), "a declared port is reachable");
        assert!(
            !connect(other.local_addr().unwrap().port()),
            "an undeclared loopback port is blocked"
        );
    }

    /// The macOS acceptance check: a write outside the run root is blocked,
    /// reported with its path and changes nothing.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn seatbelt_blocks_and_reports_outside_writes() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let outside = base.path().canonicalize().unwrap().join("outside.txt");
        let inside = root.join("inside.txt");
        let tag = format!("_testrun_{}", uuid::Uuid::new_v4().simple());
        let findings = Findings::default();
        let Some(watch) = watch(&tag, findings.clone()).await else {
            panic!("the violation monitor did not start");
        };
        let script = format!(
            "echo in > '{}'; echo out > '{}'; exit 0",
            inside.display(),
            outside.display()
        );
        let argv = wrap(
            GuardKind::Seatbelt,
            vec!["/bin/sh".into(), "-c".into(), script],
            std::slice::from_ref(&root),
            &[],
            &tag,
        )
        .unwrap();
        let status = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status()
            .unwrap();
        assert!(status.success());
        watch.finish().await;
        assert!(inside.exists());
        assert!(!outside.exists(), "the guard blocked the outside write");
        let violations = findings.snapshot();
        assert!(
            violations
                .iter()
                .any(|v| v.operation == "write" && v.target.ends_with("outside.txt")),
            "{violations:?}"
        );
    }

    /// A failed monitor start suppresses retries for the back-off period,
    /// and a later success clears it.
    #[cfg(target_os = "macos")]
    #[test]
    fn failed_monitor_start_backs_off() {
        use std::time::{Duration, Instant};
        let backoff = macos::Backoff::new();
        let period = Duration::from_secs(300);
        let now = Instant::now();
        assert!(!backoff.blocked(now, period));
        backoff.record(now, false);
        assert!(backoff.blocked(now + Duration::from_secs(1), period));
        assert!(!backoff.blocked(now + period, period));
        backoff.record(now + period, true);
        assert!(!backoff.blocked(now + period, period));
    }

    /// A host daemon's Unix socket is out of reach and the attempt is a
    /// `network` finding; sockets inside the run root and name resolution's
    /// system socket stay reachable.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn seatbelt_blocks_and_reports_outside_unix_sockets() {
        // Socket paths are limited to 104 bytes, beyond most TMPDIRs.
        let base = tempfile::Builder::new()
            .prefix("tr")
            .tempdir_in("/private/tmp")
            .unwrap();
        let base_path = base.path().to_owned();
        let root = base_path.join("root");
        std::fs::create_dir(&root).unwrap();
        let outside = base_path.join("daemon.sock");
        let inside = root.join("own.sock");
        let _daemon = std::os::unix::net::UnixListener::bind(&outside).unwrap();
        let _own = std::os::unix::net::UnixListener::bind(&inside).unwrap();
        let tag = format!("_testrun_{}", uuid::Uuid::new_v4().simple());
        let findings = Findings::default();
        let Some(watch) = watch(&tag, findings.clone()).await else {
            panic!("the violation monitor did not start");
        };
        let connect = |path: &std::path::Path| {
            let argv = wrap(
                GuardKind::Seatbelt,
                vec![
                    "/usr/bin/perl".into(),
                    "-MIO::Socket::UNIX".into(),
                    "-e".into(),
                    "exit(IO::Socket::UNIX->new(Peer => $ARGV[0]) ? 0 : 1)".into(),
                    path.to_string_lossy().into_owned(),
                ],
                std::slice::from_ref(&root),
                &[],
                &tag,
            )
            .unwrap();
            std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .status()
                .unwrap()
                .success()
        };
        let reached_inside = connect(&inside);
        let reached_resolver = connect(std::path::Path::new("/var/run/mDNSResponder"));
        let reached_outside = connect(&outside);
        watch.finish().await;
        assert!(reached_inside, "a socket inside the run root is reachable");
        assert!(reached_resolver, "the name resolution socket is reachable");
        assert!(!reached_outside, "the guard blocked the daemon socket");
        let violations = findings.snapshot();
        assert!(
            violations
                .iter()
                .any(|v| v.operation == "network" && v.target.contains("daemon.sock")),
            "{violations:?}"
        );
        assert!(
            !violations
                .iter()
                .any(|v| v.target.contains("own.sock") || v.target.contains("mDNSResponder")),
            "{violations:?}"
        );
    }

    /// The host user's keychains are out of reach and the attempt is a
    /// finding.
    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn seatbelt_blocks_and_reports_keychain_access() {
        let root = tempfile::tempdir().unwrap();
        let tag = format!("_testrun_{}", uuid::Uuid::new_v4().simple());
        let findings = Findings::default();
        let Some(watch) = watch(&tag, findings.clone()).await else {
            panic!("the violation monitor did not start");
        };
        let argv = wrap(
            GuardKind::Seatbelt,
            vec![
                "/usr/bin/security".into(),
                "find-generic-password".into(),
                "-s".into(),
                "acme-testrun-probe".into(),
            ],
            &[root.path().to_owned()],
            &[],
            &tag,
        )
        .unwrap();
        let output = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        assert!(!output.status.success());
        watch.finish().await;
        let violations = findings.snapshot();
        assert!(
            violations.iter().any(|v| v.operation == "keychain"),
            "{violations:?}: {output:?}"
        );
    }
}
