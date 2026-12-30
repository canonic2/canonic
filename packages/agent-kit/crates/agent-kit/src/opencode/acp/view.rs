//! Interpret session updates without assembling a second transcript. The
//! caller owns durable storage and receives the original update plus the
//! scope, retry transition and compaction information.
use super::{Child, Error, id};
use crate::acp::{Event, Update, UpdateKind};
use serde_json::Value;

#[derive(Clone)]
pub struct Retry {
    pub attempt: u64,
    pub next: String,
    pub kind: String,
    pub status: Option<u16>,
}

impl Retry {
    fn parse(data: &Value) -> Result<Self, Error> {
        let cause = &data["error"];
        let status = cause
            .get("status")
            .map(|s| {
                s.as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or(Error::Invalid)
            })
            .transpose()?;
        Ok(Self {
            attempt: data["attempt"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or(Error::Invalid)?,
            next: id(&data["nextRetryAt"])?.into(),
            kind: id(&cause["type"])?.into(),
            status,
        })
    }
}

/// Latest context window and optional cumulative cost for a session.
/// The effective limit may change and usage may exceed the limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionUsage {
    pub used: u64,
    pub size: u64,
    pub cost: Option<Cost>,
}

/// The server's cumulative amount including child sessions. Never sum
/// repeated notifications or assume a currency on missing reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cost {
    pub amount: serde_json::Number,
    pub currency: String,
}

/// Per-prompt usage excludes children. Session cost includes them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub total: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status<'a> {
    Running,
    Completed,
    Failed,
    Cancelled,
    Unknown(&'a str),
}

pub enum Compaction<'a> {
    Update {
        key: &'a str,
        status: Status<'a>,
        summary: Option<&'a [Value]>,
    },
    Chunk {
        key: &'a str,
        content: &'a Value,
    },
    Marker {
        key: &'a str,
        status: Status<'a>,
        automatic: bool,
    },
}

impl<'a> Compaction<'a> {
    fn parse(update: &'a Update) -> Result<Option<Self>, Error> {
        let data = &update.data;
        match update.kind {
            UpdateKind::Session => {
                let Some(marker) = data["_meta"].get("opencode/compaction") else {
                    return Ok(None);
                };
                let key = id(&marker["messageId"])?;
                let status = match marker["status"].as_str() {
                    Some("started") => Status::Running,
                    Some("completed") => Status::Completed,
                    Some("failed") => Status::Failed,
                    _ => return Err(Error::Invalid),
                };
                let automatic = match marker["reason"].as_str() {
                    Some("auto") => true,
                    Some("manual") => false,
                    _ => return Err(Error::Invalid),
                };
                Ok(Some(Self::Marker {
                    key,
                    status,
                    automatic,
                }))
            }
            UpdateKind::Compaction => {
                let key = id(&data["compactionId"])?;
                let status = match data["status"].as_str() {
                    Some("in_progress") => Status::Running,
                    Some("completed") => Status::Completed,
                    Some("failed") => Status::Failed,
                    Some("cancelled") => Status::Cancelled,
                    _ => Status::Unknown(id(&data["status"])?),
                };
                let summary = match data.get("summary") {
                    None => None,
                    Some(Value::Null) => Some(&[][..]),
                    Some(Value::Array(items)) => Some(items.as_slice()),
                    _ => return Err(Error::Invalid),
                };
                Ok(Some(Self::Update {
                    key,
                    status,
                    summary,
                }))
            }
            UpdateKind::Summary => {
                let key = id(&data["compactionId"])?;
                let content = &data["content"];
                if !content.is_object() {
                    return Err(Error::Invalid);
                }
                Ok(Some(Self::Chunk { key, content }))
            }
            _ => Ok(None),
        }
    }
}

pub struct Observation<'a> {
    pub update: &'a Update,
    pub child: Option<Child<'a>>,
    pub compaction: Option<Compaction<'a>>,
}

pub struct Turn {
    session: String,
    request: u64,
    retry: Option<Retry>,
    session_usage: Option<SessionUsage>,
    complete: bool,
}

impl Turn {
    /// Track a single outbound prompt frame from the ACP client.
    ///
    /// # Errors
    /// Requires a request ID, session and prompt method.
    pub fn start(frame: &Value) -> Result<Self, Error> {
        if frame["method"] != "session/prompt" {
            return Err(Error::Scope);
        }
        Ok(Self {
            session: id(&frame["params"]["sessionId"])?.into(),
            request: frame["id"].as_u64().ok_or(Error::Invalid)?,
            retry: None,
            session_usage: None,
            complete: false,
        })
    }

    #[must_use]
    pub fn retry(&self) -> Option<&Retry> {
        self.retry.as_ref()
    }

    /// Last parent session report observed during this turn, even after
    /// completion. Distinct from the prompt totals returned by [`Self::finish`].
    #[must_use]
    pub fn session_usage(&self) -> Option<&SessionUsage> {
        self.session_usage.as_ref()
    }

    #[must_use]
    pub fn complete(&self) -> bool {
        self.complete
    }

    /// Only a parent retry changes the parent status. Child labels belong
    /// to presentation and confer no authority over the named session.
    ///
    /// # Errors
    /// Rejects malformed updates, foreign sessions and late delivery.
    pub fn observe<'a>(&mut self, update: &'a Update) -> Result<Observation<'a>, Error> {
        if self.complete || update.session != self.session {
            return Err(Error::Scope);
        }
        let next = Observation::parse(update)?;
        if next.child.is_none()
            && let Some(usage) = next.session_usage()?
        {
            self.session_usage = Some(usage);
        }
        if next.child.is_none()
            && update.kind == UpdateKind::Session
            && let Some(transition) = update.data["_meta"].get("opencode/retry")
        {
            self.retry = if transition.is_null() {
                None
            } else {
                Some(Retry::parse(transition)?)
            };
        }
        Ok(next)
    }

    /// A matched prompt reply, including an error, retires the turn.
    /// Inspect the original event for stop reason and failure details.
    ///
    /// # Errors
    /// Rejects a mismatched reply or malformed token counts.
    pub fn finish(&mut self, event: &Event) -> Result<Option<Usage>, Error> {
        let Event::Reply {
            id,
            method: "session/prompt",
            session: Some(session),
            result,
        } = event
        else {
            return Err(Error::Scope);
        };
        if self.complete || self.request != *id || session != &self.session {
            return Err(Error::Scope);
        }
        self.retry = None;
        self.complete = true;
        let Some(usage) = result
            .as_ref()
            .ok()
            .and_then(|v| v.get("usage"))
            .filter(|v| !v.is_null())
        else {
            return Ok(None);
        };
        let tokens = |key: &str| usage[key].as_u64().ok_or(Error::Invalid);
        Ok(Some(Usage {
            input: tokens("inputTokens")?,
            output: tokens("outputTokens")?,
            total: tokens("totalTokens")?,
        }))
    }
}

impl<'a> Observation<'a> {
    /// Parse one session snapshot, including during replay. Use `child`
    /// to distinguish nested reports. Unrelated notifications return `None`.
    ///
    /// # Errors
    /// Rejects missing counts, invalid limits or incomplete costs.
    pub fn session_usage(&self) -> Result<Option<SessionUsage>, Error> {
        let data = &self.update.data;
        if self.update.kind != UpdateKind::Usage || data["sessionUpdate"] != "usage_update" {
            return Ok(None);
        }
        let cost = match &data["cost"] {
            Value::Null => None,
            cost => {
                let amount = cost["amount"].as_number().ok_or(Error::Invalid)?;
                let currency = id(&cost["currency"])?;
                if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
                    return Err(Error::Invalid);
                }
                Some(Cost {
                    amount: amount.clone(),
                    currency: currency.into(),
                })
            }
        };
        Ok(Some(SessionUsage {
            used: data["used"].as_u64().ok_or(Error::Invalid)?,
            size: data["size"]
                .as_u64()
                .filter(|s| *s > 0)
                .ok_or(Error::Invalid)?,
            cost,
        }))
    }

    /// Use this directly for history replay without an active turn.
    ///
    /// # Errors
    /// Refuses inconsistent child prefixes and invalid compaction metadata.
    pub fn parse(update: &'a Update) -> Result<Self, Error> {
        let child = Child::parse(&update.data, Some(&update.session))?;
        if let Some(scope) = child
            && matches!(update.kind, UpdateKind::Tool | UpdateKind::ToolChange)
        {
            let tool = id(&update.data["toolCallId"])?;
            if tool
                .strip_prefix(scope.id)
                .and_then(|s| s.strip_prefix(':'))
                .is_none_or(str::is_empty)
            {
                return Err(Error::Scope);
            }
        }
        Ok(Self {
            update,
            child,
            compaction: Compaction::parse(update)?,
        })
    }
}
