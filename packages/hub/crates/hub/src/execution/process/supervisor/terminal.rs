//! A guard's PTY: one token-checked client attachment, the shell child and its relay.

use super::super::model::{Command, TerminalPlan};
use crate::execution::process::terminal::{
    DATA, MAX_FRAME, RESIZE, TOKEN, read_frame, write_frame,
};
use crate::workspaces::{
    model::{Error, Result},
    storage,
};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    process::{Child, Command as Process, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// How long the admitting client has to attach before the shell is abandoned.
const ATTACH: Duration = Duration::from_secs(10);

/// A running terminal command; `detached` is set when its client goes away.
pub(super) struct Workspace {
    pub(super) child: Child,
    pub(super) detached: Arc<AtomicBool>,
    /// The PTY slave device, the controlling terminal of every process it owns.
    pub(super) device: Option<u32>,
    pub(super) outputs: Arc<std::sync::atomic::AtomicUsize>,
    pub(super) delivering: Arc<std::sync::atomic::AtomicUsize>,
}

struct Delivery(Arc<std::sync::atomic::AtomicUsize>);

impl Delivery {
    fn new(count: &Arc<std::sync::atomic::AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Waits for the admitting client, then starts the command on a fresh PTY.
pub(super) fn open(
    plan: &TerminalPlan,
    command: &Command,
    receipt: &std::path::Path,
) -> Result<Workspace> {
    let client = attach(plan)?;
    if plan.size.pipe {
        pipe(command, client)
    } else {
        start(plan, command, client, receipt)
    }
}

/// Accepts one client within the deadline and checks its admission token.
fn attach(plan: &TerminalPlan) -> Result<std::os::unix::net::UnixStream> {
    let _attach = crate::interface::trace::span("terminal.attach");
    if std::fs::symlink_metadata(&plan.socket).is_ok() {
        return Err(Error::new(
            "terminal_socket",
            "terminal socket path is already occupied",
        ));
    }
    let listener = UnixListener::bind(&plan.socket)
        .map_err(|cause| Error::io("open the terminal socket", &plan.socket, &cause))?;
    std::fs::set_permissions(&plan.socket, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + ATTACH;
    let client = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() > deadline {
                    let _ = std::fs::remove_file(&plan.socket);
                    return Err(Error::new(
                        "terminal_unattached",
                        "no client attached within ten seconds",
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(error.into()),
        }
    };
    let _ = std::fs::remove_file(&plan.socket);
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(Duration::from_secs(2)))?;
    let token = match read_frame(&client) {
        Ok(Some((TOKEN, token))) => String::from_utf8(token).unwrap_or_default(),
        _ => String::new(),
    };
    if super::super::digest(&token)? != plan.token_digest {
        return Err(Error::new(
            "terminal_token",
            "the attached client did not present the admission token",
        ));
    }
    client.set_read_timeout(None)?;
    Ok(client)
}

/// Opens a PTY whose master and slave are close-on-exec. openpty(3) leaves both
/// inheritable: a master inherited by the shell keeps its own terminal open
/// after the guard dies, so the kernel never hangs the session up. The slave
/// reaches the child only through its standard streams.
fn private_pty(size: nix::pty::Winsize) -> Result<(File, File)> {
    let pty = nix::pty::openpty(Some(&size), None)
        .map_err(|_| Error::new("terminal_open", "a PTY could not be opened"))?;
    for descriptor in [&pty.master, &pty.slave] {
        nix::fcntl::fcntl(
            descriptor,
            nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
        )
        .map_err(|_| Error::new("terminal_open", "PTY descriptors could not be made private"))?;
    }
    Ok((File::from(pty.master), File::from(pty.slave)))
}

/// Hub's own arguments for the helper that becomes `command` on the PTY.
fn helper_arguments(command: &Command, receipt: &std::path::Path) -> Result<Vec<String>> {
    let mut arguments = vec![
        "terminal-child".to_owned(),
        "--receipt".to_owned(),
        receipt.to_string_lossy().into_owned(),
        "--program".to_owned(),
        command.program().to_string_lossy().into_owned(),
    ];
    if let Some(sandbox) = &command.sandbox {
        arguments.extend([
            "--profile".to_owned(),
            super::super::sandbox::profile(sandbox)?,
        ]);
    }
    arguments.extend([
        "--".to_owned(),
        command.executable.path.to_string_lossy().into_owned(),
    ]);
    arguments.extend(command.arguments.iter().cloned());
    Ok(arguments)
}

fn start(
    plan: &TerminalPlan,
    command: &Command,
    client: std::os::unix::net::UnixStream,
    receipt: &std::path::Path,
) -> Result<Workspace> {
    use crate::interface::trace;
    let spawn = trace::span("terminal.spawn");
    let size = nix::pty::Winsize {
        ws_row: plan.size.rows,
        ws_col: plan.size.cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (master, slave) = private_pty(size)?;
    let device = u32::try_from(std::os::unix::fs::MetadataExt::rdev(&slave.metadata()?))
        .map_err(|_| Error::new("terminal_open", "PTY device number is out of range"))?;
    storage::verify(&command.cwd)?;
    super::verify_executable(command)?;
    let arguments = helper_arguments(command, receipt)?;
    trace::spawned(command.executable.path.as_os_str());
    let mut output = master.try_clone()?;
    let mut sink = client.try_clone()?;
    let executable = std::env::current_exe()?;
    let mut helper = Process::new(&executable);
    helper
        .args(&arguments)
        .current_dir(&command.cwd.path)
        .env_clear()
        .envs(&command.environment);
    if let Some(path) = trace::child_file() {
        helper.env(trace::VARIABLE, path);
    }
    let child = helper
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .spawn()
        .map_err(|cause| super::unspawned(&executable, &command.cwd.path, &cause))?;
    drop(spawn);
    let detached = Arc::new(AtomicBool::new(false));
    let outputs = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let completed = Arc::clone(&outputs);
    let delivering = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let delivery = Arc::clone(&delivering);
    // Output: PTY master to the client. Ends when every slave holder has exited.
    std::thread::spawn(move || {
        let mut buffer = vec![0; MAX_FRAME];
        while let Ok(count) = output.read(&mut buffer) {
            if count == 0 {
                break;
            }
            let _delivery = Delivery::new(&delivery);
            if write_frame(&mut sink, DATA, &buffer[..count]).is_err() {
                break;
            }
        }
        let _ = sink.shutdown(std::net::Shutdown::Write);
        completed.fetch_sub(1, Ordering::SeqCst);
    });
    // Input: client frames to the PTY master; a closed client detaches the shell.
    let mut input = master;
    let flag = Arc::clone(&detached);
    std::thread::spawn(move || {
        loop {
            match read_frame(&client) {
                Ok(Some((DATA, bytes))) => {
                    if input.write_all(&bytes).is_err() {
                        break;
                    }
                }
                Ok(Some((RESIZE, size))) if size.len() == 4 => {
                    let winsize = rustix::termios::Winsize {
                        ws_row: u16::from_be_bytes([size[0], size[1]]),
                        ws_col: u16::from_be_bytes([size[2], size[3]]),
                        ws_xpixel: 0,
                        ws_ypixel: 0,
                    };
                    let _ = rustix::termios::tcsetwinsize(&input, winsize);
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        flag.store(true, Ordering::SeqCst);
    });
    Ok(Workspace {
        child,
        detached,
        device: Some(device),
        outputs,
        delivering,
    })
}

/// The same authenticated relay for programs with literal pipe streams. The
/// guard owns the process group and observes descendants; relay EOF requests
/// cleanup, while stdin EOF only closes the program's input.
fn pipe(command: &Command, client: std::os::unix::net::UnixStream) -> Result<Workspace> {
    use crate::execution::process::terminal::{INPUT_END, STDERR};
    let sink = Arc::new(PipeSink(std::sync::Mutex::new(client.try_clone()?)));
    let mut child = super::process(command)?
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|cause| super::unspawned(&command.executable.path, &command.cwd.path, &cause))?;
    let input = child.stdin.take().expect("pipe input");
    let stdout = child.stdout.take().expect("pipe output");
    let stderr = child.stderr.take().expect("pipe errors");
    let outputs = Arc::new(std::sync::atomic::AtomicUsize::new(2));
    let delivering = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    forward(
        stdout,
        Arc::clone(&sink),
        DATA,
        Arc::clone(&outputs),
        Arc::clone(&delivering),
    );
    forward(
        stderr,
        sink,
        STDERR,
        Arc::clone(&outputs),
        Arc::clone(&delivering),
    );
    let detached = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&detached);
    std::thread::spawn(move || {
        let mut input = Some(input);
        loop {
            match read_frame(&client) {
                Ok(Some((DATA, bytes))) => {
                    if let Some(writer) = &mut input
                        && writer.write_all(&bytes).is_err()
                    {
                        input.take();
                    }
                }
                Ok(Some((INPUT_END, _))) => {
                    input.take();
                }
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        flag.store(true, Ordering::SeqCst);
    });
    Ok(Workspace {
        child,
        detached,
        device: None,
        outputs,
        delivering,
    })
}

struct PipeSink(std::sync::Mutex<std::os::unix::net::UnixStream>);

impl Drop for PipeSink {
    fn drop(&mut self) {
        if let Ok(stream) = self.0.lock() {
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    }
}

fn forward(
    mut input: impl Read + Send + 'static,
    sink: Arc<PipeSink>,
    kind: u8,
    outputs: Arc<std::sync::atomic::AtomicUsize>,
    delivering: Arc<std::sync::atomic::AtomicUsize>,
) {
    std::thread::spawn(move || {
        let mut buffer = vec![0; MAX_FRAME];
        while let Ok(count) = input.read(&mut buffer) {
            if count == 0 {
                break;
            }
            let _delivery = Delivery::new(&delivering);
            let Ok(stream) = sink.0.lock() else { break };
            if write_frame(&*stream, kind, &buffer[..count]).is_err() {
                break;
            }
        }
        outputs.fetch_sub(1, Ordering::SeqCst);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_output_consumer_retains_delivery_until_all_frames_arrive() {
        let (stream, reader) = std::os::unix::net::UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let sink = Arc::new(PipeSink(std::sync::Mutex::new(stream)));
        let outputs = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let delivering = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bytes = vec![b'x'; 2 * 1024 * 1024];
        forward(
            std::io::Cursor::new(bytes.clone()),
            sink,
            DATA,
            Arc::clone(&outputs),
            Arc::clone(&delivering),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while delivering.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        // Intentionally hold the consumer beyond the leaked-pipe threshold.
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(outputs.load(Ordering::SeqCst), 1);
        assert_eq!(delivering.load(Ordering::SeqCst), 1);
        let mut received = Vec::new();
        while let Some((kind, frame)) = read_frame(&reader).unwrap() {
            assert_eq!(kind, DATA);
            received.extend(frame);
        }
        assert_eq!(received, bytes);
        assert_eq!(outputs.load(Ordering::SeqCst), 0);
        assert_eq!(delivering.load(Ordering::SeqCst), 0);
    }
}
