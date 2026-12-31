//! One host-pumped subscription. The owner drives authorization and timers.
use super::{Arc, Duration, Instant, MAX_NUMBER, Replay, Result, Value, invalid, json};
use canonic_mcp_kit::{rpc, subscription::SUBSCRIPTION_KEY};

/// The host owns the connection, cancellation and final JSON-RPC response.
/// Drop on a write failure. Resume from the recipient's last committed cursor.
pub struct Stream {
    identity: Arc<()>,
    id: Value,
    cursor: String,
    last: Instant,
    heartbeat_ms: u64,
    ended: bool,
}

impl Replay {
    /// Start a reviewed push request at its requested replay position.
    /// Return the stream and the active notification to send first.
    ///
    /// # Errors
    /// Refuses an unadvertised mode, foreign inputs, invalid request ID
    /// or a missing heartbeat interval.
    pub fn stream(
        &self,
        id: &Value,
        params: &Value,
        now: Instant,
        heartbeat_ms: u64,
    ) -> Result<(Stream, Value)> {
        if !self.push
            || !(1..=MAX_NUMBER).contains(&heartbeat_ms)
            || !(id.is_i64()
                || id
                    .as_str()
                    .is_some_and(|value| !value.is_empty() && value.len() <= 256))
        {
            return Err(invalid());
        }
        let start = self.start(params, now)?;
        let stream = Stream {
            identity: Arc::clone(&self.identity),
            id: id.clone(),
            cursor: start.cursor.into(),
            last: now,
            heartbeat_ms,
            ended: false,
        };
        let active = stream.active(start.gap);
        Ok((stream, active))
    }
}

impl Stream {
    fn notice(&self, name: &str, mut params: Value) -> Value {
        params["_meta"] = json!({SUBSCRIPTION_KEY:self.id});
        rpc::notification(&format!("notifications/events/{name}"), params)
    }

    fn active(&self, gap: bool) -> Value {
        self.notice(
            "active",
            json!({"cursor":self.cursor,"truncated":gap,"heartbeatMs":self.heartbeat_ms}),
        )
    }

    /// Recheck authorization before each event or heartbeat. A refusal
    /// terminates delivery. Return `None` while idle. An eviction advances
    /// to the earliest retained position with a new active notification.
    ///
    /// # Errors
    /// Refuses a different source, time moving backward or a closed stream.
    pub fn advance(
        &mut self,
        source: &Replay,
        now: Instant,
        authorized: bool,
    ) -> Result<Option<Value>> {
        if self.ended || !Arc::ptr_eq(&source.identity, &self.identity) || now < self.last {
            return Err(invalid());
        }
        if !authorized {
            self.ended = true;
            return Ok(Some(self.notice(
                "terminated",
                json!({"error":{"code":-32024,"message":"Forbidden"}}),
            )));
        }
        if source.saved.back().is_some_and(|last| last.occurred > now) {
            return Err(invalid());
        }
        let Some(index) = source.locate(&self.cursor) else {
            self.cursor.clone_from(&source.floor);
            self.last = now;
            return Ok(Some(self.active(true)));
        };
        if let Some(saved) = source.saved.get(index) {
            self.cursor.clone_from(&saved.after);
            let mut params = saved.event.clone();
            params["cursor"] = Value::String(self.cursor.clone());
            self.last = now;
            return Ok(Some(self.notice("event", params)));
        }
        if now.duration_since(self.last) >= Duration::from_millis(self.heartbeat_ms) {
            self.last = now;
            return Ok(Some(
                self.notice("heartbeat", json!({"cursor":self.cursor})),
            ));
        }
        Ok(None)
    }
}
