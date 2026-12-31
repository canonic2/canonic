//! Thread operations on a trusted Codex app-server. A [`Plan`] holds the
//! state for one operation, including any required recovery. The host
//! authorizes every [`Call`] and serializes writers to the selected thread.
//! All parameters, IDs, cursors and response bodies are private.
use super::wire;
use crate::relay::{self, FRAME_BYTES, Result, error};
use serde_json::{Value, json};

pub mod goals;
pub mod images;
pub mod interrupt;
mod plan;
mod rewind;
pub use plan::{Boundary, Plan};
pub use rewind::Rewind;

fn invalid() -> relay::Error {
    error(
        "codex_thread",
        "Invalid or unexpected Codex thread operation",
    )
}

fn id(s: &str) -> Result<&str> {
    if s.trim().is_empty() || s.len() > 512 || s.contains(char::is_control) {
        return Err(invalid());
    }
    Ok(s)
}

fn identity(value: &Value) -> Result<&str> {
    id(value.as_str().ok_or_else(invalid)?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Create a thread without sending a turn.
    Start,
    List,
    Loaded,
    Read,
    Turns,
    Items,
    Resume,
    Fork,
    Archive,
    Unarchive,
    Revert,
    Rename,
    Unsubscribe,
    GoalGet,
    GoalSet,
    GoalClear,
}

impl Action {
    #[must_use]
    pub fn method(self) -> &'static str {
        match self {
            Self::Start => "thread/start",
            Self::List => "thread/list",
            Self::Loaded => "thread/loaded/list",
            Self::Read => wire::READ,
            Self::Turns => wire::TURNS,
            Self::Items => "thread/items/list",
            Self::Resume => "thread/resume",
            Self::Fork => "thread/fork",
            Self::Archive => wire::ARCHIVE,
            Self::Unarchive => "thread/unarchive",
            Self::Revert => "thread/revert",
            Self::Rename => "thread/name/set",
            Self::Unsubscribe => "thread/unsubscribe",
            Self::GoalGet => "thread/goal/get",
            Self::GoalSet => "thread/goal/set",
            Self::GoalClear => "thread/goal/clear",
        }
    }

    #[must_use]
    pub fn read_only(self) -> bool {
        matches!(
            self,
            Self::List | Self::Loaded | Self::Read | Self::Turns | Self::Items | Self::GoalGet
        )
    }
}

/// One exact native request before allocating the connection's request ID.
#[derive(Clone)]
pub struct Call {
    action: Action,
    params: Value,
}

impl Call {
    /// Use the native fields for an individual operation. The target of a
    /// fork or resume must be a thread ID. Preserve model, permissions, MCP
    /// and other caller-selected options without inserting instructions.
    ///
    /// # Errors
    /// Rejects alternate routing, missing IDs, missing mutation parameters
    /// and malformed or oversized parameter objects.
    pub fn new(action: Action, params: Value) -> Result<Self> {
        if !params.is_object()
            || serde_json::to_vec(&params).map_err(|_| invalid())?.len() >= FRAME_BYTES
        {
            return Err(invalid());
        }
        if action == Action::Start {
            if ["threadId", "lastTurnId", "path", "history", "forkedFromId"]
                .iter()
                .any(|key| params.get(*key).is_some())
            {
                return Err(invalid());
            }
        } else if !matches!(action, Action::List | Action::Loaded) {
            identity(&params["threadId"])?;
        }
        if matches!(action, Action::Fork | Action::Resume)
            && (params.get("path").is_some() || params.get("history").is_some())
        {
            return Err(invalid());
        }
        match action {
            Action::GoalGet | Action::GoalSet | Action::GoalClear => goals::check(action, &params)?,
            Action::Revert => {
                identity(&params["beforeTurnId"])?;
            }
            Action::Rename => {
                super::workspace::label(params["name"].as_str().ok_or_else(invalid)?)?;
            }
            Action::Fork if !params["lastTurnId"].is_null() => {
                identity(&params["lastTurnId"])?;
            }
            _ => {}
        }
        Ok(Self { action, params })
    }

    #[must_use]
    pub fn action(&self) -> Action {
        self.action
    }

    #[must_use]
    pub fn params(&self) -> &Value {
        &self.params
    }

    #[must_use]
    pub fn thread(&self) -> Option<&str> {
        self.params["threadId"].as_str()
    }

    fn check_response(&self, body: &Value) -> Result<()> {
        match self.action {
            Action::Start => {
                identity(&body["thread"]["id"])?;
                if !body["thread"]["forkedFromId"].is_null() {
                    return Err(invalid());
                }
            }
            Action::GoalGet | Action::GoalSet | Action::GoalClear => {
                goals::Receipt::read(self, body)?;
            }
            Action::Resume | Action::Read | Action::Revert | Action::Unarchive => {
                if body["thread"]["id"] != self.params["threadId"] {
                    return Err(invalid());
                }
            }
            Action::Fork => {
                let fork = &body["thread"];
                let new_id = identity(&fork["id"])?;
                if self.thread() == Some(new_id)
                    || (!fork["forkedFromId"].is_null()
                        && fork["forkedFromId"] != self.params["threadId"])
                {
                    return Err(invalid());
                }
            }
            Action::Turns | Action::List | Action::Loaded | Action::Items => {
                let rows = body["data"].as_array().ok_or_else(invalid)?;
                if self.params["limit"]
                    .as_u64()
                    .is_some_and(|limit| rows.len() as u64 > limit)
                {
                    return Err(invalid());
                }
                for row in rows {
                    match self.action {
                        Action::Loaded => {
                            identity(row)?;
                        }
                        Action::Items => {}
                        _ => {
                            identity(&row["id"])?;
                        }
                    }
                }
                if !body["nextCursor"].is_null() && !body["nextCursor"].is_string() {
                    return Err(invalid());
                }
            }
            Action::Unsubscribe if !body["status"].is_string() => return Err(invalid()),
            _ => {}
        }
        Ok(())
    }
}

/// Outcomes of native failures omit server messages and private request data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Declined,
    Archived,
    Closing,
    MissingRollout,
    LegacyHistory,
    Busy,
    Changed,
    MissingBoundary,
    Native(Option<i64>),
}

/// A delivered provider response or an idempotent result.
pub enum Success {
    Native { action: Action, body: Value },
    AlreadyArchived,
    Unchanged,
}

/// Known successful side effects survive later refusal or native failure.
/// On transport loss, reconcile possible side effects separately.
pub struct Report {
    pub created: Option<String>,
    pub unarchived: Option<String>,
    pub result: std::result::Result<Success, Failure>,
}

pub enum Progress {
    /// Inspect the next request and explicitly continue or decline.
    /// A closing-thread retry also requires waiting for the host window
    /// or the matching native notification.
    Review,
    Finished(Report),
}
