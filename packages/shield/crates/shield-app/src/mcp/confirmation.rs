//! Connection-owned, bounded modern confirmation state. A question stays
//! answerable until it is answered, cancelled or its connection ends; age never
//! revokes it. Echoed state selects retained arguments; it never supplies
//! authorization by itself.
use canonic_mcp_kit::{Decision, RequestContext, RpcError, ToolCall, pending::Store, rpc};

/// Open questions one connection keeps.
const CAPACITY: usize = 8;

/// Why a confirmation could not start.
#[derive(Debug)]
pub(super) enum Refusal {
    /// Eight questions are open; the review stays pending for a later attempt.
    Full(RpcError),
    /// The host cannot present this confirmation.
    Unavailable,
}

pub(super) struct Confirmations {
    pending: Store<Pending>,
}

impl Default for Confirmations {
    fn default() -> Self {
        Self {
            pending: Store::with_capacity(CAPACITY),
        }
    }
}

struct Pending {
    guard: Option<super::PolicyWait>,
    tool: String,
    arguments: serde_json::Value,
    review_binding: Option<u64>,
    action: Option<ToolCall>,
    trace: Option<crate::diagnostics::trace::Link>,
}

impl Confirmations {
    pub(super) fn discard(&mut self, request: &RequestContext) -> Option<u64> {
        self.pending
            .take(request.request_state.as_ref()?)?
            .review_binding
    }
    /// Cleanup binding of a continuation before resume consumes it, including invalid retries.
    pub(super) fn review_binding(&self, request: &RequestContext) -> Option<u64> {
        self.pending
            .inspect(request.request_state.as_ref()?, |pending| {
                pending.review_binding
            })?
    }

    pub(super) fn begin(
        &mut self,
        request: &RequestContext,
        call: &ToolCall,
        message: &str,
        review_binding: Option<u64>,
        mut guard: Option<super::PolicyWait>,
        action: Option<ToolCall>,
    ) -> Result<canonic_mcp_kit::modern::InputRequiredResult, Refusal> {
        if self.pending.len() >= CAPACITY {
            self.release_closed_reviews();
        }
        let full = || {
            Refusal::Full(RpcError::new(
                rpc::INVALID_PARAMS,
                "Too many pending confirmations; answer or cancel an open one, then retry",
            ))
        };
        if self.pending.len() >= CAPACITY {
            // A full queue leaves the new review pending for a later attempt.
            if let Some(guard) = &mut guard {
                guard.disarm();
            }
            return Err(full());
        }
        let token =
            canonic_mcp_kit::pending::state("confirmation-").map_err(|_| Refusal::Unavailable)?;
        let result = request
            .confirmation(message, &token)
            .map_err(|_| Refusal::Unavailable)?;
        let pending = Pending {
            guard,
            tool: call.name.clone(),
            arguments: call.arguments.clone(),
            review_binding,
            action,
            trace: crate::diagnostics::trace::current_link(),
        };
        if !self.pending.keep(token, pending, 0) {
            return Err(full());
        }
        Ok(result)
    }

    /// Free the slots of `policy_apply` questions whose review has closed, as
    /// when a newer proposal superseded it and the host dropped the old form.
    fn release_closed_reviews(&mut self) {
        self.pending.retain(|pending| match &mut pending.guard {
            Some(guard)
                if guard.armed
                    && !crate::review::proposal_lifecycle::still_pending(
                        &guard.context,
                        &guard.arguments,
                    ) =>
            {
                guard.disarm();
                false
            }
            _ => true,
        });
    }

    pub(super) fn resume(
        &mut self,
        request: &RequestContext,
        call: &ToolCall,
    ) -> Result<(Decision, Option<u64>, Option<ToolCall>), RpcError> {
        let invalid = || {
            RpcError::new(
                rpc::INVALID_PARAMS,
                "Invalid or consumed confirmation; inspect the proposal and receipt before retrying",
            )
        };
        let token = request.request_state.as_ref().ok_or_else(invalid)?;
        // Consume on any retry, including decline, changed arguments or missing
        // capability. Connection destruction revokes every remaining token.
        let mut pending = self.pending.take(token).ok_or_else(invalid)?;
        if pending.tool != call.name || pending.arguments != call.arguments {
            return Err(invalid());
        }
        let decision = request.confirmation_decision()?.ok_or_else(invalid)?;
        crate::diagnostics::trace::link_retry(pending.trace.as_ref());
        if let Some(guard) = &mut pending.guard {
            guard.disarm();
        }
        Ok((decision, pending.review_binding, pending.action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_mcp_kit::{Catalog, ModernOptions, ServerInfo, Session, SessionOptions, Tool};
    use serde_json::json;
    use std::sync::Arc;

    fn context(state: Option<&str>) -> Arc<RequestContext> {
        let catalog = Catalog::new(vec![Tool::new(
            "policy_apply",
            "Apply",
            json!({"type":"object"}),
        )])
        .unwrap();
        let mut session = Session::try_new(
            Arc::new(catalog),
            SessionOptions {
                modern: Some(ModernOptions::new(ServerInfo::new("shield", "test"))),
                ..SessionOptions::default()
            },
        )
        .unwrap();
        let mut params = json!({"name":"policy_apply","arguments":{},"_meta":{
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{}}}
        }});
        if let Some(state) = state {
            params["requestState"] = json!(state);
            params["inputResponses"] = json!({"confirmation":{"action":"accept"}});
        }
        session
            .receive_value(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":params}));
        session.request_context(&json!(1)).unwrap()
    }

    #[test]
    fn continuations_are_single_use_bounded_and_freed_by_answer_or_cancel() {
        let call = ToolCall {
            name: "policy_apply".into(),
            arguments: json!({}),
            progress_token: None,
        };
        let mut confirmations = Confirmations::default();
        let request = context(None);
        let begin = |confirmations: &mut Confirmations| {
            let result = confirmations
                .begin(&request, &call, "Review", None, None, None)
                .unwrap();
            result.as_value()["requestState"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let tokens: Vec<_> = (0..8).map(|_| begin(&mut confirmations)).collect();
        assert!(
            confirmations
                .begin(&request, &call, "Review", None, None, None)
                .is_err()
        );
        // An answer is accepted however long the question was open, once.
        let token = &tokens[0];
        let (decision, _, _) = confirmations.resume(&context(Some(token)), &call).unwrap();
        assert_eq!(decision, Decision::Accepted);
        assert!(confirmations.resume(&context(Some(token)), &call).is_err());
        let token = begin(&mut confirmations);
        let count = confirmations.pending.len();
        confirmations.discard(&context(Some(&token)));
        assert_eq!(confirmations.pending.len(), count - 1);
        assert!(confirmations.resume(&context(Some(&token)), &call).is_err());
    }
}
