//! Connection-scoped preview negotiation and foreground state.
use super::{Client, PENDING, Update, UpdateKind, invalid, protocol, unsupported};
use crate::relay::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// An explicit, read-only status request. Treat the response as private.
#[derive(Clone, Copy)]
pub enum Probe<'a> {
    Auth,
    Quota,
    Providers,
    Session(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Tool,
    Terminal,
}

impl Target {
    fn field(self) -> &'static str {
        match self {
            Self::Tool => "toolCallId",
            Self::Terminal => "terminalId",
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    cancellable: std::collections::BTreeSet<(String, Target, String)>,
    pub(super) requested: bool,
    pub(super) active: bool,
    pub(super) busy: BTreeMap<String, Foreground>,
}

/// Independent of the queue of prompt receipts. Background work can continue
/// after an idle update. Only the agent can report why the work stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreground {
    Accepted,
    Running,
    RequiresAction,
    Unknown,
}

impl State {
    pub(super) fn forget(&mut self, session: &str) {
        self.cancellable.retain(|(key, _, _)| key != session);
    }

    fn track(&mut self, target: Target, update: &Update) -> Result<()> {
        let data = &update.data;
        let item = protocol::id(data[target.field()].as_str().ok_or_else(invalid)?)?;
        let key = (update.session.clone(), target, item.to_owned());
        if !data["exitStatus"].is_null()
            || matches!(
                data["status"].as_str(),
                Some("completed" | "failed" | "cancelled")
            )
        {
            self.cancellable.remove(&key);
        } else if let Some(cap) = data.get("capabilities") {
            if cap["cancel"].is_object() {
                if self.cancellable.len() >= PENDING && !self.cancellable.contains(&key) {
                    return Err(invalid());
                }
                self.cancellable.insert(key);
            } else {
                self.cancellable.remove(&key);
            }
        }
        Ok(())
    }
    pub(super) fn negotiate(&mut self, result: &Value) -> Result<Value> {
        let info = &result["info"];
        protocol::id(info["name"].as_str().ok_or_else(invalid)?)?;
        protocol::id(info["version"].as_str().ok_or_else(invalid)?)?;
        let caps = &result["capabilities"];
        if !caps.is_object() {
            return Err(invalid());
        }
        if !result["authMethods"].is_null() && !result["authMethods"].is_array() {
            return Err(invalid());
        }
        self.active = true;
        Ok(caps.clone())
    }

    pub(super) fn accepted(&mut self, session: &str) -> Result<()> {
        if !self.busy.contains_key(session) {
            self.mark(session, Foreground::Accepted)?;
        }
        Ok(())
    }

    fn mark(&mut self, session: &str, state: Foreground) -> Result<()> {
        if self.busy.len() >= PENDING && !self.busy.contains_key(session) {
            return Err(invalid());
        }
        self.busy.insert(session.into(), state);
        Ok(())
    }
}

impl Client {
    /// Inspect a negotiated capability without authenticating, changing
    /// providers or opening a session. Observe later status notifications
    /// separately. A status reply does not settle any pending work.
    ///
    /// # Errors
    /// Requires an advertised capability and a valid session ID if supplied.
    pub fn probe(&mut self, query: Probe<'_>) -> Result<Value> {
        let caps = self.ready()?;
        let method = match query {
            Probe::Session(session) => {
                self.session_capability("status")?;
                return self.send(
                    "session/status",
                    json!({"sessionId":protocol::id(session)?}),
                );
            }
            Probe::Auth if self.preview.active && caps["auth"]["status"].is_object() => {
                "auth/status"
            }
            Probe::Quota if self.preview.active && caps["quota"].is_object() => "quota/status",
            Probe::Providers if self.preview.active && caps["providers"].is_object() => {
                "providers/list"
            }
            _ => return Err(unsupported()),
        };
        self.send(method, json!({}))
    }

    /// Cancel only the selected v2 background item, without interrupting
    /// unrelated foreground work. Wait for a terminal update for its outcome.
    ///
    /// # Errors
    /// Refuses stale, unadvertised and cross-session controls.
    pub fn cancel_item(&mut self, session: &str, target: Target, item: &str) -> Result<Value> {
        if !self
            .preview
            .cancellable
            .contains(&(session.into(), target, item.into()))
        {
            return Err(unsupported());
        }
        let method = match target {
            Target::Tool => "tool_call/cancel",
            Target::Terminal => "terminal/cancel",
        };
        let mut params = json!({"sessionId":session});
        params[target.field()] = json!(item);
        self.send(method, params)
    }

    /// Offer preview v2 and accept v1 fallback. Reconnect with initialize if
    /// v1-only client capabilities are required after a downgrade.
    ///
    /// # Errors
    /// Refuses repeated initialization or invalid client metadata.
    pub fn initialize_v2(
        &mut self,
        info: &crate::relay::Client<'_>,
        capabilities: Value,
    ) -> Result<Value> {
        if self.capabilities.is_some() || !self.pending.is_empty() || !capabilities.is_object() {
            return Err(invalid());
        }
        let mut params = json!({"protocolVersion":2,"info":{"name":protocol::id(info.name)?,"version":protocol::id(info.version)?}});
        params["capabilities"] = capabilities;
        self.terminals = None;
        self.preview.requested = true;
        self.send("initialize", params)
    }

    #[must_use]
    pub fn version(&self) -> Option<u8> {
        self.capabilities
            .as_ref()
            .map(|_| if self.preview.active { 2 } else { 1 })
    }

    /// None means there is no outstanding v2 foreground state. Observe
    /// state updates directly to distinguish an idle result from no evidence.
    #[must_use]
    pub fn foreground(&self, session: &str) -> Option<Foreground> {
        self.preview.busy.get(session).copied()
    }

    /// Submit even during active work. Match receipts and user updates by
    /// message ID. Retry only with a host-approved key and retention policy.
    ///
    /// # Errors
    /// Requires v2 and content supported by the session.
    pub fn insert(
        &mut self,
        session: &str,
        blocks: &[super::Content<'_>],
        idempotency_key: Option<&str>,
    ) -> Result<Value> {
        if !self.preview.active {
            return Err(unsupported());
        }
        self.submit(session, blocks, idempotency_key)
    }

    /// # Errors
    /// Requires v2 authentication methods or the v1 logout capability.
    pub fn logout(&mut self) -> Result<Value> {
        let caps = self.ready()?;
        let method = if self.preview.active {
            if self.login_methods().is_empty() {
                return Err(unsupported());
            }
            "auth/logout"
        } else {
            if !caps["auth"]["logout"].is_object() {
                return Err(unsupported());
            }
            "logout"
        };
        self.send(method, json!({}))
    }

    /// # Errors
    /// Requires the title capability and a session identifier.
    pub fn set_title(&mut self, session: &str, title: &str) -> Result<Value> {
        self.session_capability("title")?;
        self.send(
            "session/set_title",
            json!({"sessionId":protocol::id(session)?,"title":title}),
        )
    }

    pub(super) fn apply_state(&mut self, update: &Update) -> Result<()> {
        match update.data["sessionUpdate"].as_str() {
            Some("terminal_update") => return self.preview.track(Target::Terminal, update),
            Some("tool_call_update") => return self.preview.track(Target::Tool, update),
            _ if update.kind != UpdateKind::State => return Ok(()),
            _ => {}
        }
        let session = &update.session;
        let state = match update.data["state"].as_str().ok_or_else(invalid)? {
            "running" => Foreground::Running,
            "requires_action" => Foreground::RequiresAction,
            "idle" => {
                if self.preview.busy.remove(session).is_some() {
                    for pending in self.pending.values_mut().filter(|p| {
                        p.method == "session/prompt" && p.session.as_ref() == Some(session)
                    }) {
                        pending.settled = true;
                    }
                }
                return Ok(());
            }
            _ => Foreground::Unknown,
        };
        self.preview.mark(session, state)
    }
}
