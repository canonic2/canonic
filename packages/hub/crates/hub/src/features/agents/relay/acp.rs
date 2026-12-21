//! Agent Client Protocol (ACP v1) adapter for foreground `agent_run` relays:
//! shared across Gemini CLI (`gemini --acp`), Antigravity CLI (`agy acp`),
//! GitHub Copilot CLI (`copilot --acp`) and `OpenCode` (`opencode acp`).

use super::{
    Resume,
    adapter::{
        Context, INVALID, MISMATCH, ProtocolStart, RelayProtocol, Reply, Source, UNSUPPORTED,
        bind_session, confirmation,
    },
    error,
    transport::Observation,
    usage::Usage,
};
use crate::{
    features::reporting::{Coverage, Outcome, Tokens},
    workspaces::Result,
};
use canonic_mcp_kit::elicitation::{Action, Request, Response};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Host-specific launch and display parameters for an ACP-speaking CLI.
#[derive(Clone, Copy)]
pub(crate) struct AcpConfig {
    pub(crate) id: &'static str,
    pub(crate) display_name: &'static str,
    pub(crate) launch_args: &'static [&'static str],
    pub(crate) elicitation_form: bool,
}

impl AcpConfig {
    pub(crate) const fn gemini() -> Self {
        Self {
            id: "gemini",
            display_name: "Gemini CLI",
            launch_args: &["--acp"],
            elicitation_form: false,
        }
    }

    pub(crate) const fn agy() -> Self {
        Self {
            id: "agy",
            display_name: "Antigravity CLI",
            launch_args: &["acp"],
            elicitation_form: false,
        }
    }

    pub(crate) const fn copilot_cli() -> Self {
        Self {
            id: "copilot-cli",
            display_name: "GitHub Copilot CLI",
            launch_args: &["--acp"],
            elicitation_form: true,
        }
    }

    pub(crate) const fn opencode() -> Self {
        Self {
            id: "opencode",
            display_name: "OpenCode",
            launch_args: &["acp"],
            elicitation_form: false,
        }
    }
}

/// How long a session may take to open before progress names what can hold it
/// up. The turn keeps waiting: an agent can be slow to start.
const SLOW_START: Duration = Duration::from_mins(1);

enum Phase {
    Initialize,
    Session,
    SetModel,
    Running,
    Complete,
}

pub(super) struct AcpRelay {
    config: AcpConfig,
    phase: Phase,
    checkout: PathBuf,
    prompt: String,
    model: Option<String>,
    resume: Option<String>,
    session: Option<String>,
    can_load: bool,
    measure: bool,
    usage: Usage,
    started: Instant,
}

impl AcpRelay {
    pub(super) fn new(config: AcpConfig, start: ProtocolStart) -> Self {
        Self {
            config,
            phase: Phase::Initialize,
            checkout: start.checkout,
            prompt: start.prompt,
            model: start.model,
            resume: start.resume,
            session: None,
            can_load: false,
            measure: start.measure,
            usage: Usage::default(),
            started: Instant::now(),
        }
    }

    #[cfg(test)]
    pub(super) fn fixture(config: AcpConfig) -> Self {
        Self {
            config,
            phase: Phase::Running,
            checkout: PathBuf::from("/workspace"),
            prompt: String::new(),
            model: None,
            resume: None,
            session: Some("session".into()),
            can_load: true,
            measure: false,
            usage: Usage::default(),
            started: Instant::now(),
        }
    }

    #[cfg(test)]
    pub(super) fn set_starting_since(&mut self, started: Instant) {
        self.phase = Phase::Session;
        self.started = started;
    }

    fn send_prompt(&mut self, ctx: &mut Context<'_>) -> Result<()> {
        // Bind reader-thread text capture immediately before sending the prompt:
        // session/load history replay already finished before id=2 arrived, and
        // every active turn chunk emitted before id=4 arrives will be captured
        // without occupying the 16-slot protocol channel.
        if let Some(session) = self.session.as_deref() {
            ctx.observation().bind_acp(session);
        }
        let prompt = std::mem::take(&mut self.prompt);
        ctx.send(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/prompt",
            "params": {
                "sessionId": self.session,
                "prompt": [{"type": "text", "text": prompt}],
            }
        }))?;
        self.phase = Phase::Running;
        Ok(())
    }

    fn malformed(&self) -> crate::workspaces::Error {
        error(
            "agent_capability",
            &format!(
                "{} did not accept the ACP relay launch. Open it in the workspace from a terminal to check its sign-in, folder trust and version",
                self.config.display_name
            ),
        )
    }

    fn on_initialize(&mut self, result: Option<&Value>, ctx: &mut Context<'_>) -> Result<()> {
        let Some(result) = result.filter(|value| value.is_object()) else {
            return Err(self.malformed());
        };
        self.can_load = result["agentCapabilities"]["loadSession"] == true
            || result["agentCapabilities"]["load_session"] == true;
        let cwd = self.checkout.to_str().ok_or_else(|| {
            error(
                "agent_capability",
                "ACP workspace checkout path must be valid UTF-8",
            )
        })?;
        if let Some(session_id) = &self.resume {
            if !self.can_load {
                return Err(error(
                    "agent_capability",
                    &format!(
                        "{} does not support ACP session/load for relay follow-up",
                        self.config.display_name
                    ),
                ));
            }
            ctx.send(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/load",
                "params": {
                    "sessionId": session_id,
                    "cwd": cwd,
                    "mcpServers": [],
                }
            }))?;
        } else {
            ctx.send(&json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": {
                    "cwd": cwd,
                    "mcpServers": [],
                }
            }))?;
        }
        self.phase = Phase::Session;
        Ok(())
    }

    fn on_session(&mut self, result: Option<&Value>, ctx: &mut Context<'_>) -> Result<()> {
        let Some(result) = result else {
            return Err(self.malformed());
        };
        // Per ACP v1, session/load may return result: null or omit
        // sessionId (for example GitHub Copilot CLI), whereas
        // session/new must return an object containing sessionId.
        let valid = if self.resume.is_some() {
            result.is_null() || result.is_object()
        } else {
            result.is_object()
        };
        if !valid {
            return Err(self.malformed());
        }
        let session = if self.resume.is_some() && result.get("sessionId").is_none_or(Value::is_null)
        {
            self.resume.take().ok_or_else(|| self.malformed())?
        } else {
            bind_session(&mut self.resume, &result["sessionId"])?
        };
        self.session = Some(session);
        if self.measure {
            self.usage.model = observed_model(result);
        }
        if let Some(model) = self.model.clone() {
            ctx.send(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "session/set_model",
                "params": {
                    "sessionId": self.session,
                    "modelId": model,
                }
            }))?;
            self.phase = Phase::SetModel;
            Ok(())
        } else {
            self.send_prompt(ctx)
        }
    }

    fn on_prompt_done(
        &mut self,
        result: Option<&Value>,
        at: Instant,
        ctx: &mut Context<'_>,
    ) -> Result<Outcome> {
        let Some(result) = result.filter(|value| value.is_object()) else {
            return Err(self.malformed());
        };
        let streamed = ctx.observation().take_acp_text();
        if !streamed.is_empty() {
            ctx.append_text(&streamed);
        }
        if self.measure {
            self.usage.acp_result(result);
        }
        let outcome = match result["stopReason"].as_str() {
            Some("end_turn") => Outcome::Completed,
            Some("cancelled") => Outcome::Interrupted,
            _ => Outcome::Failed,
        };
        ctx.mark_ended(at);
        self.phase = Phase::Complete;
        Ok(outcome)
    }

    fn handle_reply(
        &mut self,
        frame: &Value,
        at: Instant,
        ctx: &mut Context<'_>,
    ) -> Result<Option<Outcome>> {
        let id = frame["id"].as_u64();
        if frame.get("error").is_some_and(|value| !value.is_null()) {
            // Keep raw host error payloads out of Hub errors to avoid leaking
            // unsanitized diagnostics or exceeding task result bounds.
            let (code, message) = match self.phase {
                Phase::Initialize | Phase::Session => (
                    "agent_capability",
                    format!(
                        "{} did not accept the ACP relay launch. Open it in the workspace from a terminal to check its sign-in, folder trust and version",
                        self.config.display_name
                    ),
                ),
                Phase::SetModel => (
                    "agent_capability",
                    format!("{} rejected the requested model", self.config.display_name),
                ),
                Phase::Running | Phase::Complete => (
                    "agent_protocol",
                    format!(
                        "{} reported an ACP protocol error",
                        self.config.display_name
                    ),
                ),
            };
            return Err(error(code, &message));
        }
        let result = frame.get("result");
        match (&self.phase, id) {
            (Phase::Initialize, Some(1)) => self.on_initialize(result, ctx)?,
            (Phase::Session, Some(2)) => self.on_session(result, ctx)?,
            (Phase::SetModel, Some(3)) => {
                if self.measure {
                    self.usage.model = self.model.take();
                } else {
                    self.model = None;
                }
                self.send_prompt(ctx)?;
            }
            (Phase::Running, Some(4)) => return Ok(Some(self.on_prompt_done(result, at, ctx)?)),
            _ => {}
        }
        Ok(None)
    }
}

impl RelayProtocol for AcpRelay {
    fn initialize(&mut self) -> Value {
        let capabilities = if self.config.elicitation_form {
            json!({"elicitation": {"form": {}}})
        } else {
            json!({})
        };
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": {
                    "name": "canonic-hub",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "clientCapabilities": capabilities,
            }
        })
    }

    fn request_id<'a>(&self, frame: &'a Value) -> Option<&'a Value> {
        // Only offer approval or elicitation prompts while a prompt turn is live.
        if matches!(self.phase, Phase::Running) && frame["method"].is_string() {
            frame
                .get("id")
                .filter(|id| id.is_string() || id.as_i64().is_some())
        } else {
            None
        }
    }

    fn parse_request(
        &self,
        frame: &Value,
        id: &Value,
        execution: &str,
        url_id: &str,
    ) -> std::result::Result<(Source, Request), &'static str> {
        let session = self.session.as_deref().ok_or(MISMATCH)?;
        let (question, reply) =
            parse_acp_request(self.config.display_name, frame, session, execution, url_id)?;
        Ok((
            Source {
                id: id.clone(),
                reply,
            },
            question,
        ))
    }

    fn format_response(&self, source: Source, response: &Response) -> Value {
        format_acp_response(source, response)
    }

    fn format_error(&self, id: &Value, reason: &str) -> Value {
        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":reason}})
    }

    fn handle_frame(
        &mut self,
        frame: &Value,
        at: Instant,
        ctx: &mut Context<'_>,
    ) -> Result<Option<Outcome>> {
        if frame.get("method").is_none() {
            return self.handle_reply(frame, at, ctx);
        }
        Ok(None)
    }

    fn progress(&self) -> &'static str {
        match self.phase {
            Phase::Initialize | Phase::Session if self.started.elapsed() >= SLOW_START => {
                "The agent hasn't opened a session yet. It may be waiting for sign-in or folder trust. To check, cancel this turn and open the agent in the workspace from a terminal"
            }
            Phase::Initialize | Phase::Session | Phase::SetModel => "Starting the agent turn",
            Phase::Running => "Agent turn is running",
            Phase::Complete => "Finalizing the agent result",
        }
    }

    fn resumable(&self, root: &Path, workspace: &str, _obs: &Observation) -> Option<Resume> {
        if !self.can_load {
            return None;
        }
        Some(Resume {
            root: root.to_owned(),
            workspace: workspace.to_owned(),
            kind: self.config.id.to_owned(),
            session: self.session.clone()?,
            preceding: None,
            trace_session: None,
            report_measured: false,
        })
    }

    fn finish_usage(
        &mut self,
        outcome: Outcome,
        _obs: &Observation,
    ) -> (Tokens, Coverage, Option<String>) {
        let complete = outcome == Outcome::Completed;
        let (tokens, coverage) = self.usage.acp_counters(complete);
        (tokens, coverage, self.usage.model.take())
    }
}

/// Only JSON-RPC requests and replies enter the bounded protocol channel;
/// `session/update` chunks are captured on the reader thread instead.
pub(super) fn relevant(frame: &Value) -> bool {
    frame
        .get("id")
        .is_some_and(|id| id.is_string() || id.as_i64().is_some())
}

pub(super) fn chunk_update(frame: &Value) -> bool {
    frame["method"] == "session/update"
        && frame["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
}

fn observed_model(result: &Value) -> Option<String> {
    result["models"]["currentModelId"]
        .as_str()
        .or_else(|| {
            result["configOptions"].as_array()?.iter().find_map(|item| {
                (item["category"] == "model" || item["id"] == "model")
                    .then(|| item["currentValue"].as_str())
                    .flatten()
            })
        })
        .map(str::to_owned)
}

pub(super) fn parse_acp_request(
    display_name: &str,
    frame: &Value,
    session: &str,
    execution: &str,
    url_id: &str,
) -> std::result::Result<(Request, Reply), &'static str> {
    let params = &frame["params"];
    if params["sessionId"] != session {
        return Err(MISMATCH);
    }
    match frame["method"].as_str() {
        Some("session/request_permission") => {
            let options = params["options"].as_array().ok_or(UNSUPPORTED)?;
            let allow = options
                .iter()
                .find(|opt| opt["kind"] == "allow_once")
                .and_then(|opt| opt["optionId"].as_str())
                .filter(|id| !id.is_empty())
                .ok_or(UNSUPPORTED)?
                .to_owned();
            let reject = options
                .iter()
                .find(|opt| opt["kind"] == "reject_once")
                .and_then(|opt| opt["optionId"].as_str())
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            let tool = &params["toolCall"];
            let subject = tool["title"]
                .as_str()
                .or_else(|| tool["name"].as_str())
                .filter(|text| !text.trim().is_empty())
                .ok_or(INVALID)?;
            let kind = tool["kind"].as_str().unwrap_or("tool");
            let mut description = format!("Allow {kind} once?\n{subject}");
            // Never truncate rawInput: pass the complete payload so Relay::offer
            // refuses oversized approvals at the 64 KiB cap instead of hiding a
            // dangerous suffix from the approving operator.
            if let Some(raw) = tool.get("rawInput").filter(|value| !value.is_null()) {
                description.push('\n');
                description.push_str(&raw.to_string());
            }
            confirmation(
                execution,
                &format!("{display_name} approval"),
                &description,
                Reply::AcpPermission { allow, reject },
            )
        }
        Some("elicitation/create") => {
            let mut forwarded = params.clone();
            let message = forwarded["message"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .ok_or(INVALID)?;
            forwarded["message"] =
                json!(format!("{display_name} · execution {execution}\n{message}"));
            let question = Request::from_params(&forwarded, Some(url_id)).map_err(|_| INVALID)?;
            Ok((question, Reply::Mcp))
        }
        _ => Err(UNSUPPORTED),
    }
}

pub(super) fn format_acp_response(source: Source, answer: &Response) -> Value {
    let result = match source.reply {
        Reply::Mcp => answer.as_value(),
        Reply::AcpPermission { allow, reject } => match answer.action {
            Action::Accept => json!({"outcome":{"outcome":"selected","optionId":allow}}),
            Action::Decline => match reject {
                Some(option_id) => json!({"outcome":{"outcome":"selected","optionId":option_id}}),
                None => json!({"outcome":{"outcome":"cancelled"}}),
            },
            Action::Cancel => json!({"outcome":{"outcome":"cancelled"}}),
        },
        Reply::CodexCommand | Reply::ClaudePermission(_) => {
            unreachable!("ACP never produces non-ACP replies")
        }
    };
    json!({"jsonrpc":"2.0","id":source.id,"result":result})
}
