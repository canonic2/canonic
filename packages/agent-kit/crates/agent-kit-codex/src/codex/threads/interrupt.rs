//! Correlate native turn interrupts on a host-owned app-server connection.
//! Never assume a thread's latest notification belongs to a particular send.
use super::{id, identity, invalid};
use crate::relay::Result;
use canonic_agent_kit_context::interrupt::{Policy, Reply, Request, Target, Watch};
use serde_json::{Value, json};
use std::time::Instant;

fn terminal(turn: &Value) -> Result<bool> {
    match turn["status"].as_str() {
        Some("inProgress") => Ok(false),
        Some("completed" | "interrupted" | "failed") => Ok(true),
        _ => Err(invalid()),
    }
}

/// Bind a successful `turn/start` reply to its original request. Replay
/// any buffered completions through [completed] before claiming an interrupt.
/// Create exactly one watch for this send, even if the host already stopped it.
///
/// # Errors
/// Rejects an unrelated reply, a failed start or missing native identity.
pub fn started(attempt: u64, sent: &Value, reply: &Value, policy: Policy) -> Result<Watch> {
    let key = &sent["id"];
    if sent["method"] != "turn/start"
        || !(key.is_i64() || key.as_str().is_some_and(|s| !s.is_empty()))
        || reply.get("id") != Some(key)
        || reply.get("method").is_some()
        || reply.get("error").is_some()
    {
        return Err(invalid());
    }
    let thread = identity(&sent["params"]["threadId"])?;
    let turn = &reply["result"]["turn"];
    let mut watch = Watch::new(attempt, thread, policy)?;
    watch.observe(
        Target {
            attempt,
            thread,
            turn: identity(&turn["id"])?,
        },
        terminal(turn)?,
    )?;
    watch.prompt(attempt, true)?;
    Ok(watch)
}

/// Ignore other requests, notifications, threads and turns.
///
/// # Errors
/// Refuses a malformed matching completion or an unbound watch.
pub fn completed(watch: &mut Watch, frame: &Value) -> Result<bool> {
    let root = watch.target().ok_or_else(invalid)?;
    let params = &frame["params"];
    let turn = &params["turn"];
    if frame.get("id").is_some()
        || frame["method"] != "turn/completed"
        || params["threadId"] != root.thread
        || turn["id"] != root.turn
    {
        return Ok(false);
    }
    if !terminal(turn)? || frame.get("error").is_some() || frame.get("result").is_some() {
        return Err(invalid());
    }
    let target = Target {
        attempt: root.attempt,
        thread: identity(&params["threadId"])?,
        turn: identity(&turn["id"])?,
    };
    watch.observe(target, true)?;
    Ok(true)
}

/// One request with a fresh, connection-unique string ID. Runtime restarts
/// remain a host operation and are never added to the native parameters.
pub struct Pending<'a> {
    request: &'a Request,
    key: &'a str,
}

impl<'a> Pending<'a> {
    /// # Errors
    /// Requires valid native identities and a nonempty request ID.
    pub fn new(request: &'a Request, key: &'a str) -> Result<Self> {
        id(request.thread())?;
        id(request.turn())?;
        Ok(Self {
            request,
            key: id(key)?,
        })
    }

    /// Write once, on the same connection as the original prompt.
    #[must_use]
    pub fn frame(&self) -> Value {
        json!({"method":"turn/interrupt","id":self.key,
            "params":{"threadId":self.request.thread(),"turnId":self.request.turn()}})
    }

    /// Match the response and authorize retry only for a known refusal.
    /// Returns false for unrelated frames. A successful reply still needs
    /// a matching [completed] notification.
    ///
    /// # Errors
    /// Refuses malformed, stale or duplicate responses.
    pub fn receive(
        &self,
        watch: &mut Watch,
        frame: &Value,
        now: Instant,
        retry: impl FnOnce(i64) -> bool,
    ) -> Result<bool> {
        if frame.get("method").is_some() || frame["id"] != self.key {
            return Ok(false);
        }
        if !watch.pending(self.request) {
            return Err(invalid());
        }
        let reply = match (frame.get("result"), frame.get("error")) {
            (Some(result), None) if result.is_object() => Reply::Acknowledged,
            (None, Some(error)) => {
                if retry(error["code"].as_i64().ok_or_else(invalid)?) {
                    Reply::Retryable
                } else {
                    Reply::Uncertain
                }
            }
            _ => return Err(invalid()),
        };
        watch.resolve(self.request, reply, now)?;
        Ok(true)
    }
}
