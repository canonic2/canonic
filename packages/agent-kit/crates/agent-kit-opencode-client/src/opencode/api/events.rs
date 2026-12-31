//! Live `OpenCode` events. Keep one listener set per trusted server and account.
//! The transport belongs to the caller. No event cursor can bridge a disconnect.
use super::{Api, Error, Request};
use serde_json::Value;
use std::{ops::ControlFlow, sync::Arc};

const CONNECTED: &str = "server.connected";

// The published notification schemas accept any non-null value. RPC,
// session and connection records still require structured data.
fn notification(kind: &str) -> bool {
    matches!(
        kind,
        "location.shutdown"
            | "models-dev.refreshed"
            | "integration.updated"
            | "provider.updated"
            | "model.updated"
            | "agent.updated"
            | "reference.updated"
            | "plugin.updated"
            | "command.updated"
            | "config.updated"
            | "skill.updated"
            | "websearch.updated"
            | "experimental.push.updated"
            | "artifact.updated"
    )
}

/// Raw private event, including any version-specific durable metadata.
pub struct Event(Value);

impl Event {
    /// # Errors
    /// Refuse malformed envelopes. Applications validate domain-specific data.
    pub fn parse(value: Value) -> Result<Self, Error> {
        let event = Self(value);
        let raw = event.raw();
        if !raw["id"].as_str().is_some_and(|id| id.starts_with("evt_"))
            || event.kind().is_empty()
            || raw["data"].is_null()
            || (!raw["data"].is_object() && !notification(event.kind()))
            || (!raw["metadata"].is_null() && !raw["metadata"].is_object())
            || (!raw["location"].is_null() && event.directory().is_none_or(str::is_empty))
            || (event.kind() != CONNECTED && !raw["created"].is_number())
            || (event.kind() == CONNECTED
                && !raw["data"]["stream"].is_null()
                && !raw["data"]["stream"].is_string())
            || (event.kind().starts_with("rpc.") && event.directory().is_none())
        {
            return Err(Error::Response);
        }
        Ok(event)
    }

    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.0
    }

    #[must_use]
    pub fn kind(&self) -> &str {
        self.0["type"].as_str().unwrap_or_default()
    }

    /// Optional server handle for follow-up subscriptions on this connection.
    #[must_use]
    pub fn stream(&self) -> Option<&str> {
        if self.kind() != CONNECTED {
            return None;
        }
        self.0["data"]["stream"].as_str()
    }

    #[must_use]
    pub fn directory(&self) -> Option<&str> {
        self.0["location"]["directory"].as_str()
    }
}

/// Select native or RPC events locally on the shared source. An empty native
/// list includes every event. A directory match compares server strings exactly.
#[derive(Default)]
pub struct Filter {
    types: Vec<String>,
    directory: Option<String>,
    rpc: bool,
}

impl Filter {
    #[must_use]
    pub fn native(types: &[&str]) -> Self {
        Self {
            types: types.iter().map(|s| String::from(*s)).collect(),
            ..Self::default()
        }
    }

    /// Select one local event name from a plugin contract.
    #[must_use]
    pub fn rpc(id: &str, name: &str) -> Self {
        Self {
            types: vec![format!("rpc.{id}.{name}")],
            rpc: true,
            directory: None,
        }
    }

    /// Restrict business events to one directory. Native subscribers still
    /// receive the connection marker so they can refresh their state.
    #[must_use]
    pub fn at(mut self, directory: &str) -> Self {
        self.directory = Some(directory.into());
        self
    }

    fn matches(&self, event: &Event) -> bool {
        if event.kind() == CONNECTED {
            return !self.rpc;
        }
        (self.types.is_empty() || self.types.iter().any(|name| name == event.kind()))
            && (self.directory.is_none() || self.directory.as_deref() == event.directory())
    }
}

/// The server source is volatile. Reload authoritative state on each new
/// connection, including when a previous source ended on a partial record.
pub enum Delivery<'a> {
    Event(&'a Event),
    Disconnected,
}

/// A subscription is active until cancelled, stopped by its callback or
/// disconnected. Retain its token to cancel it explicitly.
pub struct Subscription(Arc<()>);

type Handler<'a> = Box<dyn FnMut(Delivery<'_>) -> ControlFlow<()> + Send + 'a>;

struct Listener<'a> {
    token: Subscription,
    filter: Filter,
    accept: Handler<'a>,
}

/// Active listeners and the connection marker, never a business event backlog.
#[derive(Default)]
pub struct Subscribers<'a> {
    active: Vec<Listener<'a>>,
    epoch: Arc<()>,
    connected: Option<Event>,
}

/// Exactly one source per active set. A retired source cannot deliver to or
/// terminate a new set of subscribers.
pub struct Source {
    epoch: Arc<()>,
    #[cfg(feature = "sessions")]
    decoder: crate::sessions::sse::Decoder,
}

impl<'a> Subscribers<'a> {
    /// Start consuming. Only the first consumer gets a source to open.
    /// Callbacks run synchronously in registration order. Break to stop
    /// receiving events without affecting the other listeners.
    pub fn subscribe(
        &mut self,
        filter: Filter,
        mut accept: impl FnMut(Delivery<'_>) -> ControlFlow<()> + Send + 'a,
    ) -> (Subscription, Option<Source>) {
        let token = Subscription(Arc::default());
        if let Some(marker) = &self.connected
            && filter.matches(marker)
            && accept(Delivery::Event(marker)).is_break()
        {
            return (token, None);
        }
        let start = self.active.is_empty().then(|| {
            self.epoch = Arc::default();
            Source {
                epoch: self.epoch.clone(),
                #[cfg(feature = "sessions")]
                decoder: crate::sessions::sse::Decoder::default(),
            }
        });
        self.active.push(Listener {
            token: Subscription(token.0.clone()),
            filter,
            accept: Box::new(accept),
        });
        (token, start)
    }

    /// Return true only when the last listener left. Stop the transport then.
    #[must_use]
    pub fn cancel(&mut self, token: &Subscription) -> bool {
        let was_active = !self.active.is_empty();
        self.active.retain(|l| !Arc::ptr_eq(&l.token.0, &token.0));
        if self.active.is_empty() {
            self.connected = None;
            return was_active;
        }
        false
    }

    fn check(&self, epoch: &Arc<()>) -> Result<(), Error> {
        if self.active.is_empty() || !Arc::ptr_eq(&self.epoch, epoch) {
            return Err(Error::Transport);
        }
        Ok(())
    }

    fn end(&mut self) {
        self.connected = None;
        for mut listener in self.active.drain(..) {
            let _ = (listener.accept)(Delivery::Disconnected);
        }
    }

    fn dispatch(&mut self, value: Value) -> Result<bool, Error> {
        let event = Event::parse(value)?;
        let marker = event.kind() == CONNECTED;
        if marker != self.connected.is_none() {
            return Err(Error::Response);
        }
        self.active.retain_mut(|l| {
            !l.filter.matches(&event) || (l.accept)(Delivery::Event(&event)).is_continue()
        });
        if self.active.is_empty() {
            self.connected = None;
            return Ok(false);
        }
        if marker {
            self.connected = Some(event);
        }
        Ok(true)
    }
}

impl Api<'_> {
    /// Prepare the unfiltered shared stream. Authenticate it in the host.
    ///
    /// # Errors
    /// Refuse missing or incompatible routes.
    pub fn event_stream(&self) -> Result<Request, Error> {
        let request = self.prepare("event.subscribe", &[], Vec::new(), None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        Ok(request)
    }
}

impl Source {
    /// Deliver an already decoded event. Stop reading when this returns false.
    ///
    /// # Errors
    /// Malformed or out-of-sequence events end the source. Stale sources
    /// never affect the current listeners.
    pub fn deliver(&self, clients: &mut Subscribers<'_>, value: Value) -> Result<bool, Error> {
        clients.check(&self.epoch)?;
        clients.dispatch(value).inspect_err(|_| clients.end())
    }

    /// Feed raw SSE chunks from a successful response. Stop reading when
    /// this returns false. Do not mix framed and decoded delivery.
    ///
    /// # Errors
    /// Fail the whole stream on malformed frames or oversize records.
    #[cfg(feature = "sessions")]
    pub fn feed(&mut self, clients: &mut Subscribers<'_>, bytes: &[u8]) -> Result<bool, Error> {
        clients.check(&self.epoch)?;
        let mut reading = true;
        let result = self.decoder.feed(bytes, |frame| {
            let raw = crate::document::parse_json_value(&frame.data, true)
                .map_err(|_| crate::sessions::Error::Response)?;
            reading = clients
                .dispatch(raw)
                .map_err(|_| crate::sessions::Error::Response)?;
            if !reading {
                return Err(crate::sessions::Error::Response);
            }
            Ok(())
        });
        if reading && result.is_err() {
            clients.end();
            return Err(Error::Response);
        }
        Ok(reading)
    }

    /// End current subscriptions on EOF, connection failure, server overflow
    /// or host shutdown. Always call this when abandoning an active request.
    pub fn disconnect(self, clients: &mut Subscribers<'_>) {
        if clients.check(&self.epoch).is_ok() {
            clients.end();
        }
    }
}
