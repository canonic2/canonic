//! Session-scoped ACP v1 command discovery. Names describe the peer's
//! capabilities. Display strings, argument hints and prompts are untrusted.
use super::{Child, Error, id};
use crate::acp::{Update, UpdateKind};
use std::collections::BTreeSet;

pub struct Entry<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub hint: Option<&'a str>,
}

pub struct Commands<'a> {
    entries: Vec<Entry<'a>>,
}

/// Preserve unrecognized input exactly. ACP does not distinguish
/// commands from skills in a menu. Resolve that locally only if hosting.
#[derive(PartialEq, Eq)]
pub enum Route<'a> {
    Message(&'a str),
    Compact,
    Invoke { name: &'a str, arguments: &'a str },
}

fn split(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let (name, tail) = rest.split_at(end);
    // A line break ends the command separator. Keep indentation and
    // any further blank lines in the argument itself.
    let arguments = tail.trim_start_matches(|ch: char| ch.is_whitespace() && ch != '\n');
    (!name.is_empty()).then(|| (name, arguments.strip_prefix('\n').unwrap_or(arguments)))
}

impl<'a> Commands<'a> {
    /// Parse a complete replacement for `session`. Discard the old menu
    /// when the session detaches or a replacement fails validation.
    ///
    /// # Errors
    /// Rejects child or unrelated updates, invalid descriptors, duplicate
    /// names and menus larger than the chosen bound.
    pub fn parse(update: &'a Update, session: &str, limit: usize) -> Result<Self, Error> {
        if update.session != session
            || update.kind != UpdateKind::Commands
            || Child::parse(&update.data, Some(session))?.is_some()
        {
            return Err(Error::Scope);
        }
        let list = update.data["availableCommands"]
            .as_array()
            .ok_or(Error::Invalid)?;
        if list.len() > limit {
            return Err(Error::Limit);
        }
        let mut names = BTreeSet::new();
        let mut entries = Vec::with_capacity(list.len());
        for row in list {
            let name = id(&row["name"])?;
            if name.starts_with('/') || name.contains(char::is_whitespace) || !names.insert(name) {
                return Err(Error::Invalid);
            }
            let description = row["description"].as_str().ok_or(Error::Invalid)?;
            let hint = row
                .get("input")
                .filter(|v| !v.is_null())
                .map(|input| input["hint"].as_str().ok_or(Error::Invalid))
                .transpose()?;
            entries.push(Entry {
                name,
                description,
                hint,
            });
        }
        Ok(Self { entries })
    }

    #[must_use]
    pub fn entries(&self) -> &[Entry<'a>] {
        &self.entries
    }

    /// Classify an outgoing visible user prompt using the last menu.
    /// Always send the original blocks to an ACP peer.
    #[must_use]
    pub fn route<'t>(&self, text: &'t str) -> Route<'t> {
        let Some((name, arguments)) = split(text) else {
            return Route::Message(text);
        };
        if !self.entries.iter().any(|item| item.name == name) {
            return Route::Message(text);
        }
        if name == "compact" {
            Route::Compact
        } else {
            Route::Invoke { name, arguments }
        }
    }
}

/// Optional routing for an application providing an ACP endpoint.
/// Dispatch only after current project and session authorization.
#[derive(PartialEq, Eq)]
pub enum Selection<'a> {
    Message(&'a str),
    Compact,
    Command { name: &'a str, arguments: &'a str },
    Skill { name: &'a str, prompt: &'a str },
}

impl<'a> Selection<'a> {
    /// Use the same visible command and skill IDs advertised to this
    /// session. These lookups select a name only. They must not execute it.
    pub fn resolve(
        text: &'a str,
        command: impl FnOnce(&str) -> bool,
        skill: impl FnOnce(&str) -> bool,
    ) -> Self {
        let Some((name, arguments)) = split(text) else {
            return Self::Message(text);
        };
        if name == "compact" {
            Self::Compact
        } else if command(name) {
            Self::Command { name, arguments }
        } else if skill(name) {
            Self::Skill { name, prompt: text }
        } else {
            Self::Message(text)
        }
    }
}
