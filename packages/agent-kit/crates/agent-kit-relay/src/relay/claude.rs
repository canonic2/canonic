//! Claude Code stream-JSON control protocol adapter for foreground native relays.

use super::Result;
use super::{
    Resume,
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

mod input;
pub(super) use input::Interaction;
pub use input::{ClaudeInputs, ClaudePlans, ClaudeQuestions};

enum Phase {
    Initialize,
    Starting,
    Running,
    Complete,
}

pub(super) struct ClaudeRelay {
    inputs: ClaudeInputs,
    phase: Phase,
    prompt: String,
    session: Option<String>,
    measure: bool,
    usage: Usage,
}

impl ClaudeRelay {
    pub(super) fn launch_arguments(model: Option<&str>) -> Vec<String> {
        let mut args: Vec<String> = [
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--permission-prompt-tool",
            "stdio",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if let Some(model) = model {
            args.extend(["--model".into(), model.into()]);
        }
        args
    }

    pub(super) fn new(start: ProtocolStart, inputs: ClaudeInputs) -> Self {
        Self {
            inputs,
            phase: Phase::Initialize,
            prompt: start.prompt,
            session: None,
            measure: start.measure,
            usage: Usage::default(),
        }
    }
}

impl RelayProtocol for ClaudeRelay {
    fn initialize(&mut self, _client: &super::Client) -> Value {
        json!({"type":"control_request","request_id":"initialize",
            "request":{"subtype":"initialize"}})
    }

    fn request_id<'a>(&self, frame: &'a Value) -> Option<&'a Value> {
        if matches!(self.phase, Phase::Complete) {
            return None;
        }
        if frame["type"] == "control_request" {
            frame.get("request_id").filter(|id| id.is_string())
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
        let (question, reply) =
            parse_claude_request(frame, session, execution, url_id, self.inputs)?;
        Ok((
            Source {
                id: id.clone(),
                reply,
            },
            question,
        ))
    }

    fn format_response(&self, source: Source, response: &Response) -> Value {
        format_claude_response(source, response)
    }

    fn format_error(&self, id: &Value, reason: &str) -> Value {
        json!({"type":"control_response","response":{
            "request_id":id,"subtype":"error","error":reason}})
    }

    fn handle_frame(
        &mut self,
        frame: &Value,
        at: Instant,
        ctx: &mut Context<'_>,
    ) -> Result<Option<Outcome>> {
        match frame["type"].as_str() {
            Some("control_response")
                if matches!(self.phase, Phase::Initialize)
                    && frame["response"]["request_id"] == "initialize" =>
            {
                if frame["response"]["subtype"] != "success" {
                    return Err(error(
                        "agent_capability",
                        "Claude Code did not accept the stream-JSON control protocol",
                    ));
                }
                let prompt = std::mem::take(&mut self.prompt);
                ctx.send(
                    &json!({"type":"user","session_id":"default","parent_tool_use_id":null,
                    "message":{"role":"user","content":prompt}}),
                )?;
                self.phase = Phase::Starting;
            }
            Some("system")
                if frame["subtype"] == "init" && matches!(self.phase, Phase::Starting) =>
            {
                let mut expected = None;
                self.session = Some(bind_session(&mut expected, &frame["session_id"])?);
                self.phase = Phase::Running;
            }
            Some("control_cancel_request")
                if frame
                    .get("session_id")
                    .is_none_or(|id| self.session.as_deref().is_some_and(|bound| id == bound)) =>
            {
                ctx.withdraw(&frame["request_id"]);
            }
            Some("result") if self.session.is_some() => {
                if frame["session_id"].as_str() != self.session.as_deref() {
                    return Err(error(
                        "agent_protocol",
                        "Claude Code returned a result for a different session",
                    ));
                }
                if self.measure {
                    self.usage.claude_result(frame);
                }
                ctx.set_text(&frame["result"]);
                let outcome = if frame["is_error"] == false && frame["subtype"] == "success" {
                    Outcome::Completed
                } else {
                    Outcome::Failed
                };
                ctx.mark_ended(at);
                self.phase = Phase::Complete;
                return Ok(Some(outcome));
            }
            Some("result") if self.session.is_none() && frame["is_error"] == true => {
                return Err(error(
                    "agent_capability",
                    "Claude Code could not start the relay turn; check login and workspace trust in an attended terminal",
                ));
            }
            _ => {}
        }
        Ok(None)
    }

    fn progress(&self) -> &'static str {
        match self.phase {
            Phase::Initialize | Phase::Starting => "Starting the agent turn",
            Phase::Running => "Agent turn is running",
            Phase::Complete => "Finalizing the agent result",
        }
    }

    fn resumable(&self, _obs: &Observation) -> Option<Resume> {
        None
    }

    fn finish_usage(
        &mut self,
        outcome: Outcome,
        obs: &Observation,
    ) -> (Tokens, Coverage, Option<String>) {
        self.usage
            .claude_counters(outcome == Outcome::Completed, || obs.claude_usage())
    }
}

pub(super) fn relevant(frame: &Value) -> bool {
    if frame["type"] == "control_request" && frame.get("request_id").is_some_and(Value::is_string) {
        return true;
    }
    match frame["type"].as_str() {
        Some("control_response" | "control_cancel_request" | "result") => true,
        Some("system") => frame["subtype"] == "init",
        _ => false,
    }
}

pub(super) fn parse_claude_request(
    frame: &Value,
    session: &str,
    execution: &str,
    url_id: &str,
    inputs: ClaudeInputs,
) -> std::result::Result<(Request, Reply), &'static str> {
    let request = &frame["request"];
    if [frame.get("session_id"), request.get("session_id")]
        .into_iter()
        .flatten()
        .any(|id| id != session)
    {
        return Err(MISMATCH);
    }
    match request["subtype"].as_str() {
        Some("elicitation") => {
            let server = request["mcp_server_name"].as_str().ok_or(INVALID)?;
            let mut params = json!({"message":request["message"]});
            for (native, standard) in [
                ("mode", "mode"),
                ("url", "url"),
                ("requested_schema", "requestedSchema"),
            ] {
                if let Some(value) = request.get(native) {
                    params[standard] = value.clone();
                }
            }
            Ok((
                mcp_request(execution, "Claude Code", server, &params, url_id, None)?,
                Reply::Mcp(super::InputKind::Question),
            ))
        }
        Some("can_use_tool") => {
            let name = request["tool_name"].as_str().ok_or(INVALID)?;
            if matches!(name, "AskUserQuestion" | "ExitPlanMode") {
                return input::offer(request, execution, inputs);
            }
            let input = &request["input"];
            if !input.is_object() {
                return Err(INVALID);
            }
            let reason = request["decision_reason"].as_str().unwrap_or_default();
            let description = format!("Allow {} once?\n{reason}\n{input}", json!(name));
            confirmation(
                execution,
                "Claude Code approval",
                &description,
                Reply::ClaudePermission(input.clone()),
            )
        }
        _ => Err(UNSUPPORTED),
    }
}

fn denial(action: Action) -> Value {
    json!({"behavior":"deny","interrupt":action == Action::Cancel,
        "message":if action == Action::Cancel {"Operator cancelled"} else {"Operator declined"}})
}

pub(super) fn format_claude_response(source: Source, answer: &Response) -> Value {
    let result = match source.reply {
        Reply::Mcp(_) => answer.as_value(),
        Reply::ClaudeInput(input) => input.respond(answer),
        Reply::ClaudePermission(input) => match answer.action {
            Action::Accept => json!({"behavior":"allow","updatedInput":input}),
            Action::Decline | Action::Cancel => denial(answer.action),
        },
        Reply::CodexCommand
        | Reply::CodexScoped { .. }
        | Reply::CodexFile(_)
        | Reply::CodexQuestions
        | Reply::AcpQuestion(_)
        | Reply::AcpPermission { .. } => {
            unreachable!("Claude never produces non-Claude replies")
        }
    };
    json!({"type":"control_response","response":{
        "request_id":source.id,"subtype":"success","response":result}})
}
