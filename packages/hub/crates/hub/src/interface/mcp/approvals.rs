//! Connection-bound modern confirmation state; accepted work retains its original CLI preview.

use super::{confirmation, envelopes, input};
use crate::interface::cli::Cli;
use canonic_mcp_kit::{Decision, RequestContext, RpcError, rpc, stdio::Outcome};
use serde_json::Value;
use std::{path::PathBuf, time::Instant};

pub(super) enum Action {
    /// `started` is when the tool call that runs the command arrived.
    Command {
        cli: Box<Cli>,
        started: Instant,
    },
    Stop {
        cli: Box<Cli>,
        root: PathBuf,
    },
    Setup(Box<super::configuration::Setup>),
    CatalogProbe(Box<super::configuration::CatalogProbe>),
}

impl Action {
    pub(super) fn cli_mut(&mut self) -> Option<&mut Cli> {
        match self {
            Self::Command { cli, .. } | Self::Stop { cli, .. } => Some(cli),
            Self::Setup(_) | Self::CatalogProbe(_) => None,
        }
    }

    /// The action as run by the call that brought the user's answer.
    pub(super) fn answered_at(mut self, now: Instant) -> Self {
        if let Self::Command { started, .. } = &mut self {
            *started = now;
        }
        self
    }

    pub(super) fn decide(self, name: &str, arguments: &Value, decision: Decision) -> Value {
        match self {
            Self::Setup(setup) => setup.decide(decision),
            Self::CatalogProbe(probe) => probe.decide(decision),
            Self::Command { cli, .. } | Self::Stop { cli, .. } => {
                confirmation::decide(name, arguments, decision, &cli)
            }
        }
    }
}

struct Pending {
    name: String,
    call: input::Call,
    action: Action,
}

pub(super) struct Approved {
    pub name: String,
    pub arguments: Value,
    pub action: Action,
    pub decision: Decision,
}

#[derive(Default)]
pub(super) struct Approvals(input::Store<Pending>);

fn invalid(message: &str) -> RpcError {
    RpcError::new(-32602, message)
}

impl Approvals {
    pub(super) fn disconnect(&self) {
        self.0.disconnect();
    }

    /// Stores typed work, never a legacy continuation or caller-supplied digest.
    pub(super) fn ask(
        &self,
        context: &RequestContext,
        name: &str,
        public: &canonic_mcp_kit::ToolCall,
        message: &str,
        action: Action,
    ) -> Outcome {
        let state = match input::state("") {
            Ok(state) => state,
            Err(error) => return Outcome::Method(Err(error)),
        };
        let interim = match context.confirmation(message, &state) {
            Ok(interim) => interim,
            // A tool call and a 64-character server-generated state satisfy
            // the other parameter checks. Capability errors have their own code.
            Err(error) => {
                let report = if error.code == rpc::INVALID_PARAMS
                    && let Action::Setup(setup) = &action
                {
                    setup.review_too_large()
                } else {
                    action.decide(name, &public.arguments, Decision::Unavailable)
                };
                return Outcome::Tool(envelopes::result(report));
            }
        };
        let bytes = input::measure(&(&public.arguments, &context.client_info, interim.as_value()));
        let bytes = match &action {
            Action::Setup(setup) => {
                bytes + setup.retained_bytes(input::BYTE_LIMIT.saturating_sub(bytes))
            }
            Action::CatalogProbe(probe) => bytes.saturating_add(probe.retained_bytes()),
            // The pinned command retains parameters derived from the bounded call.
            _ => 2 * bytes,
        };
        if bytes > input::BYTE_LIMIT
            && let Action::Setup(setup) = &action
        {
            return Outcome::Tool(envelopes::result(setup.review_exceeds_retention()));
        }
        let offered = self.0.offer(
            state,
            Pending {
                name: name.into(),
                call: input::Call::new(context, &public.name, &public.arguments),
                action,
            },
            bytes,
            interim,
        );
        offered.map_or_else(|| Outcome::Tool(envelopes::result(envelopes::failure(
            envelopes::version(name),
            "confirmation_capacity",
                    "This connection cannot retain another confirmation. Answer or cancel an existing form, then retry. Nothing was applied by this call.",
        ))), Outcome::PendingInput)
    }

    /// A valid answer consumes state once. Invalid retries leave the question answerable.
    pub(super) fn retry(
        &self,
        context: &RequestContext,
        name: &str,
        arguments: &Value,
    ) -> Result<Option<Approved>, RpcError> {
        let Some(state) = &context.request_state else {
            return if context.input_responses.is_some() {
                Err(invalid("Confirmation responses require requestState"))
            } else {
                Ok(None)
            };
        };
        let (entry, decision) = self.0.answer(state, |entry| {
            if !entry.call.matches(context, name, arguments) {
                return Err(invalid("Confirmation does not match the original call and client"));
            }
            context.confirmation_decision()?.ok_or_else(|| invalid(
                "Confirmation response missing; retry with the user's answer or cancel",
            ))
        })?.ok_or_else(|| invalid("Unknown or consumed confirmation; the action may already have run. Inspect status or operation_show before deciding whether a new call is needed"))?;
        Ok(Some(Approved {
            name: entry.name,
            arguments: entry.call.arguments,
            action: entry.action,
            decision,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_mcp_kit::{Inbound, Session};
    use serde_json::json;

    fn public() -> canonic_mcp_kit::ToolCall {
        canonic_mcp_kit::ToolCall::from_params(
            &json!({"name":"process_stop","arguments":{"workspace":"acme"}}),
        )
        .unwrap()
    }

    fn context(params: Value) -> std::sync::Arc<RequestContext> {
        let mut session = Session::try_new(
            std::sync::Arc::new(super::super::catalog::catalog().unwrap()),
            super::super::options("", crate::features::agents::ProjectSelection::Explicit)
                .unwrap()
                .session,
        )
        .unwrap();
        let mut params = params;
        params["name"] = json!("process_stop");
        params["arguments"] = json!({"workspace":"acme","allow_self_stop":true});
        params["_meta"] = json!({canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
            canonic_mcp_kit::modern::CAPABILITIES_KEY:{"elicitation":{"form":{}}}});
        assert!(matches!(
            session.receive_value(
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params})
            ),
            Inbound::Tool { .. }
        ));
        session.request_context(&json!(1)).unwrap()
    }

    fn offer(store: &Approvals) -> Outcome {
        store.ask(
            &context(json!({})),
            "process_stop",
            &public(),
            "Stop?",
            Action::Command {
                cli: Box::new(super::super::tests::cli()),
                started: Instant::now(),
            },
        )
    }

    fn ask(store: &Approvals) -> String {
        let Outcome::PendingInput(interim) = offer(store) else {
            panic!("confirmation required")
        };
        let state = interim.result().as_value()["requestState"]
            .as_str()
            .unwrap()
            .to_owned();
        interim.mark_delivered();
        state
    }

    #[test]
    fn state_is_single_use_and_binds_arguments_tool_client_and_connection() {
        let store = Approvals::default();
        let answer = |state: &str| {
            context(
                json!({"requestState":state,"inputResponses":{"confirmation":{"action":"accept"}}}),
            )
        };
        let state = ask(&store);
        assert!(
            Approvals::default()
                .retry(
                    &answer(&state),
                    "process_stop",
                    &json!({"workspace":"acme"})
                )
                .is_err()
        );
        let approved = store
            .retry(
                &answer(&state),
                "process_stop",
                &json!({"workspace":"acme"}),
            )
            .unwrap()
            .unwrap();
        assert_eq!(approved.decision, Decision::Accepted);
        let replay = store
            .retry(
                &answer(&state),
                "process_stop",
                &json!({"workspace":"acme"}),
            )
            .err()
            .unwrap();
        assert!(replay.message.contains("may already have run"));
        assert!(replay.message.contains("operation_show"));
        let state = ask(&store);
        assert!(
            store
                .retry(
                    &answer(&state),
                    "process_stop",
                    &json!({"workspace":"other"})
                )
                .is_err()
        );
        let state = ask(&store);
        assert!(
            store
                .retry(
                    &answer(&state),
                    "workspace_remove",
                    &json!({"workspace":"acme"})
                )
                .is_err()
        );
        let state = ask(&store);
        let mut changed = (*answer(&state)).clone();
        changed.client_info = Some(json!({"name":"codex","version":"1"}));
        assert!(
            store
                .retry(&changed, "process_stop", &json!({"workspace":"acme"}))
                .is_err()
        );
    }

    #[test]
    fn missing_input_decline_and_capability_loss_never_approve() {
        let store = Approvals::default();
        let state = ask(&store);
        let missing = context(json!({"requestState":state}));
        assert!(
            store
                .retry(&missing, "process_stop", &json!({"workspace":"acme"}))
                .is_err()
        );
        let declined = context(
            json!({"requestState":state,"inputResponses":{"confirmation":{"action":"decline"}}}),
        );
        assert_eq!(
            store
                .retry(&declined, "process_stop", &json!({"workspace":"acme"}))
                .unwrap()
                .unwrap()
                .decision,
            Decision::Declined
        );
        let state = ask(&store);
        let mut lost = (*context(
            json!({"requestState":state,"inputResponses":{"confirmation":{"action":"accept"}}}),
        ))
        .clone();
        lost.capabilities = json!({});
        assert!(
            store
                .retry(&lost, "process_stop", &json!({"workspace":"acme"}))
                .is_err()
        );
        let cancelled = context(
            json!({"requestState":state,"inputResponses":{"confirmation":{"action":"cancel"}}}),
        );
        assert_eq!(
            store
                .retry(&cancelled, "process_stop", &json!({"workspace":"acme"}))
                .unwrap()
                .unwrap()
                .decision,
            Decision::Cancelled
        );
        assert!(
            store
                .retry(&cancelled, "process_stop", &json!({"workspace":"acme"}))
                .is_err()
        );
    }

    #[test]
    fn unavailable_forms_and_capacity_never_store_unapproved_work() {
        let store = Approvals::default();
        let mut no_form = (*context(json!({}))).clone();
        no_form.capabilities = json!({});
        let outcome = store.ask(
            &no_form,
            "process_stop",
            &public(),
            "Stop?",
            Action::Command {
                cli: Box::new(super::super::tests::cli()),
                started: Instant::now(),
            },
        );
        assert!(matches!(outcome, Outcome::Tool(_)));
        let first = ask(&store);
        for _ in 1..canonic_mcp_kit::pending::CAPACITY {
            ask(&store);
        }
        let outcome = store.ask(
            &context(json!({})),
            "process_stop",
            &public(),
            "Stop?",
            Action::Command {
                cli: Box::new(super::super::tests::cli()),
                started: Instant::now(),
            },
        );
        let Outcome::Tool(result) = outcome else {
            panic!("capacity must return a tool error")
        };
        assert_eq!(
            result.structured_content.unwrap()["error"]["code"],
            "confirmation_capacity"
        );
        let cancelled = context(
            json!({"requestState":first,"inputResponses":{"confirmation":{"action":"cancel"}}}),
        );
        assert_eq!(
            store
                .retry(&cancelled, "process_stop", &json!({"workspace":"acme"}))
                .unwrap()
                .unwrap()
                .decision,
            Decision::Cancelled
        );
        ask(&store);
        let answer = context(json!({"inputResponses":{"confirmation":{"action":"accept"}}}));
        assert!(
            store
                .retry(&answer, "process_stop", &json!({"workspace":"acme"}))
                .is_err()
        );
    }

    #[test]
    fn abandoned_reply_and_disconnect_revoke_confirmation() {
        let store = Approvals::default();
        let Outcome::PendingInput(interim) = offer(&store) else {
            panic!("confirmation required");
        };
        let undelivered = interim.result().as_value()["requestState"]
            .as_str()
            .unwrap()
            .to_owned();
        drop(interim);
        let accept = |state| {
            context(
                json!({"requestState":state,"inputResponses":{"confirmation":{"action":"accept"}}}),
            )
        };
        let arguments = json!({"workspace":"acme"});
        assert!(
            store
                .retry(&accept(undelivered), "process_stop", &arguments)
                .is_err()
        );
        let delivered = ask(&store);
        store.disconnect();
        assert!(
            store
                .retry(&accept(delivered), "process_stop", &arguments)
                .is_err()
        );
        assert!(matches!(offer(&store), Outcome::Tool(_)));
    }

    #[test]
    fn human_input_lifetime_concurrent_accept_and_cancel_consume_one_approval() {
        let store = Approvals::default();
        let state = ask(&store);
        let ready = std::sync::Barrier::new(2);
        let retry = |action| {
            let answer = context(json!({"requestState":state,"inputResponses":{
                "confirmation":{"action":action}
            }}));
            ready.wait();
            match store.retry(&answer, "process_stop", &json!({"workspace":"acme"})) {
                Ok(Some(approved)) => Some(approved.decision),
                Err(error) if error.message.contains("Unknown or consumed") => None,
                _ => panic!("the losing response must see consumed state"),
            }
        };
        let (accepted, cancelled) = std::thread::scope(|scope| {
            let accepted = scope.spawn(|| retry("accept"));
            let cancelled = scope.spawn(|| retry("cancel"));
            (accepted.join().unwrap(), cancelled.join().unwrap())
        });
        assert!(matches!(
            (accepted, cancelled),
            (Some(Decision::Accepted), None) | (None, Some(Decision::Cancelled))
        ));
    }
}
