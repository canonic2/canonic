//! Bounded reads of one exact native transcript, such as the one supplied by a
//! Claude hook. The SDK's `SessionMessage` contract preserves API message IDs
//! and usage. No transcript discovery, prompt matching, payload storage or
//! model call occurs.

mod messages;

pub use messages::{Message, Messages};

use crate::{
    events::identifier,
    usage::{Outcome, Tokens},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{File, Metadata, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const MAX_READ: u64 = 8 * 1024 * 1024;
const MAX_LINE: usize = 2 * 1024 * 1024;

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    device: u64,
    inode: u64,
    offset: u64,
    skipping: bool,
}

impl Cursor {
    fn at(metadata: &Metadata, offset: u64) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            offset,
            ..Self::default()
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Claude transcript does not match the native session file")]
    Identity,
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// A bounded in-memory read. Recheck the saved cursor before visiting rows
/// if more than one hook can update the same session.
pub struct Batch {
    cursor: Cursor,
    bytes: Vec<u8>,
}

/// Read only the transcript identified by a hook. Pass an opaque owner ID
/// for the caller's cursor index and the last successfully committed cursor.
///
/// # Errors
/// Returns an identity error for mismatched session paths or ownership, and an I/O error if the file cannot be inspected or read.
pub fn read(
    execution: &str,
    session: &str,
    agent: Option<&str>,
    main: &Path,
    path: &Path,
    before: Option<&Cursor>,
) -> Result<Option<Batch>, Error> {
    if [Some(session), agent]
        .into_iter()
        .flatten()
        .any(|id| identifier(id).is_none() || id.contains('/'))
    {
        return Err(Error::Identity);
    }
    if !path.is_absolute() || path.extension().is_none_or(|ext| ext != "jsonl") {
        return Err(Error::Identity);
    }
    let expected = agent.map_or_else(|| session.to_owned(), |agent| format!("agent-{agent}"));
    if path.file_stem().and_then(|name| name.to_str()) != Some(&expected) {
        return Err(Error::Identity);
    }
    if agent.is_some() {
        let base = main
            .parent()
            .ok_or(Error::Identity)?
            .join(session)
            .join("subagents")
            .canonicalize()?;
        if !path.canonicalize()?.starts_with(base) {
            return Err(Error::Identity);
        }
    }

    let Some((mut file, metadata)) = open(path)? else {
        return Ok(None);
    };
    let mut cursor = before
        .cloned()
        .filter(|cursor| {
            cursor.device == metadata.dev()
                && cursor.inode == metadata.ino()
                && cursor.offset <= metadata.len()
        })
        .unwrap_or_else(|| Cursor::at(&metadata, 0));
    cursor.owner = Some(execution.to_owned());
    file.seek(SeekFrom::Start(cursor.offset))?;
    let mut bytes = Vec::new();
    file.take(MAX_READ).read_to_end(&mut bytes)?;

    Ok(Some(Batch { cursor, bytes }))
}

/// The user's own regular file at `path`, or `None` when there is none.
fn open(path: &Path) -> Result<Option<(File, Metadata)>, Error> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != nix::unistd::getuid().as_raw() {
        return Err(Error::Identity);
    }
    Ok(Some((file, metadata)))
}

impl Batch {
    /// Whether this read continues at `before`, not at the start of a file
    /// that was replaced or shortened since.
    fn continues(&self, before: &Cursor) -> bool {
        (self.cursor.device, self.cursor.inode, self.cursor.offset)
            == (before.device, before.inode, before.offset)
    }

    /// Return the new cursor and count of malformed or oversized rows. A failed
    /// visitor returns no cursor so the caller can replay the batch safely.
    ///
    /// # Errors
    /// Propagates the first error from the visitor.
    pub fn visit<E>(
        self,
        mut visit: impl FnMut(&Value) -> Result<(), E>,
    ) -> Result<(Cursor, u64), E> {
        let Self { mut cursor, bytes } = self;
        let mut dropped = 0;
        let mut start = 0;
        for end in memchr::memchr_iter(b'\n', &bytes) {
            let line = &bytes[start..end];
            start = end + 1;
            if cursor.skipping {
                cursor.skipping = false;
                continue;
            }
            if line.len() > MAX_LINE {
                dropped += 1;
                continue;
            }
            let Ok(row) = serde_json::from_slice::<Value>(line) else {
                dropped += 1;
                continue;
            };
            visit(&row)?;
        }
        // Incomplete asynchronous writes are read again. An overlong line is
        // explicitly lost once and skipped through its eventual newline.
        if bytes.len() as u64 == MAX_READ && bytes.len() - start > MAX_LINE {
            start = bytes.len();
            cursor.skipping = true;
            dropped += 1;
        }
        cursor.offset += start as u64;

        Ok((cursor, dropped))
    }
}

/// Read the parent tool ID from an optional subagent sidecar.
///
/// # Errors
/// Returns an I/O error if an opened sidecar cannot be inspected or read.
pub fn parent_tool(path: &Path) -> std::io::Result<Option<String>> {
    // Same exact-file metadata convention exposed by get_subagent_messages.
    // An absent optional sidecar leaves the hook's coarser parent intact.
    let path = path.with_extension("meta.json");
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
    else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != nix::unistd::getuid().as_raw()
        || metadata.len() > 16 * 1024
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 {
        return Ok(None);
    }
    let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };

    Ok(meta["toolUseId"]
        .as_str()
        .and_then(identifier)
        .map(str::to_owned))
}

/// Only metadata is projected. No prompt, tool arguments or output are copied.
pub struct Response<'a> {
    pub id: &'a str,
    pub model: Option<&'a str>,
    pub version: Option<&'a str>,
    pub tokens: Tokens,
    pub outcome: Outcome,
    pub tools: Vec<Call<'a>>,
}
pub struct Call<'a> {
    pub id: &'a str,
    pub kind: CallKind<'a>,
}
pub enum CallKind<'a> {
    Skill(Option<&'a str>),
    Mcp {
        server: Option<&'a str>,
        tool: Option<&'a str>,
    },
    Native(&'a str),
}
fn tool(block: &Value) -> Option<Call<'_>> {
    if block["type"] != "tool_use" {
        return None;
    }
    let id = identifier(block["id"].as_str()?)?;
    let name = identifier(block["name"].as_str()?)?;
    let kind = if name == "Skill" {
        CallKind::Skill(block["input"]["skill"].as_str().and_then(identifier))
    } else if let Some((server, tool)) = name
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"))
    {
        CallKind::Mcp {
            server: identifier(server),
            tool: identifier(tool),
        }
    } else {
        CallKind::Native(name)
    };
    Some(Call { id, kind })
}

pub fn response<'a>(row: &'a Value, session: &str, agent: Option<&str>) -> Option<Response<'a>> {
    if row["type"] != "assistant" || row["sessionId"].as_str() != Some(session) {
        return None;
    }
    if let (Some(expected), Some(actual)) = (agent, row["agentId"].as_str())
        && expected != actual
    {
        return None;
    }
    let message = &row["message"];

    let usage = &message["usage"];
    Some(Response {
        id: identifier(message["id"].as_str()?)?,
        model: message["model"].as_str().and_then(identifier),
        version: row["version"].as_str().and_then(identifier),
        tokens: Tokens {
            input: usage["input_tokens"].as_u64(),
            output: usage["output_tokens"].as_u64(),
            cache_read_input: usage["cache_read_input_tokens"].as_u64(),
            cache_write_input: usage["cache_creation_input_tokens"].as_u64(),
            reasoning_output: usage["output_tokens_details"]["thinking_tokens"].as_u64(),
        },
        outcome: if message["stop_reason"].is_string() {
            Outcome::Completed
        } else {
            Outcome::Incomplete
        },
        tools: message["content"]
            .as_array()
            .filter(|blocks| blocks.len() <= 1024)
            .into_iter()
            .flatten()
            .filter_map(tool)
            .collect(),
    })
}
