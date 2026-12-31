//! Optional lazy Code Mode file operations. No ambient filesystem access.
use super::{Cancel, Check, Error, Host, Instant, Reply, Resource, Value, engine::Budget, json};
use serde::Deserialize;
use std::io::{self, Read};

/// The host resolves paths in its own environment, including home and
/// machine prefixes. A handle conveys no authority, even after restoration.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handle {
    path: String,
    slices: Vec<Slice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Slice {
    start: Option<i64>,
    end: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub offset: u64,
    pub length: u64,
}

fn position(bound: Option<i64>, default: u64, size: u64) -> u64 {
    match bound {
        Some(n) if n < 0 => size.saturating_sub(n.unsigned_abs()),
        Some(n) => size.min(n.unsigned_abs()),
        None => default,
    }
}

impl Handle {
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Resolve every relative range against the current snapshot.
    #[must_use]
    pub fn window(&self, size: u64) -> Window {
        let mut span = Window {
            offset: 0,
            length: size,
        };
        for slice in &self.slices {
            let first = position(slice.start, 0, span.length);
            let last = position(slice.end, span.length, span.length);
            span.offset += first;
            span.length = last.saturating_sub(first);
        }
        span
    }
}

/// An owned, stable read. Copying or appending an alias of the source
/// cannot extend the selected range. Drop releases an unfinished transfer.
pub struct Body {
    reader: Box<dyn Read>,
    remaining: u64,
    transferred: u64,
    streaming: bool,
}

impl Body {
    /// Open a private snapshot at the requested offset. The reader may
    /// return more bytes than the range. Consumers see at most its length.
    ///
    /// # Errors
    /// Rejects a failed range open.
    pub fn open(
        handle: &Handle,
        size: u64,
        open: impl FnOnce(Window) -> Result<Box<dyn Read>, Error>,
    ) -> Result<Self, Error> {
        let span = handle.window(size);
        let reader: Box<dyn Read> = if span.length == 0 {
            Box::new(io::empty())
        } else {
            open(span)?
        };
        Ok(Self {
            reader,
            remaining: span.length,
            transferred: 0,
            streaming: false,
        })
    }

    /// Exact remaining range for a file. For a streaming response this
    /// is the remaining transfer budget. Always read to EOF before commit.
    #[must_use]
    pub fn remaining(&self) -> u64 {
        self.remaining
    }

    fn inline(bytes: Vec<u8>) -> Self {
        Self {
            remaining: bytes.len() as u64,
            transferred: 0,
            streaming: false,
            reader: Box::new(io::Cursor::new(bytes)),
        }
    }
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let max = buf
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        if max == 0 {
            if self.streaming && !buf.is_empty() {
                if self.reader.read(&mut [0])? != 0 {
                    return Err(io::ErrorKind::FileTooLarge.into());
                }
                self.streaming = false;
            }
            return Ok(0);
        }
        let count = self.reader.read(&mut buf[..max])?;
        if count == 0 {
            if self.streaming {
                self.streaming = false;
                self.remaining = 0;
                return Ok(0);
            }
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if count > max {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.remaining -= count as u64;
        self.transferred += count as u64;
        Ok(count)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(serde::Serialize)]
pub struct Stat {
    #[serde(rename = "type")]
    pub kind: Kind,
    pub size: u64,
    #[serde(rename = "mtimeMs")]
    pub modified_ms: u64,
}

#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub deadline: Instant,
    pub cancel: &'a Cancel,
}

/// Consume the body to EOF before committing. Stage the destination so
/// reads through another name always refer to the starting snapshot.
pub enum Change<'a> {
    Write(&'a mut Body),
    Append(&'a mut Body),
    Delete,
}

/// Bind only for the authorized session. Resolve aliases, recheck the
/// target and external-directory policy on every operation, and enforce
/// transfer limits, cancellation and deadlines even while streaming.
/// Return [`Error::Target`] for a refused request and [`Error::Partial`]
/// on uncertain publication. No operation is automatically replayed.
pub trait Backend {
    /// Maximum materialized file read. The script's remaining wire
    /// budget applies independently. Copies use separate host limits.
    fn read_limit(&self) -> u64 {
        50 * 1024 * 1024
    }

    /// Check the requested path under the host's read or edit policy.
    fn allow(&mut self, check: Check<'_>) -> bool;

    /// Follow links. Return the link's own type when dangling.
    ///
    /// # Errors
    /// Refuse inaccessible paths. Only missing files yield `None`.
    fn stat(&mut self, path: &str, context: Context<'_>) -> Result<Option<Stat>, Error>;

    /// # Errors
    /// Reject missing files, directories, unapproved targets and oversized
    /// transfers. Use [`Body::open`] with the authorized snapshot size.
    fn open(&mut self, handle: &Handle, context: Context<'_>) -> Result<Body, Error>;

    /// Serialize mutations under the destination identity, create parents
    /// according to policy and record the permitted change in host history.
    ///
    /// # Errors
    /// Reject directories, incomplete staging, stale approvals and failed
    /// commits. Discard uncommitted staging on every failure.
    fn apply(&mut self, path: &str, change: Change<'_>, context: Context<'_>) -> Result<(), Error>;
}

mod download;
mod request;
mod upload;
pub use download::Download;
pub(super) use download::Streams;
pub use upload::{Hop, Transport};

pub(super) enum Task {
    Consume(download::Consume),
    File(request::Request),
    Upload(upload::Plan),
}

impl Task {
    pub(super) fn needs_files(&self) -> bool {
        !matches!(self, Self::Consume(_))
    }

    pub(super) fn parse(value: Value) -> Result<Self, Error> {
        if value.get("response").is_some() {
            serde_json::from_value(value)
                .map(Self::Consume)
                .map_err(|_| Error::Input)
        } else if value.get("url").is_some() {
            let plan: upload::Plan = serde_json::from_value(value).map_err(|_| Error::Input)?;
            request::validate(&plan.handle)?;
            Ok(Self::Upload(plan))
        } else {
            request::Request::parse(value).map(Self::File)
        }
    }

    pub(super) fn send(
        self,
        host: &mut impl Host,
        http: bool,
        budget: &mut Budget<'_>,
        limit: usize,
    ) -> Result<Reply, Error> {
        let result = match self {
            Self::Consume(action) => budget.streams.consume(&action, limit).map(Reply::Value),
            Self::File(file) => {
                let api = host.files().ok_or(Error::Target)?;
                let context = Context {
                    deadline: budget.deadline,
                    cancel: budget.cancel,
                };
                file.perform(api, context, limit, &mut budget.streams)
                    .map(Reply::Value)
            }
            Self::Upload(plan) => plan.run(host, http, budget, limit),
        };
        match result {
            Err(Error::Target | Error::Input | Error::Conflict | Error::Binary) => {
                Ok(Reply::Failed)
            }
            other => other,
        }
    }
}
