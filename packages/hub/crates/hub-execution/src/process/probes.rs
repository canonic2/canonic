//! Bounded local HTTP/TCP health observations associated with owned process groups.

use super::{model::Native, native};
use canonic_hub_foundation::{Error, Result};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};

/// Dev servers may be busy compiling when a probe arrives. Keep attempts
/// bounded without requiring a subsecond response from a loaded local stack.
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// One owned in-flight answer; the coordinator only polls completed work.
#[derive(Default)]
pub struct Answer(Option<std::thread::JoinHandle<Result<()>>>);

impl Answer {
    /// # Panics
    /// Panics if the owned probe is absent after scheduling it.
    pub fn poll(&mut self, port: u16, path: Option<&str>, timeout: Duration) -> Option<Result<()>> {
        if self.0.is_none() {
            let path = path.map(str::to_owned);
            let deadline = Instant::now() + timeout.min(IO_TIMEOUT);
            self.0 = Some(std::thread::spawn(move || {
                answer_until(port, path.as_deref(), deadline)
            }));
        }
        if !self.0.as_ref().expect("scheduled probe").is_finished() {
            return None;
        }
        Some(
            self.0
                .take()
                .expect("finished probe")
                .join()
                .unwrap_or_else(|_| {
                    Err(Error::new("runtime_probe", "network probe worker failed"))
                }),
        )
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            let _ = task.join();
        }
    }
}

pub fn http_target(url: &str) -> Result<(u16, String)> {
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        Error::new(
            "runtime_probe",
            "HTTP readiness requires plain HTTP on IPv4 loopback",
        )
    })?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (host, port) = authority.rsplit_once(':').unwrap_or((authority, "80"));
    if !matches!(host, "127.0.0.1" | "localhost") || path.chars().any(char::is_control) {
        return Err(Error::new(
            "runtime_probe",
            "HTTP readiness must target literal loopback without control characters",
        ));
    }
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| Error::new("runtime_probe", "HTTP readiness port is invalid"))?;
    Ok((port, format!("/{path}")))
}

/// Returns `None` when the application answered but listener ownership could not
/// be observed within its budget.
pub fn network(port: u16, path: Option<&str>, guard: &Native) -> Result<Option<bool>> {
    answer(port, path)?;
    network_health(ownership(port, guard)?)
}

/// Interpret fresh listener evidence obtained after the network answer.
pub fn network_health(status: &str) -> Result<Option<bool>> {
    Ok(match status {
        "unobserved" => None,
        "verified" | "verified_ipv6" => Some(true),
        status => {
            return Err(Error::new(
                "runtime_probe",
                format!("native listener ownership: {status}"),
            ));
        }
    })
}

/// Checks a loopback connection and, for HTTP, a 2xx status. This proves
/// nothing about which process listens. Bodies, compression and transfer framing do not
/// affect acceptance. Rejections contain transport/status evidence, never bodies.
pub fn answer(port: u16, path: Option<&str>) -> Result<()> {
    answer_until(port, path, Instant::now() + IO_TIMEOUT)
}

/// Marks a probe that ran out of time, as opposed to one that was rejected.
const TIMED_OUT: &str = "probe_timed_out";

fn timed_out(message: impl Into<String>) -> Error {
    let mut error = Error::new("runtime_probe", message);
    error.context.insert(TIMED_OUT.into(), true.into());
    error
}

/// Whether a probe failed only because no answer came in time. A busy server
/// does this; a stopped or failing one refuses or rejects the request.
#[must_use]
pub fn unanswered(error: &Error) -> bool {
    error.context.contains_key(TIMED_OUT)
}

pub fn answer_until(port: u16, path: Option<&str>, deadline: Instant) -> Result<()> {
    let remaining = || {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(timed_out("network probe deadline exceeded"))
        } else {
            Ok(remaining)
        }
    };
    let ipv4 = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let ipv6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
    let (mut stream, address) = match TcpStream::connect_timeout(&ipv4, remaining()?) {
        Ok(stream) => (stream, ipv4),
        Err(error) => (
            TcpStream::connect_timeout(&ipv6, remaining()?)
                .map_err(|_| Error::new("runtime_probe", format!("connect: {}", error.kind())))?,
            ipv6,
        ),
    };
    stream.set_read_timeout(Some(remaining()?))?;
    stream.set_write_timeout(Some(remaining()?))?;
    if let Some(path) = path {
        stream.write_all(
            format!("GET {path} HTTP/1.0\r\nHost: {address}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )?;
        let mut bytes = Vec::with_capacity(1024);
        while !bytes.contains(&b'\n') {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(timed_out("HTTP status-line deadline exceeded"));
            }
            stream.set_read_timeout(Some(remaining))?;
            let mut chunk = [0; 128];
            let count = stream.read(&mut chunk).map_err(|error| {
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) {
                    timed_out("HTTP status-line deadline exceeded")
                } else {
                    Error::new(
                        "runtime_probe",
                        format!("HTTP status-line read: {}", error.kind()),
                    )
                }
            })?;
            if count == 0 || bytes.len() + count > 1024 {
                return Err(Error::new(
                    "runtime_probe",
                    "HTTP status line missing or exceeds 1024 bytes",
                ));
            }
            bytes.extend_from_slice(&chunk[..count]);
        }
        let line = String::from_utf8_lossy(&bytes);
        let mut fields = line.lines().next().unwrap_or_default().split_whitespace();
        let protocol = fields.next();
        let status = fields.next().and_then(|s| s.parse::<u16>().ok());
        if !matches!(protocol, Some("HTTP/1.0" | "HTTP/1.1")) {
            return Err(Error::new("runtime_probe", "invalid HTTP status line"));
        }
        let status =
            status.ok_or_else(|| Error::new("runtime_probe", "invalid HTTP status line"))?;
        if !(200..300).contains(&status) {
            return Err(Error::new(
                "runtime_probe",
                format!("HTTP status {status} rejected; expected 2xx"),
            ));
        }
    }
    Ok(())
}

/// Association requires exact native births from the still-owned anchor group.
pub fn ownership(port: u16, guard: &Native) -> Result<&'static str> {
    ownership_with_members(port, guard, &[])
}

pub fn ownership_with_members(
    port: u16,
    guard: &Native,
    followed: &[Native],
) -> Result<&'static str> {
    if !native::matches(guard)? {
        return Ok("unobservable");
    }
    let mut members = native::group(guard.pid)?;
    members.extend_from_slice(followed);
    // A slow inspection proves nothing either way; it is not ownership evidence.
    let Some(output) = listener_pids(port)? else {
        return Ok("unobserved");
    };
    listener_status(port, &output, &members)
}

fn listener_status(port: u16, output: &[u8], members: &[Native]) -> Result<&'static str> {
    let mut pid = None;
    let mut family = None;
    let mut found = false;
    let mut found_ipv6 = false;
    let mut foreign = false;
    for line in String::from_utf8_lossy(output).lines() {
        if let Some(value) = line.strip_prefix('p') {
            pid = value.parse::<u32>().ok();
        }
        if line.starts_with('f') {
            family = None;
        }
        if let Some(value) = line.strip_prefix('t') {
            family = Some(value);
        }
        if let Some(address) = line.strip_prefix('n') {
            let mut owned = false;
            for member in members.iter().filter(|m| Some(m.pid) == pid) {
                if native::matches(member)? {
                    owned = true;
                    break;
                }
            }
            if family.is_none() {
                return Ok("unobservable");
            }
            let loopback_v6 = family == Some("IPv6") && address == format!("[::1]:{port}");
            let loopback_v4 = family == Some("IPv4") && address == format!("127.0.0.1:{port}");
            if owned && !loopback_v4 && !loopback_v6 {
                return Ok("unsafe_bind");
            }
            if loopback_v4
                || loopback_v6
                || (family == Some("IPv4") && address == format!("*:{port}"))
            {
                found |= !loopback_v6;
                found_ipv6 |= loopback_v6;
                foreign |= !owned;
            }
        }
    }
    Ok(if foreign {
        "foreign"
    } else if found {
        "verified"
    } else if found_ipv6 {
        "verified_ipv6"
    } else {
        "waiting"
    })
}

/// Listener PIDs are diagnostic evidence only and confer no signaling authority.
#[must_use]
pub fn holders(port: u16) -> Vec<u32> {
    let output = listener_pids(port).ok().flatten().unwrap_or_default();
    String::from_utf8_lossy(&output)
        .lines()
        .filter_map(|line| line.strip_prefix('p')?.parse::<u32>().ok())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(all(test, target_os = "macos"))]
mod tests;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
fn listener_pids(port: u16) -> Result<Option<Vec<u8>>> {
    macos::listeners(port, Instant::now() + Duration::from_secs(1))
}

/// Returns `None` when inspection exceeds its one-second budget.
#[cfg(not(target_os = "macos"))]
fn listener_pids(port: u16) -> Result<Option<Vec<u8>>> {
    let mut command = std::process::Command::new("/usr/sbin/lsof");
    command.args([
        "-nP",
        "-a",
        &format!("-iTCP:{port}"),
        "-sTCP:LISTEN",
        "-Fptn",
    ]);
    inspect(command)
}

/// Runs one inspection within one second. Exit status 1 means no match.
#[cfg(any(not(target_os = "macos"), test))]
fn inspect(mut command: std::process::Command) -> Result<Option<Vec<u8>>> {
    use std::process::Stdio;
    let _traced = canonic_hub_foundation::trace::spawn(command.get_program());
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().expect("listener inspection stdout");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = output
            .take(64 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        if let Some(status) = child.try_wait()? {
            if status.code() == Some(1) {
                return Ok(Some(Vec::new()));
            }
            if !status.success() {
                return Err(Error::new(
                    "runtime_probe_observation",
                    "listener inspection failed",
                ));
            }
            let Ok(bytes) = rx.recv_timeout(Duration::from_millis(100)) else {
                return Ok(None);
            };
            let bytes = bytes?;
            if bytes.len() > 64 * 1024 {
                return Err(Error::new(
                    "runtime_probe_observation",
                    "listener inspection output exceeded its bound",
                ));
            }
            return Ok(Some(bytes));
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
