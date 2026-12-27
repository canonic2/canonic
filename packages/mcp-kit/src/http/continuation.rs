//! Private state behind expiring, single-use HTTP continuation handles.

use crate::{
    InputRequiredResult, RequestContext, RpcError, pending, rpc, schema, stdio::PendingInput,
};
use serde_json::Value;
use std::time::{Duration, Instant};

struct Round {
    expires: Instant,
    principal: String,
    method: String,
    target: String,
    client: Option<Value>,
    input: Value,
    state: Value,
}

/// Process-local private state shared across independent HTTP requests.
/// Pass a principal derived from verified identity and application scope
/// on every call. Recheck authorization and validate the answer before
/// consuming a round. No grant or business approval is conferred by a handle.
pub struct Continuations {
    store: pending::Store<Round>,
    ttl: Duration,
}

impl Continuations {
    /// Creates a bounded store. Use a separate store for each service.
    ///
    /// # Errors
    /// Refuses zero limits, more than 4096 entries or a lifetime above a day.
    pub fn new(capacity: usize, ttl: Duration) -> Result<Self, RpcError> {
        if !(1..=4096).contains(&capacity) || ttl.is_zero() || ttl > Duration::from_hours(24) {
            return Err(RpcError::new(
                rpc::INVALID_PARAMS,
                "Invalid continuation limits",
            ));
        }
        Ok(Self {
            store: pending::Store::with_capacity(capacity),
            ttl,
        })
    }

    /// Retains private state and builds an interim reply with a fresh random
    /// handle. Return it as [`crate::stdio::Outcome::PendingInput`]. An abandoned
    /// reply withdraws the handle automatically. Expired entries are reclaimed
    /// on new offers. Use the published operation name or URI as `target`.
    ///
    /// # Errors
    /// Refuses invalid bindings, excessive data, a question using a different
    /// handle or a full store. Each round is limited to the default value budget.
    pub fn offer(
        &self,
        context: &RequestContext,
        principal: &str,
        target: &str,
        input: &Value,
        state: Value,
        question: impl FnOnce(&str) -> Result<InputRequiredResult, RpcError>,
    ) -> Result<PendingInput, RpcError> {
        if principal.is_empty()
            || target.is_empty()
            || principal.len() > 4096
            || target.len() > 4096
        {
            return Err(invalid());
        }
        let key = pending::state("round-")?;
        let interim = question(&key)?;
        if interim.as_value()["requestState"].as_str() != Some(key.as_str()) {
            return Err(invalid());
        }
        let bytes = crate::json::measure(
            &(
                &key,
                principal,
                &context.method,
                target,
                &context.client_info,
                input,
                &state,
            ),
            schema::MAX_VALUE_BYTES,
            &|| Ok(()),
        )
        .map_err(|_| RpcError::new(rpc::SERVER_ERROR, "Continuation exceeds the state limit"))?;
        let now = Instant::now();
        self.store.retain(|round| round.expires > now);
        let round = Round {
            expires: now + self.ttl,
            principal: principal.to_owned(),
            method: context.method.clone(),
            target: target.to_owned(),
            client: context.client_info.clone(),
            input: input.clone(),
            state,
        };
        self.store
            .offer(key, round, bytes, interim)
            .ok_or_else(|| RpcError::new(rpc::SERVER_ERROR, "No continuation capacity"))
    }

    /// Atomically consumes the private value once on a matching retry.
    /// An unsuccessful match never consumes another caller's round.
    ///
    /// # Errors
    /// Missing, expired, replayed and mismatched handles use the same error.
    pub fn take(
        &self,
        context: &RequestContext,
        principal: &str,
        target: &str,
        input: &Value,
    ) -> Result<Value, RpcError> {
        self.take_when(context, principal, target, input, Instant::now)
    }

    fn take_when(
        &self,
        context: &RequestContext,
        principal: &str,
        target: &str,
        input: &Value,
        now: impl FnOnce() -> Instant,
    ) -> Result<Value, RpcError> {
        let key = context.request_state.as_deref().ok_or_else(invalid)?;
        let (round, ()) = self
            .store
            .answer(key, |round| {
                if round.principal != principal
                    || round.target != target
                    || round.method != context.method
                    || round.client != context.client_info
                    || round.input != *input
                    || round.expires <= now()
                {
                    return Err(invalid());
                }
                Ok(())
            })?
            .ok_or_else(invalid)?;
        Ok(round.state)
    }
}

fn invalid() -> RpcError {
    RpcError::new(rpc::INVALID_PARAMS, "Invalid or expired continuation")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ModernOptions, ServerInfo, modern};
    use serde_json::json;
    use std::sync::Arc;

    fn context(state: Option<&str>) -> Arc<RequestContext> {
        let mut params = json!({"_meta":{
            modern::VERSION_KEY:modern::PROTOCOL_VERSION,
            modern::CAPABILITIES_KEY:{}
        }});
        if let Some(state) = state {
            params["requestState"] = json!(state);
        }
        RequestContext::parse(
            &params,
            &ModernOptions::new(ServerInfo::new("acme", "1")),
            "tools/call",
            None,
            None,
        )
        .expect("modern call")
    }

    #[test]
    fn handles_are_single_use_and_bound_to_the_original_http_work() {
        let rounds = Continuations::new(1, Duration::from_secs(60)).expect("limits");
        let first = context(None);
        let args = json!({"id":12});
        let offer = || {
            rounds.offer(
                &first,
                "tenant/user",
                "lookup",
                &args,
                json!({"private":"value"}),
                |key| first.state_only(key),
            )
        };
        let pending = offer().expect("offer");
        let reply = pending.result().as_value();
        assert!(!reply.to_string().contains("private"));
        let retry = context(reply["requestState"].as_str());
        assert!(offer().is_err());
        drop(pending);
        assert!(rounds.take(&retry, "tenant/user", "lookup", &args).is_err());

        let pending = offer().expect("capacity restored");
        let retry = context(pending.result().as_value()["requestState"].as_str());
        pending.mark_delivered();
        assert!(rounds.take(&retry, "other", "lookup", &args).is_err());
        assert!(rounds.take(&retry, "tenant/user", "delete", &args).is_err());
        assert!(
            rounds
                .take(&retry, "tenant/user", "lookup", &json!({"id":13}))
                .is_err()
        );
        let altered = context(Some("round-other"));
        assert!(
            rounds
                .take(&altered, "tenant/user", "lookup", &args)
                .is_err()
        );
        assert_eq!(
            rounds
                .take(&retry, "tenant/user", "lookup", &args)
                .expect("accepted"),
            json!({"private":"value"})
        );
        assert!(rounds.take(&retry, "tenant/user", "lookup", &args).is_err());

        let pending = offer().expect("new round");
        let expired = context(pending.result().as_value()["requestState"].as_str());
        pending.mark_delivered();
        assert!(
            rounds
                .take_when(&expired, "tenant/user", "lookup", &args, || Instant::now()
                    + Duration::from_secs(61))
                .is_err()
        );
    }
}
