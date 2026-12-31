//! Explicit Kiro V3 controls for one private ACP connection.
//! The host selects accounts, agents, hooks and tool authority.
use super::{
    Client, Content, Event, Open, Session, Steering, Update, UpdateKind, invalid, protocol,
    unsupported,
};
use crate::relay::Result;
use serde_json::{Value, json};

pub mod review;

const COMPACT: &str = "_kiro/session/compact";
const STEER: &str = "_session/steer";

/// Append a Kiro client capability only after approving native hook
/// execution. Merge with other client metadata before initializing.
#[must_use]
pub fn hooks() -> Value {
    json!({"kiro":{"hooks":{"enabled":true,"v2":true}}})
}

impl Client {
    pub(super) fn compacting_kiro(&self, session: &str) -> bool {
        self.pending
            .values()
            .any(|p| p.method == COMPACT && p.session.as_deref() == Some(session))
    }

    fn kiro_v1(&self) -> Result<&Value> {
        if self.version() != Some(1) {
            return Err(unsupported());
        }
        self.ready()
    }

    /// Compact with the native extension. No chat prompt is constructed.
    ///
    /// # Errors
    /// Rejects a missing capability or a busy session.
    pub fn compact_kiro(&mut self, session: &str) -> Result<Value> {
        if !self.kiro_v1()?["_meta"]["kiro"]["extensionMethods"]
            .as_array()
            .is_some_and(|v| v.iter().any(|x| x == COMPACT))
        {
            return Err(unsupported());
        }
        if self.prompting(session) || self.compacting_kiro(session) {
            return Err(invalid());
        }
        self.send(COMPACT, json!({"sessionId":protocol::id(session)?}))
    }

    /// Fork through the answer to the selected Kiro user message. The
    /// caller must authorize the source, destination and attachments.
    ///
    /// # Errors
    /// Rejects unsupported message boundaries or invalid session settings.
    pub fn fork_kiro(&mut self, turn: &Boundary<'_>, options: &Session<'_>) -> Result<Value> {
        let caps = self.kiro_v1()?;
        if caps["sessionCapabilities"]["fork"]["_meta"]["kiro"]["messageId"] != true {
            return Err(unsupported());
        }
        let mut params = options.params(caps, false)?;
        params["_meta"] = json!({"kiro":{"messageId":protocol::id(turn.message)?}});
        self.open_params(Open::Fork(turn.session), params)
    }

    /// Begin a Kiro turn with text steering enabled.
    ///
    /// # Errors
    /// Requires an idle v1 session and supported content.
    pub fn prompt_kiro(&mut self, session: &str, blocks: &[Content<'_>]) -> Result<Value> {
        self.kiro_v1()?;
        let frame = self.prompt(session, blocks)?;
        self.pending
            .get_mut(&self.next)
            .ok_or_else(invalid)?
            .steering = Steering::Kiro;
        Ok(frame)
    }

    /// Queue a text follow-up on the exact pending request.
    /// Keep the receipt separate from the later model injection notice.
    ///
    /// # Errors
    /// Rejects late or cancelled requests, blank messages and foreign sessions.
    pub fn steer_kiro(&mut self, session: &str, first: u64, text: &str) -> Result<Value> {
        let pending = self.pending.get(&first).ok_or_else(invalid)?;
        if !matches!(pending.steering, Steering::Kiro)
            || pending.session.as_deref() != Some(session)
            || text.trim().is_empty()
        {
            return Err(invalid());
        }
        self.send(STEER, json!({"sessionId":session,"message":text}))
    }
}

/// The native user message that bounds a Kiro fork.
pub struct Boundary<'a> {
    pub session: &'a str,
    pub message: &'a str,
}

fn signal<'a>(update: &'a Update, kind: &str, key: &str) -> Option<&'a str> {
    let meta = &update.data["_meta"]["kiro"];
    if update.kind != UpdateKind::Session || meta["kind"] != kind {
        return None;
    }
    protocol::id(meta[key].as_str()?).ok()
}

impl<'a> Boundary<'a> {
    #[must_use]
    pub fn assigned(update: &'a Update) -> Option<Self> {
        Some(Self {
            session: &update.session,
            message: signal(update, "user_message_id_assigned", "userMessageId")?,
        })
    }
}

/// A queue receipt. Retain the native ID in the
/// original connection and check subsequent or buffered updates.
pub struct Queued<'a> {
    pub session: &'a str,
    pub message: &'a str,
}

impl<'a> Queued<'a> {
    /// # Errors
    /// Rejects unrelated replies, rejections and missing native IDs.
    pub fn from_reply(event: &'a Event, expected: u64) -> Result<Self> {
        let Event::Reply {
            id,
            method,
            session: Some(session),
            result: Ok(data),
        } = event
        else {
            return Err(invalid());
        };
        if *id != expected || *method != STEER || data["queued"] != true {
            return Err(invalid());
        }
        Ok(Self {
            session,
            message: protocol::id(data["messageId"].as_str().ok_or_else(invalid)?)?,
        })
    }

    #[must_use]
    pub fn injected(&self, update: &Update) -> bool {
        self.session == update.session.as_str()
            && signal(update, "steering_injected", "messageId") == Some(self.message)
    }
}

/// Confirm successful compaction against a particular request.
#[must_use]
pub fn compacted(event: &Event, expected: u64) -> bool {
    matches!(event,Event::Reply{id,method,result:Ok(data),..} if *id==expected && *method==COMPACT && data["success"]==true)
}

/// Observe one session across turns. Kiro may disregard a premature
/// cancel. The caller decides how long to wait before sending it anyway.
pub struct Activity<'a> {
    session: &'a str,
    setup: std::collections::BTreeSet<String>,
}

impl<'a> Activity<'a> {
    #[must_use]
    pub fn new(session: &'a str) -> Self {
        Self {
            session,
            setup: std::collections::BTreeSet::new(),
        }
    }

    /// Feed updates from session setup onward. Only use returned activity
    /// as start evidence while waiting on a prompt, never during replay.
    ///
    /// # Errors
    /// Rejects missing tool identity and excessive open setup requests.
    pub fn observe(&mut self, update: &Update) -> Result<bool> {
        if update.session.as_str() != self.session {
            return Ok(false);
        }
        let data = &update.data;
        let meta = &data["_meta"]["kiro"];
        match update.kind {
            UpdateKind::Tool | UpdateKind::ToolChange => {
                let id = protocol::id(data["toolCallId"].as_str().ok_or_else(invalid)?)?;
                if meta["toolId"] == "fetch_cloud_config" {
                    if self.setup.len() >= super::PENDING && !self.setup.contains(id) {
                        return Err(invalid());
                    }
                    self.setup.insert(id.to_owned());
                }
                if !self.setup.contains(id) {
                    return Ok(true);
                }
                if matches!(data["status"].as_str(), Some("completed" | "failed")) {
                    self.setup.remove(id);
                }
                Ok(false)
            }
            UpdateKind::Session => Ok(meta["kind"] == "turn_start"),
            UpdateKind::Message | UpdateKind::Thought | UpdateKind::Plan => {
                Ok(data["sessionUpdate"] != "plan_removed")
            }
            _ => Ok(false),
        }
    }
}
