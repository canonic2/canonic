//! Inspect native Kiro permissions. File paths and resource descriptions
//! are display data supplied by the provider. They grant no authority.
use super::{Result, Value, invalid, protocol};
use crate::acp::permission::{Scope as Native, options, selected};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub enum Scope {
    Once,
    /// May persist for the workspace or more broadly.
    Persistent,
    Reject,
}

pub struct Review<'a> {
    pub files: Vec<&'a str>,
    pub resource: Option<&'a str>,
    pub capability: Option<&'a str>,
    pub turn: bool,
    choices: BTreeMap<Native, &'a str>,
}

fn description(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

impl<'a> Review<'a> {
    /// Inspect a request from the selected session before asking the host.
    /// Use the original request to review complete commands and edits.
    ///
    /// # Errors
    /// Refuses missing IDs, foreign sessions, ambiguous options and
    /// malformed file lists. Unknown option kinds cannot be selected.
    pub fn parse(session: &str, params: &'a Value) -> Result<Self> {
        if params["sessionId"] != protocol::id(session)? {
            return Err(invalid());
        }
        let choices = options(params)?;
        let info = &params["_meta"]["kiro"];
        let turn = info["type"] == "turn_approval";
        let mut files = Vec::new();
        let mut seen = BTreeSet::new();
        if turn && let Some(entries) = info.get("files") {
            for entry in entries.as_array().ok_or_else(invalid)? {
                let path = description(entry)
                    .or_else(|| description(&entry["path"]))
                    .ok_or_else(invalid)?;
                let name = path
                    .strip_prefix("file://")
                    .filter(|s| s.starts_with('/'))
                    .unwrap_or(path);
                if seen.insert(name) {
                    files.push(path);
                }
            }
        }
        let consent = &info["consent"];
        Ok(Self {
            turn,
            files,
            resource: description(&consent["resource"]),
            capability: description(&consent["capability"])
                .or_else(|| description(&info["toolId"])),
            choices,
        })
    }

    #[must_use]
    pub fn option(&self, scope: Scope) -> Option<&'a str> {
        let native = match scope {
            Scope::Once => Native::AllowOnce,
            Scope::Persistent => Native::AllowAlways,
            Scope::Reject => Native::RejectOnce,
        };
        self.choices.get(&native).copied()
    }

    /// Select only a one-time approval. If absent the host must ask for a
    /// separate decision or refuse. There is no persistent fallback.
    #[must_use]
    pub fn once(&self) -> Option<Value> {
        self.option(Scope::Once).map(selected)
    }

    /// Bind an operator's reviewed choice to its exact scope and ID.
    ///
    /// # Errors
    /// Rejects an absent or mismatched choice.
    pub fn decide(&self, scope: Scope, id: &str) -> Result<Value> {
        if self.option(scope) != Some(id) {
            return Err(invalid());
        }
        Ok(selected(id))
    }
}
