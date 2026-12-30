use super::{CHANGED, Duration, Instant, PreparedSchema, Request, Timing, Value, bounded, json};
use crate::mcp::subscription::{Pending, id};
use canonic_mcp_kit::rpc;
use std::sync::{Arc, LazyLock};

/// The remote message and data may contain private or untrusted text.
#[derive(serde::Deserialize)]
pub struct Fault {
    pub code: i64,
    pub message: String,
    pub data: Option<serde_json::Map<String, Value>>,
}

/// One accepted payload with its subscription arguments. The host binds
/// this to the authenticated principal and server, never a server-supplied ID.
pub struct Record {
    name: String,
    arguments: Arc<Value>,
    event_id: String,
    timestamp: String,
    data: Value,
    cursor: Option<String>,
}

impl Record {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
    #[must_use]
    pub fn arguments(&self) -> &Value {
        &self.arguments
    }
    #[must_use]
    pub fn event_id(&self) -> &str {
        &self.event_id
    }
    #[must_use]
    pub fn timestamp(&self) -> &str {
        &self.timestamp
    }
    #[must_use]
    pub fn data(&self) -> &Value {
        &self.data
    }
    #[must_use]
    pub fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }
}

pub enum Notice {
    Active {
        cursor: Option<String>,
        truncated: bool,
        heartbeat: Duration,
    },
    Event(Record),
    Heartbeat {
        cursor: Option<String>,
    },
    Warning(Fault),
    Terminated(Fault),
    /// Wrong event name or invalid event data. Never advance a durable
    /// cursor or run an automation on the strength of a dropped message.
    Dropped,
    Complete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid event stream or correlation")]
    Protocol,
    #[error("event stream closed")]
    Closed,
    #[error("event stream heartbeat expired")]
    Silence,
    #[error("event headers changed before activation")]
    Headers,
    #[error("event subscription rejected")]
    Rejected(i64),
    #[error("event stream failed")]
    Remote(i64),
    #[error("event stream unavailable")]
    Delivery,
    #[error("event subscription denied")]
    Denied,
}

/// A single authenticated stream. The host owns routing and cancellation.
pub struct Feed {
    pending: Pending,
    id: Value,
    name: String,
    arguments: Arc<Value>,
    payload: PreparedSchema,
    last: Instant,
    silence: Duration,
    missed: u32,
    active: bool,
    closed: bool,
}

pub(super) fn cursor(params: &Value) -> Result<Option<String>, Error> {
    match &params["cursor"] {
        Value::Null => Ok(None),
        Value::String(value) => Ok(Some(value.clone())),
        _ => Err(Error::Protocol),
    }
}

pub(super) fn timestamp(value: &Value) -> bool {
    static SCHEMA: LazyLock<Option<PreparedSchema>> = LazyLock::new(|| {
        PreparedSchema::new(&json!({"type":"string",
            "pattern":concat!(
                "^[0-9]{4}-(0[1-9]|1[012])-(0[1-9]|[12][0-9]|3[01])T",
                "([01][0-9]|2[0-3]):[0-5][0-9](:[0-5][0-9]([.][0-9]+)?)?",
                "(Z|[+-](0[0-9]|1[0-4]):[0-5][0-9])$"
            )
        }))
        .ok()
    });
    SCHEMA
        .as_ref()
        .is_some_and(|schema| schema.validate(value).is_ok())
}

impl Feed {
    pub(super) fn new(
        sequence: u64,
        request: Request<'_>,
        payload: PreparedSchema,
        timing: Timing,
        now: Instant,
        pending: Pending,
    ) -> Self {
        Self {
            pending,
            id: sequence.into(),
            name: request.name.into(),
            arguments: Arc::new(request.arguments.clone()),
            payload,
            last: now,
            silence: timing.initial,
            missed: timing.missed,
            active: false,
            closed: false,
        }
    }

    #[must_use]
    pub fn id(&self) -> &Value {
        &self.id
    }

    #[must_use]
    pub fn closed(&self) -> bool {
        self.closed
    }

    /// Stop a multiplexed request. For HTTP, drop the response stream.
    #[must_use]
    pub fn cancel(self) -> Option<Value> {
        (!self.closed)
            .then(|| rpc::notification("notifications/cancelled", json!({"requestId":self.id})))
    }

    /// Set the transport's next read deadline from the remaining silence.
    /// Zero means stop even if another frame arrives later.
    #[must_use]
    pub fn remaining(&self, now: Instant) -> Duration {
        if self.closed {
            return Duration::ZERO;
        }
        now.checked_duration_since(self.last)
            .map_or(Duration::ZERO, |elapsed| {
                self.silence.saturating_sub(elapsed)
            })
    }

    /// Accept a single demultiplexed frame. Persist a cursor only after
    /// handling the corresponding delivery and any replay gap.
    ///
    /// # Errors
    /// Closes on expiry, bad framing, a foreign subscription, a repeated
    /// activation without a gap or a protocol refusal. A gap resets the
    /// cursor and heartbeat on this same stream.
    pub fn receive(&mut self, frame: Value, now: Instant) -> Result<Notice, Error> {
        if self.closed {
            return Err(Error::Closed);
        }
        let result = if self.remaining(now).is_zero() {
            Err(Error::Silence)
        } else {
            self.handle(frame)
        };
        self.closed = matches!(
            &result,
            Err(_) | Ok(Notice::Complete | Notice::Terminated(_))
        );
        self.last = now;
        result
    }

    fn handle(&mut self, frame: Value) -> Result<Notice, Error> {
        bounded(&frame).map_err(|_| Error::Protocol)?;
        if id(&frame) != Some(&self.id) {
            return Err(Error::Protocol);
        }
        let (method, mut params) = match rpc::classify(frame).map_err(|_| Error::Protocol)? {
            rpc::Message::Notification { method, params } => (method, params),
            rpc::Message::Response {
                outcome: Some(Ok(result)),
                ..
            } if self.active && result["resultType"] == "complete" => return Ok(Notice::Complete),
            rpc::Message::Response {
                outcome: Some(Err(reason)),
                ..
            } => {
                let code = reason["code"].as_i64().ok_or(Error::Protocol)?;
                if code == i64::from(rpc::HEADER_MISMATCH) {
                    self.pending.record(CHANGED);
                    if !self.active {
                        return Err(Error::Headers);
                    }
                }
                return Err(
                    if !self.active && matches!(code, -32601 | -32602 | -32023 | -32024 | -32026) {
                        Error::Rejected(code)
                    } else {
                        Error::Remote(code)
                    },
                );
            }
            _ => return Err(Error::Protocol),
        };
        match method.as_str() {
            "notifications/events/active" => {
                let heartbeat = Duration::from_millis(
                    params["heartbeatMs"]
                        .as_u64()
                        .filter(|v| *v > 0)
                        .ok_or(Error::Protocol)?,
                );
                let truncated = params
                    .get("truncated")
                    .map_or(Some(false), Value::as_bool)
                    .ok_or(Error::Protocol)?;
                if self.active && !truncated {
                    return Err(Error::Protocol);
                }
                self.silence = heartbeat.checked_mul(self.missed).ok_or(Error::Protocol)?;
                self.active = true;
                Ok(Notice::Active {
                    cursor: cursor(&params)?,
                    truncated,
                    heartbeat,
                })
            }
            "notifications/events/heartbeat" if self.active => Ok(Notice::Heartbeat {
                cursor: cursor(&params)?,
            }),
            "notifications/events/event" if self.active => {
                Record::decode(&self.name, &self.arguments, &self.payload, params)
            }
            "notifications/events/error" | "notifications/events/terminated" => {
                let error = params.get_mut("error").ok_or(Error::Protocol)?.take();
                let fault = serde_json::from_value(error).map_err(|_| Error::Protocol)?;
                Ok(if method == "notifications/events/error" {
                    Notice::Warning(fault)
                } else {
                    Notice::Terminated(fault)
                })
            }
            _ => Err(Error::Protocol),
        }
    }
}

impl Record {
    pub(super) fn decode(
        name: &str,
        arguments: &Arc<Value>,
        payload: &PreparedSchema,
        mut params: Value,
    ) -> Result<Notice, Error> {
        let Some(key) = params["eventId"].as_str().filter(|s| !s.trim().is_empty()) else {
            return Ok(Notice::Dropped);
        };
        if params["name"] != name
            || !timestamp(&params["timestamp"])
            || !params["data"].is_object()
            || payload.validate(&params["data"]).is_err()
        {
            return Ok(Notice::Dropped);
        }
        Ok(Notice::Event(Record {
            name: name.to_owned(),
            arguments: Arc::clone(arguments),
            event_id: key.to_owned(),
            timestamp: params["timestamp"].as_str().ok_or(Error::Protocol)?.into(),
            cursor: cursor(&params)?,
            data: params["data"].take(),
        }))
    }
}
