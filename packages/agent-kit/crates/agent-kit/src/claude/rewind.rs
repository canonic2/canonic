//! Bounded reads of host-approved Claude transcripts. Keep each input
//! stable and private until the host commits the rewind or fork.
mod memory;

use super::session::is_id;
pub use memory::{Action, Restore, memory};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Invalid Claude transcript evidence")]
    Invalid,
    #[error("Claude transcript read limit exceeded")]
    Limit,
    #[error("Claude transcript unavailable or changed")]
    Unavailable,
    #[error("Cannot establish Claude rewind ancestry")]
    Unreachable,
}

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Unavailable
    }
}

type Result<T> = std::result::Result<T, Error>;

/// Bound each scan and the number of authorized source sessions.
/// The host controls read deadlines and the lifetime of open handles.
#[derive(Clone, Copy)]
pub struct Limits {
    pub tail: u64,
    pub transcript: u64,
    pub line: u64,
    pub rows: usize,
    pub memory_bytes: usize,
    pub sessions: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            tail: 2 * 1024 * 1024,
            transcript: (1 << 31) - 1,
            line: 8 * 1024 * 1024,
            rows: 250_000,
            memory_bytes: 32 * 1024 * 1024,
            sessions: 16,
        }
    }
}

fn id(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.len() > 128
        || value.trim() != value
        || value.contains(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(value)
}

fn optional<'a>(row: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match row.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => id(s).map(Some),
        Some(_) => Err(Error::Invalid),
    }
}

fn scan(
    input: &mut (impl Read + Seek),
    session: &str,
    limits: Limits,
    end: u64,
    start: u64,
    mut visit: impl FnMut(&str, &Value) -> Result<()>,
) -> Result<()> {
    if !is_id(session) {
        return Err(Error::Invalid);
    }
    if end - start > limits.transcript || limits.line == 0 || limits.line == u64::MAX {
        return Err(Error::Limit);
    }
    // Include a delimiter before an exact boundary. Otherwise discard the cut row.
    let offset = start.saturating_sub(1);
    input.seek(SeekFrom::Start(offset))?;
    let mut rows = BufReader::new((&mut *input).take(end - offset));
    if start != 0 {
        rows.skip_until(b'\n')?;
    }
    let mut buffer = Vec::new();
    let mut count = 0;
    loop {
        buffer.clear();
        let n = (&mut rows)
            .take(limits.line + 1)
            .read_until(b'\n', &mut buffer)?;
        if n == 0 {
            break;
        }
        count += 1;
        if n as u64 > limits.line || count > limits.rows {
            return Err(Error::Limit);
        }
        if buffer.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let row: Value = serde_json::from_slice(&buffer).map_err(|_| Error::Invalid)?;
        if !row.is_object() {
            return Err(Error::Invalid);
        }
        match row.get("isSidechain") {
            Some(Value::Bool(true)) => continue,
            None | Some(Value::Bool(false)) => {}
            Some(_) => return Err(Error::Invalid),
        }
        let Some(uuid) = optional(&row, "uuid")? else {
            continue;
        };
        if row.get("sessionId").is_some_and(|s| s != session) {
            return Err(Error::Invalid);
        }
        visit(uuid, &row)?;
    }
    if input.seek(SeekFrom::End(0))? != end {
        return Err(Error::Unavailable);
    }
    Ok(())
}

#[derive(Default)]
struct Copies {
    direct: bool,
    by_source: BTreeMap<String, BTreeMap<String, String>>,
}

impl Copies {
    fn read(
        input: &mut (impl Read + Seek),
        session: &str,
        cursor: &str,
        limits: Limits,
    ) -> Result<Self> {
        let end = input.seek(SeekFrom::End(0))?;
        let start = end.saturating_sub(limits.tail);
        let mut index = Self::default();
        if start > 0 && limits.tail > 0 {
            scan(input, session, limits, end, start, |uuid, _| {
                index.direct |= uuid == cursor;
                Ok(())
            })?;
            if index.direct {
                return Ok(index);
            }
        }
        scan(input, session, limits, end, 0, |uuid, row| {
            index.direct |= uuid == cursor;
            let source = &row["forkedFrom"];
            if !source.is_null() {
                let origin = optional(source, "sessionId")?
                    .filter(|id| is_id(id))
                    .ok_or(Error::Invalid)?;
                let message = optional(source, "messageUuid")?.ok_or(Error::Invalid)?;
                let mapping = index.by_source.entry(origin.to_owned()).or_default();
                if mapping.insert(message.into(), uuid.into()).is_some() {
                    return Err(Error::Invalid);
                }
            }
            Ok(())
        })?;
        Ok(index)
    }
}

struct Search<'a> {
    target: &'a str,
    limits: Limits,
    visited: BTreeSet<String>,
    known: BTreeMap<String, Option<String>>,
}

impl Search<'_> {
    fn lookup<R: Read + Seek>(
        &mut self,
        session: &str,
        open: &mut impl FnMut(&str) -> io::Result<Option<R>>,
    ) -> Result<Option<String>> {
        if let Some(result) = self.known.get(session) {
            return Ok(result.clone());
        }
        if !self.visited.insert(session.to_owned()) {
            return Err(Error::Invalid);
        }
        if self.visited.len() > self.limits.sessions.min(64) {
            return Err(Error::Limit);
        }
        let result = if let Some(mut file) = open(session)? {
            let copies = Copies::read(&mut file, session, self.target, self.limits)?;
            drop(file);
            self.resolve(copies, open)?
        } else {
            None
        };
        self.known.insert(session.into(), result.clone());
        Ok(result)
    }

    fn resolve<R: Read + Seek>(
        &mut self,
        copies: Copies,
        open: &mut impl FnMut(&str) -> io::Result<Option<R>>,
    ) -> Result<Option<String>> {
        if copies.direct {
            return Ok(Some(self.target.to_owned()));
        }
        let mut direct = copies.by_source.values().filter_map(|m| m.get(self.target));
        if let Some(uuid) = direct.next() {
            return if direct.next().is_some() {
                Err(Error::Invalid)
            } else {
                Ok(Some(uuid.clone()))
            };
        }
        let mut candidate = None;
        for (source, map) in copies.by_source {
            if let Some(source_id) = self.lookup(&source, open)?
                && let Some(uuid) = map.get(&source_id)
                && candidate.replace(uuid.clone()).is_some()
            {
                return Err(Error::Invalid);
            }
        }
        Ok(candidate)
    }
}

/// Find a message in the selected Claude session, following copied message
/// IDs through older forks. Authorize each requested session independently
/// on the same profile. Return `Ok(None)` for an unavailable source.
/// A recent direct match needs only the tail, even on a long transcript.
///
/// # Errors
/// Refuses conflicting, cyclic or invalid evidence, changed files,
/// read failures and budget overflow. At most 64 sessions are visited.
pub fn cursor<R: Read + Seek>(
    session: &str,
    message: &str,
    limits: Limits,
    mut open: impl FnMut(&str) -> io::Result<Option<R>>,
) -> Result<Option<String>> {
    if !is_id(session) {
        return Err(Error::Invalid);
    }
    Search {
        target: id(message)?,
        limits,
        visited: BTreeSet::new(),
        known: BTreeMap::new(),
    }
    .lookup(session, &mut open)
}
