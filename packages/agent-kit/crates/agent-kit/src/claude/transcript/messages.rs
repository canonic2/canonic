//! The text an agent adds to its own session file while it works. Prompts,
//! thinking, tool calls, tool results and subagents are left out.

use super::{Cursor, Error, open, read};
use crate::events::identifier;
use serde_json::Value;
use std::{
    convert::Infallible,
    path::{Path, PathBuf},
};

/// The model Claude Code names in replies it wrote itself, such as an API
/// error.
const SYNTHETIC: &str = "<synthetic>";

/// One block of text an agent wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Unique in the conversation and the same on every read.
    pub id: String,
    pub text: String,
}

/// Follows one conversation's session file. It holds only a position, so each
/// read costs what was added since the last one.
pub struct Messages {
    session: String,
    path: PathBuf,
    cursor: Option<Cursor>,
}

impl Messages {
    /// Follows `session` in the file at `path` from its first message. The
    /// file may not exist yet.
    #[must_use]
    pub fn from_start(session: &str, path: PathBuf) -> Self {
        Self {
            session: session.to_owned(),
            path,
            cursor: None,
        }
    }

    /// Follows `session` in the file at `path`, without the messages it
    /// already holds.
    ///
    /// # Errors
    /// Returns an error when the file can't be inspected or isn't the user's.
    pub fn from_end(session: &str, path: PathBuf) -> Result<Self, Error> {
        let mut messages = Self::from_start(session, path);
        messages.cursor = end(&messages.path)?;
        Ok(messages)
    }

    /// The messages added since the last read, oldest first. When the file
    /// was replaced or shortened, following continues at its current end:
    /// messages may be missed, but none is returned twice.
    ///
    /// One call reads at most 8 MiB. The next continues from there.
    ///
    /// # Errors
    /// Returns an error when `path` isn't the session's own file or can't be
    /// read. The position is kept, so a later read continues from it.
    pub fn read(&mut self) -> Result<Vec<Message>, Error> {
        let before = self.cursor.as_ref();
        let Some(batch) = read(
            &self.session,
            &self.session,
            None,
            &self.path,
            &self.path,
            before,
        )?
        else {
            return Ok(Vec::new());
        };
        if before.is_some_and(|before| !batch.continues(before)) {
            self.cursor = end(&self.path)?;
            return Ok(Vec::new());
        }
        let mut messages = Vec::new();
        let Ok((cursor, _)) = batch.visit(|row| {
            messages.extend(written(row, &self.session));
            Ok::<_, Infallible>(())
        });
        self.cursor = Some(cursor);
        Ok(messages)
    }
}

/// The position after everything the file at `path` holds, or `None` without
/// a file.
fn end(path: &Path) -> Result<Option<Cursor>, Error> {
    Ok(open(path)?.map(|(_, metadata)| Cursor::at(&metadata, metadata.len())))
}

/// The text blocks of one session file row, when the agent of `session`
/// wrote them.
fn written(row: &Value, session: &str) -> Vec<Message> {
    let message = &row["message"];
    let own = row["type"] == "assistant"
        && row["sessionId"] == session
        && row["isSidechain"] != true
        && message["model"] != SYNTHETIC;
    let Some(id) = row["uuid"].as_str().and_then(identifier).filter(|_| own) else {
        return Vec::new();
    };
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, block)| block["type"] == "text")
        .filter_map(|(index, block)| {
            let text = block["text"].as_str()?.trim();
            (!text.is_empty()).then(|| Message {
                id: format!("{id}.{index}"),
                text: text.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        fs::{self, OpenOptions},
        io::Write,
    };

    const SESSION: &str = "0b8f7a52-7c1e-4d0a-9f3b-2f6f0a1c9d11";

    fn session_file() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(format!("{SESSION}.jsonl"));
        (temp, path)
    }

    fn reply(uuid: &str, blocks: &Value) -> Value {
        json!({
            "type": "assistant", "uuid": uuid, "sessionId": SESSION, "isSidechain": false,
            "message": {"id": "msg_1", "model": "claude-acme", "content": blocks},
        })
    }

    fn text(uuid: &str, text: &str) -> Value {
        reply(uuid, &json!([{"type": "text", "text": text}]))
    }

    fn append(path: &Path, text: &str) {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    fn ids(messages: &[Message]) -> Vec<&str> {
        messages.iter().map(|message| message.id.as_str()).collect()
    }

    #[test]
    fn only_text_the_agent_wrote_is_a_message() {
        let (_temp, path) = session_file();
        let mut messages = Messages::from_start(SESSION, path.clone());
        assert_eq!(messages.read().unwrap(), []);
        let mut subagent = text("sub", "Searching.");
        subagent["isSidechain"] = json!(true);
        let mut other = text("other", "Another conversation.");
        other["sessionId"] = json!("another");
        let mut notice = text("notice", "API Error: 529");
        notice["message"]["model"] = json!(SYNTHETIC);
        for row in [
            json!({"type": "user", "uuid": "u", "sessionId": SESSION,
                "message": {"content": [{"type": "text", "text": "Run the tests."}]}}),
            reply(
                "mixed",
                &json!([
                    {"type": "thinking", "thinking": "Hm."},
                    {"type": "text", "text": "\n\nI'll run the tests.\n"},
                    {"type": "tool_use", "id": "t", "name": "Bash", "input": {}},
                    {"type": "text", "text": "  "},
                    {"type": "text", "text": "Then I'll fix them."},
                ]),
            ),
            subagent,
            other,
            notice,
        ] {
            append(&path, &format!("{row}\n"));
        }
        let read = messages.read().unwrap();
        assert_eq!(ids(&read), ["mixed.1", "mixed.4"]);
        assert_eq!(read[0].text, "I'll run the tests.");
    }

    #[test]
    fn each_read_returns_only_complete_new_rows() {
        let (_temp, path) = session_file();
        append(&path, &format!("{}\n", text("old", "From before.")));
        let mut messages = Messages::from_end(SESSION, path.clone()).unwrap();
        assert_eq!(messages.read().unwrap(), []);
        let row = text("new", "Working on it.").to_string();
        let (start, rest) = row.split_at(row.len() / 2);
        append(&path, start);
        assert_eq!(messages.read().unwrap(), []);
        append(&path, &format!("{rest}\n"));
        assert_eq!(ids(&messages.read().unwrap()), ["new.0"]);
        assert_eq!(messages.read().unwrap(), []);
    }

    #[test]
    fn a_rewritten_file_never_repeats_a_message() {
        let (temp, path) = session_file();
        let mut messages = Messages::from_start(SESSION, path.clone());
        let row = |uuid: &str| format!("{}\n", text(uuid, "Done."));
        append(&path, &["a", "b", "c"].map(row).concat());
        assert_eq!(messages.read().unwrap().len(), 3);
        fs::write(&path, ["a", "b"].map(row).concat()).unwrap();
        assert_eq!(messages.read().unwrap(), []);
        append(&path, &row("d"));
        assert_eq!(ids(&messages.read().unwrap()), ["d.0"]);
        let replacement = temp.path().join("replacement");
        fs::write(&replacement, ["a", "b", "d"].map(row).concat()).unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert_eq!(messages.read().unwrap(), []);
        append(&path, &row("e"));
        assert_eq!(ids(&messages.read().unwrap()), ["e.0"]);
    }
}
