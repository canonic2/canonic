//! Multiplexed ACP v1 and opt-in v2 client for application-owned connections.
//! No I/O, automatic approvals, prompt construction or credential handling.
//! Treat every incoming value as untrusted and potentially private.

mod protocol;
pub mod registry;
mod v2;
pub use protocol::{Content, Open, Session, Update, UpdateKind};
pub use v2::{Foreground, Target};

use crate::relay::{FRAME_BYTES, Result, error};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const PENDING: usize = 128;

/// Explicit ACP setup instructions. Neither mode changes tool permissions.
#[derive(Clone, Copy)]
pub enum Instructions<'a> {
    Append(&'a str),
    Override(&'a str),
}

/// One transaction on a private stream. Keep one client per agent process.
/// After an ambiguous write or a malformed frame, discard the connection.
#[derive(Default)]
pub struct Client {
    preview: v2::State,
    next: u64,
    capabilities: Option<Value>,
    pending: BTreeMap<u64, Pending>,
    incoming: BTreeMap<u128, Incoming>,
}

struct Incoming {
    id: Value,
    session: Option<String>,
}

struct Pending {
    settled: bool,
    method: &'static str,
    session: Option<String>,
}

/// A correlated response, agent request, or notification. Raw results and
/// errors are available only here, never interpolated into library diagnostics.
pub enum Event {
    Reply {
        id: u64,
        method: &'static str,
        session: Option<String>,
        result: std::result::Result<Value, Value>,
    },
    /// The host must verify the session and authorize any action before replying.
    Request {
        key: u128,
        method: String,
        params: Value,
    },
    Update(Update),
    Notification {
        method: String,
        params: Value,
    },
}

fn invalid() -> crate::relay::Error {
    error("agent_protocol", "Invalid or unexpected ACP message")
}

fn unsupported() -> crate::relay::Error {
    error(
        "agent_capability",
        "The agent did not advertise this ACP capability",
    )
}

fn bounded(frame: &Value) -> Result<()> {
    if serde_json::to_vec(frame).map_err(|_| invalid())?.len() >= FRAME_BYTES {
        return Err(error("agent_protocol", "ACP frame exceeds the byte limit"));
    }
    Ok(())
}

impl Client {
    /// # Errors
    /// Refuses repeated initialization, non-object capabilities and oversized input.
    pub fn initialize(
        &mut self,
        info: &crate::relay::Client<'_>,
        capabilities: Value,
    ) -> Result<Value> {
        if self.capabilities.is_some() || !self.pending.is_empty() || !capabilities.is_object() {
            return Err(invalid());
        }
        let mut params = json!({
            "protocolVersion":1,
            "clientInfo":{"name":info.name,"version":info.version}
        });
        params["clientCapabilities"] = capabilities;
        self.preview = v2::State::default();
        self.send("initialize", params)
    }

    /// The agent's complete advertised capabilities, including extensions.
    #[must_use]
    pub fn capabilities(&self) -> Option<&Value> {
        self.capabilities.as_ref()
    }

    fn ready(&self) -> Result<&Value> {
        self.capabilities.as_ref().ok_or_else(invalid)
    }

    fn session_capability(&self, name: &str) -> Result<()> {
        if self.preview.active {
            let session = &self.ready()?["session"];
            return if session.is_object()
                && (matches!(name, "list" | "resume" | "close") || session[name].is_object())
            {
                Ok(())
            } else {
                Err(unsupported())
            };
        }
        let cap = &self.ready()?["sessionCapabilities"][name];
        if cap.is_object() || cap == true {
            Ok(())
        } else {
            Err(unsupported())
        }
    }

    fn allocate(&mut self) -> Result<u64> {
        self.next = self.next.checked_add(1).ok_or_else(invalid)?;
        Ok(self.next)
    }

    fn send(&mut self, method: &'static str, params: Value) -> Result<Value> {
        if self.pending.len() >= PENDING {
            return Err(error("agent_capacity", "Too many outstanding ACP requests"));
        }
        let id = self.allocate()?;
        let session = params["sessionId"].as_str().map(str::to_owned);
        let mut frame = json!({"jsonrpc":"2.0","id":id,"method":method});
        frame["params"] = params;
        bounded(&frame)?;
        self.pending.insert(
            id,
            Pending {
                method,
                session,
                settled: false,
            },
        );
        Ok(frame)
    }

    /// Use a method advertised by the agent. Terminal login stays with the host.
    ///
    /// # Errors
    /// Requires initialization and a nonempty method ID.
    pub fn authenticate(&mut self, method: &str) -> Result<Value> {
        self.ready()?;
        if self.preview.active {
            if !self
                .preview
                .auth
                .iter()
                .any(|m| m["type"] == "agent" && m["methodId"] == method)
            {
                return Err(unsupported());
            }
            return self.send("auth/login", json!({"methodId":protocol::id(method)?}));
        }
        self.send("authenticate", json!({"methodId":protocol::id(method)?}))
    }

    /// Request one page of native sessions for import or discovery.
    ///
    /// # Errors
    /// Requires session listing support and an absolute directory when supplied.
    pub fn list(&mut self, cwd: Option<&std::path::Path>, cursor: Option<&str>) -> Result<Value> {
        self.session_capability("list")?;
        let mut params = json!({});
        if let Some(cwd) = cwd {
            params["cwd"] = json!(protocol::directory(cwd)?);
        }
        if let Some(cursor) = cursor {
            params["cursor"] = json!(cursor);
        }
        self.send("session/list", params)
    }

    /// New and fork return a new ID. Load replays history before its response.
    ///
    /// # Errors
    /// Rejects unsupported operations, invalid paths and malformed input.
    pub fn open(&mut self, session: Open<'_>, options: &Session<'_>) -> Result<Value> {
        self.open_with(session, options, None, &[])
    }

    /// Discover settings before opening a session. MCP servers are omitted.
    ///
    /// # Errors
    /// Requires advertised options and a valid workspace selection.
    pub fn options(&mut self, session: Option<&str>, workspace: &Session<'_>) -> Result<Value> {
        self.session_capability("options")?;
        let query = Session {
            servers: &[],
            cwd: workspace.cwd,
            additional_directories: workspace.additional_directories,
        };
        let caps = self.ready()?;
        let mut params = query.params(caps, self.preview.active)?;
        params
            .as_object_mut()
            .ok_or_else(invalid)?
            .remove("mcpServers");
        if let Some(id) = session {
            if !self.preview.active && caps["loadSession"] != true {
                self.session_capability("resume")?;
            }
            params["sessionId"] = json!(protocol::id(id)?);
        }
        self.send("session/options", params)
    }

    fn setting(&self, key: &str, value: Value) -> Result<Value> {
        let mut entry = json!({"configId":protocol::id(key)?});
        match &value {
            Value::Bool(_) => entry["type"] = json!("boolean"),
            Value::String(_) if self.preview.active => entry["type"] = json!("id"),
            _ if self.preview.active => return Err(invalid()),
            _ => {}
        }
        entry["value"] = value;
        Ok(entry)
    }

    /// Choose system-level text for this session. Use the same selection on
    /// resume if the agent should keep using the same instructions.
    ///
    /// # Errors
    /// Refuses unadvertised modes and unsupported operations before sending.
    pub fn open_with(
        &mut self,
        session: Open<'_>,
        options: &Session<'_>,
        instructions: Option<Instructions<'_>>,
        settings: &[(&str, Value)],
    ) -> Result<Value> {
        let mut params = options.params(self.ready()?, self.preview.active)?;
        if !settings.is_empty() {
            self.session_capability("options")?;
            if matches!(session, Open::Fork(_)) {
                return Err(unsupported());
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut entries = Vec::new();
            for (key, value) in settings {
                if !seen.insert(key) || !(value.is_string() || value.is_boolean()) {
                    return Err(invalid());
                }
                entries.push(self.setting(key, value.clone())?);
            }
            params["configOptions"] = Value::Array(entries);
        }
        if let Some(instructions) = instructions {
            let group = if self.preview.active {
                "session"
            } else {
                "sessionCapabilities"
            };
            let cap = &self.ready()?[group]["systemPrompt"];
            if !cap.is_object() || matches!(session, Open::Fork(_)) {
                return Err(unsupported());
            }
            let (mode, text) = match instructions {
                Instructions::Append(text) => ("append", text),
                Instructions::Override(text) if cap["mode"]["override"].is_object() => {
                    ("override", text)
                }
                Instructions::Override(_) => return Err(unsupported()),
            };
            params["systemPrompt"] = json!({"mode":mode,"content":[{"type":"text","text":text}]});
        }
        let method = match session {
            Open::New => "session/new",
            Open::Load(id) if self.preview.active => {
                params["sessionId"] = json!(protocol::id(id)?);
                params["replayFrom"] = json!({"type":"start"});
                "session/resume"
            }
            Open::Load(id) => {
                if self.ready()?["loadSession"] != true {
                    return Err(unsupported());
                }
                params["sessionId"] = json!(protocol::id(id)?);
                "session/load"
            }
            Open::Resume(id) => {
                self.session_capability("resume")?;
                params["sessionId"] = json!(protocol::id(id)?);
                "session/resume"
            }
            Open::Fork(id) => {
                self.session_capability("fork")?;
                params["sessionId"] = json!(protocol::id(id)?);
                "session/fork"
            }
        };
        self.send(method, params)
    }

    /// Set a model, effort, agent or other advertised configuration option.
    ///
    /// # Errors
    /// Requires initialization, identifiers and an encodable value.
    pub fn configure(&mut self, session: &str, key: &str, value: Value) -> Result<Value> {
        let caps = self.ready()?;
        if self.preview.active && !caps["session"].is_object() {
            return Err(unsupported());
        }
        let mut params = self.setting(key, value)?;
        params["sessionId"] = json!(protocol::id(session)?);
        self.send("session/set_config_option", params)
    }

    /// # Errors
    /// Requires initialization, a session and a mode ID.
    pub fn set_mode(&mut self, session: &str, mode: &str) -> Result<Value> {
        if self.preview.active {
            return Err(unsupported());
        }
        self.ready()?;
        self.send(
            "session/set_mode",
            json!({"sessionId":protocol::id(session)?,"modeId":protocol::id(mode)?}),
        )
    }

    /// # Errors
    /// Requires initialization, a session and a model ID.
    pub fn set_model(&mut self, session: &str, model: &str) -> Result<Value> {
        if self.preview.active {
            return Err(unsupported());
        }
        self.ready()?;
        self.send(
            "session/set_model",
            json!({"sessionId":protocol::id(session)?,"modelId":protocol::id(model)?}),
        )
    }

    fn prompting(&self, session: &str) -> bool {
        self.preview.busy.contains_key(session)
            || self
                .pending
                .values()
                .any(|p| p.method == "session/prompt" && p.session.as_deref() == Some(session))
    }

    /// Send exactly the caller's ordered blocks, including commands and attachments.
    ///
    /// # Errors
    /// Refuses overlapping prompts in one session, empty input and unsupported content.
    pub fn prompt(&mut self, session: &str, blocks: &[Content<'_>]) -> Result<Value> {
        if self.prompting(session) {
            return Err(invalid());
        }
        self.submit(session, blocks, None)
    }

    fn submit(
        &mut self,
        session: &str,
        blocks: &[Content<'_>],
        key: Option<&str>,
    ) -> Result<Value> {
        let caps = self.ready()?;
        if self.preview.active && !caps["session"].is_object() {
            return Err(unsupported());
        }
        if blocks.is_empty() {
            return Err(invalid());
        }
        let prompt = blocks
            .iter()
            .map(|b| b.encode(caps, self.preview.active))
            .collect::<Result<Vec<_>>>()?;
        let mut params = json!({"sessionId":protocol::id(session)?, "prompt":prompt});
        if let Some(key) = key {
            params["idempotencyKey"] = json!(protocol::id(key)?);
        }
        self.send("session/prompt", params)
    }

    /// Request cancellation. In v2 also wait for an idle state update.
    ///
    /// # Errors
    /// Requires an outstanding prompt on this connection.
    pub fn cancel(&mut self, session: &str) -> Result<Value> {
        if !self.prompting(session) {
            return Err(invalid());
        }
        self.withdraw(session);
        Ok(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}))
    }

    fn withdraw(&mut self, session: &str) {
        self.incoming
            .retain(|_, request| request.session.as_deref() != Some(session));
    }

    /// Detach without deleting saved history.
    ///
    /// # Errors
    /// Requires a session and advertised close support.
    pub fn close(&mut self, session: &str) -> Result<Value> {
        self.session_capability("close")?;
        self.send("session/close", json!({"sessionId":protocol::id(session)?}))
    }

    /// Request permanent deletion. The application must authorize this separately.
    ///
    /// # Errors
    /// Requires a session and advertised deletion support.
    pub fn delete(&mut self, session: &str) -> Result<Value> {
        self.session_capability("delete")?;
        self.send(
            "session/delete",
            json!({"sessionId":protocol::id(session)?}),
        )
    }

    /// Accept one complete record, preserving unknown methods and update payloads.
    ///
    /// # Errors
    /// Rejects malformed frames, duplicate live requests and unsolicited replies.
    pub fn receive(&mut self, mut frame: Value) -> Result<Event> {
        bounded(&frame)?;
        if frame["jsonrpc"] != "2.0" {
            return Err(invalid());
        }
        if let Some(method) = frame.get("method") {
            self.ready()?;
            if frame.get("result").is_some() || frame.get("error").is_some() {
                return Err(invalid());
            }
            let method = protocol::id(method.as_str().ok_or_else(invalid)?)?.to_owned();
            let params = frame["params"].take();
            if let Some(id) = frame.get("id") {
                if !(id.is_string() || id.is_i64())
                    || self.incoming.len() >= PENDING
                    || self.incoming.values().any(|live| live.id == *id)
                {
                    return Err(invalid());
                }
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes).map_err(|_| invalid())?;
                let key = u128::from_be_bytes(bytes);
                if self.incoming.contains_key(&key) {
                    return Err(invalid());
                }
                let session = params["sessionId"].as_str().map(str::to_owned);
                self.incoming.insert(
                    key,
                    Incoming {
                        id: id.clone(),
                        session,
                    },
                );
                return Ok(Event::Request {
                    key,
                    method,
                    params,
                });
            }
            if method == "$/cancel_request" {
                self.incoming
                    .retain(|_, request| request.id != params["requestId"]);
            }
            return if method == "session/update" {
                let update = Update::parse(params)?;
                if self.preview.active {
                    self.apply_state(&update)?;
                }
                Ok(Event::Update(update))
            } else {
                Ok(Event::Notification { method, params })
            };
        }
        self.response(frame)
    }

    fn response(&mut self, mut frame: Value) -> Result<Event> {
        let id = frame["id"].as_u64().ok_or_else(invalid)?;
        let Pending {
            method,
            session,
            settled,
        } = self.pending.remove(&id).ok_or_else(invalid)?;
        if let Some(session) = &session
            && !self.preview.active
            && matches!(
                method,
                "session/prompt" | "session/close" | "session/delete"
            )
        {
            self.withdraw(session);
        }
        let result = match (frame.get("result"), frame.get("error")) {
            (Some(_), None) => Ok(frame["result"].take()),
            (None, Some(e)) if e["code"].is_i64() && e["message"].is_string() => {
                Err(frame["error"].take())
            }
            _ => return Err(invalid()),
        };
        if let Ok(value) = &result {
            match method {
                "initialize" if value["protocolVersion"] == 2 && self.preview.requested => {
                    self.capabilities = Some(self.preview.negotiate(value)?);
                }
                "initialize" => {
                    if value["protocolVersion"] != 1 {
                        return Err(unsupported());
                    }
                    let caps = value
                        .get("agentCapabilities")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    if !caps.is_object() {
                        return Err(invalid());
                    }
                    self.capabilities = Some(caps);
                }
                "session/new" | "session/fork" => {
                    protocol::id(value["sessionId"].as_str().ok_or_else(invalid)?)?;
                }
                "session/resume" | "session/load" => {
                    if !(value.is_object() || value.is_null())
                        || value.get("sessionId").is_some_and(|seen| {
                            !seen.is_null() && seen.as_str() != session.as_deref()
                        })
                    {
                        return Err(invalid());
                    }
                }
                "session/prompt" if self.preview.active => {
                    protocol::id(value["messageId"].as_str().ok_or_else(invalid)?)?;
                    if !settled {
                        self.preview
                            .accepted(session.as_deref().ok_or_else(invalid)?)?;
                    }
                }
                "session/close" | "session/delete" if self.preview.active => {
                    let key = session.as_deref().ok_or_else(invalid)?;
                    self.withdraw(key);
                    self.preview.busy.remove(key);
                    self.preview.forget(key);
                }
                "session/prompt" => {
                    protocol::id(value["stopReason"].as_str().ok_or_else(invalid)?)?;
                }
                _ => {}
            }
        }
        Ok(Event::Reply {
            id,
            method,
            session,
            result,
        })
    }

    /// Reply to an agent request once, with a result or JSON-RPC error.
    /// Keys belong to this connection. Drop the connection after a failed write.
    ///
    /// # Errors
    /// Rejects unknown or spent keys, invalid error objects and oversized answers.
    pub fn reply(&mut self, key: u128, answer: std::result::Result<Value, Value>) -> Result<Value> {
        let id = &self.incoming.get(&key).ok_or_else(invalid)?.id;
        let frame = match answer {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(err) if err["code"].is_i64() && err["message"].is_string() => {
                json!({"jsonrpc":"2.0","id":id,"error":err})
            }
            Err(_) => return Err(invalid()),
        };
        bounded(&frame)?;
        self.incoming.remove(&key);
        Ok(frame)
    }
}
