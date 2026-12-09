//! One foreground native turn and the pending input on its private protocol pipe.

mod native;
#[cfg(test)]
mod tests;
mod transport;
mod usage;

use crate::features::agents::permission_mode::Selection;
use crate::features::reporting::{Coverage, Measurement, Outcome, Tokens};
use crate::workspaces::{self, Error, Result, client::agent_terminal::Start};
use canonic_mcp_kit::{
    elicitation::{Relay, Request, Requests, Response},
    stdio::Context,
};
use native::{Kind, Source};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use transport::{Connection, Observation};
use usage::Usage;

const INIT_LIMIT: Duration = Duration::from_secs(30);
const HISTORY_LIMIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(50);
const MAX_NATIVE_REQUESTS: usize = 128;
const MAX_TEXT_BYTES: usize = 64 * 1024;

enum Phase {
    Initialize,
    Thread,
    VerifyHead(Instant),
    Starting,
    Running,
    VerifyTail(Instant),
    Complete(Outcome),
}

pub(crate) struct Run {
    io: Connection,
    kind: Kind,
    root: PathBuf,
    workspace: String,
    phase: Phase,
    prompt: String,
    model: Option<String>,
    resume: Option<String>,
    session: Option<String>,
    turn: Option<String>,
    startup: Instant,
    seen: Vec<Value>,
    questions: Relay<Source>,
    text: String,
    measurement: Option<Measurement>,
    report_id: Option<String>,
    usage: Usage,
    preceding: Option<PrecedingTurn>,
    /// The permission mode Hub selected for a Claude Code launch.
    permission_mode: Option<Selection>,
}

struct PrecedingTurn {
    id: String,
    counters: Tokens,
}

pub(crate) struct Resume {
    pub(crate) root: PathBuf,
    pub(crate) workspace: String,
    pub(crate) session: String,
    preceding: Option<PrecedingTurn>,
}

pub(super) fn error(code: &str, message: &str) -> Error {
    Error::new(code, message)
}

fn request_cancelled() -> Error {
    error("request_cancelled", "The starting request ended")
}

impl Run {
    pub(crate) fn observe(&self) -> Observation {
        self.io.observation().clone()
    }

    pub(crate) fn start(
        root: &Path,
        input: &Start,
        prompt: String,
        resume: Option<Resume>,
        measurement: Option<Measurement>,
        context: &Context,
    ) -> Result<Self> {
        let kind = match input.kind.as_str() {
            "codex" => Kind::Codex,
            "claude" => Kind::Claude,
            _ => {
                return Err(error(
                    "agent_capability",
                    "Input relay is available for Codex and Claude Code",
                ));
            }
        };
        let measure = measurement.is_some();
        let report_id = measurement.as_ref().map(|capture| capture.id().to_owned());
        let connection = workspaces::client::agent_terminal::open_protocol(
            root,
            input,
            kind.arguments(input.model.as_deref()),
            &|| context.check().is_err(),
        )
        .and_then(|session| {
            let permission_mode = session.permission_mode;
            Connection::new(session, kind, measure).map(|io| (io, permission_mode))
        });
        let (io, permission_mode) = match connection {
            Ok(connection) => connection,
            Err(mut cause) => {
                if let Some(measurement) = measurement {
                    let status = if cause.code == "request_cancelled" {
                        Outcome::Cancelled
                    } else {
                        Outcome::Failed
                    };
                    let saved =
                        measurement.finish(status, Coverage::Unknown, Tokens::default(), None);
                    attach_report_error(&mut cause, report_id.as_deref(), saved);
                }
                return Err(cause);
            }
        };
        let (resume, preceding) = resume.map_or((None, None), |resume| {
            (Some(resume.session), resume.preceding)
        });
        let usage = if kind == Kind::Codex {
            Usage::codex(resume.is_some())
        } else {
            Usage::default()
        };
        let mut run = Self {
            io,
            kind,
            root: root.to_owned(),
            workspace: input.workspace.clone(),
            phase: Phase::Initialize,
            prompt,
            model: input.model.clone(),
            resume,
            session: None,
            turn: None,
            startup: Instant::now() + INIT_LIMIT,
            seen: Vec::new(),
            questions: Relay::default(),
            text: String::new(),
            measurement,
            report_id,
            usage,
            preceding: if measure { preceding } else { None },
            permission_mode,
        };
        if let Err(cause) = run.io.send(&kind.initialize()) {
            let cause = run.io.execution_error(root, context, cause);
            return Err(run.fail(cause));
        }
        Ok(run)
    }

    pub(crate) fn resumable(&self) -> Option<Resume> {
        if self.kind != Kind::Codex || !matches!(self.phase, Phase::Complete(Outcome::Completed)) {
            return None;
        }
        let (snapshots, _) = self.io.observation().codex_usage(self.turn.as_deref());
        Some(Resume {
            root: self.root.clone(),
            workspace: self.workspace.clone(),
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

    fn bind_session(&mut self, session: &Value) -> Result<()> {
        let id = session.as_str().filter(|id| {
            !id.is_empty()
                && id.len() <= 512
                && !id.starts_with('-')
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        });
        let Some(id) = id.filter(|id| {
            self.resume
                .as_deref()
                .is_none_or(|expected| *id == expected)
        }) else {
            return Err(error(
                "agent_protocol",
                "The agent did not confirm the expected session ID",
            ));
        };
        self.session = Some(self.resume.take().unwrap_or_else(|| id.to_owned()));
        Ok(())
    }

    /// Drain already observable resolutions and replies before publishing or settling input.
    pub(crate) fn advance(&mut self, context: &Context, wait: bool) -> Result<Option<Value>> {
        self.advance_frames(context, wait).map_err(|cause| {
            let cause = self.io.execution_error(&self.root, context, cause);
            self.fail(cause)
        })
    }

    fn advance_frames(&mut self, context: &Context, wait: bool) -> Result<Option<Value>> {
        loop {
            if context.check().is_err() {
                return Err(request_cancelled());
            }
            if let Phase::Complete(outcome) = self.phase {
                let mut result = self.result(outcome);
                if let Err(error) = self.finish_measurement(outcome, true) {
                    result["report_status"] = json!("incomplete");
                    result["report_error"] = json!(error.code);
                }
                return Ok(Some(result));
            }
            match self.phase {
                Phase::VerifyHead(deadline) if Instant::now() >= deadline => {
                    self.preceding = None;
                    self.start_turn()?;
                    continue;
                }
                Phase::VerifyTail(deadline) if Instant::now() >= deadline => {
                    self.phase = Phase::Complete(Outcome::Completed);
                    continue;
                }
                _ => {}
            }
            let pending = self.questions.first().is_some();
            let timeout = if wait && !pending {
                POLL
            } else {
                Duration::ZERO
            };
            let frame = match self.io.receive(timeout) {
                Ok(frame) => frame,
                Err(_) if matches!(self.phase, Phase::VerifyTail(_)) => {
                    // The native turn already ended successfully. A failed
                    // history read leaves its resumed counters unknown.
                    self.phase = Phase::Complete(Outcome::Completed);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if let Some(received) = frame {
                self.frame(&received.frame, received.at)?;
            } else if pending || !wait {
                return Ok(None);
            } else if !matches!(self.phase, Phase::Running) && Instant::now() >= self.startup {
                return Err(error(
                    "agent_capability",
                    "The installed agent did not start its relay protocol. Check login, trust, and agent version in an attended terminal",
                ));
            }
        }
    }

    /// The finished turn's result, before its measurement settles.
    fn result(&self, outcome: Outcome) -> Value {
        let mut result = json!({"execution":self.io.execution(),"workspace_id":self.workspace,
            "outcome":outcome,"text":self.text});
        if let Some(report_id) = &self.report_id {
            result["report_id"] = json!(report_id);
        }
        if let Some(mode) = self.permission_mode {
            mode.extend(&mut result);
        }
        result
    }

    pub(crate) fn settle(&mut self, key: &str, response: &Response) -> Result<()> {
        if let Some(source) = self.questions.settle(key) {
            self.observe_wait(Instant::now());
            if let Err(error) = self.io.send(&source.response(self.kind, response)) {
                return Err(self.fail(error));
            }
        }
        Ok(())
    }

    pub(crate) fn first_question(&self) -> Option<&str> {
        self.questions.first().map(|(key, _, _)| key)
    }

    pub(crate) fn watch_first_question(&self) -> Option<(String, Request, Arc<AtomicBool>)> {
        let (key, source, request) = self.questions.first()?;
        let kind = self.kind;
        let session = self.session.clone()?;
        let turn = self.turn.clone();
        let id = source.id.clone();
        let changed = self
            .io
            .observation()
            .watch_question(move |frame| match kind {
                Kind::Codex => {
                    let params = &frame["params"];
                    params["threadId"] == session
                        && match frame["method"].as_str() {
                            Some("serverRequest/resolved") => params["requestId"] == id,
                            Some("turn/completed") => {
                                params["turn"]["id"].as_str() == turn.as_deref()
                            }
                            _ => false,
                        }
                }
                Kind::Claude => match frame["type"].as_str() {
                    Some("control_cancel_request") => frame["request_id"] == id,
                    Some("result") => true,
                    _ => false,
                },
            });
        Some((key.to_owned(), request.clone(), changed))
    }

    pub(crate) fn questions(&self) -> Option<Requests> {
        self.questions.requests()
    }

    fn frame(&mut self, frame: &Value, at: Instant) -> Result<()> {
        if matches!(self.phase, Phase::VerifyTail(_)) {
            // Once the native turn has ended, only its optional report
            // verification reply may advance the relay.
            if frame.get("method").is_none() {
                self.codex_reply(frame)?;
            }
            return Ok(());
        }
        if let Some(id) = self.kind.request_id(frame) {
            self.offer(frame, id)?;
        } else {
            match self.kind {
                Kind::Codex => self.codex(frame, at)?,
                Kind::Claude => self.claude(frame, at)?,
            }
        }
        self.observe_wait(at);
        Ok(())
    }

    fn observe_wait(&mut self, at: Instant) {
        if let Some(measurement) = &mut self.measurement {
            measurement.wait_at(self.questions.first().is_some(), at);
        }
    }

    fn offer(&mut self, frame: &Value, id: &Value) -> Result<()> {
        if self.seen.contains(id) || self.seen.len() == MAX_NATIVE_REQUESTS {
            return Err(error(
                "agent_protocol",
                "Native request ID repeated or the turn exceeded its request limit",
            ));
        }
        self.seen.push(id.clone());
        let question = self
            .session
            .as_deref()
            .ok_or(native::MISMATCH)
            .and_then(|session| {
                native::request(
                    self.kind,
                    frame,
                    id,
                    session,
                    self.turn.as_deref(),
                    self.io.execution(),
                    &workspaces::model::id().map_err(|_| "Cannot create input identity")?,
                )
            });
        let result = question.and_then(|(source, question)| {
            self.questions
                .offer(source, question)
                .map_err(|_| "Hub relay input capacity is exhausted")
        });
        if let Err(reason) = result {
            self.io.send(&self.kind.error(id, reason))?;
            return Err(error("agent_relay_input", reason));
        }
        Ok(())
    }

    fn codex(&mut self, frame: &Value, at: Instant) -> Result<()> {
        if frame.get("method").is_none() {
            return self.codex_reply(frame);
        }
        let params = &frame["params"];
        if self
            .session
            .as_deref()
            .is_none_or(|thread| params["threadId"] != thread)
        {
            return Ok(());
        }
        if frame["method"] == "serverRequest/resolved" {
            self.questions
                .withdraw(|source| source.id == params["requestId"]);
            return Ok(());
        }
        let turn = if frame["method"] == "turn/completed" {
            &params["turn"]["id"]
        } else {
            &params["turnId"]
        };
        if self.turn.as_deref().is_none_or(|id| turn != id) {
            return Ok(());
        }
        match frame["method"].as_str() {
            Some("item/completed") if params["item"]["type"] == "agentMessage" => {
                self.record_text(&params["item"]["text"]);
            }
            Some("turn/completed") if matches!(self.phase, Phase::Running) => {
                let outcome = match params["turn"]["status"].as_str() {
                    Some("completed") => Outcome::Completed,
                    Some("interrupted") => Outcome::Interrupted,
                    _ => Outcome::Failed,
                };
                self.complete(outcome, at);
                if outcome == Outcome::Completed
                    && self.preceding.is_some()
                    && self.request_history(5, 2).is_ok()
                {
                    self.phase = Phase::VerifyTail(Instant::now() + HISTORY_LIMIT);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn codex_reply(&mut self, frame: &Value) -> Result<()> {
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
                self.io.send(&json!({"method":"initialized"}))?;
                let mut params = json!({});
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
                self.io
                    .send(&json!({"id":2,"method":method,"params":params}))?;
                self.phase = Phase::Thread;
            }
            (Phase::Thread, Some(2)) => {
                self.bind_session(&result["thread"]["id"])?;
                if self.measurement.is_some() {
                    self.usage.model = result["model"].as_str().map(str::to_owned);
                    self.io
                        .observation()
                        .bind_codex(self.session.as_deref().expect("bound thread"));
                }
                if self.preceding.is_some() {
                    self.request_history(4, 1)?;
                    self.phase = Phase::VerifyHead(Instant::now() + HISTORY_LIMIT);
                } else {
                    self.start_turn()?;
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
                self.start_turn()?;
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
                self.phase = Phase::Complete(Outcome::Completed);
            }
            _ => {}
        }
        Ok(())
    }

    fn request_history(&mut self, request: u64, limit: u64) -> Result<()> {
        self.io
            .send(&json!({"id":request,"method":"thread/turns/list","params":{
                "threadId":self.session,"limit":limit,"sortDirection":"desc","itemsView":"notLoaded"
            }}))
    }

    fn start_turn(&mut self) -> Result<()> {
        let prompt = std::mem::take(&mut self.prompt);
        self.io
            .send(&json!({"id":3,"method":"turn/start","params":{
            "threadId":self.session,"input":[{"type":"text","text":prompt,"text_elements":[]}]}}))?;
        self.phase = Phase::Starting;
        Ok(())
    }

    fn claude(&mut self, frame: &Value, at: Instant) -> Result<()> {
        match frame["type"].as_str() {
            Some("control_response")
                if matches!(self.phase, Phase::Initialize)
                    && frame["response"]["request_id"] == "hub-init" =>
            {
                if frame["response"]["subtype"] != "success" {
                    return Err(error(
                        "agent_capability",
                        "Claude Code did not accept the stream-JSON control protocol",
                    ));
                }
                let prompt = std::mem::take(&mut self.prompt);
                self.io.send(
                    &json!({"type":"user","session_id":"default","parent_tool_use_id":null,
                    "message":{"role":"user","content":prompt}}),
                )?;
                self.phase = Phase::Starting;
            }
            Some("system")
                if frame["subtype"] == "init" && matches!(self.phase, Phase::Starting) =>
            {
                self.bind_session(&frame["session_id"])?;
                self.phase = Phase::Running;
            }
            Some("control_cancel_request") => self
                .questions
                .withdraw(|source| source.id == frame["request_id"]),
            Some("result") if self.session.is_some() => {
                if frame["session_id"].as_str() != self.session.as_deref() {
                    return Err(error(
                        "agent_protocol",
                        "Claude Code returned a result for a different session",
                    ));
                }
                if self.measurement.is_some() {
                    self.usage.claude_result(frame);
                }
                self.record_text(&frame["result"]);
                self.complete(
                    if frame["is_error"] == false && frame["subtype"] == "success" {
                        Outcome::Completed
                    } else {
                        Outcome::Failed
                    },
                    at,
                );
            }
            Some("result") if self.session.is_none() && frame["is_error"] == true => {
                return Err(error(
                    "agent_capability",
                    "Claude Code could not start the relay turn; check login and workspace trust in an attended terminal",
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn complete(&mut self, outcome: Outcome, at: Instant) {
        self.phase = Phase::Complete(outcome);
        self.questions.withdraw(|_| true);
        if let Some(measurement) = self.measurement.as_mut() {
            measurement.end_at(at);
        }
    }

    fn record_text(&mut self, text: &Value) {
        if let Some(text) = text.as_str() {
            text[..text.floor_char_boundary(MAX_TEXT_BYTES)].clone_into(&mut self.text);
        }
    }

    fn finish_measurement(&mut self, outcome: Outcome, wait: bool) -> Result<()> {
        let Some(measurement) = self.measurement.take() else {
            return Ok(());
        };
        self.io.shutdown();
        let complete = outcome == Outcome::Completed;
        let (snapshots, rerouted) = self.io.observation().codex_usage(self.turn.as_deref());
        let (tokens, coverage) = match self.kind {
            Kind::Codex => self.usage.codex_result(snapshots, complete),
            Kind::Claude => self.usage.claude_counters(complete),
        };
        let model = if rerouted {
            None
        } else {
            self.usage.model.take()
        };
        if wait {
            measurement.finish(outcome, coverage, tokens, model)
        } else {
            measurement.finish_if_available(outcome, coverage, tokens, model)
        }
    }

    fn fail(&mut self, mut cause: Error) -> Error {
        let status = match cause.code.as_str() {
            "request_cancelled" => Outcome::Cancelled,
            "agent_disconnected" => Outcome::Interrupted,
            _ => Outcome::Failed,
        };
        let saved = self.finish_measurement(status, status == Outcome::Failed);
        attach_report_error(&mut cause, self.report_id.as_deref(), saved);
        cause
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // Cancellation/disconnect can withdraw a parked approval round without
        // advancing the relay again. Its durable intent remains incomplete if
        // this best-effort settlement itself is interrupted.
        let outcome = match self.phase {
            Phase::VerifyTail(_) => Outcome::Completed,
            Phase::Complete(outcome) => outcome,
            _ => Outcome::Interrupted,
        };
        let _ = self.finish_measurement(outcome, false);
    }
}

fn completed_turn(turn: &Value, id: &str) -> bool {
    turn["id"] == id && turn["status"] == "completed"
}

fn attach_report_error(cause: &mut Error, report_id: Option<&str>, saved: Result<()>) {
    if let Some(report_id) = report_id {
        cause.context.insert("report_id".into(), json!(report_id));
        if let Err(error) = saved {
            cause
                .context
                .insert("report_status".into(), json!("incomplete"));
            cause
                .context
                .insert("report_error".into(), json!(error.code));
        }
    }
}
