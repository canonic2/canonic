//! Foreground execution lifetime, reporting, cancellation and relay I/O.
#[cfg(test)]
mod tests;
mod transport;
use crate::features::agents::permission_mode::Selection;
use crate::features::reporting::{Coverage, Measurement, Outcome, Tokens};
use crate::features::tracing::{Capture, Launch, Tags};
use crate::workspaces::{self, Error, Result, client::agent_terminal::Start};
use canonic_agent_kit::{
    relay::{self, Client, PrecedingTurn, ProtocolStart, Turn},
    terminal::Provider,
};

use canonic_mcp_kit::elicitation::{Requests, Response};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use transport::Connection;

fn protocol_error(cause: relay::Error) -> Error {
    Error::new(&cause.code, cause.message)
}
const CLIENT: Client<'static> = Client {
    name: "canonic-hub",
    version: env!("CARGO_PKG_VERSION"),
};

pub(crate) struct Run {
    io: Connection,
    turn: Turn,
    root: PathBuf,
    workspace: String,
    completed: Option<Outcome>,
    measurement: Option<Measurement>,
    report_id: Option<String>,
    report_has_baseline: bool,
    trace: Option<Capture>,
    trace_session: Option<String>,
    trace_fields: serde_json::Map<String, Value>,
    /// The permission mode Hub selected for a launch whose adapter supports one.
    permission_mode: Option<Selection>,
}

pub(crate) struct Resume {
    pub(crate) root: PathBuf,
    pub(crate) workspace: String,
    pub(crate) kind: String,
    pub(crate) session: String,
    pub(super) preceding: Option<PrecedingTurn>,
    pub(crate) trace_session: Option<String>,
    pub(super) report_measured: bool,
}

pub(super) fn error(code: &str, message: &str) -> Error {
    Error::new(code, message)
}

fn request_cancelled() -> Error {
    error("request_cancelled", "The agent Task stopped")
}

/// The agent ended because someone stopped its execution.
pub(crate) fn agent_stopped(execution: &str, reason: &str) -> Error {
    let detail = super::read::end_reason(Some(reason)).unwrap_or("It was stopped.");
    let mut cause = error(
        "agent_stopped",
        &format!("The agent did not finish its turn. {detail}"),
    );
    cause.context.insert("execution".into(), json!(execution));
    cause.context.insert("reason".into(), json!(reason));
    cause
}

#[derive(Clone, Copy)]
pub(crate) enum Stop {
    Cancelled,
    /// The MCP connection that started the turn closed.
    Interrupted,
    /// The turn's Task could not be saved.
    Unsaved,
}

pub(crate) type StopCheck = Arc<dyn Fn() -> Option<Stop> + Send + Sync>;

impl Stop {
    fn error(self) -> Error {
        match self {
            Self::Cancelled => request_cancelled(),
            Self::Interrupted => error(
                "agent_relay_interrupted",
                "The originating MCP connection closed",
            ),
            Self::Unsaved => error("agent_task_unsaved", "Hub could not save the agent Task"),
        }
    }
}

fn begin_trace(
    root: &Path,
    input: &Start,
    resume: Option<&Resume>,
    tags: Tags,
    trace_fields: &mut serde_json::Map<String, Value>,
) -> Option<Capture> {
    let trace = Capture::begin(
        root,
        Launch {
            workspace: &input.workspace,
            execution: input.request_id.as_deref().expect("relay execution ID"),
            agent: &input.kind,
            requested_model: input.model.as_deref(),
            tags,
            parent: None,
            relay: true,
            resumed_session: resume.and_then(|resume| resume.trace_session.as_deref()),
        },
    );
    let trace = match trace {
        Ok(trace) => trace,
        Err(error) => {
            trace_error(trace_fields, &error, "unavailable");
            None
        }
    };
    if let Some(trace) = &trace {
        trace.identify(trace_fields);
    }
    trace
}

impl Run {
    pub(crate) fn start(
        root: &Path,
        input: &Start,
        prompt: String,
        resume: Option<Resume>,
        measurement: Option<Measurement>,
        tags: Tags,
        stop: &StopCheck,
    ) -> Result<Self> {
        let provider = Provider::from_id(&input.kind).ok_or_else(|| {
            error(
                "agent_capability",
                "Input relay is not available for this agent kind",
            )
        })?;
        let mut trace_fields = serde_json::Map::new();
        let trace = begin_trace(root, input, resume.as_ref(), tags, &mut trace_fields);
        let trace_session = trace.as_ref().map(|trace| trace.session_id().to_owned());
        let measure = measurement.is_some() || trace.is_some();
        let report_id = measurement.as_ref().map(|capture| capture.id().to_owned());
        let report_has_baseline = provider != Provider::Codex
            || resume.as_ref().is_none_or(|resume| resume.report_measured);
        let connection = workspaces::client::agent_terminal::open_protocol(
            root,
            input,
            relay::launch_arguments(provider, input.model.as_deref()),
            &|| stop().is_some(),
        )
        .and_then(|session| {
            let permission_mode = session.permission_mode.clone();
            let checkout = session.checkout.clone();
            let (resume, preceding) = resume.map_or((None, None), |resume| {
                (Some(resume.session), resume.preceding)
            });
            let (turn, reader, init) = Turn::start(
                provider,
                &CLIENT,
                session.execution.clone(),
                ProtocolStart {
                    prompt,
                    model: input.model.clone(),
                    resume,
                    preceding,
                    checkout,
                    measure,
                },
            );
            Connection::new(root, session, reader, Arc::clone(stop))
                .map(|io| (io, permission_mode, turn, init))
        });
        let (io, permission_mode, turn, init) = match connection {
            Ok(connection) => connection,
            Err(mut cause) => {
                if cause.code == "request_cancelled"
                    && let Some(stop) = stop()
                {
                    cause = stop.error();
                }
                if let Some(measurement) = measurement {
                    let status = error_outcome(&cause);
                    let saved =
                        measurement.finish(status, Coverage::Unknown, Tokens::default(), None);
                    attach_report_error(&mut cause, report_id.as_deref(), saved);
                }
                if let Some(trace) = trace
                    && let Err(error) = trace.settle(error_outcome(&cause))
                {
                    trace_error(&mut trace_fields, &error, "incomplete");
                }
                cause.context.extend(trace_fields);
                return Err(cause);
            }
        };
        let mut run = Self {
            io,
            turn,
            root: root.to_owned(),
            workspace: input.workspace.clone(),
            completed: None,
            measurement,
            report_id,
            report_has_baseline,
            trace,
            trace_session,
            trace_fields,
            permission_mode,
        };
        if let Err(cause) = run.io.send(&init) {
            return Err(run.fail(cause));
        }
        Ok(run)
    }

    pub(crate) fn resumable(&self) -> Option<Resume> {
        if self.completed != Some(Outcome::Completed) {
            return None;
        }
        self.turn.resumable().map(|resume| Resume {
            root: self.root.clone(),
            workspace: self.workspace.clone(),
            kind: resume.kind,
            session: resume.session,
            preceding: resume.preceding,
            trace_session: self.trace_session.clone(),
            report_measured: self.report_id.is_some(),
        })
    }

    /// Drain already observable resolutions and replies before publishing or settling input.
    pub(crate) fn advance(&mut self, wait: Duration) -> Result<Option<Value>> {
        self.advance_frames(wait).map_err(|cause| self.fail(cause))
    }

    fn advance_frames(&mut self, mut wait: Duration) -> Result<Option<Value>> {
        loop {
            if let Some(outcome) = self.completed {
                let (outcome, reason) = self.io.settle(&self.root, outcome);
                self.completed = Some(outcome);
                let mut result = self.result(outcome);
                if let Some(reason) = reason {
                    result["reason_detail"] = json!(super::read::end_reason(Some(&reason)));
                    result["reason"] = json!(reason);
                }
                if let Err(error) = self.finish_measurement(outcome, true) {
                    result["report_status"] = json!("incomplete");
                    result["report_error"] = json!(error.code);
                }
                result
                    .as_object_mut()
                    .expect("agent result object")
                    .extend(self.trace_fields.clone());
                return Ok(Some(result));
            }
            if let Some(stop) = self.io.stop() {
                if let Some(outcome) = self.turn.finish_on_stop() {
                    self.completed = Some(outcome);
                    continue;
                }
                return Err(stop.error());
            }
            if let Some(outcome) = self.step(None, Instant::now())? {
                self.completed = Some(outcome);
                continue;
            }
            let frame = match self.io.receive(std::mem::take(&mut wait)) {
                Ok(frame) => frame,
                Err(err) => {
                    if let Some(outcome) = self.turn.on_disconnect() {
                        self.completed = Some(outcome);
                        continue;
                    }
                    // A stopped agent usually exits without a final message.
                    if self.io.stop_reason(&self.root).is_some() {
                        self.completed = Some(Outcome::Cancelled);
                        continue;
                    }
                    return Err(err);
                }
            };
            // Startup has no deadline: it ends when the agent answers, exits,
            // breaks the protocol, or the turn is cancelled or loses its owner.
            let Some(received) = frame else {
                return Ok(None);
            };
            self.frame(&received.frame, received.at)?;
        }
    }

    /// The finished turn's result, before its measurement settles.
    fn result(&self, outcome: Outcome) -> Value {
        let mut result = json!({"execution":self.io.execution(),"workspace_id":self.workspace,
            "outcome":outcome,"text":self.turn.text()});
        if let Some(report_id) = &self.report_id {
            result["report_id"] = json!(report_id);
        }
        if let Some(mode) = &self.permission_mode {
            mode.extend(&mut result);
        }
        result
            .as_object_mut()
            .expect("agent result object")
            .extend(self.declines());
        result
    }

    /// The requests Hub declined during the turn, when there were any.
    fn declines(&self) -> serde_json::Map<String, Value> {
        let mut fields = serde_json::Map::new();
        if self.turn.declined_total() > 0 {
            fields.insert(
                "declined_requests".into(),
                json!(self.turn.declined_requests()),
            );
            fields.insert(
                "declined_requests_total".into(),
                json!(self.turn.declined_total()),
            );
        }
        fields
    }

    pub(crate) fn settle(&mut self, key: &str, response: &Response) -> Result<()> {
        if let Some(reply) = self.turn.settle(key, response) {
            self.observe_wait(Instant::now());
            if let Err(error) = self.io.send(&reply) {
                return Err(self.fail(error));
            }
        }
        Ok(())
    }

    pub(crate) fn progress(&self) -> &'static str {
        if self.completed.is_some() {
            "Finalizing the agent result"
        } else {
            self.turn.progress()
        }
    }

    pub(crate) fn questions(&self) -> Option<Requests> {
        self.turn.questions()
    }

    pub(crate) fn reject_input(&mut self, message: &str) -> Error {
        let mut cause = error("agent_relay_unavailable", message);
        cause
            .context
            .insert("execution".into(), json!(self.io.execution()));
        self.fail(cause)
    }

    fn step(&mut self, frame: Option<&Value>, at: Instant) -> Result<Option<Outcome>> {
        let outcome = self
            .turn
            .advance(frame, at, |value| {
                self.io.send(value).map_err(|err| relay::Error {
                    code: err.code,
                    message: err.message,
                })
            })
            .map_err(protocol_error)?;
        if let Some(measurement) = &mut self.measurement
            && let Some(end) = self.turn.ended_at()
        {
            measurement.end_at(end);
        }
        Ok(outcome)
    }
    fn frame(&mut self, frame: &Value, at: Instant) -> Result<()> {
        self.completed = self.step(Some(frame), at)?;
        self.observe_wait(at);
        Ok(())
    }
    fn observe_wait(&mut self, at: Instant) {
        if let Some(measurement) = &mut self.measurement {
            measurement.wait_at(self.turn.first_question().is_some(), at);
        }
    }
    fn finish_measurement(&mut self, outcome: Outcome, wait: bool) -> Result<()> {
        let measurement = self.measurement.take();
        let trace = self.trace.take();
        if measurement.is_none() && trace.is_none() {
            return Ok(());
        }
        self.io.shutdown();
        let (tokens, coverage, model) = self.turn.finish_usage(outcome);
        if let Some(trace) = trace
            && let Err(error) = trace.finish(outcome, coverage, tokens, model.as_deref())
        {
            trace_error(&mut self.trace_fields, &error, "incomplete");
        }
        let Some(measurement) = measurement else {
            return Ok(());
        };
        let (tokens, coverage) = if self.report_has_baseline {
            (tokens, coverage)
        } else {
            (Tokens::default(), Coverage::Unknown)
        };
        if wait {
            measurement.finish(outcome, coverage, tokens, model)
        } else {
            measurement.finish_if_available(outcome, coverage, tokens, model)
        }
    }

    /// Ends the turn for `cause`, or for what the execution shows behind it.
    fn fail(&mut self, cause: Error) -> Error {
        let mut cause = self.io.execution_error(&self.root, cause);
        let status = error_outcome(&cause);
        // Settling the measurement closes the owner channel, which the manager
        // records as a lost client. Name the real reason first.
        match cause.code.as_str() {
            // The execution already has its reason, or the client did leave.
            "agent_execution_failed" | "agent_stopped" | "agent_relay_interrupted" => {}
            "request_cancelled" => self.io.end(&self.root, "interrupt"),
            _ => self.io.end(&self.root, "relay_failed"),
        }
        cause.context.extend(self.declines());
        let saved = self.finish_measurement(status, status == Outcome::Failed);
        attach_report_error(&mut cause, self.report_id.as_deref(), saved);
        cause.context.extend(self.trace_fields.clone());
        cause
    }
}

fn error_outcome(cause: &Error) -> Outcome {
    match cause.code.as_str() {
        "request_cancelled" | "agent_stopped" => Outcome::Cancelled,
        "agent_disconnected" | "agent_relay_interrupted" | "agent_task_unsaved" => {
            Outcome::Interrupted
        }
        _ => Outcome::Failed,
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // Cancellation/disconnect can withdraw a parked approval round without
        // advancing the relay again. Its durable intent remains incomplete if
        // this best-effort settlement itself is interrupted.
        let outcome = self
            .completed
            .or_else(|| self.turn.on_disconnect())
            .unwrap_or(Outcome::Interrupted);
        let _ = self.finish_measurement(outcome, false);
    }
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

fn trace_error(fields: &mut serde_json::Map<String, Value>, error: &Error, status: &str) {
    fields.insert("trace_status".into(), json!(status));
    fields.insert("trace_error".into(), json!(error.code));
}
