//! Shell-free Docker Engine exec and exact completion evidence over the frozen Unix endpoint.

use super::{Error, Result};
use crate::interface::http1;
use nix::{
    errno::Errno,
    fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
    poll::{PollFd, PollFlags, poll},
    sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, connect, socket},
};
use serde_json::{Value, json};
use std::{
    io::{self, BufReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    path::Path,
    time::{Duration, Instant},
};

const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
const REPLY_LIMIT: u64 = 1024 * 1024;

pub(super) fn create(
    endpoint: &str,
    container: &str,
    argv: &[String],
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<String> {
    if container.is_empty()
        || !container
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(Error::new(
            "compose_container_missing",
            "invalid exact container ID",
        ));
    }
    let response = request(
        endpoint,
        "POST",
        &format!("/containers/{container}/exec"),
        Some(&json!({
            "AttachStdout": true, "AttachStderr": true, "Cmd": argv,
        })),
        deadline,
        cancelled,
    )?;
    let reply = json_reply(response, 201)?;
    reply["Id"]
        .as_str()
        .filter(|id| valid_exec_id(id))
        .map(str::to_owned)
        .ok_or_else(|| Error::new("compose_output", "Docker did not return a valid exec ID"))
}

fn valid_exec_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn attach(
    endpoint: &str,
    id: &str,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let response = request(
        endpoint,
        "POST",
        &format!("/exec/{id}/start"),
        Some(&json!({"Detach":false,"Tty":false})),
        deadline,
        cancelled,
    )?;
    if response.status != 200
        || !response.headers.iter().any(|(key, value)| {
            key == "content-type"
                && matches!(
                    value.as_str(),
                    "application/vnd.docker.raw-stream"
                        | "application/vnd.docker.multiplexed-stream"
                )
        })
    {
        return Err(Error::new(
            "compose_output",
            "Docker did not open an exec output stream",
        ));
    }
    multiplexed(response.body)
}

pub(super) fn exit_code(
    endpoint: &str,
    container: &str,
    id: &str,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<i32> {
    if !valid_exec_id(id) {
        return Err(Error::new(
            "compose_output",
            "invalid recorded Docker exec ID",
        ));
    }
    let response = request(
        endpoint,
        "GET",
        &format!("/exec/{id}/json"),
        None,
        deadline,
        cancelled,
    )?;
    let reply = json_reply(response, 200)?;
    if reply["ID"] != id || reply["ContainerID"] != container || reply["Running"] != false {
        return Err(Error::new(
            "compose_output",
            "Docker did not confirm completion of the owned exec",
        ));
    }
    reply["ExitCode"]
        .as_i64()
        .and_then(|code| i32::try_from(code).ok())
        .ok_or_else(|| Error::new("compose_output", "Docker did not report an exec exit code"))
}

fn json_reply(response: http1::Response<impl std::io::BufRead>, status: u16) -> Result<Value> {
    if response.status != status {
        return Err(Error::new(
            "compose_failed",
            format!("Docker exec API returned HTTP {}", response.status),
        ));
    }
    let mut bytes = Vec::new();
    response
        .body
        .take(REPLY_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > REPLY_LIMIT {
        return Err(Error::new(
            "compose_output_limit",
            "Docker exec API response exceeds 1 MiB",
        ));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn multiplexed(mut body: impl Read) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut frame = [0; 8];
    loop {
        if body.read(&mut frame[..1])? == 0 {
            return Ok((stdout, stderr));
        }
        body.read_exact(&mut frame[1..])?;
        let stream = match frame[..4] {
            [1, 0, 0, 0] => &mut stdout,
            [2, 0, 0, 0] => &mut stderr,
            _ => {
                return Err(Error::new(
                    "compose_output",
                    "invalid Docker exec output frame",
                ));
            }
        };
        let len = u32::from_be_bytes(frame[4..].try_into().expect("length field")) as usize;
        if len > OUTPUT_LIMIT - stream.len() {
            return Err(Error::new(
                "compose_output_limit",
                "Docker exec output exceeds 4 MiB",
            ));
        }
        let start = stream.len();
        stream.resize(start + len, 0);
        body.read_exact(&mut stream[start..])?;
    }
}

fn request<'a>(
    endpoint: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
    deadline: Instant,
    cancelled: &'a impl Fn() -> bool,
) -> Result<http1::Response<impl std::io::BufRead + 'a>> {
    let socket = endpoint
        .strip_prefix("unix://")
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            Error::new(
                "compose_context",
                "Docker exec requires a local Unix-socket endpoint",
            )
        })?;
    let mut stream = Connection::open(socket, deadline, cancelled)?;
    let bytes = body
        .map(serde_json::to_vec)
        .transpose()?
        .unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        bytes.len()
    )?;
    stream.write_all(&bytes)?;
    Ok(http1::read(BufReader::new(stream), method)?)
}

struct Connection<'a, C> {
    stream: UnixStream,
    deadline: Instant,
    cancelled: &'a C,
}

impl<'a, C: Fn() -> bool> Connection<'a, C> {
    fn open(path: &Path, deadline: Instant, cancelled: &'a C) -> io::Result<Self> {
        let fd = socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::empty(),
            None,
        )?;
        fcntl(&fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC))?;
        fcntl(&fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        let connection = Self {
            stream: UnixStream::from(fd),
            deadline,
            cancelled,
        };
        connection.check()?;
        let address = UnixAddr::new(path)?;
        match connect(connection.stream.as_raw_fd(), &address) {
            Ok(()) => {}
            Err(Errno::EINPROGRESS) => {
                connection.ready(PollFlags::POLLOUT)?;
                if let Some(error) = connection.stream.take_error()? {
                    return Err(error);
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(connection)
    }

    fn check(&self) -> io::Result<Duration> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Docker exec deadline expired",
            ));
        }
        if (self.cancelled)() {
            return Err(io::Error::other("Docker exec was cancelled"));
        }
        Ok(remaining)
    }

    fn ready(&self, flags: PollFlags) -> io::Result<()> {
        let mut fds = [PollFd::new(self.stream.as_fd(), flags)];
        loop {
            let millis = self.check()?.as_millis().clamp(1, 100);
            let millis = u16::try_from(millis).expect("bounded poll duration");
            match poll(&mut fds, millis) {
                Ok(0) | Err(Errno::EINTR) => {}
                Ok(_) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl<C: Fn() -> bool> Read for Connection<'_, C> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        loop {
            self.check()?;
            match self.stream.read(bytes) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.ready(PollFlags::POLLIN)?;
                }
                result => return result,
            }
        }
    }
}

impl<C: Fn() -> bool> Write for Connection<'_, C> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            self.check()?;
            match self.stream.write(bytes) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.ready(PollFlags::POLLOUT)?;
                }
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
