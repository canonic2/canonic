//! PTY relay frames and the session-leader helper that executes a shell command.
//!
//! Frames are one kind byte, a big-endian u32 length and the payload. The client
//! sends its attach token first, then data and resize frames; the guard sends data.

use crate::workspaces::model::{Error, Result};
#[cfg(unix)]
use std::io::{self, Read, Write};

#[cfg(unix)]
pub(crate) const TOKEN: u8 = 0;
#[cfg(unix)]
pub(crate) const DATA: u8 = 1;
#[cfg(unix)]
pub(crate) const RESIZE: u8 = 2;
#[cfg(unix)]
pub(crate) const STDERR: u8 = 3;
#[cfg(unix)]
pub(crate) const INPUT_END: u8 = 4;
/// Largest frame payload in either direction.
#[cfg(any(unix, test))]
pub(crate) const MAX_FRAME: usize = 64 * 1024;

#[cfg(unix)]
pub(crate) fn write_frame(mut writer: impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let length = u32::try_from(payload.len())
        .ok()
        .filter(|n| *n as usize <= MAX_FRAME)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(kind);
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(payload);
    writer.write_all(&frame)
}

/// Reads one frame; `None` means the peer closed the connection between frames.
#[cfg(unix)]
pub(crate) fn read_frame(mut reader: impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0; 5];
    match reader.read_exact(&mut header[..1]) {
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        other => other?,
    }
    reader.read_exact(&mut header[1..])?;
    let length = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame exceeds its bound",
        ));
    }
    let mut payload = vec![0; length];
    reader.read_exact(&mut payload)?;
    Ok(Some((header[0], payload)))
}

#[cfg(unix)]
pub(crate) fn resize(rows: u16, cols: u16) -> [u8; 4] {
    let [a, b] = rows.to_be_bytes();
    let [c, d] = cols.to_be_bytes();
    [a, b, c, d]
}

/// Becomes a session leader with stdin as its controlling terminal, then executes.
///
/// The guard starts this helper with the PTY slave as stdin, stdout and stderr and
/// with the command's environment and working directory already applied. A
/// sandbox profile is applied after the terminal is attached, before exec.
#[cfg(unix)]
pub(crate) fn child(
    program: Option<&str>,
    profile: Option<&str>,
    receipt: Option<&std::path::Path>,
    command: &[String],
) -> Result<()> {
    use crate::interface::trace;
    use std::os::unix::process::CommandExt;
    let setup = trace::span("terminal.helper_setup");
    let (path, arguments) = command
        .split_first()
        .ok_or_else(|| Error::new("terminal_child", "a command is required"))?;
    if let Some(receipt) = receipt {
        await_receipt(receipt)?;
    }
    nix::unistd::setsid().map_err(|_| Error::new("terminal_child", "setsid failed"))?;
    rustix::process::ioctl_tiocsctty(std::io::stdin())
        .map_err(|_| Error::new("terminal_child", "controlling terminal unavailable"))?;
    drop(setup);
    // The trace file belongs to Hub, so emit before applying the application's
    // sandbox and strip the setting from the program's inherited environment.
    trace::finish();
    if let Some(profile) = profile {
        crate::execution::process::sandbox::apply(profile)?;
    }
    let error = std::process::Command::new(path)
        .arg0(program.unwrap_or(path))
        .args(arguments)
        .env_remove(trace::VARIABLE)
        .exec();
    Err(Error::new(
        "terminal_child",
        format!("exec failed: {error}"),
    ))
}

#[cfg(not(unix))]
pub(crate) fn child(
    _program: Option<&str>,
    _profile: Option<&str>,
    _receipt: Option<&std::path::Path>,
    _command: &[String],
) -> Result<()> {
    Err(Error::new(
        "runtime_platform",
        "terminals require a Unix host",
    ))
}

/// Maximum time the terminal helper waits for its guard to durably record
/// its native birth in `report.json` before calling `setsid` and `exec`.
#[cfg(unix)]
const RECEIPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(unix)]
fn await_receipt(path: &std::path::Path) -> Result<()> {
    use crate::execution::process::model::Report;
    use crate::execution::process::native;
    use crate::workspaces::storage;
    use std::time::{Duration, Instant};
    let _waiting = crate::interface::trace::span("terminal.application_receipt");
    let own = native::identity(std::process::id())?
        .ok_or_else(|| Error::new("process_identity", "terminal helper birth unavailable"))?;
    let parent = native::identity(std::os::unix::process::parent_id())?
        .ok_or_else(|| Error::new("process_identity", "terminal guard disappeared"))?;
    // Register the directory watch before the first read so an atomic rename
    // after this point wakes the helper immediately instead of polling.
    let watch = path.parent().and_then(native::DirectoryWatch::new);
    let deadline = Instant::now() + RECEIPT_TIMEOUT;
    let reason = loop {
        let report: Report = storage::decode(&storage::read(path)?)?;
        if report.guard != parent {
            break "guard identity mismatch";
        }
        match report.phase.as_str() {
            "running" if report.application.as_ref() == Some(&own) => return Ok(()),
            "running" => break "guard entered running without matching helper birth",
            "waiting" => {}
            _ => break "guard left waiting phase before publishing helper birth",
        }
        if !native::running(&parent)? {
            break "guard exited before publishing helper birth";
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break "timed out waiting for guard receipt";
        }
        if let Some(watch) = &watch {
            let _ = watch.wait(remaining.min(Duration::from_millis(50)));
        } else {
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    };
    Err(Error::new(
        "terminal_child",
        format!("guard did not publish the terminal helper's native birth before exec ({reason})"),
    ))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::{DATA, MAX_FRAME, read_frame, write_frame};

    #[test]
    #[cfg(target_os = "macos")]
    fn a_terminal_helper_requires_its_exact_birth_and_guard_before_exec() {
        use crate::execution::process::model::Report;
        use crate::execution::process::native;
        use crate::workspaces::storage;
        let directory = assert_fs::TempDir::new().unwrap();
        let path = directory.path().join("report.json");
        let own = native::identity(std::process::id()).unwrap().unwrap();
        let parent = native::identity(std::os::unix::process::parent_id())
            .unwrap()
            .unwrap();
        let mut report: Report = serde_json::from_value(serde_json::json!({
            "generation_id":"fixture", "service":"command", "guard":parent, "phase":"running",
            "application":own, "members":[], "exit_code":null,"signal":null,"healthy":null,"cleaned":false,"issues":[]
        })).unwrap();
        storage::atomic(&path, &storage::encode(&report).unwrap()).unwrap();
        super::await_receipt(&path).unwrap();
        report.phase = "stopping".into();
        storage::atomic(&path, &storage::encode(&report).unwrap()).unwrap();
        assert_eq!(
            super::await_receipt(&path).unwrap_err().code,
            "terminal_child"
        );
        report.phase = "running".into();
        report.application = None;
        storage::atomic(&path, &storage::encode(&report).unwrap()).unwrap();
        assert_eq!(
            super::await_receipt(&path).unwrap_err().code,
            "terminal_child"
        );
        report.application = Some(own);
        report.guard.birth_seconds += 1;
        storage::atomic(&path, &storage::encode(&report).unwrap()).unwrap();
        assert_eq!(
            super::await_receipt(&path).unwrap_err().code,
            "terminal_child"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn terminal_helper_wakes_when_waiting_report_publishes_its_birth() {
        use crate::execution::process::model::Report;
        use crate::execution::process::native;
        use crate::workspaces::storage;
        let directory = assert_fs::TempDir::new().unwrap();
        let path = directory.path().join("report.json");
        let own = native::identity(std::process::id()).unwrap().unwrap();
        let parent = native::identity(std::os::unix::process::parent_id())
            .unwrap()
            .unwrap();
        let waiting: Report = serde_json::from_value(serde_json::json!({
            "generation_id":"fixture", "service":"command", "guard":parent, "phase":"waiting",
            "application":null, "members":[], "exit_code":null,"signal":null,"healthy":null,"cleaned":false,"issues":[]
        })).unwrap();
        storage::atomic(&path, &storage::encode(&waiting).unwrap()).unwrap();
        let publisher_path = path.clone();
        let mut running_report = waiting;
        running_report.phase = "running".into();
        running_report.application = Some(own);
        let publisher = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            storage::atomic(&publisher_path, &storage::encode(&running_report).unwrap()).unwrap();
        });
        super::await_receipt(&path).unwrap();
        publisher.join().unwrap();
    }

    #[test]
    fn frames_round_trip_and_bound_their_length() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, DATA, b"ls\r").unwrap();
        write_frame(&mut bytes, DATA, b"").unwrap();
        let mut reader = bytes.as_slice();
        assert_eq!(
            read_frame(&mut reader).unwrap(),
            Some((DATA, b"ls\r".to_vec()))
        );
        assert_eq!(read_frame(&mut reader).unwrap(), Some((DATA, Vec::new())));
        assert_eq!(read_frame(&mut reader).unwrap(), None);
        assert!(write_frame(Vec::new(), DATA, &vec![0; MAX_FRAME + 1]).is_err());
        let oversized = [DATA, 0, 1, 0, 1];
        assert!(read_frame(oversized.as_slice()).is_err());
        assert!(read_frame([DATA, 0, 0].as_slice()).is_err());
    }
}
