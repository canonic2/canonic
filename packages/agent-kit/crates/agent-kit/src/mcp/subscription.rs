//! One modern subscription. The host multiplexes stdio by subscription
//! ID or binds this object to one dedicated HTTP response stream.
use super::{Catalog, Changes, Connection, Result, Value, Wire, bounded, invalid, json};
use canonic_mcp_kit::{
    rpc,
    subscription::{MAX_FILTER_BYTES, MAX_RESOURCE_SUBSCRIPTIONS, SUBSCRIPTION_KEY},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

/// Keep only the pending classes. No catalog lock is held across I/O or a
/// host callback, so a reader can signal a change during a tool review.
#[derive(Default, Clone)]
pub(super) struct Pending(Arc<Mutex<Changes>>);

impl Pending {
    fn lock(&self) -> std::sync::MutexGuard<'_, Changes> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn take(&self) -> Changes {
        std::mem::take(&mut *self.lock())
    }

    pub(super) fn affects(&self, catalog: Catalog) -> bool {
        self.lock().affects(catalog)
    }

    pub(super) fn record(&self, method: &str) {
        self.lock().record(method);
    }
}

/// Request only events the application intends to handle. A URI is a
/// disclosure to the server and must be independently approved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the four catalog subscriptions are independent MCP wire flags"
)]
pub struct Filter {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub tools_list_changed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub prompts_list_changed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub resources_list_changed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub events_list_changed: bool,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub resource_subscriptions: BTreeSet<String>,
}

impl Filter {
    fn check(&self) -> Result<()> {
        if self.resource_subscriptions.len() > MAX_RESOURCE_SUBSCRIPTIONS
            || canonic_mcp_kit::json::encode(self, MAX_FILTER_BYTES).is_err()
            || self
                .resource_subscriptions
                .iter()
                .any(|uri| canonic_mcp_kit::resource::validate_uri(uri).is_err())
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn permits(&self, other: &Self) -> bool {
        (!other.tools_list_changed || self.tools_list_changed)
            && (!other.prompts_list_changed || self.prompts_list_changed)
            && (!other.resources_list_changed || self.resources_list_changed)
            && (!other.events_list_changed || self.events_list_changed)
            && other
                .resource_subscriptions
                .is_subset(&self.resource_subscriptions)
    }

    /// Mark affected lists stale when a stream is interrupted. A resource
    /// update is separate from a resources list change.
    fn invalidate(&self, pending: &Pending) {
        let mut changes = pending.lock();
        for (active, method) in [
            (self.tools_list_changed, TOOLS),
            (self.prompts_list_changed, PROMPTS),
            (self.resources_list_changed, RESOURCES),
            (self.events_list_changed, super::events::CHANGED),
        ] {
            if active {
                changes.record(method);
            }
        }
    }
}

const TOOLS: &str = "notifications/tools/list_changed";
const PROMPTS: &str = "notifications/prompts/list_changed";
const RESOURCES: &str = "notifications/resources/list_changed";
const ACK: &str = "notifications/subscriptions/acknowledged";

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// Actual filter, possibly narrower than requested.
    Acknowledged(Filter),
    /// The originating client's snapshot is already invalidated.
    ListChanged(&'static str),
    ResourceUpdated(String),
    Closed,
}

/// The ID to use for routing before parsing a stream record. A plain
/// response may belong to another RPC. Match only live subscription IDs.
#[must_use]
pub fn id(frame: &Value) -> Option<&Value> {
    if frame.get("method").is_some() {
        frame["params"]["_meta"].get(SUBSCRIPTION_KEY)
    } else {
        frame.get("id")
    }
}

enum Phase {
    Pending,
    Listening(Filter),
    Closed,
}

/// A single stream. Closing it, dropping it or losing a frame invalidates
/// the watched lists on the originating client. It cannot affect a replacement.
pub struct Subscription {
    pending: Pending,
    id: Value,
    requested: Filter,
    phase: Phase,
}

impl<W: Wire> super::Client<Connection<W>> {
    /// Reserve the next connection ID and prepare one listen request on a
    /// negotiated modern connection. Send it once on this transport.
    ///
    /// # Errors
    /// Refuses legacy peers, excessive filters, invalid URIs and failed connections.
    pub fn subscribe(&mut self, filter: Filter) -> Result<(Subscription, Value)> {
        filter.check()?;
        let (sequence, request) = self.transport.listen_frame(&filter)?;
        Ok((
            Subscription {
                pending: self.pending.clone(),
                id: sequence.into(),
                requested: filter,
                phase: Phase::Pending,
            },
            request,
        ))
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.close();
    }
}

impl Subscription {
    fn close(&mut self) {
        match std::mem::replace(&mut self.phase, Phase::Closed) {
            Phase::Pending => self.requested.invalidate(&self.pending),
            Phase::Listening(filter) => filter.invalidate(&self.pending),
            Phase::Closed => {}
        }
    }
    #[must_use]
    pub fn id(&self) -> &Value {
        &self.id
    }

    #[must_use]
    pub fn requested(&self) -> &Filter {
        &self.requested
    }

    #[must_use]
    pub fn closed(&self) -> bool {
        matches!(self.phase, Phase::Closed)
    }

    /// End a stdio subscription. For HTTP, drop its response body instead.
    #[must_use]
    pub fn cancel(self) -> Option<Value> {
        (!self.closed())
            .then(|| rpc::notification("notifications/cancelled", json!({"requestId":self.id})))
    }

    /// Feed one complete, demultiplexed frame. On error the
    /// watched catalogs are invalidated. Reconnect explicitly. Never assume delivery
    /// continued through a gap.
    ///
    /// # Errors
    /// Retires the subscription on a foreign ID, a missing or repeated
    /// acknowledgment, a wider filter, an unexpected event or a bad terminal reply.
    pub fn receive(&mut self, frame: Value) -> Result<Event> {
        let result = self.handle(frame);
        match &result {
            Ok(Event::Closed) | Err(_) => self.close(),
            Ok(Event::ListChanged(method)) => self.pending.record(method),
            _ => {}
        }
        result
    }

    fn handle(&mut self, frame: Value) -> Result<Event> {
        let phase = &self.phase;
        bounded(&frame)?;
        if id(&frame) != Some(&self.id) {
            return Err(invalid());
        }
        let (method, params) = match rpc::classify(frame).map_err(|_| invalid())? {
            rpc::Message::Notification { method, params } => (method, params),
            rpc::Message::Response {
                outcome: Some(Ok(result)),
                ..
            } if matches!(phase, Phase::Listening(_))
                && result["resultType"] == "complete"
                && result["_meta"][SUBSCRIPTION_KEY] == self.id =>
            {
                return Ok(Event::Closed);
            }
            _ => return Err(invalid()),
        };
        let Phase::Listening(filter) = phase else {
            if !matches!(phase, Phase::Pending) || method != ACK {
                return Err(invalid());
            }
            let raw = &params["notifications"];
            if raw["resourceSubscriptions"]
                .as_array()
                .is_some_and(|uris| uris.len() > MAX_RESOURCE_SUBSCRIPTIONS)
                || canonic_mcp_kit::json::encode(raw, MAX_FILTER_BYTES).is_err()
            {
                return Err(invalid());
            }
            let accepted: Filter = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
            accepted.check()?;
            if !self.requested.permits(&accepted) {
                return Err(invalid());
            }
            self.phase = Phase::Listening(accepted.clone());
            return Ok(Event::Acknowledged(accepted));
        };
        let event = match method.as_str() {
            TOOLS if filter.tools_list_changed => Event::ListChanged(TOOLS),
            PROMPTS if filter.prompts_list_changed => Event::ListChanged(PROMPTS),
            RESOURCES if filter.resources_list_changed => Event::ListChanged(RESOURCES),
            super::events::CHANGED if filter.events_list_changed => {
                Event::ListChanged(super::events::CHANGED)
            }
            "notifications/resources/updated" => {
                let uri = params["uri"]
                    .as_str()
                    .filter(|uri| filter.resource_subscriptions.contains(*uri))
                    .ok_or_else(invalid)?;
                Event::ResourceUpdated(uri.into())
            }
            _ => return Err(invalid()),
        };
        Ok(event)
    }
}
