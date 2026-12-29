//! Catalog discovery over a stdio launch: newline-delimited JSON-RPC on the
//! child's standard streams, within one deadline and the catalog byte limit.
//! Discovery owns the child in a Unix process group or a Windows job.

use super::{
    CLOSE_LIMIT, MAX_BYTES, Page, collect_pages, failed, initialize, result_for, tools_list,
};
use crate::integrations::agent_config::{Error, Result};
use serde_json::{Value, json};
use std::{
    io::{BufRead as _, BufReader, Read as _, Write as _},
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
    thread,
    time::{Duration, Instant},
};

/// One deadline for the whole exchange. It includes process startup, which
/// can include a package manager fetching the server.
const TIME_LIMIT: Duration = Duration::from_secs(60);

/// Earlier revisions share the stdio framing and the `tools/list` shape,
/// so their servers can report a catalog too.
const EARLIER_VERSIONS: [&str; 2] = ["2024-11-05", "2025-03-26"];

type Line = std::result::Result<Vec<u8>, &'static str>;

/// Start `command`, collect every tool page and stop the server.
pub(super) fn collect(command: Command) -> Result<Vec<Page>> {
    collect_until(command, Instant::now() + TIME_LIMIT)
}

fn collect_until(mut command: Command, until: Instant) -> Result<Vec<Page>> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let start_failed = |error| failed(&format!("could not start the server ({error})"));
    #[cfg(windows)]
    let (mut child, job) =
        canonic_supervisor_kit::launch::spawn_owned_command(&mut command).map_err(start_failed)?;
    #[cfg(not(windows))]
    let mut child = command.spawn().map_err(start_failed)?;
    let stdin = child.stdin.take().expect("piped input");
    let stdout = child.stdout.take().expect("piped output");
    let (sender, lines) = mpsc::channel();
    let (input, messages) = mpsc::sync_channel(1);
    let (written, writes) = mpsc::channel();
    thread::spawn(move || read_lines(stdout, &sender));
    thread::spawn(move || write_lines(stdin, messages, &written));
    Server {
        child,
        #[cfg(windows)]
        _job: job,
        input: Some(input),
        writes,
        lines,
        until,
    }
    .discover()
}

struct Server {
    child: Child,
    #[cfg(windows)]
    _job: canonic_supervisor_kit::launch::OwnedJob,
    input: Option<SyncSender<Vec<u8>>>,
    writes: Receiver<std::io::Result<()>>,
    lines: Receiver<Line>,
    until: Instant,
}

impl Server {
    fn discover(mut self) -> Result<Vec<Page>> {
        let result = self.exchange();
        let status = self.close_input();
        match (result, status) {
            (Err(Error::CapabilityUnavailable(message)), Some(status)) if !status.success() => {
                Err(Error::CapabilityUnavailable(format!(
                    "{message}. The server process exited with {status}."
                )))
            }
            (result, _) => result,
        }
    }

    fn exchange(&mut self) -> Result<Vec<Page>> {
        let result = self.request(&initialize())?;
        if !result["protocolVersion"].as_str().is_some_and(|version| {
            canonic_mcp_kit::SUPPORTED_PROTOCOL_VERSIONS.contains(&version)
                || EARLIER_VERSIONS.contains(&version)
        }) {
            return Err(failed(
                "server selected an unsupported MCP protocol version",
            ));
        }
        if !result["capabilities"]["tools"].is_object() {
            return Err(failed("server did not advertise tools"));
        }
        self.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        collect_pages(|id, cursor| self.request(&tools_list(id, cursor)))
    }

    /// Observe a natural exit during the existing shutdown grace, before
    /// cleanup can terminate the process and change its exit status.
    fn close_input(&mut self) -> Option<ExitStatus> {
        drop(self.input.take()?);
        let until = Instant::now() + CLOSE_LIMIT;
        while Instant::now() < until {
            if let Some(status) = self.child.try_wait().ok()? {
                return Some(status);
            }
            thread::sleep(Duration::from_millis(10));
        }
        None
    }

    fn send(&mut self, message: &Value) -> Result<()> {
        let mut bytes = message.to_string().into_bytes();
        bytes.push(b'\n');
        let remaining = self.remaining()?;
        self.input
            .as_ref()
            .expect("open server input")
            .try_send(bytes)
            .map_err(|_| failed("the server closed its input"))?;
        match self.writes.recv_timeout(remaining) {
            Ok(Ok(())) => Ok(()),
            Err(RecvTimeoutError::Timeout) => Err(failed("deadline expired")),
            _ => Err(failed("the server closed its input")),
        }
    }

    fn remaining(&self) -> Result<Duration> {
        self.until
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| failed("deadline expired"))
    }

    fn request(&mut self, message: &Value) -> Result<Value> {
        self.send(message)?;
        loop {
            let line = match self.lines.recv_timeout(self.remaining()?) {
                Ok(Ok(line)) => line,
                Ok(Err(reason)) => return Err(failed(reason)),
                Err(RecvTimeoutError::Timeout) => return Err(failed("deadline expired")),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(failed("the server closed its output"));
                }
            };
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let value: Value = serde_json::from_slice(&line)
                .map_err(|_| failed("the server wrote a line that is not JSON-RPC"))?;
            if let Some(method) = value["method"].as_str()
                && value.get("id").is_some()
            {
                // Answer the server's own requests so it never waits on
                // discovery. This client declares no capabilities.
                let id = value["id"].clone();
                self.send(&if method == "ping" {
                    json!({"jsonrpc":"2.0","id":id,"result":{}})
                } else {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})
                })?;
                continue;
            }
            if let Some(result) = result_for(&value, &message["id"])? {
                return Ok(result);
            }
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn stdio_discovery_ends_the_windows_job_when_the_launcher_exits() {
    let marker = tempfile::tempdir().unwrap();
    let pid_file = marker.path().join("child.pid");
    let mut launcher = Command::new("powershell.exe");
    launcher
        .env("ACME_CHILD_PID_FILE", &pid_file)
        .args(["-NoProfile", "-NonInteractive", "-Command", r#"
$ErrorActionPreference = 'Stop'
$child = [Diagnostics.Process]::Start('powershell.exe', '-NoProfile -NonInteractive -Command "Start-Sleep -Seconds 110"')
[IO.File]::WriteAllText($env:ACME_CHILD_PID_FILE, [string]$child.Id)
[void][Console]::ReadLine()
[Console]::WriteLine('{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}')
[void][Console]::ReadLine()
[void][Console]::ReadLine()
[Console]::WriteLine('{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}')
"#]);
    // The child outlives the discovery deadline, so only the job can end it.
    collect(launcher).unwrap();
    let pid: u32 = std::fs::read_to_string(pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let status = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &format!(
            "try {{ $child = [Diagnostics.Process]::GetProcessById({pid}) }} catch [ArgumentException] {{ exit 0 }}; if ($child.WaitForExit(5000)) {{ exit 0 }}; exit 1"
        )])
        .status()
        .unwrap();
    assert!(
        status.success(),
        "server descendant {pid} survived discovery"
    );
}

impl Drop for Server {
    fn drop(&mut self) {
        // Close input on unwind too, then end the owned process tree.
        self.close_input();
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(self.child.id()) {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Keep blocking pipe writes off the deadline-owning thread. Only one write is
/// outstanding. On timeout, process-tree cleanup closes the peer end of the pipe.
fn write_lines(
    mut stdin: ChildStdin,
    messages: Receiver<Vec<u8>>,
    written: &Sender<std::io::Result<()>>,
) {
    for bytes in messages {
        let result = stdin.write_all(&bytes).and_then(|()| stdin.flush());
        let closed = result.is_err();
        if written.send(result).is_err() || closed {
            break;
        }
    }
}

/// Forward output lines until the stream ends, fails or exceeds the
/// catalog byte limit across all lines.
fn read_lines(stdout: ChildStdout, sender: &Sender<Line>) {
    let mut reader = BufReader::new(stdout);
    let mut remaining = MAX_BYTES;
    loop {
        let mut line = Vec::new();
        let next = match (&mut reader)
            .take(remaining + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => Err("the server closed its output"),
            Ok(read) if read as u64 > remaining => Err("responses exceeded the byte limit"),
            Ok(read) => {
                remaining -= read as u64;
                Ok(line)
            }
            Err(_) => Err("could not read the server output"),
        };
        let last = next.is_err();
        if sender.send(next).is_err() || last {
            return;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A shell stand-in for a stdio server, answering each request in turn.
    fn server(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    /// Answers `initialize` with an earlier revision and reads `initialized`.
    const INITIALIZED: &str = r#"read line; printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}}}}'; read line;"#;

    #[test]
    fn stdio_discovery_pages_answers_pings_and_ignores_notifications() {
        let script = format!(
            r#"{INITIALIZED}
read line; printf '%s\n' '{{"jsonrpc":"2.0","method":"notifications/message","params":{{}}}}' '{{"jsonrpc":"2.0","id":"s1","method":"ping"}}'
read pong; case "$pong" in *'"id":"s1"'*'"result"'*) ;; *) exit 9;; esac
printf '%s\n' '' '{{"jsonrpc":"2.0","id":1,"result":{{"tools":[{{"name":"first","inputSchema":{{"type":"object"}}}}],"nextCursor":"more"}}}}'
read line; case "$line" in *'"cursor":"more"'*) ;; *) exit 9;; esac
printf '%s\n' '{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"second","inputSchema":{{"type":"object"}}}}]}}}}'
read line"#
        );
        let pages = collect(server(&script)).unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].tools[0]["name"], "first");
        assert_eq!(pages[1].cursor.as_deref(), Some("more"));
    }

    #[test]
    fn stdio_discovery_refuses_servers_without_tools_or_with_stray_output() {
        let no_tools = r#"read line; printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{}}}'; read line"#;
        let error = collect(server(no_tools)).unwrap_err().to_string();
        assert!(error.contains("did not advertise tools"), "{error}");
        let stray = "read line; echo starting server; read line";
        let error = collect(server(stray)).unwrap_err().to_string();
        assert!(error.contains("not JSON-RPC"), "{error}");
        let exited = collect(server("printf private-mcp-diagnostic >&2; exit 3"))
            .unwrap_err()
            .to_string();
        assert!(
            exited.contains("closed its") || exited.contains("could not read"),
            "{exited}"
        );
        assert!(exited.contains("exit status: 3"), "{exited}");
        assert!(!exited.contains("private-mcp-diagnostic"), "{exited}");
        let missing = collect(Command::new("/nonexistent/acme-mcp"))
            .unwrap_err()
            .to_string();
        assert!(missing.contains("could not start the server"), "{missing}");
    }

    #[test]
    fn stdio_discovery_times_out_when_the_server_stops_reading() {
        let marker = tempfile::tempdir().unwrap();
        let sent = marker.path().join("sent");
        // A large ping ID makes the reply larger than the unread stdin pipe.
        let script = format!(
            r#"{INITIALIZED} read line
awk 'BEGIN {{ printf "{{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":\""; for (i=0; i<1048576; i++) printf "x"; print "\"}}" }}'
touch '{}'; sleep 10"#,
            sent.display()
        );
        let start = Instant::now();
        let error = collect_until(server(&script), start + Duration::from_secs(2)).unwrap_err();
        assert!(sent.exists(), "{error}");
        assert!(error.to_string().contains("deadline expired"), "{error}");
        assert!(start.elapsed() < Duration::from_secs(6), "{error}");
    }

    #[test]
    fn stdio_discovery_ends_the_whole_process_group() {
        let marker = tempfile::tempdir().unwrap();
        let pid_file = marker.path().join("child.pid");
        // A grandchild that ignores closed input must not outlive discovery.
        let script = format!(
            r#"sleep 300 & echo $! > '{}'; {INITIALIZED} read line; printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"tools":[]}}}}'; trap '' HUP; while :; do sleep 1; done"#,
            pid_file.display()
        );
        collect(server(&script)).unwrap();
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok() {
            assert!(
                Instant::now() < until,
                "grandchild {pid} survived discovery"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}
