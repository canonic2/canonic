//! One foreground native turn and the pending input on its private protocol pipe.

mod native;
#[cfg(test)]
mod tests;
mod transport;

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

const INIT_LIMIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);
const MAX_NATIVE_REQUESTS: usize = 128;
const MAX_TEXT_BYTES: usize = 64 * 1024;

enum Phase {
    Initialize,
    Thread,
    Starting,
    Running,
    Complete(&'static str),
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
}

pub(crate) struct Resume {
    pub(crate) root: PathBuf,
    pub(crate) workspace: String,
    pub(crate) session: String,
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
        resume: Option<String>,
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
        let session = workspaces::client::agent_terminal::open_protocol(
            root,
            input,
            kind.arguments(input.model.as_deref()),
            &|| context.check().is_err(),
        )?;
        let mut run = Self {
            io: Connection::new(session, kind)?,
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
        };
        run.io
            .send(&kind.initialize())
            .map_err(|cause| run.io.execution_error(root, context, cause))?;
        Ok(run)
    }

    pub(crate) fn resumable(&self) -> Option<Resume> {
        if self.kind != Kind::Codex || !matches!(self.phase, Phase::Complete("completed")) {
            return None;
        }
        Some(Resume {
            root: self.root.clone(),
            workspace: self.workspace.clone(),
            session: self.session.clone()?,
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
        self.advance_frames(context, wait)
            .map_err(|cause| self.io.execution_error(&self.root, context, cause))
    }

    fn advance_frames(&mut self, context: &Context, wait: bool) -> Result<Option<Value>> {
        loop {
            if context.check().is_err() {
                return Err(request_cancelled());
            }
            if let Phase::Complete(outcome) = self.phase {
                return Ok(Some(
                    json!({"execution":self.io.execution(),"workspace_id":self.workspace,
                    "outcome":outcome,"text":self.text}),
                ));
            }
            let pending = self.questions.first().is_some();
            let timeout = if wait && !pending {
                POLL
            } else {
                Duration::ZERO
            };
            if let Some(frame) = self.io.receive(timeout)? {
                self.frame(&frame)?;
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

    pub(crate) fn settle(&mut self, key: &str, response: &Response) -> Result<()> {
        if let Some(source) = self.questions.settle(key) {
            self.io.send(&source.response(self.kind, response))?;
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

    fn frame(&mut self, frame: &Value) -> Result<()> {
        if let Some(id) = self.kind.request_id(frame) {
            return self.offer(frame, id);
        }
        match self.kind {
            Kind::Codex => self.codex(frame),
            Kind::Claude => self.claude(frame),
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

    fn codex(&mut self, frame: &Value) -> Result<()> {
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
            Some("turn/completed") => {
                self.complete(match params["turn"]["status"].as_str() {
                    Some("completed") => "completed",
                    Some("interrupted") => "interrupted",
                    _ => "failed",
                });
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
                let prompt = std::mem::take(&mut self.prompt);
                self.io.send(&json!({"id":3,"method":"turn/start","params":{
                    "threadId":self.session,"input":[{"type":"text","text":prompt,"text_elements":[]}]}}))?;
                self.phase = Phase::Starting;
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
            _ => {}
        }
        Ok(())
    }

    fn claude(&mut self, frame: &Value) -> Result<()> {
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
                self.record_text(&frame["result"]);
                self.complete(
                    if frame["is_error"] == false && frame["subtype"] == "success" {
                        "completed"
                    } else {
                        "failed"
                    },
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

    fn complete(&mut self, outcome: &'static str) {
        self.phase = Phase::Complete(outcome);
        self.questions.withdraw(|_| true);
    }

    fn record_text(&mut self, text: &Value) {
        if let Some(text) = text.as_str() {
            text[..text.floor_char_boundary(MAX_TEXT_BYTES)].clone_into(&mut self.text);
        }
    }
}
