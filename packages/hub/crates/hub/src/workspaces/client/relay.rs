//! Attached session streams and scoped signal handlers; no lifecycle ownership.

use super::{Result, focus, window};
use crate::execution::process::terminal::{
    DATA, INPUT_END, RESIZE, STDERR, read_frame, resize, write_frame,
};
use std::{
    io::{self, Read},
    os::fd::AsFd,
    os::unix::net::UnixStream,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
pub(super) struct Signals {
    interrupted: Arc<AtomicBool>,
    resized: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
    hungup: Arc<AtomicBool>,
    registrations: Vec<signal_hook::SigId>,
    defaults: Option<DefaultActions>,
}

// signal-hook unregister removes callbacks, not its process-wide handler.
// Keep one conditional default action per signal for use outside relay scopes.
#[derive(Default)]
struct Defaults {
    active: usize,
    enabled: Arc<AtomicBool>,
    registrations: Vec<signal_hook::SigId>,
}

fn defaults() -> &'static std::sync::Mutex<Defaults> {
    static DEFAULTS: std::sync::OnceLock<std::sync::Mutex<Defaults>> = std::sync::OnceLock::new();
    DEFAULTS.get_or_init(|| std::sync::Mutex::new(Defaults::default()))
}

struct DefaultActions;

impl DefaultActions {
    fn acquire() -> Result<Self> {
        let mut state = defaults()
            .lock()
            .map_err(|_| super::Error::new("signal_handler", "signal state is poisoned"))?;
        state.enabled.store(state.active == 0, Ordering::SeqCst);
        let registered = state.registrations.len();
        if registered < 3 {
            for signal in [
                signal_hook::consts::SIGINT,
                signal_hook::consts::SIGTERM,
                signal_hook::consts::SIGHUP,
            ]
            .into_iter()
            .skip(registered)
            {
                let registration = signal_hook::flag::register_conditional_default(
                    signal,
                    Arc::clone(&state.enabled),
                )?;
                state.registrations.push(registration);
            }
        }
        state.active += 1;
        state.enabled.store(false, Ordering::SeqCst);
        Ok(Self)
    }
}

#[cfg(test)]
mod tests;

impl Drop for DefaultActions {
    fn drop(&mut self) {
        if let Ok(mut state) = defaults().lock() {
            state.active -= 1;
            state.enabled.store(state.active == 0, Ordering::SeqCst);
        }
    }
}

impl Signals {
    pub(super) fn register() -> Result<Self> {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM, SIGWINCH};
        let mut signals = Self::default();
        signals.defaults = Some(DefaultActions::acquire()?);
        for (signal, flag) in [
            (SIGINT, &signals.interrupted),
            (SIGWINCH, &signals.resized),
            (SIGTERM, &signals.terminated),
            (SIGHUP, &signals.hungup),
        ] {
            signals
                .registrations
                .push(signal_hook::flag::register(signal, Arc::clone(flag))?);
        }
        Ok(signals)
    }

    pub(super) fn status(&self) -> Option<u8> {
        if self.terminated.load(Ordering::SeqCst) {
            Some(143)
        } else if self.hungup.load(Ordering::SeqCst) {
            Some(129)
        } else if self.interrupted.load(Ordering::SeqCst) {
            Some(130)
        } else {
            None
        }
    }

    fn take_status(&self) -> Option<u8> {
        let terminated = self.terminated.swap(false, Ordering::SeqCst);
        let hungup = self.hungup.swap(false, Ordering::SeqCst);
        let interrupted = self.interrupted.swap(false, Ordering::SeqCst);
        if terminated {
            Some(143)
        } else if hungup {
            Some(129)
        } else if interrupted {
            Some(130)
        } else {
            None
        }
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        for registration in &self.registrations {
            signal_hook::low_level::unregister(*registration);
        }
    }
}

pub(super) fn run(
    stream: UnixStream,
    pending: &[u8],
    mode: (Option<focus::LateReply>, bool),
    signals: &Signals,
    detach_key: Option<u8>,
    stop: impl Fn(&str) -> Result<()>,
) -> Result<Option<u8>> {
    // Workers only hold the socket during wire I/O. Shutdown can close the
    // attachment even when the caller's terminal read or write is stalled.
    let (late, pipe) = mode;
    let control = Arc::new(stream);
    input(Arc::downgrade(&control), pending, late, pipe, detach_key)?;
    // A terminal or pipe can block a write indefinitely. Keep the subscribed
    // signal handlers and attachment shutdown on the foreground thread.
    let (finished, received) = std::sync::mpsc::channel();
    let reader = Arc::downgrade(&control);
    std::thread::spawn(move || {
        let _ = finished.send(output(&reader));
    });
    let result = loop {
        if signals.terminated.load(Ordering::SeqCst) || signals.hungup.load(Ordering::SeqCst) {
            let _ = stop("interrupt");
            break Ok(());
        }
        if signals.interrupted.load(Ordering::SeqCst) {
            if pipe {
                let _ = stop("interrupt");
                break Ok(());
            }
            signals.interrupted.store(false, Ordering::SeqCst);
            let _ = write_frame(&*control, DATA, b"\x03");
        }
        if !pipe && signals.resized.swap(false, Ordering::SeqCst) {
            let size = window();
            let _ = write_frame(&*control, RESIZE, &resize(size.rows, size.cols));
        }
        match received.recv_timeout(Duration::from_millis(100)) {
            Ok(Err(_)) => {
                break stop("output_closed");
            }
            Ok(Ok(())) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    };
    let _ = control.shutdown(std::net::Shutdown::Both);
    drop(control);
    result?;
    // Preserve this signal's exit status while allowing cleanup to settle.
    // Another signal during the following waits is a fresh interruption.
    Ok(signals.take_status())
}

fn output(reader: &Weak<UnixStream>) -> io::Result<()> {
    let stdout = io::stdout();
    let stderr = io::stderr();
    while let Some((kind, bytes)) = reader
        .upgrade()
        .and_then(|stream| read_frame(&*stream).ok().flatten())
    {
        let sink = match kind {
            DATA => stdout.as_fd(),
            STDERR => stderr.as_fd(),
            _ => continue,
        };
        write_raw(sink, &bytes)?;
    }
    Ok(())
}

/// The CLI may exit while this write is stalled. Holding stdio's lock here
/// would also block Rust's exit-time stdout flush.
pub(super) fn write_raw(sink: std::os::fd::BorrowedFd<'_>, mut remaining: &[u8]) -> io::Result<()> {
    while !remaining.is_empty() {
        match rustix::io::write(sink, remaining) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => remaining = &remaining[count..],
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn input(
    writer: Weak<UnixStream>,
    pending: &[u8],
    mut late: Option<focus::LateReply>,
    pipe: bool,
    detach_key: Option<u8>,
) -> Result<()> {
    const SHARE: u8 = 0x1e; // Ctrl+^ shares future output on detach.
    let mut relayed = move |bytes: &[u8]| match late.as_mut() {
        Some(late) => late.filter(bytes),
        None => bytes.to_vec(),
    };
    let first = relayed(pending);
    if !first.is_empty()
        && let Some(stream) = writer.upgrade()
        && let Err(error) = write_frame(&*stream, DATA, &first)
    {
        return if matches!(
            error.kind(),
            std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::NotConnected
        ) {
            Ok(())
        } else {
            Err(error.into())
        };
    }
    std::thread::spawn(move || {
        let mut buffer = vec![0; 16 * 1024];
        loop {
            match std::io::stdin().lock().read(&mut buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Ok(0) | Err(_) => {
                    if let Some(stream) = writer.upgrade() {
                        if pipe {
                            let _ = write_frame(&*stream, INPUT_END, &[]);
                        } else if detach_key.is_some() {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                        }
                    }
                    return;
                }
                Ok(count) => {
                    let Some(stream) = writer.upgrade() else {
                        return;
                    };
                    let detach = detach_key.and_then(|key| {
                        buffer[..count]
                            .iter()
                            .position(|b| *b == key || *b == SHARE)
                    });
                    let bytes = relayed(&buffer[..detach.unwrap_or(count)]);
                    if !bytes.is_empty() && write_frame(&*stream, DATA, &bytes).is_err() {
                        return;
                    }
                    if detach.is_some() {
                        #[cfg(target_os = "macos")]
                        if detach.is_some_and(|index| buffer[index] == SHARE) {
                            let _ =
                                write_frame(&*stream, super::agent_terminal::RESUME_CAPTURE, &[]);
                        }
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        return;
                    }
                }
            }
        }
    });
    Ok(())
}
