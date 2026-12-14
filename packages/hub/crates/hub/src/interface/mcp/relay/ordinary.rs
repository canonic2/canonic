//! Ordinary MCP delivery for the same supervised native worker used by Tasks.
//! Modern callers retry typed input rounds; legacy callers receive elicitation.

use super::{POLL, RunInput, Runs, Signals, client_fingerprint, store};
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

    fn advance(self, arguments: &Value, context: &Context) -> Outcome {
        let mut previous = None;
        let mut progress = 0_u32;
        loop {
            if context.check().is_err() {
                return super::super::cancelled();
            }
            let snapshot = match self.snapshot(None) {
                Ok(snapshot) => snapshot,
                Err(error) => return Outcome::Method(Err(error)),
            };
            let value = json!(snapshot);
            if snapshot.terminal() {
                return settled(value);
            }
            let message = snapshot.metadata().status_message();
            if previous.as_deref() != message {
                progress += 1;
                context.progress(f64::from(progress), None, message);
                previous = message.map(str::to_owned);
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
                            "The starting client could not answer the agent's input request",
                        )));
                    };
                    if let Err(error) = self.snapshot(Some(&json!({key:response.as_value()}))) {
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
                        if let Err(error) = pending.handle.snapshot(Some(&Value::Object(responses)))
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
        };
        handle.advance(arguments, context)
    }
}
