//! Decode bounded HTTP/1 response heads and framed bodies over an existing connection.

use std::io::{self, BufRead, Read};

const HEADER_LIMIT: usize = 64 * 1024;

pub(crate) struct Response<R> {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Body<R>,
}

pub(crate) fn read<R: BufRead>(mut reader: R, method: &str) -> io::Result<Response<R>> {
    let (status, headers) = loop {
        let (status, headers) = read_head(&mut reader)?;
        if !(100..200).contains(&status) {
            break (status, headers);
        }
    };
    let framing = if method == "HEAD" || status == 204 || status == 304 {
        Framing::Length(0)
    } else if header(&headers, "transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        Framing::Chunked {
            remaining: 0,
            done: false,
        }
    } else if let Some(length) = header(&headers, "content-length") {
        Framing::Length(
            length
                .trim()
                .parse()
                .map_err(|_| invalid("Invalid Content-Length"))?,
        )
    } else {
        Framing::Close
    };
    Ok(Response {
        status,
        headers,
        body: Body { reader, framing },
    })
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

fn read_line(reader: &mut impl BufRead, limit: usize) -> io::Result<String> {
    let mut line = Vec::new();
    let read = reader.take(limit as u64 + 1).read_until(b'\n', &mut line)?;
    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Connection closed",
        ));
    }
    if line.len() > limit {
        return Err(invalid("Line too long"));
    }
    while line
        .last()
        .is_some_and(|byte| matches!(byte, b'\n' | b'\r'))
    {
        line.pop();
    }
    String::from_utf8(line).map_err(|_| invalid("Invalid header encoding"))
}

fn read_head(reader: &mut impl BufRead) -> io::Result<(u16, Vec<(String, String)>)> {
    let mut used = 0;
    let status_line = read_line(reader, HEADER_LIMIT)?;
    used += status_line.len();
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(invalid("Not an HTTP/1 response"));
    }
    let status = parts
        .next()
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| invalid("Invalid status line"))?;
    let mut headers = Vec::new();
    loop {
        let line = read_line(reader, HEADER_LIMIT)?;
        used += line.len() + 2;
        if used > HEADER_LIMIT || headers.len() > 256 {
            return Err(invalid("Response headers too large"));
        }
        if line.is_empty() {
            return Ok((status, headers));
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| invalid("Invalid header"))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

enum Framing {
    Length(u64),
    Chunked { remaining: u64, done: bool },
    Close,
}

/// A response body, decoded from its length or chunked framing.
pub(crate) struct Body<R> {
    reader: R,
    framing: Framing,
}

impl<R: BufRead> Read for Body<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        match &mut self.framing {
            Framing::Close => match self.reader.read(buffer) {
                // A peer that closes TLS without notify is still a complete close-delimited body.
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(0),
                other => other,
            },
            Framing::Length(remaining) => {
                if *remaining == 0 {
                    return Ok(0);
                }
                let cap = usize::try_from(*remaining)
                    .unwrap_or(usize::MAX)
                    .min(buffer.len());
                let read = self.reader.read(&mut buffer[..cap])?;
                if read == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Body ended early",
                    ));
                }
                *remaining -= read as u64;
                Ok(read)
            }
            Framing::Chunked { remaining, done } => {
                if *done {
                    return Ok(0);
                }
                if *remaining == 0 {
                    let line = read_line(&mut self.reader, 1024)?;
                    let size = line.split(';').next().unwrap_or_default().trim();
                    *remaining =
                        u64::from_str_radix(size, 16).map_err(|_| invalid("Invalid chunk size"))?;
                    if *remaining == 0 {
                        loop {
                            if read_line(&mut self.reader, HEADER_LIMIT)?.is_empty() {
                                break;
                            }
                        }
                        *done = true;
                        return Ok(0);
                    }
                }
                let cap = usize::try_from(*remaining)
                    .unwrap_or(usize::MAX)
                    .min(buffer.len());
                let read = self.reader.read(&mut buffer[..cap])?;
                if read == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Chunk ended early",
                    ));
                }
                *remaining -= read as u64;
                if *remaining == 0 {
                    read_line(&mut self.reader, 2)?;
                }
                Ok(read)
            }
        }
    }
}
