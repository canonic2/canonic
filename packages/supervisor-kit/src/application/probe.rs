//! Deadline-bound observations of endpoints selected by the application.
use super::{Context, Failure, Result};
use crate::transfer::remaining;
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    time::Instant,
};

#[derive(Clone, Debug)]
pub enum Probe {
    Running,
    Output(Vec<u8>),
    Tcp(SocketAddr),
    /// A local HTTP GET. Accept only a complete 2xx status line.
    Http {
        address: SocketAddr,
        path: String,
    },
    /// An owner-private local socket with same-user peer validation.
    Local(PathBuf),
}

impl Probe {
    pub(super) fn validate(&self) -> Result<()> {
        match self {
            Self::Http { path, .. }
                if !path.starts_with('/')
                    || path.len() > 2048
                    || !path.bytes().all(|b| b.is_ascii_graphic()) =>
            {
                Err(Failure::Invalid)
            }
            Self::Local(path) if !path.is_absolute() => Err(Failure::Invalid),
            _ => Ok(()),
        }
    }

    pub(super) fn check(&self, context: &Context<'_>) -> Result<bool> {
        let deadline = context.deadline;
        let timeout = remaining(deadline)?;
        match self {
            Self::Running => Ok(context.pid.is_some()),
            Self::Output(_) => Ok(context.marker_seen),
            Self::Tcp(address) => Ok(TcpStream::connect_timeout(address, timeout).is_ok()),
            Self::Local(path) => Ok(crate::endpoint::connect_local(path, timeout).is_ok()),
            Self::Http { address, path } => Ok(http(*address, path, deadline).unwrap_or(false)),
        }
    }
}

fn http(address: SocketAddr, path: &str, deadline: Instant) -> io::Result<bool> {
    let mut socket = TcpStream::connect_timeout(&address, remaining(deadline)?)?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    let mut data = request.as_bytes();
    while !data.is_empty() {
        socket.set_write_timeout(Some(remaining(deadline)?))?;
        let written = socket.write(data)?;
        if written == 0 {
            return Ok(false);
        }
        data = &data[written..];
    }
    let mut buffer = [0; 1024];
    let mut used = 0;
    while used < buffer.len() {
        socket.set_read_timeout(Some(remaining(deadline)?))?;
        let count = socket.read(&mut buffer[used..])?;
        if count == 0 {
            break;
        }
        used += count;
        if let Some(end) = buffer[..used].windows(2).position(|s| s == b"\r\n") {
            let line = &buffer[..end];
            return Ok(
                (line.starts_with(b"HTTP/1.1 ") || line.starts_with(b"HTTP/1.0 "))
                    && line.len() >= 13
                    && line[9] == b'2'
                    && line[10..12].iter().all(u8::is_ascii_digit)
                    && line[12] == b' ',
            );
        }
    }
    Ok(false)
}
