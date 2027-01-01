//! Agent Client Protocol (ACP v1) adapter for foreground native relays:
//! shared across Gemini CLI (`gemini --acp`), Antigravity CLI (`agy acp`),
//! GitHub Copilot CLI (`copilot --acp`) and `OpenCode` (`opencode acp`).

use super::{AcpConfig, Result};
use super::{
    Resume,
    adapter::{
        Context, INVALID, MISMATCH, ProtocolStart, RelayProtocol, Reply, Source, UNSUPPORTED,
        bind_session, confirmation,
    },
    error,
    reader::Observation,
    usage::Usage,
};
use crate::acp::antigravity::permission;
use crate::acp::permission::{Scope, options, selected};
use crate::usage::{Coverage, Outcome, Tokens};
use canonic_mcp_kit::elicitation::{Action, Request, Response};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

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
    setup: Option<std::sync::Arc<crate::acp::Setup>>,
    antigravity_questions: Option<bool>,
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
    pub(super) fn antigravity(config: AcpConfig, start: ProtocolStart, questions: bool) -> Self {
        let mut relay = Self::new(config, start);
        relay.antigravity_questions = Some(questions);
        relay
    }

    pub(super) fn new(config: AcpConfig, start: ProtocolStart) -> Self {
        Self {
            config,
            setup: None,
            antigravity_questions: None,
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

    pub(super) fn with_setup(mut self, setup: Option<std::sync::Arc<crate::acp::Setup>>) -> Self {
        self.setup = setup;
        self
    }

    fn send_prompt(&mut self, ctx: &mut Context<'_>) -> Result<()> {
        // Bind reader-thread text capture immediately before sending the prompt:
        // session/load history replay already finished before id=2 arrived, and
        // every active turn chunk emitted before id=4 arrives will be captured
        // without occupying the 16-slot protocol channel.
        if let Some(session) = self.session.as_deref() {
            ctx.observation().bind_acp(session, ctx.text.limit);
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

    fn malformed(&self) -> super::Error {
        error(
            "agent_capability",
            &format!(
                "{} did not accept the ACP relay launch. Open it in the workspace from a terminal to check its sign-in, folder trust and version",
                self.config.name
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
        if self.resume.is_some() && !self.can_load {
            return Err(error(
                "agent_capability",
                &format!(
                    "{} does not support ACP session/load for relay follow-up",
                    self.config.name
                ),
            ));
        }
        if let Some(setup) = &self.setup {
            if result["protocolVersion"] != 1 {
                return Err(self.malformed());
            }
            let frame = if self.antigravity_questions.is_some() {
                setup.open_for_agent(result, &self.checkout, self.resume.as_deref())?
            } else {
                setup.open(
                    &result["agentCapabilities"],
                    &self.checkout,
                    self.resume.as_deref(),
                )?
            };
            ctx.send(&frame)?;
        } else if let Some(session_id) = &self.resume {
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
            let option = model_option(result).and_then(|item| item["id"].as_str());
            let (method, params) = if let Some(id) = option {
                (
                    "session/set_config_option",
                    json!({"sessionId":self.session, "configId":id, "value":model}),
                )
            } else {
                (
                    "session/set_model",
                    json!({"sessionId":self.session, "modelId":model}),
                )
            };
            ctx.send(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": method,
                "params": params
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
        if let Some(streamed) = ctx.observation().take_acp_text() {
            *ctx.text = streamed;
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
            if matches!(self.phase, Phase::Session) && id == Some(2) {
                use crate::acp::McpFailure;
                let method = if self.resume.is_some() {
                    "session/load"
                } else {
                    "session/new"
                };
                if let Some(failure) = McpFailure::classify(method, &frame["error"])
                    && (failure == McpFailure::InitializationFailed
                        || self
                            .setup
                            .as_ref()
                            .is_some_and(|setup| !setup.servers.is_empty()))
                {
                    return Err(error("agent_capability", failure.message()));
                }
            }
            // Keep raw host error payloads out of protocol errors to avoid leaking
            // unsanitized diagnostics or exceeding task result bounds.
            let (code, message) = match self.phase {
                Phase::Initialize | Phase::Session => return Err(self.malformed()),
                Phase::SetModel => (
                    "agent_capability",
                    format!("{} rejected the requested model", self.config.name),
                ),
                Phase::Running | Phase::Complete => (
                    "agent_protocol",
                    format!("{} reported an ACP protocol error", self.config.name),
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
    fn initialize(&mut self, client: &super::Client) -> Value {
        let mut capabilities = if self.config.elicitation_form {
            json!({"elicitation": {"form": {}}})
        } else {
            json!({})
        };
        if self
            .setup
            .as_ref()
            .is_some_and(|setup| setup.settings.iter().any(|(_, value)| value.is_boolean()))
        {
            capabilities["session"] = json!({"configOptions":{"boolean":{}}});
        }
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": {
                    "name": client.name,
                    "version": client.version,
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
        &mut self,
        frame: &Value,
        id: &Value,
        execution: &str,
        url_id: &str,
    ) -> std::result::Result<(Source, Request), &'static str> {
        let session = self.session.as_deref().ok_or(MISMATCH)?;
        if let Some(enabled) = self.antigravity_questions
            && frame["method"] == "session/request_permission"
        {
            let params = &frame["params"];
            if params["sessionId"] != session {
                return Err(MISMATCH);
            }
            let request = permission::Request::parse(session, params).map_err(|_| INVALID)?;
            if request.purpose() == permission::Purpose::Question {
                if !enabled {
                    return Err(UNSUPPORTED);
                }
                return Ok((
                    Source {
                        id: id.clone(),
                        reply: Reply::AcpQuestion(
                            request.choices().iter().map(|c| c.id.to_owned()).collect(),
                        ),
                    },
                    choice_form(&request, self.config.name, execution)?,
                ));
            }
        }
        let (question, reply) =
            parse_acp_request(self.config.name, frame, session, execution, url_id)?;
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
        if frame["method"] == "$/cancel_request"
            && frame.get("id").is_none()
            && let Some(id) = frame["params"].get("requestId")
            && frame["params"].get("sessionId").is_none_or(|session| {
                session
                    .as_str()
                    .is_some_and(|s| self.session.as_deref() == Some(s))
            })
        {
            ctx.withdraw(id);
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

    fn resumable(&self, _obs: &Observation) -> Option<Resume> {
        if !self.can_load {
            return None;
        }
        Some(Resume {
            kind: self.config.id.to_owned(),
            session: self.session.clone()?,
            preceding: None,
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

fn model_option(result: &Value) -> Option<&Value> {
    result["configOptions"]
        .as_array()?
        .iter()
        .find(|item| item["category"] == "model" || item["id"] == "model")
}

fn observed_model(result: &Value) -> Option<String> {
    result["models"]["currentModelId"]
        .as_str()
        .or_else(|| model_option(result)?["currentValue"].as_str())
        .map(str::to_owned)
}

fn choice_form(
    request: &permission::Request<'_>,
    name: &str,
    execution: &str,
) -> std::result::Result<Request, &'static str> {
    use canonic_mcp_kit::elicitation::Form;
    let choices: Vec<_> = request
        .choices()
        .iter()
        .map(|choice| json!({"const":choice.id,"title":choice.label}))
        .collect();
    let field =
        json!({"type":"string","title":request.title.unwrap_or(request.tool),"oneOf":choices});
    let form =
        Form::new(json!({"type":"object","properties":{"choice":field},"required":["choice"]}))
            .map_err(|_| INVALID)?;
    Request::form(&format!("{name} question · execution {execution}"), form).map_err(|_| INVALID)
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
            if params["toolCall"]["toolCallId"]
                .as_str()
                .is_some_and(|id| id.starts_with("interaction_"))
            {
                return Err(UNSUPPORTED);
            }
            let choices = options(params).map_err(|_| INVALID)?;
            let allow = (*choices.get(&Scope::AllowOnce).ok_or(UNSUPPORTED)?).to_owned();
            let reject = choices.get(&Scope::RejectOnce).copied().map(str::to_owned);
            let tool = &params["toolCall"];
            let subject = tool["title"]
                .as_str()
                .or_else(|| tool["name"].as_str())
                .filter(|text| !text.trim().is_empty())
                .ok_or(INVALID)?;
            let kind = tool["kind"].as_str().unwrap_or("tool");
            let mut description = format!("Allow {kind} once?\n{subject}");
            // Preserve the entire proposal. The relay refuses oversized
            // questions instead of hiding details from the reviewer.
            for (field, value) in [
                ("Subject", &params["subject"]),
                ("Input", &tool["rawInput"]),
                ("Locations", &tool["locations"]),
                ("Content", &tool["content"]),
            ] {
                if !value.is_null() {
                    use std::fmt::Write as _;
                    let _ = write!(description, "\n{field}: {value}");
                }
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
            Ok((question, Reply::Mcp(super::InputKind::Question)))
        }
        _ => Err(UNSUPPORTED),
    }
}

pub(super) fn format_acp_response(source: Source, answer: &Response) -> Value {
    let result = match source.reply {
        Reply::Mcp(_) => answer.as_value(),
        Reply::AcpQuestion(options) => match answer
            .content
            .as_ref()
            .and_then(|v| v.get("choice"))
            .and_then(Value::as_str)
        {
            Some(id) if answer.action == Action::Accept && options.iter().any(|s| s == id) => {
                selected(id)
            }
            _ => json!({"outcome":{"outcome":"cancelled"}}),
        },
        Reply::AcpPermission { allow, reject } => match answer.action {
            Action::Accept => selected(&allow),
            Action::Decline => match reject {
                Some(option_id) => selected(&option_id),
                None => json!({"outcome":{"outcome":"cancelled"}}),
            },
            Action::Cancel => json!({"outcome":{"outcome":"cancelled"}}),
        },
        Reply::CodexCommand
        | Reply::CodexScoped { .. }
        | Reply::CodexFile(_)
        | Reply::CodexQuestions
        | Reply::ClaudeInput(_)
        | Reply::ClaudePermission(_) => {
            unreachable!("ACP never produces non-ACP replies")
        }
    };
    json!({"jsonrpc":"2.0","id":source.id,"result":result})
}

#[test]
fn antigravity_does_not_turn_a_disabled_question_into_an_approval() {
    let mut acp = AcpRelay::antigravity(
        canonic_agent_kit_protocol::ANTIGRAVITY,
        ProtocolStart {
            prompt: String::new(),
            model: None,
            resume: None,
            preceding: None,
            checkout: "/project".into(),
            measure: false,
        },
        false,
    );
    acp.session = Some("s".into());
    let frame = json!({"method":"session/request_permission","params":{"sessionId":"s",
        "toolCall":{"toolCallId":"interaction_1","title":"Choose"},
        "options":[{"optionId":"a","kind":"allow_once","name":"A"}]}});
    assert!(matches!(
        acp.parse_request(&frame, &json!(1), "exec", "url"),
        Err(UNSUPPORTED)
    ));
}

#[test]
fn antigravity_eager_mcp_attaches_meta_only_when_peer_supports_it() {
    let mut setup = crate::acp::Setup::default();
    setup.antigravity_eager_mcp(["hub".into(), "remote".into()]);
    setup.servers = vec![
        json!({"name": "hub", "command": "hub", "args": ["mcp", "serve"], "env": []}),
        json!({"name": "remote", "type": "http", "url": "https://example.com/mcp", "headers": []}),
    ];
    let cwd = std::env::current_dir().unwrap();
    let modern = setup
        .open_for_agent(
            &json!({
                "protocolVersion": 1,
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.7"},
                "agentCapabilities": {"loadSession": true}
            }),
            &cwd,
            None,
        )
        .unwrap();
    assert_eq!(
        modern["params"]["_meta"],
        json!({"antigravity": {"eagerMcpServers": ["hub", "remote"]}})
    );
    assert_eq!(modern["params"]["mcpServers"].as_array().unwrap().len(), 2);

    let older = setup
        .open_for_agent(
            &json!({
                "protocolVersion": 1,
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.25"},
                "agentCapabilities": {"loadSession": true}
            }),
            &cwd,
            None,
        )
        .unwrap();
    assert!(older["params"].get("_meta").is_none());
    // Without advertised HTTP capabilities, fallback keeps only stdio servers.
    assert_eq!(older["params"]["mcpServers"].as_array().unwrap().len(), 1);
    assert_eq!(older["params"]["mcpServers"][0]["name"], "hub");
}

#[test]
fn a_slow_acp_start_says_what_can_hold_it_up_and_keeps_waiting() {
    let mut acp = AcpRelay::antigravity(
        canonic_agent_kit_protocol::ANTIGRAVITY,
        ProtocolStart {
            prompt: String::new(),
            model: None,
            resume: None,
            preceding: None,
            checkout: "/project".into(),
            measure: false,
        },
        false,
    );
    assert_eq!(acp.progress(), "Starting the agent turn");
    acp.started = Instant::now().checked_sub(Duration::from_mins(2)).unwrap();
    assert!(acp.progress().contains("folder trust"));
    acp.phase = Phase::Running;
    assert_eq!(acp.progress(), "Agent turn is running");
}
