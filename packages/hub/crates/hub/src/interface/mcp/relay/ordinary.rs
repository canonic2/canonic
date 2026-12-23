//! Ordinary MCP delivery for the same supervised native worker used by Tasks.
//! Modern callers retry typed input rounds; legacy callers receive elicitation.

use super::{POLL, RunInput, Runs, Signals, client_fingerprint, store};
use crate::features::agents::relay::input_unavailable;
use crate::interface::mcp::catalog::AGENT_RUN;
use crate::interface::{
    cli::Cli,
    hash,
    mcp::{envelopes, input},
};
use canonic_mcp_kit::{
    RequestContext, RpcError,
    stdio::{Context, Outcome},
    task::TaskResult,
};
use canonic_mcp_kit::{
    elicitation::{Answer, Request, Requests},
    stdio::Elicit,
    task::Snapshot,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

pub(super) struct Pending {
    call: input::Call,
    handle: Handle,
    questions: Requests,
}

struct Handle {
    runs: Arc<Runs>,
    root: PathBuf,
    id: String,
    signals: Arc<Signals>,
    /// The last milestone sent, kept across input rounds.
    seen: u64,
    /// The last progress value. A legacy round continues the same request,
    /// where progress must keep increasing.
    progress: u32,
}

impl Drop for Handle {
    fn drop(&mut self) {
        // Also covers undelivered input-required replies and abandoned legacy
        // confirmations. The existing worker alone releases native resources.
        self.signals.cancelled.store(true, Ordering::Release);
    }
}

impl Handle {
    fn snapshot(&self, responses: Option<&Value>) -> Result<Snapshot, RpcError> {
        store::ordinary(
            &self.root,
            &self.id,
            self.runs.owner.get().expect("admitted owner"),
            responses,
            || self.signals.interrupted.store(true, Ordering::Release),
        )
    }

    /// The snapshot, waiting out a busy ledger while the caller does. Returning
    /// that error would drop this handle and cancel the running agent.
    fn awaited(&self, responses: Option<&Value>, context: &Context) -> Result<Snapshot, RpcError> {
        store::patiently(|| context.check().is_ok(), || self.snapshot(responses))
    }

    /// Whether the connection took the message; it holds only a few at once.
    fn report(&mut self, context: &Context, message: &str) -> bool {
        self.progress += 1;
        context.progress(f64::from(self.progress), None, Some(message))
    }

    /// Sends the next milestones, each as the message of one progress
    /// notification, as `agent_wait` does. Returns whether it had any: more
    /// may be left, and the connection needs a moment to write these.
    fn report_milestones(&mut self, context: &Context) -> bool {
        if context.progress_reporter().is_none() {
            return false;
        }
        let Some(page) = self.signals.feed.get().map(|feed| feed.page(self.seen)) else {
            return false;
        };
        let milestones = page["milestones"].as_array().map_or(&[][..], Vec::as_slice);
        if page["dropped"].as_u64().is_some_and(|dropped| dropped > 0) {
            let gap = json!({"type": "watch.dropped", "total": page["dropped"], "counts": {}, "reason": "journal_retention"});
            if !self.report(context, &gap.to_string()) {
                return true;
            }
        }
        // A page ends at `next` and has no gaps.
        let next = page["next"].as_u64().unwrap_or(self.seen);
        let start = next.saturating_sub(milestones.len() as u64);
        for (position, milestone) in (start + 1..).zip(milestones) {
            if !self.report(context, &milestone.to_string()) {
                return true;
            }
            self.seen = position;
        }
        !milestones.is_empty()
    }

    fn advance(mut self, arguments: &Value, context: &Context) -> Outcome {
        let mut previous = None;
        loop {
            if context.check().is_err() {
                return super::super::cancelled();
            }
            let snapshot = match self.awaited(None, context) {
                Ok(snapshot) => snapshot,
                Err(error) => return Outcome::Method(Err(error)),
            };
            let value = json!(snapshot);
            // The relay journals a question or the outcome before it saves
            // the Task, so a caller hears of either before it must act.
            if self.report_milestones(context) {
                thread::sleep(POLL);
                continue;
            }
            if snapshot.terminal() {
                return settled(value);
            }
            let message = snapshot.metadata().status_message();
            if let Some(message) = message
                && previous.as_deref() != Some(message)
            {
                self.report(context, message);
                previous = Some(message.to_owned());
            }
            if let Some(questions) = value.get("inputRequests") {
                let questions = match Requests::restore(questions) {
                    Ok(questions) => questions,
                    Err(error) => return Outcome::Method(Err(error)),
                };
                return match context.request_context() {
                    Some(protocol) => self.modern(arguments, protocol, questions),
                    None => self.legacy(arguments.clone(), &questions),
                };
            }
            thread::sleep(POLL);
        }
    }

    fn modern(self, arguments: &Value, protocol: &RequestContext, questions: Requests) -> Outcome {
        let state = match input::state("agent-round:") {
            Ok(state) => state,
            Err(error) => return Outcome::Method(Err(error)),
        };
        let interim = match protocol.elicitation(questions.clone(), Some(&state)) {
            Ok(interim) => interim,
            Err(error) => return Outcome::Method(Err(error)),
        };
        let bytes = input::measure(&(arguments, &protocol.client_info, interim.as_value()));
        let runs = Arc::clone(&self.runs);
        let pending = Pending {
            call: input::Call::new(protocol, AGENT_RUN, arguments),
            handle: self,
            questions,
        };
        runs.pending
            .offer(state, pending, bytes, interim)
            .map_or_else(
                || {
                    Outcome::Method(Err(RpcError::new(
                        -32000,
                        "Too many pending agent input rounds",
                    )))
                },
                Outcome::PendingInput,
            )
    }

    fn legacy(self, arguments: Value, questions: &Requests) -> Outcome {
        let value = questions.as_value();
        let (key, question) = value
            .as_object()
            .expect("question map")
            .iter()
            .next()
            .expect("nonempty questions");
        let key = key.clone();
        let question = Request::restore(question).expect("validated question");
        let changed = Arc::new(AtomicBool::new(false));
        // Ledger keys prepend the admission's generation to the native relay
        // key. The worker observes native withdrawals even while MCP is parked.
        let native = key
            .split_once(':')
            .expect("generation-bound key")
            .1
            .to_owned();
        self.signals
            .watches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((native, Arc::downgrade(&changed)));
        // Close the registration race if withdrawal preceded the watch.
        let live = self
            .snapshot(None)
            .is_ok_and(|snapshot| snapshot.pending_keys().any(|live| live == key));
        if !live {
            changed.store(true, Ordering::Release);
        }
        let wake = Arc::clone(&changed);
        Outcome::Elicit(
            Elicit::new(question, move |answer, context| {
                if !wake.load(Ordering::Acquire) {
                    let Answer::Response(response) = answer else {
                        return Outcome::Tool(envelopes::result(envelopes::failure(
                            2,
                            "agent_relay_unavailable",
                            &input_unavailable(
                                "The starting client could not answer the agent's input request",
                            ),
                        )));
                    };
                    if let Err(error) =
                        self.awaited(Some(&json!({key:response.as_value()})), context)
                    {
                        return Outcome::Method(Err(error));
                    }
                    self.signals.changed.store(true, Ordering::Release);
                }
                self.advance(&arguments, context)
            })
            .until_source_closes(changed),
        )
    }
}

fn settled(mut value: Value) -> Outcome {
    match value["status"].as_str() {
        Some("completed") => match serde_json::from_value(value["result"].take()) {
            Ok(result) => Outcome::Tool(result),
            Err(_) => Outcome::Method(Err(store::unavailable())),
        },
        Some("failed") => Outcome::Method(Err(RpcError::new(
            value["error"]["code"]
                .as_i64()
                .and_then(|code| i32::try_from(code).ok())
                .unwrap_or(-32603),
            value["error"]["message"]
                .as_str()
                .unwrap_or("Agent turn failed"),
        )
        .with_data(value["error"]["data"].take()))),
        _ => super::super::cancelled(),
    }
}

impl Runs {
    pub(super) fn ordinary(
        self: &Arc<Self>,
        base: &Cli,
        root: PathBuf,
        arguments: &Value,
        context: &Context,
    ) -> Outcome {
        if let Some(protocol) = context.request_context() {
            if let Some(state) = &protocol.request_state {
                let pending = self.pending.answer(state, |pending| {
                    if !pending.call.matches(protocol, AGENT_RUN, arguments) {
                        return Err(RpcError::new(
                            -32602,
                            "Agent input does not match the originating call and client",
                        ));
                    }
                    let answers = protocol.elicitation_answers(&pending.questions)?;
                    if answers.is_empty() {
                        return Err(RpcError::new(-32602, "Agent input requires an answer"));
                    }
                    Ok(answers)
                });
                return match pending {
                    Ok(Some((pending, answers))) => {
                        let responses: serde_json::Map<_, _> = answers
                            .into_iter()
                            .map(|(key, answer)| (key, answer.as_value()))
                            .collect();
                        if let Err(error) = pending
                            .handle
                            .awaited(Some(&Value::Object(responses)), context)
                        {
                            return Outcome::Method(Err(error));
                        }
                        pending
                            .handle
                            .signals
                            .changed
                            .store(true, Ordering::Release);
                        pending.handle.advance(arguments, context)
                    }
                    Ok(None) => Outcome::Method(Err(RpcError::new(
                        -32602,
                        "Unknown or consumed agent input round",
                    ))),
                    Err(error) => Outcome::Method(Err(error)),
                };
            }
            if protocol.input_responses.is_some() {
                return Outcome::Method(Err(RpcError::new(
                    -32602,
                    "Agent input requires requestState",
                )));
            }
        }
        let input = match RunInput::new(root, arguments) {
            Ok(input) => input,
            Err(error) => {
                return Outcome::Tool(envelopes::result(envelopes::workspace_error(&error)));
            }
        };
        let root = match self.project(
            base,
            arguments["project"].as_str().map(|_| input.root.as_path()),
        ) {
            Ok(root) => root,
            Err(error) => return Outcome::Method(Err(error)),
        };
        let protocol = context.request_context();
        let client = protocol.map_or_else(|| Ok(hash::digest(b"legacy")), client_fingerprint);
        let admitted = self.admit(
            base,
            input,
            arguments,
            client,
            protocol.map(|protocol| protocol.capabilities.clone()),
        );
        let snapshot = match admitted {
            Ok(TaskResult::Created(snapshot)) => snapshot,
            Ok(_) => unreachable!("admission returns creation"),
            Err(error) => return Outcome::Method(Err(error)),
        };
        if snapshot.terminal() {
            return settled(json!(snapshot));
        }
        let id = snapshot.metadata().id().as_str().to_owned();
        let signals = self
            .jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned();
        // A completed worker may have retired between admission and this lookup.
        let handle = Handle {
            runs: Arc::clone(self),
            root,
            id,
            signals: signals.unwrap_or_default(),
            seen: 0,
            progress: 0,
        };
        handle.advance(arguments, context)
    }
}
