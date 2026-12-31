//! Response bytes stay in the host until a script consumes or cancels them.
use super::{Body, Deserialize, Error, Read, Value, json};
use std::{collections::BTreeMap, io};

/// An approved HTTP response. Supply the final URL and only headers safe
/// to disclose. The reader must honor the original cancellation and time
/// bounds and close the transport on drop. Limit decompressed bytes.
pub struct Download {
    pub url: String,
    pub redirected: bool,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub reader: Box<dyn Read + Send>,
    pub limit: u64,
}

impl Download {
    /// Require an exact decoded body size when the host knows it.
    /// Use only for the representation returned by the reader. An encoded
    /// wire length may differ from the decoded payload size.
    ///
    /// # Errors
    /// Rejects an expected size above the existing byte limit. The
    /// returned reader rejects early EOF and extra bytes while streaming.
    pub fn require_length(mut self, bytes: u64) -> Result<Self, Error> {
        if bytes > self.limit {
            return Err(Error::Limit);
        }
        self.limit = bytes;
        self.reader = Box::new(Exact {
            inner: self.reader,
            left: bytes,
        });
        Ok(self)
    }
}

struct Exact {
    inner: Box<dyn Read + Send>,
    left: u64,
}

impl Read for Exact {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let count = self.inner.read(buf)?;
        if count == 0 && self.left != 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left = self
            .left
            .checked_sub(count as u64)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        Ok(count)
    }
}

#[derive(Default)]
pub(in crate::opencode::tools::execute) struct Streams {
    next: u64,
    bodies: BTreeMap<u64, Body>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Text,
    Bytes,
    Next,
    Cancel,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::opencode::tools::execute) struct Consume {
    response: u64,
    mode: Mode,
}

impl Streams {
    pub(in crate::opencode::tools::execute) fn insert(
        &mut self,
        response: Download,
    ) -> Result<Value, Error> {
        let Download {
            url,
            redirected,
            status,
            headers,
            reader,
            limit,
        } = response;
        if !(100..600).contains(&status) {
            return Err(Error::Backend);
        }
        let headers: BTreeMap<_, _> = headers
            .into_iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect();
        let token = self.next;
        self.next = token.checked_add(1).ok_or(Error::Limit)?;
        self.bodies.insert(
            token,
            Body {
                reader,
                remaining: limit,
                transferred: 0,
                streaming: true,
            },
        );
        Ok(
            json!({"ok":true,"stream":token,"value":{"url":url,"status":status,"redirected":redirected,"headers":headers}}),
        )
    }

    pub(super) fn take(&mut self, token: u64) -> Result<Body, Error> {
        self.bodies.remove(&token).ok_or(Error::Target)
    }

    pub(super) fn consume(&mut self, action: &Consume, available: usize) -> Result<Value, Error> {
        let mut body = self.take(action.response)?;
        match action.mode {
            Mode::Cancel => Ok(Value::Null),
            Mode::Text | Mode::Bytes => {
                materialize(body, matches!(action.mode, Mode::Bytes), available)
            }
            Mode::Next => {
                let count = (available / 2).min(16 * 1024);
                if count == 0 {
                    return Err(Error::Limit);
                }
                let mut chunk = vec![0; count];
                let read = body.read(&mut chunk).map_err(|_| Error::Target)?;
                if read == 0 {
                    return Ok(Value::Null);
                }
                self.bodies.insert(action.response, body);
                Ok(Value::String(crate::storage::hex(&chunk[..read])))
            }
        }
    }
}

pub(super) fn materialize(body: Body, binary: bool, available: usize) -> Result<Value, Error> {
    let limit = if binary { available / 2 } else { available } as u64;
    if !body.streaming && body.remaining() > limit {
        return Err(Error::Limit);
    }
    let mut bytes = Vec::new();
    body.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Target)?;
    if bytes.len() as u64 > limit {
        return Err(Error::Limit);
    }
    if binary {
        return Ok(Value::String(crate::storage::hex(&bytes)));
    }
    let text = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    Ok(Value::String(String::from_utf8_lossy(text).into_owned()))
}
