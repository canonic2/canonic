//! Multiplexed ACP v1 and opt-in v2 client for application-owned connections.
//! The client is I/O free. Use `native` for optional process management.
//! Treat every incoming value as untrusted and potentially private.

pub mod antigravity;
mod failure;
pub mod form;
pub mod fx;
pub mod kiro;
#[cfg(feature = "sessions")]
pub mod native;
pub mod opencode;
pub mod permission;
mod protocol;
pub mod registry;
mod setup;
mod steering;
pub mod terminal;
mod v2;
pub use failure::McpFailure;
pub use protocol::{Content, Open, Session, Update, UpdateKind};
pub use setup::Setup;
pub use steering::{SteerEnd, SteerWatch};
pub use v2::{Foreground, Probe, Target};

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
    prompt_bytes: Option<usize>,
    capabilities: Option<Value>,
    metadata: Option<Value>,
    server: Option<Value>,
    methods: Option<Value>,
    pending: BTreeMap<u64, Pending>,
    incoming: BTreeMap<u128, Incoming>,
    terminals: Option<std::sync::Arc<()>>,
}

struct Incoming {
    terminal: Option<terminal::Ticket>,
    permission: Option<permission::Request>,
    form: Option<Box<crate::relay::Request>>,
    id: Value,
    session: Option<String>,
    cancellation: Cancellation,
}

enum Cancellation {
    Permission,
    Elicitation,
    Other,
}

enum Steering {
    Disabled,
    AntigravityWaiting,
    AntigravityActive,
    Fx,
    Kiro,
    OpenCode,
}

struct Pending {
    settled: bool,
    steering: Steering,
    watch: std::sync::OnceLock<SteerWatch>,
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
    bounded_by(frame, FRAME_BYTES)
}

fn bounded_by(frame: &Value, limit: usize) -> Result<()> {
    if serde_json::to_vec(frame).map_err(|_| invalid())?.len() >= limit {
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
        self.terminals = (capabilities["terminal"] == true).then(std::sync::Arc::default);
        params["clientCapabilities"] = capabilities;
        self.preview = v2::State::default();
        self.send("initialize", params)
    }

    /// The agent's complete advertised capabilities, including extensions.
    #[must_use]
    pub fn capabilities(&self) -> Option<&Value> {
        self.capabilities.as_ref()
    }

    /// Raw implementation identity, when advertised.
    #[must_use]
    pub fn agent_info(&self) -> Option<&Value> {
        self.server.as_ref()
    }

    /// Raw top-level initialization metadata. Keep it scoped to this peer.
    #[must_use]
    pub fn agent_metadata(&self) -> Option<&Value> {
        self.metadata.as_ref()
    }

    /// Raw login methods. Availability does not grant account access.
    #[must_use]
    pub fn auth_methods(&self) -> Option<&Value> {
        self.methods.as_ref()
    }

    fn login_methods(&self) -> &[Value] {
        self.methods
            .as_ref()
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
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

    /// Set the wire byte limit including the newline for outgoing prompts.
    /// Other messages and incoming frames retain the relay limit.
    /// Use None to restore that default. Zero refuses all prompts.
    pub fn set_prompt_limit(&mut self, bytes: Option<usize>) {
        self.prompt_bytes = bytes;
    }

    fn outgoing_limit(&self, frame: &Value) -> usize {
        if matches!(
            frame["method"].as_str(),
            Some("session/prompt" | opencode::STEER)
        ) {
            self.prompt_bytes.unwrap_or(FRAME_BYTES)
        } else {
            FRAME_BYTES
        }
    }

    fn send(&mut self, method: &'static str, params: Value) -> Result<Value> {
        if self.pending.len() >= PENDING {
            return Err(error("agent_capacity", "Too many outstanding ACP requests"));
        }
        let id = self.allocate()?;
        let session = params["sessionId"].as_str().map(str::to_owned);
        let mut frame = json!({"jsonrpc":"2.0","id":id,"method":method});
        frame["params"] = params;
        bounded_by(&frame, self.outgoing_limit(&frame))?;
        self.pending.insert(
            id,
            Pending {
                method,
                session,
                steering: Steering::Disabled,
                watch: std::sync::OnceLock::new(),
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
                .login_methods()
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

    /// Whether a freshly decoded event belongs to this pending v1
    /// `session/load`. Use on the receiving client to drive an optional
    /// replay idle deadline. A notification never completes the request.
    #[must_use]
    pub fn is_load_progress(&self, id: u64, event: &Event) -> bool {
        let Event::Update(update) = event else {
            return false;
        };
        self.pending.get(&id).is_some_and(|pending| {
            pending.method == "session/load"
                && pending.session.as_deref() == Some(update.session.as_str())
                && update.data["sessionUpdate"]
                    .as_str()
                    .is_some_and(|kind| !kind.trim().is_empty())
        })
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
        self.open_configured(session, options, instructions, settings, None)
    }

    fn open_configured(
        &mut self,
        session: Open<'_>,
        options: &Session<'_>,
        instructions: Option<Instructions<'_>>,
        settings: &[(&str, Value)],
        metadata: Option<Value>,
    ) -> Result<Value> {
        let mut params = options.params(self.ready()?, self.preview.active)?;
        if let Some(meta) = metadata {
            params["_meta"] = meta;
        }
        setup::configure_open(
            &mut params,
            self.ready()?,
            self.preview.active,
            session,
            instructions,
            settings,
        )?;
        self.open_params(session, params)
    }

    fn open_params(&mut self, session: Open<'_>, mut params: Value) -> Result<Value> {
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
        let mut params = setup::setting(key, value, self.preview.active)?;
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

    fn stop_steering(&mut self, session: &str) {
        for p in self
            .pending
            .values_mut()
            .filter(|p| p.session.as_deref() == Some(session))
        {
            p.steering = Steering::Disabled;
            if let Some(watch) = p.watch.get() {
                watch.finish(SteerEnd::Stopped);
            }
        }
    }

    /// Outstanding prompt requests on this connection, including steers
    /// sent as prompts. Use the request ID and session together. A v2
    /// receipt removes the request before foreground work necessarily ends.
    #[must_use = "iterate to inspect prompts awaiting a reply"]
    pub fn pending_prompts(&self) -> impl Iterator<Item = (u64, &str)> {
        self.pending.iter().filter_map(|(&id, p)| {
            (p.method == "session/prompt").then_some((id, p.session.as_deref()?))
        })
    }

    fn prompting(&self, session: &str) -> bool {
        self.preview.busy.contains_key(session) || self.pending_prompts().any(|(_, s)| s == session)
    }

    /// Send exactly the caller's ordered blocks, including commands and attachments.
    ///
    /// # Errors
    /// Refuses overlapping prompts in one session, empty input and unsupported content.
    pub fn prompt(&mut self, session: &str, blocks: &[Content<'_>]) -> Result<Value> {
        if self.prompting(session) || self.compacting_kiro(session) {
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
        let mut params = self.prompt_params(session, blocks)?;
        if let Some(key) = key {
            params["idempotencyKey"] = json!(protocol::id(key)?);
        }
        self.send("session/prompt", params)
    }

    fn prompt_params(&self, session: &str, blocks: &[Content<'_>]) -> Result<Value> {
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
        let mut params = json!({"sessionId":protocol::id(session)?});
        params["prompt"] = Value::Array(prompt);
        Ok(params)
    }

    /// Request cancellation. In v2 also wait for an idle state update.
    ///
    /// # Errors
    /// Requires an outstanding prompt on this connection.
    pub fn cancel(&mut self, session: &str) -> Result<Value> {
        if !self.prompting(session) {
            return Err(invalid());
        }
        self.stop_steering(session);
        self.withdraw(session);
        Ok(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}))
    }

    /// Cancel one active v1 prompt and answer outstanding permission
    /// and form requests. Write every returned frame in order, then
    /// drain the matching prompt reply. Discard a failed connection.
    ///
    /// # Errors
    /// Requires a pending prompt in this session and bounded answers.
    pub fn cancel_frames(&mut self, session: &str) -> Result<Vec<Value>> {
        if self.version() != Some(1) || !self.prompting(session) {
            return Err(invalid());
        }
        let mut frames = Vec::new();
        for request in self
            .incoming
            .values()
            .filter(|r| r.session.as_deref() == Some(session))
        {
            let answer = match request.cancellation {
                Cancellation::Permission => json!({"outcome":{"outcome":"cancelled"}}),
                Cancellation::Elicitation => json!({"action":"cancel"}),
                Cancellation::Other => continue,
            };
            let frame = json!({"jsonrpc":"2.0","id":request.id,"result":answer});
            bounded(&frame)?;
            frames.push(frame);
        }
        frames.insert(0, self.cancel(session)?);
        Ok(frames)
    }

    /// Cancel an ACP v1 prompt by its outgoing JSON-RPC ID. Keep the
    /// correlation alive until the agent replies.
    ///
    /// # Errors
    /// Rejects unknown or completed IDs and non-prompt operations.
    pub fn cancel_prompt_request(&mut self, request: u64) -> Result<Value> {
        if self.version() != Some(1) {
            return Err(unsupported());
        }
        let session = self
            .pending
            .get(&request)
            .filter(|entry| entry.method == "session/prompt")
            .and_then(|entry| entry.session.clone())
            .ok_or_else(invalid)?;
        self.stop_steering(&session);
        self.withdraw(&session);
        Ok(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":request}}))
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
                        form: form::parse(&method, &params),
                        permission: (method == "session/request_permission")
                            .then(|| permission::Request::parse(&params))
                            .and_then(std::result::Result::ok),
                        terminal: self
                            .terminals
                            .as_ref()
                            .and_then(|_| terminal::Ticket::parse(&method, &params)),
                        id: id.clone(),
                        session,
                        cancellation: match method.as_str() {
                            "session/request_permission" => Cancellation::Permission,
                            "elicitation/create" => Cancellation::Elicitation,
                            _ => Cancellation::Other,
                        },
                    },
                );
                return Ok(Event::Request {
                    key,
                    method,
                    params,
                });
            }
            if method == "$/cancel_request" {
                self.incoming.retain(|_, request| {
                    request.id != params["requestId"]
                        || params["sessionId"]
                            .as_str()
                            .is_some_and(|id| request.session.as_deref() != Some(id))
                });
            }
            return if method == "session/update" {
                let update = Update::parse(params)?;
                if self.preview.active {
                    self.apply_state(&update)?;
                } else {
                    self.note_activity(&update);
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
            watch,
            ..
        } = self.pending.remove(&id).ok_or_else(invalid)?;
        if let Some(session) = &session
            && !self.preview.active
            && (matches!(method, "session/close" | "session/delete")
                || (method == "session/prompt" && !self.prompting(session)))
        {
            self.stop_steering(session);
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
                    self.metadata = value.get("_meta").cloned();
                    self.server = value.get("info").cloned();
                    self.methods = value.get("authMethods").cloned();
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
                    self.server = value.get("agentInfo").cloned();
                    self.metadata = value.get("_meta").cloned();
                    self.methods = value.get("authMethods").cloned();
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
        if let Some(watch) = watch.get() {
            watch.finish(match &result {
                Ok(value) if value["stopReason"] == "end_turn" => SteerEnd::Finished,
                Ok(value) if value["stopReason"] == "cancelled" => SteerEnd::Stopped,
                _ => SteerEnd::Other,
            });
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
