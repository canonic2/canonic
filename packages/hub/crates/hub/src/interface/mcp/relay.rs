//! The starting MCP connection owns the run and every modern continuation token.

use super::{catalog::AGENT_RUN, envelopes, input};
use crate::{
    features::agents::relay::{Resume, Run},
    features::reporting::{Agent, Evidence, Measurement},
    workspaces::{self, Error, client::agent_terminal::Start},
};
use canonic_mcp_kit::{
    RequestContext, RpcError,
    elicitation::{Answer, Requests},
    stdio::{Context, Elicit, Outcome},
};
use serde_json::Value;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex, atomic::Ordering},
};

const STATE_PREFIX: &str = "agent-relay:";
const RESUME_PREFIX: &str = "agent-relay-resume:";

struct Pending {
    call: input::Call,
    run: Running,
    requests: Requests,
}

struct Running {
    child: Run,
    notice: Option<ReportNotice>,
}

struct ReportNotice {
    status: &'static str,
    code: String,
    id: Option<String>,
}

impl ReportNotice {
    fn fields(&self) -> impl Iterator<Item = (String, Value)> {
        [
            ("report_status", Some(Value::from(self.status))),
            ("report_error", Some(Value::from(self.code.clone()))),
            ("report_id", self.id.clone().map(Value::from)),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key.into(), value)))
    }
}

#[derive(Default)]
pub(super) struct Runs {
    pending: input::Store<Pending>,
    resumes: Arc<Resumes>,
}

#[derive(Default)]
struct Resumes(Mutex<ResumeEntries>);

#[derive(Default)]
struct ResumeEntries {
    closed: bool,
    entries: VecDeque<(String, Option<Resume>)>,
}

impl Resumes {
    fn offer(&self, resume: Resume) -> Option<String> {
        let token = input::state(RESUME_PREFIX).ok()?;
        let mut saved = self.0.lock().ok()?;
        if saved.closed {
            return None;
        }
        if saved.entries.len() == input::CAPACITY {
            saved.entries.pop_front();
        }
        saved.entries.push_back((token.clone(), Some(resume)));
        Some(token)
    }

    fn prepare<T>(
        &self,
        token: &str,
        root: &Path,
        workspace: &str,
        prepare: impl FnOnce() -> workspaces::Result<T>,
    ) -> workspaces::Result<(Resume, T)> {
        let reserve = || {
            let mut saved = self.0.lock().ok()?;
            let (_, slot) = saved.entries.iter_mut().find(|(key, resume)| {
                key == token
                    && resume
                        .as_ref()
                        .is_some_and(|resume| resume.root == root && resume.workspace == workspace)
            })?;
            slot.take()
        };
        let resume = reserve().ok_or_else(|| {
            Error::new(
                "agent_relay_resume",
                "The relay continuation is unknown, used or belongs to another connection or workspace",
            )
        })?;
        // Reserve without holding the connection lock while accessing report
        // storage. A refused admission restores the token if its slot is still retained.
        let prepared = prepare();
        let mut saved = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = saved.entries.iter().position(|(key, _)| key == token) {
            if let Err(error) = prepared {
                saved.entries[index].1 = Some(resume);
                return Err(error);
            }
            saved.entries.remove(index);
        }
        prepared.map(|value| (resume, value))
    }

    fn disconnect(&self) {
        let mut saved = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        saved.closed = true;
        saved.entries.clear();
    }
}

impl Runs {
    pub(super) fn disconnect(&self) {
        self.pending.disconnect();
        self.resumes.disconnect();
    }

    pub(super) fn call(&self, root: &Path, arguments: &Value, context: &Context) -> Outcome {
        if let Some(protocol) = context.request_context()
            && let Some(state) = protocol.request_state.as_deref()
        {
            return self.retry(protocol, state, arguments, context);
        }
        let launch = || -> workspaces::Result<Running> {
            let prompt = arguments["prompt"].as_str().expect("validated prompt");
            if prompt.trim().is_empty() || prompt.len() > 128 * 1024 {
                return Err(Error::new(
                    "invalid_arguments",
                    "The relay prompt must contain text and hold at most 128 KiB",
                ));
            }
            let workspace = workspaces::select_id(root, arguments["workspace"].as_str())?;
            let kind = arguments["kind"].as_str().expect("validated kind");
            let agent = match kind {
                "codex" => Agent::Codex,
                "claude" => Agent::Claude,
                _ => unreachable!("validated kind"),
            };
            let evidence = Evidence::from_input(arguments)?;
            let execution = workspaces::model::id()?;
            let measure = arguments["measure"].as_bool();
            let prepare =
                || match Measurement::begin(root, &workspace, &execution, agent, measure, evidence)
                {
                    Ok(measurement) => Ok((measurement, None)),
                    Err(error) if measure.is_none() || error.code == "report_capacity" => {
                        let status = if error.code == "report_capacity" {
                            "incomplete"
                        } else {
                            "unavailable"
                        };
                        let notice = ReportNotice {
                            status,
                            code: error.code,
                            id: error
                                .context
                                .get("report_id")
                                .and_then(Value::as_str)
                                .filter(|id| workspaces::model::valid_id(id))
                                .map(str::to_owned),
                        };
                        Ok((None, Some(notice)))
                    }
                    Err(error) => Err(error),
                };
            let (resume, (measurement, notice)) = if let Some(token) = arguments["resume"].as_str()
            {
                if kind != "codex" {
                    return Err(Error::new(
                        "agent_relay_resume",
                        "Relay follow-up is available for Codex",
                    ));
                }
                let (resume, prepared) = self.resumes.prepare(token, root, &workspace, prepare)?;
                (Some(resume), prepared)
            } else {
                (None, prepare()?)
            };
            let start = Start {
                workspace,
                kind: kind.to_owned(),
                model: arguments["model"].as_str().map(str::to_owned),
                prompt: None,
                request_id: Some(execution),
                config: None,
            };
            let child = Run::start(
                root,
                &start,
                prompt.to_owned(),
                resume,
                measurement,
                context,
            )
            .map_err(|mut error| {
                if let Some(notice) = &notice {
                    error.context.extend(notice.fields());
                }
                error
            })?;
            Ok(Running { child, notice })
        };
        match launch() {
            Ok(run) => self.advance(run, arguments, context),
            Err(error) => failure(&error),
        }
    }

    fn retry(
        &self,
        protocol: &RequestContext,
        state: &str,
        arguments: &Value,
        context: &Context,
    ) -> Outcome {
        let taken = self.pending.answer(state, |pending| {
            if !pending.call.matches(protocol, AGENT_RUN, arguments) {
                return Err(RpcError::new(
                    -32602,
                    "Relay response does not match the originating client and call",
                ));
            }
            let answers = protocol.elicitation_answers(&pending.requests)?;
            if answers.is_empty() {
                return Err(RpcError::new(
                    -32602,
                    "Relay response is missing an answer to a pending question",
                ));
            }
            Ok(answers)
        });
        let (mut pending, answers) = match taken {
            Ok(Some(pending)) => pending,
            Ok(None) => {
                return Outcome::Method(Err(RpcError::new(
                    -32602,
                    "Unknown, consumed or disconnected relay round",
                )));
            }
            Err(error) => return Outcome::Method(Err(error)),
        };
        if let Some(outcome) = finished(&self.resumes, &mut pending.run, context, false) {
            return outcome;
        }
        for (key, answer) in answers {
            if context.check().is_err() {
                return super::cancelled();
            }
            if let Err(error) = pending.run.child.settle(&key, &answer) {
                return pending.run.failure(error);
            }
        }
        self.advance(pending.run, arguments, context)
    }

    fn advance(&self, mut run: Running, arguments: &Value, context: &Context) -> Outcome {
        if let Some(outcome) = finished(&self.resumes, &mut run, context, true) {
            return outcome;
        }
        match context.request_context() {
            Some(protocol) => self.ask(protocol, arguments, run),
            None => legacy(self.resumes.clone(), run, context),
        }
    }

    fn ask(&self, protocol: &RequestContext, arguments: &Value, run: Running) -> Outcome {
        let requests = run.child.questions().expect("a pending round");
        let state = match input::state(STATE_PREFIX) {
            Ok(state) => state,
            Err(error) => return Outcome::Method(Err(error)),
        };
        let interim = match protocol.elicitation(requests.clone(), Some(&state)) {
            Ok(interim) => interim,
            Err(error) => return Outcome::Method(Err(error)),
        };
        let bytes = input::measure(&(arguments, &protocol.client_info, interim.as_value()));
        let observation = run.child.observe();
        let pending = Pending {
            call: input::Call::new(protocol, AGENT_RUN, arguments),
            run,
            requests,
        };
        let Some(interim) = self.pending.offer(state.clone(), pending, bytes, interim) else {
            return failure(&Error::new(
                "agent_relay_capacity",
                "This connection has too many pending relay runs",
            ));
        };
        if !observation.on_close(self.pending.withdraw(state)) {
            return failure(&Error::new(
                "agent_disconnected",
                "The child agent closed its native protocol connection",
            ));
        }
        Outcome::PendingInput(interim)
    }
}

fn legacy(resumes: Arc<Resumes>, mut run: Running, context: &Context) -> Outcome {
    let (key, question, changed) = loop {
        let (key, question, changed) = run
            .child
            .watch_first_question()
            .expect("a pending legacy question");
        // The reader may already have published a withdrawal before the watch was armed.
        if let Some(outcome) = finished(&resumes, &mut run, context, false) {
            return outcome;
        }
        if run.child.first_question() == Some(key.as_str()) {
            break (key, question, changed);
        }
        if let Some(outcome) = finished(&resumes, &mut run, context, true) {
            return outcome;
        }
    };
    let wake = changed.clone();
    Outcome::Elicit(
        Elicit::new(question, move |answer, context| {
            if let Some(outcome) = finished(&resumes, &mut run, context, false) {
                return outcome;
            }
            if wake.load(Ordering::Acquire) || run.child.first_question() != Some(key.as_str()) {
                return finished(&resumes, &mut run, context, true)
                    .unwrap_or_else(|| legacy(resumes, run, context));
            }
            let Answer::Response(response) = answer else {
                let (code, message) = match answer {
                    Answer::Invalid => (
                        "agent_relay_invalid",
                        "The starting client returned an invalid elicitation answer",
                    ),
                    _ => (
                        "agent_relay_unavailable",
                        "The starting client cannot answer the required elicitation mode or schema",
                    ),
                };
                return run.failure(Error::new(code, message));
            };
            if let Err(error) = run.child.settle(&key, &response) {
                return run.failure(error);
            }
            finished(&resumes, &mut run, context, true)
                .unwrap_or_else(|| legacy(resumes, run, context))
        })
        .until_source_closes(changed),
    )
}

/// Advances the run; returns its outcome once it completes or fails, and `None`
/// while a question is pending. Draining first keeps a withdrawn or finished
/// run from receiving a stale answer.
fn finished(
    resumes: &Resumes,
    run: &mut Running,
    context: &Context,
    wait: bool,
) -> Option<Outcome> {
    match run.child.advance(context, wait) {
        Ok(Some(mut result)) => {
            if let Some(token) = run
                .child
                .resumable()
                .and_then(|resume| resumes.offer(resume))
            {
                result["resume"] = Value::String(token);
            }
            if let Some(notice) = &run.notice
                && let Some(fields) = result.as_object_mut()
            {
                fields.extend(notice.fields());
            }
            Some(completed(result))
        }
        Ok(None) => None,
        Err(error) => Some(run.failure(error)),
    }
}

impl Running {
    fn failure(&self, mut error: Error) -> Outcome {
        if let Some(notice) = &self.notice {
            error.context.extend(notice.fields());
        }
        failure(&error)
    }
}

fn completed(result: Value) -> Outcome {
    Outcome::Tool(envelopes::result(envelopes::success(2, result)))
}

fn failure(error: &Error) -> Outcome {
    Outcome::Tool(envelopes::result(envelopes::workspace_error(error)))
}
