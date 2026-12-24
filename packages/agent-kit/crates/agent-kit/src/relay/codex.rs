//! Codex app-server protocol adapter for foreground native relays.

use super::Result;
use super::{
    HISTORY_LIMIT, PrecedingTurn, Resume,
    adapter::{
        Context, INVALID, MISMATCH, ProtocolStart, RelayProtocol, Reply, Source, UNSUPPORTED,
        bind_session, confirmation, mcp_request,
    },
    error,
    reader::Observation,
    usage::Usage,
};
use crate::codex::approvals::{Offer, Scope};
use crate::codex::models::Selection;
use crate::codex::wire;
use crate::codex::workspace::Controls;
use crate::usage::{Coverage, Outcome, Tokens};
use canonic_mcp_kit::elicitation::{Action, Request, Response};
use serde_json::{Value, json};
use std::time::Instant;

mod input;

/// Evidence for the one explicit history batch on this relay.
/// Neither variant includes the text or a native session identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryImport {
    /// A write was attempted. Do not retry if the reply is lost.
    Unconfirmed { items: usize },
    /// The bound app-server acknowledged the batch. The new prompt
    /// may still fail or be interrupted independently.
    Confirmed { items: usize },
}

/// Untrusted identifiers on a live, persistable MCP tool request.
/// Equality also binds the exact request, even if a new connection
/// repeats the same native IDs and input key.
#[derive(Clone, PartialEq, Eq)]
pub struct CodexTool {
    pub server: String,
    pub name: String,
    nonce: String,
}

impl super::Turn {
    /// Evidence of an explicit Codex history import. A normal launch,
    /// resume, usage read or Stop alone returns no import.
    #[must_use]
    pub fn history_import(&self) -> Option<HistoryImport> {
        self.protocol.history_import()
    }

    /// Inspect the first scoped tool proposal eligible for a one-time
    /// answer. Authenticate its source independently before using a rule.
    #[must_use]
    pub fn codex_tool(&self) -> Option<&CodexTool> {
        self.protocol.active_codex_turn()?;
        let (_, source, _) = self.questions.first()?;
        match &source.reply {
            Reply::CodexScoped { tool, .. } => tool.as_deref(),
            _ => None,
        }
    }
}

/// Additional native requests to offer for a Codex turn. These are
/// independent of MCP elicitation and command confirmations.
#[derive(Clone, Copy, Default)]
pub struct CodexInputs {
    /// Offer proposed edits with complete file changes for a one-shot decision.
    pub file_changes: bool,
    /// Negotiate the experimental API and offer non-secret tool questions.
    pub tool_questions: bool,
}

impl CodexInputs {
    pub(crate) const NONE: Self = Self {
        file_changes: false,
        tool_questions: false,
    };
}

enum Phase {
    Initialize,
    Thread,
    VerifyHead(Instant),
    Injecting,
    Starting,
    Running,
    VerifyTail(Instant),
    Complete,
}

#[derive(Default)]
pub(super) struct Options {
    pub scopes: Option<Vec<Scope>>,
    pub selection: Option<Selection>,
    pub workspace: Controls,
}

pub(super) struct CodexRelay {
    startup: crate::codex::startup::Startup,
    inputs: CodexInputs,
    edits: input::Edits,
    scopes: Option<Vec<Scope>>,
    phase: Phase,
    prompt: String,
    base_instructions: Option<String>,
    model: Option<String>,
    selection: Option<Selection>,
    workspace: Controls,
    history_import: Option<HistoryImport>,
    checkout: std::path::PathBuf,
    resume: Option<String>,
    session: Option<String>,
    turn: Option<String>,
    measure: bool,
    usage: Usage,
    preceding: Option<PrecedingTurn>,
}

impl CodexRelay {
    pub(super) fn launch_arguments() -> Vec<String> {
        vec!["app-server".into(), "--listen".into(), "stdio://".into()]
    }

    pub(super) fn new(
        start: ProtocolStart,
        base_instructions: Option<String>,
        inputs: CodexInputs,
        options: Options,
    ) -> Self {
        let usage = Usage::codex(start.resume.is_some());
        Self {
            startup: crate::codex::startup::Startup::default(),
            inputs,
            edits: input::Edits::default(),
            phase: Phase::Initialize,
            prompt: start.prompt,
            base_instructions,
            model: start.model,
            selection: options.selection,
            workspace: options.workspace,
            history_import: None,
            scopes: options.scopes,
            checkout: start.checkout,
            resume: start.resume,
            session: None,
            turn: None,
            measure: start.measure,
            usage,
            preceding: if start.measure { start.preceding } else { None },
        }
    }

    fn request_history(&self, ctx: &mut Context<'_>, request: u64, limit: usize) -> Result<()> {
        let thread = self
            .session
            .as_deref()
            .ok_or_else(|| error("agent_protocol", "No bound Codex thread"))?;
        let params = wire::turns(thread, limit, "notLoaded");
        ctx.send(&json!({"id":request,"method":wire::TURNS,"params":params}))
    }

    fn start_turn(&mut self, ctx: &mut Context<'_>) -> Result<()> {
        if let Some(batch) = self.workspace.history.take() {
            let thread = self.session.as_deref().ok_or_else(injection_error)?;
            let items = batch.items().len();
            let params = batch.params(thread)?;
            let frame = json!({"id":6,"method":"thread/inject_items","params":params});
            if serde_json::to_vec(&frame)
                .map_err(|_| injection_error())?
                .len()
                >= super::FRAME_BYTES
            {
                return Err(injection_error());
            }
            self.phase = Phase::Injecting;
            self.history_import = Some(HistoryImport::Unconfirmed { items });
            return ctx.send(&frame);
        }
        let prompt = std::mem::take(&mut self.prompt);
        let mut params = self
            .selection
            .as_ref()
            .map_or_else(|| json!({}), Selection::turn_params);
        params["threadId"] = json!(self.session);
        let mut input = vec![json!({"type":"text","text":prompt,"text_elements":[]})];
        input.extend_from_slice(self.workspace.inputs());
        params["input"] = Value::Array(input);
        ctx.send(&json!({"id":3,"method":"turn/start","params":params}))?;
        self.phase = Phase::Starting;
        Ok(())
    }

    fn handle_reply(&mut self, frame: &Value, ctx: &mut Context<'_>) -> Result<Option<Outcome>> {
        let result = &frame["result"];
        let malformed = || {
            error(
                "agent_capability",
                "Codex did not accept the relay launch; check the installed app-server and workspace trust",
            )
        };
        match (&self.phase, frame["id"].as_u64()) {
            (Phase::Initialize, Some(1)) => {
                if !result.is_object() {
                    return Err(malformed());
                }
                self.workspace.check_checkout(&self.checkout)?;
                ctx.send(&json!({"method":"initialized"}))?;
                let mut params = self
                    .selection
                    .as_ref()
                    .map_or_else(|| json!({}), Selection::thread_params);
                if let Value::Object(access) = self.workspace.access.thread_params() {
                    params.as_object_mut().ok_or_else(malformed)?.extend(access);
                }
                if let Some(instructions) = self.base_instructions.take() {
                    params["baseInstructions"] = Value::String(instructions);
                }
                if self.selection.is_none()
                    && let Some(model) = self.model.take()
                {
                    params["model"] = json!(model);
                }
                let method = if let Some(thread) = &self.resume {
                    params["threadId"] = json!(thread);
                    params["excludeTurns"] = json!(true);
                    "thread/resume"
                } else {
                    "thread/start"
                };
                ctx.send(&json!({"id":2,"method":method,"params":params}))?;
                self.phase = Phase::Thread;
            }
            (Phase::Thread, Some(2)) => {
                let session = bind_session(&mut self.resume, &result["thread"]["id"])?;
                self.startup.bind(&session);
                self.session = Some(session);
                if self.measure {
                    self.usage.model = result["model"].as_str().map(str::to_owned);
                    ctx.observation()
                        .bind_codex(self.session.as_deref().expect("bound thread"));
                }
                if self.preceding.is_some() {
                    self.request_history(ctx, 4, 1)?;
                    self.phase = Phase::VerifyHead(Instant::now() + HISTORY_LIMIT);
                } else {
                    self.start_turn(ctx)?;
                }
            }
            (Phase::VerifyHead(_), Some(4)) => {
                if !self
                    .preceding
                    .as_ref()
                    .is_some_and(|prior| completed_turn(&result["data"][0], &prior.id))
                {
                    self.preceding = None;
                }
                self.start_turn(ctx)?;
            }
            (Phase::Injecting, Some(6)) => {
                if !result.is_object() || frame.get("error").is_some() {
                    return Err(injection_error());
                }
                let Some(HistoryImport::Unconfirmed { items }) = self.history_import else {
                    return Err(injection_error());
                };
                self.history_import = Some(HistoryImport::Confirmed { items });
                self.start_turn(ctx)?;
            }
            (Phase::Starting, Some(3)) => {
                self.turn = Some(
                    result["turn"]["id"]
                        .as_str()
                        .ok_or_else(malformed)?
                        .to_owned(),
                );
                self.phase = Phase::Running;
            }
            (Phase::VerifyTail(_), Some(5)) => {
                // Checking again after completion rules out a turn inserted
                // between the head check and this turn's actual admission.
                if let (Some(current), Some(prior)) = (&self.turn, self.preceding.take())
                    && current != &prior.id
                    && completed_turn(&result["data"][0], current)
                    && completed_turn(&result["data"][1], &prior.id)
                {
                    self.usage.baseline = Some(prior.counters);
                }
                self.phase = Phase::Complete;
                return Ok(Some(Outcome::Completed));
            }
            _ => {}
        }
        Ok(None)
    }
}

impl RelayProtocol for CodexRelay {
    fn history_import(&self) -> Option<HistoryImport> {
        self.history_import
    }

    fn mcp_startup_failures(&self) -> &[crate::codex::startup::Failure] {
        if self.session.is_some() {
            self.startup.failures()
        } else {
            &[]
        }
    }

    fn active_codex_turn(&self) -> Option<(&str, &str)> {
        if !matches!(self.phase, Phase::Running) {
            return None;
        }
        Some((self.session.as_deref()?, self.turn.as_deref()?))
    }

    fn initialize(&mut self, client: &super::Client) -> Value {
        let capabilities = self
            .inputs
            .tool_questions
            .then(|| json!({"experimentalApi":true}));
        let params = crate::codex::initialize(client.name, client.version, None, capabilities);
        json!({"id":1,"method":"initialize","params":params})
    }

    fn request_id<'a>(&self, frame: &'a Value) -> Option<&'a Value> {
        // Ignore late server requests while VerifyTail finishes reading usage
        // history after turn/completed so a completed turn cannot re-enter
        // input_required or fail.
        if matches!(self.phase, Phase::VerifyTail(_) | Phase::Complete) {
            return None;
        }
        if frame["method"].is_string() {
            frame
                .get("id")
                .filter(|id| id.is_string() || id.as_i64().is_some())
        } else {
            None
        }
    }

    fn parse_request(
        &mut self,
        frame: &Value,
        id: &Value,
        execution: &str,
        url_id: &str,
    ) -> std::result::Result<(Source, Request), &'static str> {
        let session = self.session.as_deref().ok_or(MISMATCH)?;
        let params = &frame["params"];
        let method = frame["method"].as_str().ok_or(UNSUPPORTED)?;
        let scopes = self.scopes.as_deref();
        let (question, reply) = match (method, scopes) {
            ("item/fileChange/requestApproval", _) if self.inputs.file_changes => {
                let item = self.item(params, session)?;
                self.edits.approval(item, params, execution, scopes)?
            }
            ("item/tool/requestUserInput", _) if self.inputs.tool_questions => {
                let item = self.item(params, session)?;
                input::questions(item, params, execution)?
            }
            (
                "item/permissions/requestApproval" | "item/commandExecution/requestApproval",
                Some(scopes),
            ) => {
                self.item(params, session)?;
                let offer = Offer::parse(method, params).ok_or(UNSUPPORTED)?;
                let description = format!("Codex · execution {execution}\n{method}\n{params}");
                input::scoped(scopes, offer, None, None, description)?
            }
            ("mcpServer/elicitation/request", Some(scopes)) => {
                let original =
                    parse_codex_request(frame, session, self.turn.as_deref(), execution, url_id)?;
                if let Some(offer) = Offer::parse(method, params) {
                    if self
                        .active_codex_turn()
                        .is_none_or(|(_, turn)| params["turnId"] != turn)
                    {
                        return Err(MISMATCH);
                    }
                    let message = original.0.as_value()["params"]["message"]
                        .as_str()
                        .ok_or(INVALID)?
                        .to_owned();
                    let server = params["serverName"].as_str().ok_or(INVALID)?;
                    input::scoped(scopes, offer, None, Some((server, url_id)), message)?
                } else if crate::codex::approvals::has_scope_field(params) {
                    return Err(UNSUPPORTED);
                } else {
                    original
                }
            }
            _ => parse_codex_request(frame, session, self.turn.as_deref(), execution, url_id)?,
        };
        Ok((
            Source {
                id: id.clone(),
                reply,
            },
            question,
        ))
    }

    fn format_response(&self, source: Source, response: &Response) -> Value {
        format_codex_response(&source, response)
    }

    fn format_error(&self, id: &Value, reason: &str) -> Value {
        json!({"id":id,"error":{"code":-32000,"message":reason}})
    }

    fn handle_frame(
        &mut self,
        frame: &Value,
        at: Instant,
        ctx: &mut Context<'_>,
    ) -> Result<Option<Outcome>> {
        if matches!(self.phase, Phase::VerifyTail(_)) {
            if frame.get("method").is_none() {
                return self.handle_reply(frame, ctx);
            }
            return Ok(None);
        }
        if frame.get("method").is_none() {
            return self.handle_reply(frame, ctx);
        }
        let params = &frame["params"];
        if frame["method"] == "mcpServer/startupStatus/updated" {
            self.startup.observe(self.session.as_deref(), params)?;
            return Ok(None);
        }
        if self
            .session
            .as_deref()
            .is_none_or(|thread| params["threadId"] != thread)
        {
            return Ok(None);
        }
        if frame["method"] == "serverRequest/resolved" {
            ctx.withdraw(&params["requestId"]);
            return Ok(None);
        }
        let turn = if frame["method"] == "turn/completed" {
            &params["turn"]["id"]
        } else {
            &params["turnId"]
        };
        if self.turn.as_deref().is_none_or(|id| turn != id) {
            return Ok(None);
        }
        match frame["method"].as_str() {
            Some("item/started" | "item/completed")
                if self.inputs.file_changes && params["item"]["type"] == "fileChange" =>
            {
                self.edits
                    .observe(&params["item"], frame["method"] == "item/started", ctx);
            }
            Some("item/completed") if params["item"]["type"] == "agentMessage" => {
                let item = &params["item"];
                if item["delivery"] == "async"
                    && item["questions"]
                        .as_array()
                        .is_some_and(|items| !items.is_empty())
                {
                    if let Some((thread, active)) = self.active_codex_turn() {
                        ctx.inbox.observe(thread, active, item)?;
                    }
                } else {
                    ctx.set_text(&item["text"]);
                }
            }
            Some("turn/completed") if matches!(self.phase, Phase::Running) => {
                let outcome = match params["turn"]["status"].as_str() {
                    Some("completed") => Outcome::Completed,
                    Some("interrupted") => Outcome::Interrupted,
                    _ => Outcome::Failed,
                };
                ctx.mark_ended(at);
                if outcome == Outcome::Completed
                    && self.preceding.is_some()
                    && self.request_history(ctx, 5, 2).is_ok()
                {
                    self.phase = Phase::VerifyTail(Instant::now() + HISTORY_LIMIT);
                    return Ok(None);
                }
                self.phase = Phase::Complete;
                return Ok(Some(outcome));
            }
            _ => {}
        }
        Ok(None)
    }

    fn on_tick(&mut self, now: Instant, ctx: &mut Context<'_>) -> Result<Option<Outcome>> {
        match self.phase {
            Phase::VerifyHead(deadline) if now >= deadline => {
                self.preceding = None;
                self.start_turn(ctx)?;
                Ok(None)
            }
            Phase::VerifyTail(deadline) if now >= deadline => {
                self.phase = Phase::Complete;
                Ok(Some(Outcome::Completed))
            }
            _ => Ok(None),
        }
    }

    fn on_disconnect(&mut self) -> Option<Outcome> {
        matches!(self.phase, Phase::VerifyTail(_)).then(|| {
            self.phase = Phase::Complete;
            Outcome::Completed
        })
    }

    fn finish_on_stop(&mut self) -> Option<Outcome> {
        matches!(self.phase, Phase::VerifyTail(_)).then(|| {
            self.preceding = None;
            self.phase = Phase::Complete;
            Outcome::Completed
        })
    }

    fn progress(&self) -> &'static str {
        match self.phase {
            Phase::Injecting => "Importing conversation history",
            Phase::Initialize | Phase::Thread | Phase::VerifyHead(_) | Phase::Starting => {
                "Starting the agent turn"
            }
            Phase::Running => "Agent turn is running",
            Phase::VerifyTail(_) | Phase::Complete => "Finalizing the agent result",
        }
    }

    fn resumable(&self, obs: &Observation) -> Option<Resume> {
        let (snapshots, _) = obs.codex_usage(self.turn.as_deref());
        Some(Resume {
            kind: "codex".into(),
            session: self.session.clone()?,
            preceding: self
                .usage
                .continuation(snapshots)
                .zip(self.turn.as_ref())
                .map(|(counters, id)| PrecedingTurn {
                    id: id.clone(),
                    counters,
                }),
        })
    }

    fn finish_usage(
        &mut self,
        outcome: Outcome,
        obs: &Observation,
    ) -> (Tokens, Coverage, Option<String>) {
        let complete = outcome == Outcome::Completed;
        let (snapshots, rerouted) = obs.codex_usage(self.turn.as_deref());
        let (tokens, coverage) = self.usage.codex_result(snapshots, complete);
        let model = if rerouted {
            None
        } else {
            self.usage.model.take()
        };
        (tokens, coverage, model)
    }
}

impl CodexRelay {
    fn item<'a>(
        &self,
        params: &'a Value,
        session: &str,
    ) -> std::result::Result<&'a str, &'static str> {
        if !matches!(self.phase, Phase::Running)
            || params["threadId"] != session
            || self.turn.as_deref().is_none_or(|id| params["turnId"] != id)
        {
            return Err(MISMATCH);
        }
        params["itemId"]
            .as_str()
            .filter(|id| !id.trim().is_empty() && id.len() <= 512)
            .ok_or(INVALID)
    }
}

fn injection_error() -> super::Error {
    error("codex_history", "Codex history write was not confirmed")
}

pub(super) fn relevant(frame: &Value, files: bool) -> bool {
    if frame["method"].is_string()
        && frame
            .get("id")
            .is_some_and(|id| id.is_string() || id.as_i64().is_some())
    {
        return true;
    }
    match frame["method"].as_str() {
        None
        | Some("serverRequest/resolved" | "turn/completed" | "mcpServer/startupStatus/updated") => {
            true
        }
        Some("item/started" | "item/completed")
            if files && frame["params"]["item"]["type"] == "fileChange" =>
        {
            true
        }
        Some("item/completed") => frame["params"]["item"]["type"] == "agentMessage",
        _ => false,
    }
}

pub(super) fn parse_codex_request(
    frame: &Value,
    session: &str,
    turn: Option<&str>,
    execution: &str,
    url_id: &str,
) -> std::result::Result<(Request, Reply), &'static str> {
    let params = &frame["params"];
    if params["threadId"] != session
        || (!params["turnId"].is_null() && params["turnId"].as_str() != turn)
    {
        return Err(MISMATCH);
    }
    match frame["method"].as_str() {
        Some("mcpServer/elicitation/request") => {
            let server = params["serverName"].as_str().ok_or(INVALID)?;
            let meta = &params["_meta"];
            let detail = meta
                .get("tool_params")
                .filter(|value| !value.is_null())
                .or_else(|| {
                    meta.get("tool_params_display")
                        .filter(|value| !value.is_null())
                });
            let question = mcp_request(execution, "Codex", server, params, url_id, detail)?;
            // Codex carries its own tool confirmations over MCP elicitation.
            // Preserve the wire reply even when the caller displays an approval.
            let kind = if detail.is_some()
                && question.mode() == "form"
                && params["requestedSchema"]["properties"]
                    .as_object()
                    .is_some_and(serde_json::Map::is_empty)
            {
                super::InputKind::Approval
            } else {
                super::InputKind::Question
            };
            Ok((question, Reply::Mcp(kind)))
        }
        Some("item/commandExecution/requestApproval") => {
            let description = if params["networkApprovalContext"].is_object() {
                format!(
                    "Allow this network access once?\n{}",
                    params["networkApprovalContext"]
                )
            } else {
                let command = params["command"].as_str().ok_or(UNSUPPORTED)?;
                let cwd = params["cwd"].as_str().ok_or(UNSUPPORTED)?;
                format!("Allow this command once?\nWorking directory: {cwd}\n{command}")
            };
            if params
                .get("availableDecisions")
                .and_then(Value::as_array)
                .is_some_and(|decisions| !decisions.contains(&json!("accept")))
            {
                return Err(UNSUPPORTED);
            }
            confirmation(
                execution,
                "Codex approval",
                &description,
                Reply::CodexCommand,
            )
        }
        _ => Err(UNSUPPORTED),
    }
}

pub(super) fn format_codex_response(source: &Source, answer: &Response) -> Value {
    let result = match source.reply {
        Reply::Mcp(_) => answer.as_value(),
        Reply::CodexScoped { ref approval, .. } => input::decision(approval, answer),
        Reply::CodexQuestions => input::response(answer),
        Reply::CodexCommand | Reply::CodexFile(_) => json!({"decision":match answer.action {
            Action::Accept => "accept",
            Action::Decline => "decline",
            Action::Cancel => "cancel",
        }}),
        Reply::ClaudeInput(_)
        | Reply::ClaudePermission(_)
        | Reply::AcpQuestion(_)
        | Reply::AcpPermission { .. } => {
            unreachable!("Codex never produces non-Codex replies")
        }
    };
    json!({"id":source.id,"result":result})
}

fn completed_turn(turn: &Value, id: &str) -> bool {
    turn["id"] == id && turn["status"] == "completed"
}
