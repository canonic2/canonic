use super::{Result, Value, invalid, protocol};
use crate::acp::{Update, UpdateKind};
use std::collections::BTreeSet;

const MAX_PATHS: usize = 256;
const MAX_BYTES: usize = 64 * 1024;

/// Agent-supplied operation. A command subject always denotes execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Read,
    Search,
    Think,
    Edit,
    Delete,
    Move,
    Execute,
    Other,
}

impl Kind {
    fn parse(value: &Value) -> Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        Ok(Some(
            match protocol::id(value.as_str().ok_or_else(invalid)?)? {
                "read" => Self::Read,
                "search" => Self::Search,
                "think" => Self::Think,
                "edit" => Self::Edit,
                "delete" => Self::Delete,
                "move" => Self::Move,
                "execute" => Self::Execute,
                _ => Self::Other,
            },
        ))
    }
}

#[derive(Clone, Default)]
struct Paths {
    files: BTreeSet<String>,
    bytes: usize,
}

impl Paths {
    fn insert(&mut self, path: &str) -> Option<()> {
        if self.files.contains(path) {
            return Some(());
        }
        if path.trim().is_empty()
            || path.contains('\0')
            || path.len() > 4096
            || self.files.len() >= MAX_PATHS
        {
            return None;
        }
        self.bytes = self
            .bytes
            .checked_add(path.len())
            .filter(|n| *n <= MAX_BYTES)?;
        self.files.insert(path.to_owned());
        Some(())
    }

    fn read(tool: &Value) -> Option<Self> {
        let mut paths = Self::default();
        if !tool["locations"].is_null() {
            for entry in tool["locations"].as_array()? {
                paths.insert(entry["path"].as_str()?)?;
            }
        }
        if !tool["content"].is_null() {
            for entry in tool["content"].as_array()? {
                match entry["type"].as_str()? {
                    "content" | "terminal" => (),
                    "diff" => paths.diff(entry)?,
                    _ => return None,
                }
            }
        }
        let raw = &tool["rawInput"];
        if !raw.is_null() {
            raw.as_object()?;
            for name in ["path", "filePath", "file_path"] {
                if !raw[name].is_null() {
                    paths.insert(raw[name].as_str()?)?;
                }
            }
        }
        Some(paths)
    }

    fn diff(&mut self, entry: &Value) -> Option<()> {
        if entry["changes"].is_null() || !entry["path"].is_null() {
            self.insert(entry["path"].as_str()?)?;
        }
        if !entry["changes"].is_null() {
            for change in entry["changes"].as_array()? {
                match change["operation"].as_str()? {
                    "move" => self.insert(change["oldPath"].as_str()?)?,
                    "add" | "delete" | "modify" | "copy" => (),
                    _ => return None,
                }
                self.insert(change["path"].as_str()?)?;
            }
        }
        Some(())
    }
}

/// Evidence for one live tool call. Start fresh for each connection, turn
/// and session. Discard on completion, a gap or a rejected update.
#[derive(Clone)]
pub struct Call {
    session: String,
    id: String,
    kind: Option<Kind>,
    paths: Option<Paths>,
}

impl Call {
    fn parse(session: &str, tool: &Value) -> Result<Self> {
        let id = protocol::id(tool["toolCallId"].as_str().ok_or_else(invalid)?)?;
        if id.starts_with("interaction_") {
            return Err(invalid());
        }
        Ok(Self {
            session: protocol::id(session)?.to_owned(),
            id: id.to_owned(),
            kind: Kind::parse(&tool["kind"])?,
            paths: Paths::read(tool),
        })
    }

    pub(super) fn request(params: &Value) -> Result<Self> {
        if params["_meta"]["kiro"]["type"] == "turn_approval" {
            return Err(invalid());
        }
        let mut call = Self::parse(
            params["sessionId"].as_str().ok_or_else(invalid)?,
            &params["toolCall"],
        )?;
        if params["subject"]["type"] == "command" {
            call.kind = Some(Kind::Execute);
        }
        Ok(call)
    }

    /// Collect data from a tool call or a change to that call.
    ///
    /// # Errors
    /// Rejects other notifications, missing identities and malformed kinds.
    pub fn from_update(update: &Update) -> Result<Self> {
        if !matches!(update.kind, UpdateKind::Tool | UpdateKind::ToolChange)
            || update.child().is_some()
        {
            return Err(invalid());
        }
        Self::parse(&update.session, &update.data)
    }

    /// Include all prior and current write targets. An incomplete set stays
    /// unknown even after a later message names one valid path.
    ///
    /// # Errors
    /// Refuses a different session, call or conflicting operation. Stop
    /// automatic handling of this call on an error.
    pub fn include(&mut self, other: &Self) -> Result<()> {
        if self.session != other.session
            || self.id != other.id
            || self.kind.zip(other.kind).is_some_and(|(a, b)| a != b)
        {
            return Err(invalid());
        }
        self.kind = self.kind.or(other.kind);
        self.paths = self.paths.take().and_then(|mut paths| {
            for path in &other.paths.as_ref()?.files {
                paths.insert(path)?;
            }
            Some(paths)
        });
        Ok(())
    }

    #[must_use]
    pub fn identity(&self) -> (&str, &str) {
        (&self.session, &self.id)
    }

    #[must_use]
    pub fn kind(&self) -> Option<Kind> {
        self.kind
    }

    /// Exact paths, before filesystem checks. Unknown and empty sets
    /// cannot establish containment.
    #[must_use]
    pub fn paths(&self) -> Option<&BTreeSet<String>> {
        self.paths.as_ref().map(|paths| &paths.files)
    }
}
