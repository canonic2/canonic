//! Prepare the visible conversation for a T3 Code move. Keep source
//! ownership, destination access and disclosure decisions in the host.
use crate::{
    dispatch::{Entry, Role, Thread, context::Location},
    relay::Result,
};
use serde::Serialize;
use serde_json::Value;

pub mod budget;
mod import;
pub use import::{Import, Receipt, Source};

const COUNT: usize = 2_000;
const BYTES: usize = 4 * 1024 * 1024;
const UNITS: usize = 200_000;

fn invalid() -> crate::relay::Error {
    crate::relay::error("t3_handoff", "Invalid T3 Code conversation move")
}

/// Host-approved sections, most important first. The first section starts
/// the newest report. No headings, instructions or timestamps are inferred.
#[derive(Clone, Copy, Default)]
pub struct Reports<'a> {
    pub sections: &'a [&'a str],
    pub created_at: &'a str,
}

/// One message in the receiver's import format.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub role: Role,
    pub text: String,
    pub created_at: String,
}

/// A chronological view for review. The serialized messages omit checkpoints,
/// queues, native continuations, attachments and message identifiers.
pub struct Conversation {
    messages: Vec<Message>,
    limited: bool,
}

impl Conversation {
    #[must_use]
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// True if a message was shortened or a budget stopped the scan early.
    #[must_use]
    pub fn limited(&self) -> bool {
        self.limited
    }

    /// Export settled messages of one branch, newest first during review.
    /// Return an approved ISO timestamp for each visible, completed message.
    /// Return `None` to exclude private, interrupted or synthetic entries.
    ///
    /// # Errors
    /// Refuses active turns, invalid report data and failed review.
    pub fn from_thread<S>(
        thread: &Thread<S>,
        reports: Reports<'_>,
        mut review: impl FnMut(Location, &Entry) -> Result<Option<String>>,
    ) -> Result<Self> {
        if thread.active.is_some() {
            return Err(crate::dispatch::busy());
        }
        let mut window = Window::new(reports)?;
        for record in thread.history().iter().rev() {
            for (index, entry) in record.messages.iter().enumerate().rev() {
                if !matches!(entry.role, Role::User | Role::Assistant)
                    || entry.text.trim().is_empty()
                {
                    continue;
                }
                let location = Location {
                    turn: record.id,
                    index,
                };
                if let Some(at) = review(location, entry)?
                    && !window.push(entry.role, &entry.text, &at)?
                {
                    return Ok(window.finish());
                }
            }
        }
        Ok(window.finish())
    }

    /// Read authorized T3 messages-view pages for one pinned thread revision.
    /// The callback gets the exclusive upper position, initially unbounded.
    /// Bound incoming bytes, check the revision and validate ISO timestamps
    /// at the source. Review each visible item again before disclosure.
    ///
    /// # Errors
    /// Rejects unreadable, malformed, repeated, overlapping or out-of-order
    /// pages and refuses incomplete scans at the host's page limit.
    pub fn from_pages(
        max_pages: usize,
        reports: Reports<'_>,
        mut read: impl FnMut(Option<i64>) -> Result<Value>,
        mut approve: impl FnMut(&Value) -> Result<bool>,
    ) -> Result<Self> {
        let mut window = Window::new(reports)?;
        let mut before = None;
        for _ in 0..max_pages {
            let page = read(before)?;
            let items = page["items"].as_array().ok_or_else(invalid)?;
            let earlier = page["hasEarlier"].as_bool().ok_or_else(invalid)?;
            if items.len() > COUNT || (earlier && items.is_empty()) {
                return Err(invalid());
            }
            for row in items.iter().rev() {
                let position = row["position"].as_i64().ok_or_else(invalid)?;
                if before.is_some_and(|bound| position >= bound) {
                    return Err(invalid());
                }
                before = Some(position);
                let item = &row["item"];
                let role = match item["type"].as_str().ok_or_else(invalid)? {
                    "user_message" => Role::User,
                    "assistant_message" if !item["streaming"].as_bool().ok_or_else(invalid)? => {
                        Role::Assistant
                    }
                    _ => continue,
                };
                let text = item["text"].as_str().ok_or_else(invalid)?;
                if text.trim().is_empty() || !approve(item)? {
                    continue;
                }
                let at = if item["startedAt"].is_null() {
                    &item["updatedAt"]
                } else {
                    &item["startedAt"]
                };
                if !window.push(role, text, at.as_str().ok_or_else(invalid)?)? {
                    return Ok(window.finish());
                }
            }
            if !earlier || window.full() {
                window.limited |= earlier;
                return Ok(window.finish());
            }
        }
        Err(crate::relay::error(
            "t3_handoff_pages",
            "Conversation page limit reached",
        ))
    }
}

fn encoded(value: &(impl Serialize + ?Sized)) -> Result<usize> {
    serde_json::to_vec(value)
        .map(|v| v.len())
        .map_err(|_| invalid())
}

/// Stop before a surrogate pair that straddles the receiver's cutoff.
fn prefix(text: &str) -> &str {
    if text.len() <= UNITS {
        return text;
    }
    let mut remaining = UNITS;
    for (i, ch) in text.char_indices() {
        let Some(next) = remaining.checked_sub(ch.len_utf16()) else {
            return &text[..i];
        };
        remaining = next;
    }
    text
}

struct Window {
    messages: Vec<Message>,
    reports: Vec<Message>,
    remaining: usize,
    limited: bool,
}

impl Window {
    fn new(reports: Reports<'_>) -> Result<Self> {
        let mut window = Self {
            messages: Vec::new(),
            reports: Vec::new(),
            remaining: BYTES,
            limited: false,
        };
        let mut chunk = String::new();
        let mut size = 0;
        for &section in reports.sections {
            if section.len() > UNITS * 3 || section.trim().is_empty() || prefix(section) != section
            {
                return Err(invalid());
            }
            let extra = encoded(section)? + if size == 0 { 0 } else { 4 };
            if !chunk.is_empty() && size + extra > 12_000 {
                if !window.push(Role::Assistant, &chunk, reports.created_at)? {
                    return Err(invalid());
                }
                chunk.clear();
                size = 0;
            }
            if !chunk.is_empty() {
                chunk.push_str("\n\n");
            }
            size += extra;
            chunk.push_str(section);
        }
        if !chunk.is_empty() && !window.push(Role::Assistant, &chunk, reports.created_at)? {
            return Err(invalid());
        }
        window.reports = std::mem::take(&mut window.messages);
        Ok(window)
    }

    fn full(&self) -> bool {
        self.messages.len() + self.reports.len() >= COUNT
    }

    fn push(&mut self, role: Role, text: &str, at: &str) -> Result<bool> {
        if at.len() > 64 || at.trim().is_empty() || at.chars().any(char::is_control) {
            return Err(invalid());
        }
        let part = prefix(text);
        if part.trim().is_empty() {
            return Err(invalid());
        }
        let message = Message {
            role,
            text: part.to_owned(),
            created_at: at.to_owned(),
        };
        let cost = encoded(&message)? + 1;
        if self.full() || cost > self.remaining {
            self.limited = true;
            return Ok(false);
        }
        self.limited |= part.len() < text.len();
        self.remaining -= cost;
        self.messages.push(message);
        Ok(true)
    }

    fn finish(mut self) -> Conversation {
        let after_exchange = [Role::User, Role::Assistant]
            .into_iter()
            .filter_map(|role| self.messages.iter().position(|m| m.role == role))
            .max()
            .map_or(0, |index| index + 1);
        self.messages
            .splice(after_exchange..after_exchange, self.reports);
        self.messages.reverse();
        Conversation {
            messages: self.messages,
            limited: self.limited,
        }
    }
}
