//! Local delivery for an explicitly approved automation. Normalize calendar
//! instants, time zones, durations and expiry in the host. The workflow store
//! serializes claims per occurrence, including after a process restart.
//! This module never evaluates code, sends a prompt or starts a shell.
use super::{Api, Error, Value, lifecycle::Expiry};
use crate::dispatch::workflow::{Definition, Kind, Run, Step, Store, Trigger, schedule::Interval};
use serde_json::json;
use std::num::NonZeroU64;
pub mod code;

/// Host-resolved schedule in absolute milliseconds. The approval covers
/// both the original payload and this interpretation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    Once { at: u64 },
    Every { first: u64, interval: NonZeroU64 },
    Cron { first: u64 },
    Event,
}

/// A host-authenticated delivery. Event IDs must be stable across retries.
/// A manual key must be unique for every intentional invocation.
pub enum Delivery<'a> {
    Manual(&'a str),
    Timer(u64),
    /// Supply the authenticated server name separately from the
    /// received event. Check the principal, session and scope in the host.
    Subscription {
        server: &'a str,
        record: &'a crate::mcp::events::Record,
    },
    Event {
        server: &'a str,
        event: &'a str,
        key: &'a str,
        data: Value,
    },
}

pub struct Plan {
    definition: Definition,
    schedule: Schedule,
    expires: Option<u64>,
    expiry: Expiry,
}

impl Plan {
    /// Validate the original create payload, bind its immutable action,
    /// then ask the host to approve the full definition. For an MCP event
    /// watch the host must confirm the live session subscription and origin.
    /// Resolve any expiry in the same clock as the timer.
    ///
    /// # Errors
    /// Refuses unmatched schedules, missing expiration conversions, implicit
    /// host scope and unapproved actions.
    pub fn new(
        api: &Api<'_>,
        name: &str,
        version: &str,
        payload: Value,
        schedule: Schedule,
        expires: Option<u64>,
        approve: impl FnOnce(&Value, Schedule, Option<u64>) -> bool,
    ) -> Result<Self, Error> {
        api.component("Automation.CreatePayload")?.check(&payload)?;
        let trigger = &payload["trigger"];
        let action = &payload["action"];
        let kind = match action["type"].as_str() {
            Some("prompt") => Kind::Agent,
            Some("shell") => Kind::Shell,
            Some("code") => Kind::Code,
            _ => return Err(Error::Parameters),
        };
        let scope = payload["sessionID"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty());
        if name.trim().is_empty()
            || version.trim().is_empty()
            || payload.get("expires").is_some() != expires.is_some()
            || (!scope
                && payload["directory"]
                    .as_str()
                    .is_none_or(|s| s.trim().is_empty()))
            || (!scope
                && (schedule == Schedule::Event
                    || (kind == Kind::Agent && !action["to"]["session"].is_string())))
            || !matches!(
                (trigger["type"].as_str(), schedule),
                (Some("at"), Schedule::Once { .. })
                    | (Some("every"), Schedule::Every { .. })
                    | (Some("cron"), Schedule::Cron { .. })
                    | (Some("event"), Schedule::Event)
            )
            || !approve(&payload, schedule, expires)
        {
            return Err(Error::Parameters);
        }
        Ok(Self {
            definition: Definition {
                name: name.into(),
                version: version.into(),
                steps: vec![Step {
                    name: "action".into(),
                    kind,
                    arguments: payload,
                }],
            },
            schedule,
            expires,
            expiry: Expiry::Exclusive,
        })
    }

    /// Opt into the approved expiry policy for this definition version.
    /// The default is exclusive. Grace applies only to scheduled timers.
    #[must_use]
    pub fn with_expiry(mut self, policy: Expiry) -> Self {
        self.expiry = policy;
        self
    }

    /// Find the next occurrence strictly after the supplied cursor. With
    /// no cursor this returns the first slot. Pass the last due time to
    /// catch up or the current clock to skip missed intervals. Cron lookup
    /// uses the host's calendar and daylight-saving rules.
    ///
    /// # Errors
    /// Rejects overflow or a non-advancing calendar.
    pub fn next(
        &self,
        after: Option<u64>,
        calendar: impl FnOnce(&Value, u64) -> Result<u64, Error>,
    ) -> Result<Option<u64>, Error> {
        let due = match self.schedule {
            Schedule::Event => return Ok(None),
            Schedule::Once { at } if after.is_some_and(|last| last >= at) => return Ok(None),
            Schedule::Once { at } => at,
            Schedule::Every { first, interval } => Interval {
                first_ms: first,
                period_ms: interval,
            }
            .next(after)
            .ok_or(Error::Parameters)?,
            Schedule::Cron { first } => {
                if let Some(last) = after.filter(|last| *last >= first) {
                    let next = calendar(&self.definition.steps[0].arguments["trigger"], last)?;
                    if next <= last {
                        return Err(Error::Parameters);
                    }
                    next
                } else {
                    first
                }
            }
        };
        Ok((!self.expiry.beyond(due, self.expires)).then_some(due))
    }

    /// Persist a delivery once per automation name and trigger key.
    /// Pass the last committed code state in `state` and use identical input
    /// when redelivering. For timers supply the previous scheduler cursor,
    /// not the wall clock. The host serializes occurrences that share state.
    ///
    /// Use the returned run with `Store::execute` to claim before executing
    /// the typed action. Apply the host deadline and sandbox inside that
    /// handler. A running receipt after a crash requires reconciliation.
    ///
    /// # Errors
    /// Rejects expired, early, out-of-order, unrelated or conflicting
    /// deliveries and propagates storage failures.
    pub fn deliver(
        &self,
        store: &Store,
        delivery: Delivery<'_>,
        state: Value,
        now: u64,
        cursor: Option<u64>,
        calendar: impl FnOnce(&Value, u64) -> Result<u64, Error>,
    ) -> Result<Run, Error> {
        let due = if let Delivery::Timer(slot) = &delivery {
            Some(*slot)
        } else {
            None
        };
        if self.expiry.elapsed(due, now, self.expires) {
            return Err(Error::Parameters);
        }
        let source = &self.definition.steps[0].arguments["trigger"];
        let (key, trigger, event) = match delivery {
            Delivery::Manual(key) if self.schedule != Schedule::Event && !key.trim().is_empty() => {
                (format!("manual:{key}"), Trigger::Manual, Value::Null)
            }
            Delivery::Timer(due) => {
                if due > now || self.next(cursor, calendar)? != Some(due) {
                    return Err(Error::Parameters);
                }
                (
                    format!("timer:{due}"),
                    Trigger::Scheduled { due_ms: due },
                    Value::Null,
                )
            }
            Delivery::Subscription { server, record }
                if self.schedule == Schedule::Event
                    && source["server"] == server
                    && source["event"] == record.name()
                    && source.get("args").map_or_else(
                        || {
                            record
                                .arguments()
                                .as_object()
                                .is_some_and(serde_json::Map::is_empty)
                        },
                        |args| args == record.arguments(),
                    ) =>
            {
                (
                    format!("event:{}", record.event_id()),
                    Trigger::McpEvent,
                    record.data().clone(),
                )
            }
            Delivery::Event {
                server,
                event,
                key,
                data,
            } if self.schedule == Schedule::Event
                && !key.trim().is_empty()
                && source["server"] == server
                && source["event"] == event =>
            {
                (format!("event:{key}"), Trigger::McpEvent, data)
            }
            _ => return Err(Error::Parameters),
        };
        let mut input = json!({});
        input["state"] = state;
        input["event"] = event;
        store
            .start(self.definition.clone(), &key, trigger, input, now)
            .map_err(|_| Error::Transport)
    }
}
