//! An in-memory index of explicitly disclosed session snapshots. Use a
//! separate index per tenant and access scope. A search filter is not an
//! authorization boundary. This module never opens a server database.
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use time::OffsetDateTime;

mod dates;
mod query;
mod read;
mod terms;
mod tool;
pub use query::{Query, Scope, Sort};
pub use read::{Direction, Read};
pub use tool::Tool;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid session search input")]
    Input,
    #[error("session or message unavailable")]
    Missing,
    #[error("session search budget exhausted")]
    Limit,
    #[error("session search index unavailable")]
    Index,
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Index
    }
}

/// Serialized UTF-8 byte budgets. Bound the original input before
/// decoding it. `SQLite` and the decoded snapshots also consume memory.
#[derive(Clone, Copy)]
pub struct Limits {
    pub source_bytes: usize,
    pub query_bytes: usize,
    pub result_bytes: usize,
}

pub struct Index {
    database: Connection,
    snapshots: BTreeMap<String, Snapshot>,
    limits: Limits,
    used: usize,
    partial: bool,
}

struct Snapshot {
    summary: Value,
    messages: Vec<Value>,
    positions: BTreeMap<String, usize>,
    brief: Vec<usize>,
    full: Vec<usize>,
    bytes: usize,
}

fn size(value: &impl serde::Serialize) -> Result<usize, Error> {
    Ok(serde_json::to_vec(value).map_err(|_| Error::Input)?.len())
}

fn string(value: &Value) -> Result<&str, Error> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or(Error::Input)
}

fn timestamp(value: &Value) -> Result<i64, Error> {
    value.as_i64().ok_or(Error::Input)
}

fn display(ms: i64) -> Result<String, Error> {
    let dt = OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .map_err(|_| Error::Input)?;
    Ok(format!("{} {:02}:{:02}", dt.date(), dt.hour(), dt.minute()))
}

fn summary(info: &Value) -> Result<Value, Error> {
    let mut value = json!({"sessionID":string(&info["id"])?,
        "title":info["title"].as_str().filter(|s|!s.is_empty()).unwrap_or("(untitled)"),
        "directory":string(&info["location"]["directory"])?,
        "created":display(timestamp(&info["time"]["created"])?)?,
        "updated":display(timestamp(&info["time"]["updated"])?)?});
    if !info["parentID"].is_null() {
        value["parentID"] = string(&info["parentID"])?.into();
    }
    Ok(value)
}

impl Index {
    /// Create a private, empty `FTS5` store with no file backing.
    ///
    /// # Errors
    /// Fails if `SQLite` cannot create the search tables.
    pub fn new(limits: Limits) -> Result<Self, Error> {
        let database = Connection::open_in_memory()?;
        database.execute_batch("PRAGMA temp_store=MEMORY;
          CREATE TABLE sessions(id TEXT PRIMARY KEY,project TEXT,dir TEXT,child INTEGER,updated INTEGER);
          CREATE INDEX recent ON sessions(updated DESC,id DESC);
          CREATE TABLE sources(num INTEGER PRIMARY KEY,sid TEXT,seq INTEGER,stamp INTEGER);
          CREATE INDEX contents ON sources(sid);
          CREATE VIRTUAL TABLE terms USING fts5(title,summary,prompt,answer,tokenize='porter unicode61 remove_diacritics 2');
          CREATE TRIGGER discard AFTER DELETE ON sources BEGIN DELETE FROM terms WHERE rowid=old.num; END;")?;
        Ok(Self {
            database,
            snapshots: BTreeMap::new(),
            limits,
            used: 0,
            partial: false,
        })
    }

    /// Mark search results incomplete during an incremental rebuild.
    pub fn set_partial(&mut self, partial: bool) {
        self.partial = partial;
    }

    /// Replace one session atomically with an unwrapped session record
    /// and its complete chronological SDK messages, including history
    /// before compaction. Validate scope and order before supplying rows.
    ///
    /// # Errors
    /// Fails on inconsistent or duplicate rows, exhausted storage budget
    /// or unavailable index. The old snapshot survives a failed update.
    pub fn replace(&mut self, info: &Value, messages: Vec<Value>) -> Result<(), Error> {
        let id = string(&info["id"])?;
        let summary = summary(info)?;
        let bytes = size(&(info, &messages))?;
        let used = self.used - self.snapshots.get(id).map_or(0, |item| item.bytes);
        if bytes > self.limits.source_bytes - used {
            return Err(Error::Limit);
        }
        let mut positions = BTreeMap::new();
        let mut brief = Vec::new();
        let mut full = Vec::new();
        let tx = self.database.transaction()?;
        tx.execute("DELETE FROM sources WHERE sid=?", [id])?;
        tx.execute(
            "INSERT OR REPLACE INTO sessions VALUES(?,?,?,?,?)",
            params![
                id,
                string(&info["projectID"])?,
                string(&info["location"]["directory"])?.replace('\\', "/"),
                !info["parentID"].is_null(),
                timestamp(&info["time"]["updated"])?
            ],
        )?;
        {
            let mut source = tx.prepare("INSERT INTO sources(sid,seq,stamp) VALUES(?,?,?)")?;
            let mut add = tx.prepare(
                "INSERT INTO terms(rowid,title,summary,prompt,answer) VALUES(?,?,?,?,?)",
            )?;
            let mut insert = |seq: Option<i64>,
                              created: &Value,
                              field: usize,
                              text: &str|
             -> Result<(), Error> {
                if !text.trim().is_empty() {
                    let row = source.insert(params![id, seq, timestamp(created)?])?;
                    let mut fields = [None; 4];
                    let folded = terms::fold(&text.chars().take(65536).collect::<String>());
                    fields[field] = Some(folded.as_str());
                    add.execute(params![row, fields[0], fields[1], fields[2], fields[3]])?;
                }
                Ok(())
            };
            if let Some(title) = info["title"].as_str() {
                insert(None, &info["time"]["created"], 0, title)?;
            }
            for (seq, row) in messages.iter().enumerate() {
                if row.get("sessionID").is_some_and(|v| v != id)
                    || positions
                        .insert(string(&row["id"])?.to_owned(), seq)
                        .is_some()
                {
                    return Err(Error::Input);
                }
                if read::visible(row, false) {
                    brief.push(seq);
                }
                if read::visible(row, true) {
                    full.push(seq);
                }
                let created = &row["time"]["created"];
                timestamp(created)?;
                if let Some((field, text)) = read::indexed(row)? {
                    let position = i64::try_from(seq).map_err(|_| Error::Limit)?;
                    insert(Some(position), created, field, &text)?;
                }
            }
        }
        tx.commit()?;
        self.snapshots.insert(
            id.to_owned(),
            Snapshot {
                summary,
                messages,
                positions,
                brief,
                full,
                bytes,
            },
        );
        self.used = used + bytes;
        Ok(())
    }

    /// Forget both search data and the retained transcript.
    ///
    /// # Errors
    /// Returns an index failure without publishing a partial removal.
    pub fn remove(&mut self, session: &str) -> Result<bool, Error> {
        let tx = self.database.transaction()?;
        tx.execute("DELETE FROM sources WHERE sid=?", [session])?;
        tx.execute("DELETE FROM sessions WHERE id=?", [session])?;
        tx.commit()?;
        if let Some(previous) = self.snapshots.remove(session) {
            self.used -= previous.bytes;
            return Ok(true);
        }
        Ok(false)
    }

    fn bounded(&self, value: Value) -> Result<Value, Error> {
        if size(&value)? > self.limits.result_bytes {
            return Err(Error::Limit);
        }
        Ok(value)
    }
}
