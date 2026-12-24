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
use crate::usage::{Coverage, Outcome, Tokens};
use canonic_mcp_kit::elicitation::{Action, Request, Response};
use serde_json::{Value, json};
use std::time::Instant;

enum Phase {
    Initialize,
    Thread,
    VerifyHead(Instant),
    Starting,
    Running,
    VerifyTail(Instant),
    Complete,
}

pub(super) struct CodexRelay {
    phase: Phase,
    prompt: String,
    base_instructions: Option<String>,
    model: Option<String>,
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

    pub(super) fn new(start: ProtocolStart, base_instructions: Option<String>) -> Self {
        let usage = Usage::codex(start.resume.is_some());
        Self {
            phase: Phase::Initialize,
            prompt: start.prompt,
            base_instructions,
            model: start.model,
            resume: start.resume,
            session: None,
            turn: None,
            measure: start.measure,
            usage,
            preceding: if start.measure { start.preceding } else { None },
        }
    }

    fn request_history(&self, ctx: &mut Context<'_>, request: u64, limit: u64) -> Result<()> {
        ctx.send(&json!({"id":request,"method":"thread/turns/list","params":{
            "threadId":self.session,"limit":limit,"sortDirection":"desc","itemsView":"notLoaded"
        }}))
    }

    fn start_turn(&mut self, ctx: &mut Context<'_>) -> Result<()> {
        let prompt = std::mem::take(&mut self.prompt);
        ctx.send(&json!({"id":3,"method":"turn/start","params":{
            "threadId":self.session,"input":[{"type":"text","text":prompt,"text_elements":[]}]
        }}))?;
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
                ctx.send(&json!({"method":"initialized"}))?;
                let mut params = json!({});
                if let Some(instructions) = self.base_instructions.take() {
                    params["baseInstructions"] = Value::String(instructions);
                }
                if let Some(model) = self.model.take() {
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
    fn initialize(&mut self, client: &super::Client) -> Value {
        json!({"id":1,"method":"initialize","params":{
            "clientInfo":{"name":client.name,"version":client.version}
        }})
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
        &self,
        frame: &Value,
        id: &Value,
        execution: &str,
        url_id: &str,
    ) -> std::result::Result<(Source, Request), &'static str> {
        let session = self.session.as_deref().ok_or(MISMATCH)?;
        let (question, reply) =
            parse_codex_request(frame, session, self.turn.as_deref(), execution, url_id)?;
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
            Some("item/completed") if params["item"]["type"] == "agentMessage" => {
                ctx.set_text(&params["item"]["text"]);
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

pub(super) fn relevant(frame: &Value) -> bool {
    if frame["method"].is_string()
        && frame
            .get("id")
            .is_some_and(|id| id.is_string() || id.as_i64().is_some())
    {
        return true;
    }
    match frame["method"].as_str() {
        None | Some("serverRequest/resolved" | "turn/completed") => true,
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
        Reply::CodexCommand => json!({"decision":match answer.action {
            Action::Accept => "accept",
            Action::Decline => "decline",
            Action::Cancel => "cancel",
        }}),
        Reply::ClaudePermission(_) | Reply::AcpPermission { .. } => {
            unreachable!("Codex never produces non-Codex replies")
        }
    };
    json!({"id":source.id,"result":result})
}

fn completed_turn(turn: &Value, id: &str) -> bool {
    turn["id"] == id && turn["status"] == "completed"
}
