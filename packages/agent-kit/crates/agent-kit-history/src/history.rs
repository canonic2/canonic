//! Read a host-selected native transcript into reviewable conversation
//! text. No filesystem search, grant, resume token or model call is implicit.
use crate::dispatch::{Entry, Record, Role};
use serde_json::Value;
use std::{
    collections::VecDeque,
    io::{BufRead, Read},
    path::PathBuf,
};

mod claude;
mod codex;
pub use codex::codex_request_text;
mod pi;
pub(crate) use pi::LivePi;
pub mod scan;

/// Native on-disk JSON Lines dialect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Format {
    ClaudeCode,
    Codex,
    Pi,
}

/// Input bounds include delimiters. Retention counts UTF-8 bytes of the
/// selected text and metadata. The caller also bounds concurrent imports.
#[derive(Clone, Copy)]
pub struct Limits {
    pub bytes: u64,
    pub record_bytes: u64,
    pub records: usize,
    pub retained_bytes: usize,
    pub messages: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            bytes: 4 * 1024 * 1024 * 1024,
            record_bytes: 32 * 1024 * 1024,
            records: 100_000,
            retained_bytes: 32 * 1024 * 1024,
            messages: 200,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Unreadable or unsafe native history source")]
    Unavailable,
    #[error("Native history changed since selection")]
    Changed,
    #[error("Native history limit exceeded")]
    Limit,
    #[error("Malformed native history")]
    Malformed,
    #[error("Missing native history identity")]
    Identity,
    #[error("No user conversation to import")]
    Empty,
    #[error("Not a primary conversation")]
    Subagent,
    #[error("Unsupported or invalid native history encoding")]
    Encoding,
    #[error("Unresolved or mismatched native history base")]
    Base,
}

type Result<T> = std::result::Result<T, Error>;

/// A visible message with its opaque, unverified source timestamp.
/// Ordinals count visible messages before applying the history window.
#[derive(Clone)]
pub struct Message {
    pub ordinal: u64,
    pub timestamp: Option<String>,
    pub role: Role,
    pub text: String,
}

impl Message {
    fn cost(&self) -> usize {
        self.text
            .len()
            .saturating_add(len(self.timestamp.as_deref()))
    }
}

/// A Codex rollout may inherit only a byte prefix of another transcript.
/// Resolve the reference against an approved profile, never as a path.
#[derive(Clone, PartialEq, Eq)]
pub struct Base {
    pub session: String,
    pub bytes: u64,
}

/// Most recent native occupancy evidence, independent of the visible text
/// window. A boundary without a count invalidates earlier measurements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    Reply(u64),
    Compacted(Option<u64>),
}

/// Native identifiers and recorded paths are untrusted metadata. Scope
/// a session to its profile and project before matching an existing import.
pub struct Transcript {
    pub format: Format,
    pub session: String,
    /// Present if only the local suffix was read.
    pub missing_base: Option<Base>,
    pub cwd: Option<PathBuf>,
    pub title: Option<String>,
    pub model: Option<String>,
    pub context: Option<Context>,
    pub messages: Vec<Message>,
    pub omitted: u64,
}

impl Transcript {
    /// Merge a new scan into this same authorized session and model.
    /// The host supplies cache expiry and whether any local run has
    /// started. After that point only live telemetry updates occupancy.
    #[must_use]
    pub fn imported_usage(
        &self,
        previous: Option<crate::dispatch::queue::compact::Usage>,
        has_run: bool,
        warm_until_ms: Option<u64>,
    ) -> Option<crate::dispatch::queue::compact::Usage> {
        if has_run {
            return previous;
        }
        let tokens = match self.context {
            None => return previous,
            Some(Context::Reply(count)) => count,
            Some(Context::Compacted(after)) => after?,
        };
        Some(crate::dispatch::queue::compact::Usage {
            tokens,
            warm_until_ms,
        })
    }

    /// One portable record per retained message, with no native authority.
    /// Review the disclosure before passing records to `Thread::import`.
    #[must_use]
    pub fn into_records(self) -> Vec<Record> {
        self.messages
            .into_iter()
            .map(|message| Record {
                id: message.ordinal,
                checkpoint: None,
                messages: vec![Entry {
                    role: message.role,
                    text: message.text,
                }],
            })
            .collect()
    }
}

fn len(value: Option<&str>) -> usize {
    value.map_or(0, str::len)
}

fn field<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn content(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.trim_start_matches(['\r', '\n']).trim_end().to_owned();
    }
    let mut text = String::new();
    for part in value.as_array().into_iter().flatten() {
        if matches!(
            field(part, "type"),
            Some("text" | "input_text" | "output_text")
        ) && let Some(fragment) = part["text"].as_str()
        {
            let fragment = fragment.trim_start_matches(['\r', '\n']).trim_end();
            if !fragment.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(fragment);
            }
        }
    }
    text
}

fn message(row: &Value, role: Role, text: String) -> Option<Message> {
    (!text.trim().is_empty()).then(|| Message {
        ordinal: 0,
        role,
        text,
        timestamp: field(row, "timestamp").map(str::to_owned),
    })
}

/// Identify only a complete leading block with a known tag. Quoted
/// markup elsewhere in a request remains part of the message.
fn block<'a>(text: &'a str, names: &[&str]) -> Option<(&'a str, &'a str, &'a str)> {
    let (open, body) = text.trim_start().strip_prefix('<')?.split_once('>')?;
    let name = open.split_ascii_whitespace().next()?;
    if !names.contains(&name) {
        return None;
    }
    let (value, rest) = body.split_once(&format!("</{name}>"))?;
    Some((name, value, rest))
}

fn title(mut text: &str, tags: &[&str]) -> Option<String> {
    while let Some((_, _, rest)) = block(text, tags) {
        text = rest;
    }
    if let Some((_, wake, _)) = block(text, &["wake"]) {
        text = wake;
    }
    let line = text.trim().lines().next()?;
    Some(line.chars().take(100).collect())
}

#[derive(Default)]
struct Header {
    id: Option<String>,
    cwd: Option<String>,
    base: Option<Base>,
}

impl Header {
    fn cost(&self) -> usize {
        len(self.id.as_deref())
            .saturating_add(len(self.cwd.as_deref()))
            .saturating_add(self.base.as_ref().map_or(0, |base| base.session.len()))
    }

    fn observe(&mut self, format: Format, row: &Value) -> Result<()> {
        let (record, id) = match format {
            Format::ClaudeCode if !claude::hidden(row) => (row, field(row, "sessionId")),
            Format::Pi if row["type"] == "session" => (row, field(row, "id")),
            Format::Codex if row["type"] == "session_meta" => {
                let meta = &row["payload"];
                let source = &meta["source"];
                if !source["subagent"].is_null() || !source["subAgent"].is_null() {
                    return Err(Error::Subagent);
                }
                if let Some(value) = meta.get("history_base").filter(|v| !v.is_null()) {
                    let base = Base {
                        session: field(value, "thread_id").ok_or(Error::Base)?.to_owned(),
                        bytes: value["end_byte_offset"].as_u64().ok_or(Error::Base)?,
                    };
                    if self.base.as_ref().is_some_and(|previous| previous != &base) {
                        return Err(Error::Base);
                    }
                    self.base = Some(base);
                }
                (
                    meta,
                    field(meta, "id").or_else(|| field(meta, "session_id")),
                )
            }
            Format::Codex if row["type"] == "turn_context" => (&row["payload"], None),
            _ => return Ok(()),
        };
        if let Some(id) = id {
            if self.id.as_deref().is_some_and(|known| known != id) {
                return Err(Error::Identity);
            }
            self.id.get_or_insert_with(|| id.to_owned());
        }
        if self.cwd.is_none()
            && let Some(path) = record["cwd"].as_str().filter(|s| !s.trim().is_empty())
        {
            self.cwd = Some(path.to_owned());
        }
        Ok(())
    }

    fn identity(&self, format: Format, fallback: Option<&str>) -> Result<String> {
        self.id
            .as_deref()
            .or_else(|| fallback.filter(|s| format != Format::Codex && !s.trim().is_empty()))
            .map(str::to_owned)
            .ok_or(Error::Identity)
    }
}

struct Window {
    limits: Limits,
    header_bytes: usize,
    messages: VecDeque<Message>,
    count: u64,
    first_user: Option<u64>,
    bytes: usize,
    title: Option<String>,
    model: Option<String>,
    context: Option<Context>,
}

impl Window {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            header_bytes: 0,
            messages: VecDeque::new(),
            count: 0,
            first_user: None,
            bytes: 0,
            title: None,
            model: None,
            context: None,
        }
    }

    fn check(&self, extra: usize) -> Result<()> {
        let bytes = self
            .bytes
            .saturating_add(self.header_bytes)
            .saturating_add(extra)
            .saturating_add(len(self.title.as_deref()))
            .saturating_add(len(self.model.as_deref()));
        if bytes > self.limits.retained_bytes {
            return Err(Error::Limit);
        }
        Ok(())
    }

    fn push(&mut self, mut msg: Message) -> Result<()> {
        self.count += 1;
        msg.ordinal = self.count;
        if msg.role == Role::User {
            self.first_user.get_or_insert(msg.ordinal);
        }
        self.bytes = self.bytes.saturating_add(msg.cost());
        self.messages.push_back(msg);
        if self.messages.len() > self.limits.messages {
            let protect = self.messages.front().map(|m| m.ordinal) == self.first_user;
            let removed = self
                .messages
                .remove(usize::from(protect))
                .ok_or(Error::Limit)?;
            self.bytes -= removed.cost();
        }
        self.check(0)
    }

    fn finish(
        mut self,
        format: Format,
        header: Header,
        fallback: Option<&str>,
    ) -> Result<Transcript> {
        if self.first_user.is_none() {
            return Err(Error::Empty);
        }
        let session = header.identity(format, fallback)?;
        self.header_bytes = header.cost();
        self.check(if header.id.is_none() {
            session.len()
        } else {
            0
        })?;
        Ok(Transcript {
            format,
            session,
            missing_base: header.base,
            cwd: header.cwd.map(PathBuf::from),
            title: self.title,
            model: self.model,
            context: self.context,
            omitted: self.count - self.messages.len() as u64,
            messages: self.messages.into(),
        })
    }
}

/// Read one JSON Lines stream. A host can also supply a bounded decompressor.
/// Only Claude Code and Pi accept a host-supplied filename fallback ID.
/// The first user prompt and most recent visible messages survive eviction.
///
/// # Errors
/// Rejects invalid JSON, inconsistent identities, missing user prompts,
/// malformed links, subagent rollouts, exceeded limits and I/O failures.
pub fn read(
    format: Format,
    input: impl BufRead,
    fallback: Option<&str>,
    limits: Limits,
) -> Result<Transcript> {
    if limits.messages == 0 {
        return Err(Error::Limit);
    }
    let mut header = Header::default();
    let mut window = Window::new(limits);
    let mut claude = claude::Session::default();
    let mut codex = codex::Session::default();
    let mut pi = pi::Session::default();
    rows(input, limits, |row| {
        header.observe(format, row)?;
        window.header_bytes = header.cost();
        match format {
            Format::ClaudeCode => claude.observe(row, &mut window)?,
            Format::Codex => codex.observe(row, &mut window)?,
            Format::Pi => pi.observe(row, &mut window)?,
        }
        window.check(0)?;
        Ok(true)
    })?;
    match format {
        Format::ClaudeCode => claude.finish(&mut window)?,
        Format::Codex => codex.flush(&mut window)?,
        Format::Pi => pi.finish(&mut window)?,
    }
    window.finish(format, header, fallback)
}

fn rows(
    mut input: impl BufRead,
    limits: Limits,
    mut visit: impl FnMut(&Value) -> Result<bool>,
) -> Result<usize> {
    let mut line = Vec::new();
    let mut remaining = limits.bytes;
    let mut records = 0;
    loop {
        line.clear();
        let allowed = remaining.min(limits.record_bytes);
        let used = input
            .by_ref()
            .take(allowed.saturating_add(1))
            .read_until(b'\n', &mut line)
            .map_err(|_| Error::Unavailable)?;
        if used == 0 {
            return Ok(records);
        }
        if used as u64 > allowed || records >= limits.records {
            return Err(Error::Limit);
        }
        remaining -= used as u64;
        records += 1;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let row: Value = serde_json::from_slice(&line).map_err(|_| Error::Malformed)?;
        if !row.is_object() {
            return Err(Error::Malformed);
        }
        if !visit(&row)? {
            return Ok(records);
        }
    }
}
