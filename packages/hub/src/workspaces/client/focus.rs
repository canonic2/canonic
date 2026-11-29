//! Bounded local-terminal focus-mode capture and restoration around a relayed child.

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use std::io::{self, IsTerminal, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::time::{Duration, Instant};

/// Restore only a setting the terminal actually reported; unsupported terminals
/// keep their own mode rather than having an enclosing session's mode disabled.
pub(super) struct Mode(Option<(OwnedFd, bool)>);

/// Input read during capture, and a filter for a reply that arrives after it.
pub(super) type Captured = (Mode, Vec<u8>, Option<LateReply>);

impl Mode {
    /// Queries only a raw terminal: in line mode the reply would be echoed and
    /// delivered to the child after the next Enter.
    pub(super) fn capture(raw: bool) -> io::Result<Captured> {
        let stdin = io::stdin();
        if !raw || !stdin.is_terminal() {
            return Ok((Self(None), Vec::new(), None));
        }
        let Some(terminal) = output_terminal() else {
            return Ok((Self(None), Vec::new(), None));
        };
        let query = b"\x1b[?1004$p";
        if rustix::io::write(&terminal, query) != Ok(query.len()) {
            return Ok((Self(None), Vec::new(), None));
        }
        let deadline = Instant::now() + Duration::from_millis(150);
        let mut pending = Vec::new();
        let unanswered = |pending| Ok((Self(None), pending, Some(LateReply::default())));
        loop {
            if let Some((range, mode)) = response(&pending) {
                pending.drain(range);
                return Ok((Self(mode.map(|enabled| (terminal, enabled))), pending, None));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || pending.len() >= 4096 {
                return unanswered(pending);
            }
            let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
            let timeout = PollTimeout::try_from(remaining).unwrap_or(PollTimeout::ZERO);
            match poll(&mut fds, timeout) {
                Ok(0) => return unanswered(pending),
                Err(nix::errno::Errno::EINTR) => continue,
                Err(error) => return Err(io::Error::from_raw_os_error(error as i32)),
                Ok(_) => {}
            }
            if !fds[0]
                .revents()
                .is_some_and(|flags| flags.contains(PollFlags::POLLIN))
            {
                return unanswered(pending);
            }
            let mut bytes = [0; 256];
            match stdin.lock().read(&mut bytes) {
                Ok(0) => return unanswered(pending),
                Ok(count) => pending.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// Open a separate terminal description for advisory writes. Changing the
/// inherited stdout's status flags would also affect the caller's terminal.
fn output_terminal() -> Option<OwnedFd> {
    use rustix::fs::{Mode, OFlags, fstat, open};
    let stdout = io::stdout();
    let path = nix::unistd::ttyname(&stdout).ok()?;
    let original = fstat(&stdout).ok()?;
    let output = open(
        path,
        OFlags::WRONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let opened = fstat(&output).ok()?;
    (original.st_dev == opened.st_dev && original.st_ino == opened.st_ino).then_some(output)
}

/// Removes an unanswered query's reply from relayed input, for a grace period
/// that starts with the relay so a reply queued during admission is caught.
/// Only a complete report is removed; a trailing start of one (at least
/// `ESC [ ?`) is held for the next read, and all other input passes unchanged.
#[derive(Default)]
pub(super) struct LateReply {
    until: Option<Instant>,
    done: bool,
    held: Vec<u8>,
}

impl LateReply {
    const GRACE: Duration = Duration::from_secs(1);

    pub(super) fn filter(&mut self, input: &[u8]) -> Vec<u8> {
        let mut bytes = std::mem::take(&mut self.held);
        bytes.extend_from_slice(input);
        let until = *self
            .until
            .get_or_insert_with(|| Instant::now() + Self::GRACE);
        if self.done || Instant::now() >= until {
            return bytes;
        }
        if let Some((range, _)) = response(&bytes) {
            bytes.drain(range);
            self.done = true;
            return bytes;
        }
        let keep = (3..=bytes.len().min(10))
            .rev()
            .find(|&length| report_start(&bytes[bytes.len() - length..]))
            .unwrap_or(0);
        self.held = bytes.split_off(bytes.len() - keep);
        bytes
    }
}

fn report_start(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .zip(b"\x1b[?1004;0$y")
        .enumerate()
        .all(|(index, (byte, expected))| {
            if index == 8 {
                (b'0'..=b'4').contains(byte)
            } else {
                byte == expected
            }
        })
}

impl Drop for Mode {
    fn drop(&mut self) {
        if let Some((terminal, enabled)) = &self.0 {
            let _ = rustix::io::write(
                terminal,
                if *enabled {
                    b"\x1b[?1004h"
                } else {
                    b"\x1b[?1004l"
                },
            );
        }
    }
}

fn response(bytes: &[u8]) -> Option<(std::ops::Range<usize>, Option<bool>)> {
    let prefix = b"\x1b[?1004;";
    for (start, window) in bytes.windows(11).enumerate() {
        if &window[..8] == prefix && &window[9..] == b"$y" && (b'0'..=b'4').contains(&window[8]) {
            return Some((
                start..start + 11,
                match window[8] {
                    b'1' | b'3' => Some(true),
                    b'2' | b'4' => Some(false),
                    _ => None,
                },
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{LateReply, response};

    #[test]
    fn a_late_reply_is_removed_even_when_split_and_other_input_passes() {
        let mut late = LateReply::default();
        assert_eq!(late.filter(b"\x1b"), b"\x1b");
        assert_eq!(late.filter(b"\x1b[A"), b"\x1b[A");
        assert_eq!(late.filter(b"ls\x1b[?10"), b"ls");
        assert_eq!(late.filter(b"04;2$y\r"), b"\r");
        // After one reply, a later identical sequence is real input.
        assert_eq!(late.filter(b"\x1b[?1004;2$y"), b"\x1b[?1004;2$y");
        let mut expired = LateReply {
            until: Some(std::time::Instant::now()),
            ..LateReply::default()
        };
        assert_eq!(expired.filter(b"\x1b[?1004;1$y"), b"\x1b[?1004;1$y");
    }

    #[test]
    fn focus_reply_preserves_surrounding_input_and_requires_a_complete_mode_report() {
        let mut bytes = b"typed\x1b[?1004;1$yafter".to_vec();
        let (range, mode) = response(&bytes).unwrap();
        assert_eq!(mode, Some(true));
        bytes.drain(range);
        assert_eq!(bytes, b"typedafter");
        assert_eq!(response(b"\x1b[?1004;2$y").unwrap().1, Some(false));
        assert_eq!(response(b"\x1b[?1004;0$y").unwrap().1, None);
        assert!(response(b"\x1b[?1004;1$").is_none());
        assert!(response(b"\x1b[?1005;1$y").is_none());
    }
}
