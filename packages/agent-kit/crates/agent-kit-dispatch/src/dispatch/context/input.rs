//! Prepare the first message after a handoff. All text, including
//! separators, comes from the caller. Nothing is sent or acknowledged.
use crate::{
    acp::{Update, UpdateKind},
    dispatch::Draft,
    relay::{Result, error},
};
use serde_json::Value;
use std::collections::BTreeSet;

fn invalid() -> crate::relay::Error {
    error("agent_commands", "Invalid command advertisement")
}

/// Names without the initial slash. Scope one list to the current
/// provider, folder, session and authorization. Replace on every update.
#[derive(Default)]
pub struct Commands {
    names: BTreeSet<String>,
    extensions: BTreeSet<String>,
}

impl Commands {
    /// Supply an approved menu or native command list.
    ///
    /// # Errors
    /// Rejects empty names, leading slashes, whitespace and control characters.
    pub fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Self> {
        let mut result = Self::default();
        for name in names {
            result.add(name)?;
        }
        Ok(result)
    }

    fn add(&mut self, name: &str) -> Result<bool> {
        if name.is_empty()
            || name.starts_with('/')
            || name.contains(char::is_whitespace)
            || name.contains(char::is_control)
        {
            return Err(invalid());
        }
        Ok(self.names.insert(name.into()))
    }

    /// Read an ACP command replacement from the named session.
    ///
    /// # Errors
    /// Rejects unrelated updates and malformed command lists.
    pub fn acp(session: &str, update: &Update) -> Result<Self> {
        if session.is_empty() || update.session != session || update.kind != UpdateKind::Commands {
            return Err(invalid());
        }
        Self::parse(&update.data["availableCommands"], false)
    }

    /// Read the successful, correlated `get_commands` response's data.
    ///
    /// # Errors
    /// Rejects missing commands or malformed names.
    pub fn pi(data: &Value) -> Result<Self> {
        Self::parse(&data["commands"], true)
    }

    fn parse(commands: &Value, pi: bool) -> Result<Self> {
        let mut result = Self::default();
        for command in commands.as_array().ok_or_else(invalid)? {
            let name = command["name"].as_str().ok_or_else(invalid)?;
            if result.add(name)? && pi && command["source"] == "extension" {
                result.extensions.insert(name.into());
            } else {
                result.extensions.remove(name);
            }
        }
        Ok(result)
    }

    #[must_use]
    pub fn extension(&self, name: &str) -> bool {
        self.extensions.contains(name)
    }

    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }
}

/// Use explicit input boundaries from the composer. Never infer what
/// the user wrote by searching the rendered transcript.
#[derive(Clone, Copy)]
pub enum Part<'a> {
    /// Fresh input eligible for host-owned skill expansion.
    Typed(&'a str),
    /// Quoted or generated text, including any separators.
    Literal(&'a str),
}

/// Opt into protecting a displayed quotation from a provider that scans
/// its entire input for dollar-prefixed skills. Insert a word joiner only
/// for approved names. Apply to quote text alone, before adding metadata.
/// Names use ASCII letters, digits, underscores and hyphens.
#[must_use]
pub fn quote_skills(text: &str, mut known: impl FnMut(&str) -> bool) -> String {
    let mut result = String::new();
    let mut from = 0;
    for (offset, _) in text.match_indices('$') {
        let tail = &text[offset + 1..];
        let length = tail
            .bytes()
            .take_while(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            .count();
        if length != 0 && known(&tail[..length]) {
            result.push_str(&text[from..=offset]);
            from = offset + 1;
            result.push('\u{2060}');
        }
    }
    result.push_str(&text[from..]);
    result
}

/// Supply only for a standalone user message. The host authorizes the
/// operation and scopes both lists to the current provider and workspace.
pub struct Standalone<'a> {
    pub cached: &'a Commands,
    pub live: &'a Commands,
}

/// One proposed delivery. Keep the pending handoff until the host
/// confirms acceptance of a message that actually carried it.
pub struct Prepared {
    text: String,
    boundary: usize,
    command: bool,
    deferred: bool,
}

impl Prepared {
    /// `history` is a fully rendered, authorized prefix. Use `Some("")`
    /// for pending files without text. Omit menus for joined steers,
    /// continuations and provider-specific operations.
    /// Expansion runs only on fresh text and never on a bare command.
    ///
    /// # Errors
    /// Propagates the application's skill lookup or rendering errors.
    pub fn draft(
        history: Option<&str>,
        draft: &Draft,
        standalone: Option<Standalone<'_>>,
        expand: impl FnMut(&str) -> Result<String>,
    ) -> Result<Self> {
        if draft.attachments.is_empty()
            && let Some(commands) = standalone
            && let Some(name) = draft
                .text
                .split_whitespace()
                .next()
                .and_then(|s| s.strip_prefix('/'))
            && commands.cached.contains(name)
            && commands.live.contains(name)
        {
            return Ok(Self {
                text: draft.text.clone(),
                boundary: 0,
                command: true,
                deferred: history.is_some(),
            });
        }
        Self::render(history, &[Part::Typed(&draft.text)], expand)
    }

    /// Render mixed content without command promotion. Quotes and other
    /// literal content are never offered for expansion.
    ///
    /// # Errors
    /// Propagates the application's skill lookup or rendering errors.
    pub fn render(
        history: Option<&str>,
        parts: &[Part<'_>],
        mut expand: impl FnMut(&str) -> Result<String>,
    ) -> Result<Self> {
        let mut text = history.unwrap_or_default().to_owned();
        let boundary = text.len();
        for part in parts {
            match part {
                Part::Typed(input) => text.push_str(&expand(input)?),
                Part::Literal(quote) => text.push_str(quote),
            }
        }
        Ok(Self {
            text,
            boundary,
            command: false,
            deferred: false,
        })
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Byte-exact approved prefix, excluding the current message.
    #[must_use]
    pub fn history(&self) -> &str {
        &self.text[..self.boundary]
    }

    /// The current message, without any handed-off history.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.text[self.boundary..]
    }

    #[must_use]
    pub fn is_command(&self) -> bool {
        self.command
    }

    #[must_use]
    pub fn deferred(&self) -> bool {
        self.deferred
    }
}
