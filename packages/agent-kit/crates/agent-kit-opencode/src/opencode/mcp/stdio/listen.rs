//! Multiplex modern streams on one single-flight child. A watch never
//! borrows the process between reads. The host decides when to pump it.
use super::super::{Error, Lease};
use super::{Failure, Host, Stdio};
use crate::mcp::{
    events::{self, Feed, Notice, Request, Timing},
    subscription::{self, Event, Filter, Subscription},
};
use canonic_mcp_kit::rpc;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

const MAX_WATCHES: usize = 16;
const MAX_EVENTS: usize = 64;

enum Receiver {
    Changes(Subscription),
    Push(Box<Feed>),
}

impl Receiver {
    fn closed(&self) -> bool {
        match self {
            Self::Changes(stream) => stream.closed(),
            Self::Push(stream) => stream.closed(),
        }
    }
}

enum Item {
    Change(Event),
    Push(Result<Notice, events::Error>),
}

struct Inbox {
    receiver: Receiver,
    events: VecDeque<Item>,
}

#[derive(Default)]
pub(super) struct Streams(BTreeMap<u64, Weak<Mutex<Inbox>>>, VecDeque<u64>);

impl Streams {
    // A terminal response or opening rejection can omit subscription
    // metadata. The server's own requests have a separate ID space.
    pub(super) fn owns_reply(&self, frame: &Value) -> bool {
        frame.get("method").is_none()
            && frame["id"]
                .as_u64()
                .is_some_and(|id| self.0.contains_key(&id) || self.1.contains(&id))
    }

    pub(super) fn push(&mut self, frame: Value) -> Result<u64, Failure> {
        let id = subscription::id(&frame)
            .and_then(Value::as_u64)
            .ok_or(Failure::Unavailable)?;
        if self.1.contains(&id) {
            return Ok(id);
        }
        let handle = self.0.get(&id).ok_or(Failure::Unavailable)?;
        // An event may have been sent before our deferred cancellation.
        if let Some(inbox) = handle.upgrade() {
            let mut inbox = inbox.lock().map_err(|_| Failure::Unavailable)?;
            if inbox.events.len() >= MAX_EVENTS {
                return Err(Failure::Unavailable);
            }
            let event = match &mut inbox.receiver {
                Receiver::Changes(stream) => {
                    Item::Change(stream.receive(frame).map_err(|_| Failure::Unavailable)?)
                }
                Receiver::Push(stream) => Item::Push(stream.receive(frame, Instant::now())),
            };
            if inbox.receiver.closed() {
                self.0.remove(&id);
                remember(&mut self.1, id);
            }
            inbox.events.push_back(event);
        }
        Ok(id)
    }

    fn full(&self) -> bool {
        self.0
            .values()
            .filter(|slot| slot.strong_count() > 0)
            .count()
            >= MAX_WATCHES
    }

    pub(super) fn retire(&mut self) -> Vec<Value> {
        let mut cancel = Vec::new();
        self.0.retain(|&id, handle| {
            if handle.strong_count() > 0 {
                return true;
            }
            cancel.push(rpc::notification(
                "notifications/cancelled",
                json!({"requestId":id}),
            ));
            remember(&mut self.1, id);
            false
        });
        cancel
    }
}

fn remember(closed: &mut VecDeque<u64>, id: u64) {
    if closed.len() >= MAX_EVENTS {
        let _ = closed.pop_front();
    }
    closed.push_back(id);
}

/// A subscription handle bound to its original lease. Closing it sends
/// cancellation. Drop invalidates the lists and defers cancellation to
/// the next exchange or termination of the child.
pub struct Watch<'a, H: Host> {
    lease: &'a Lease<Stdio<H>>,
    inbox: Arc<Mutex<Inbox>>,
    id: u64,
}

impl<H: Host> Lease<Stdio<H>> {
    /// Write a listen request. Read its acknowledgment with `receive`.
    ///
    /// # Errors
    /// Refuses unsupported peers, invalid filters, busy connections,
    /// excessive subscriptions and write failures.
    pub fn listen(&self, filter: Filter, timeout: Duration) -> Result<Watch<'_, H>, Error> {
        self.open_watch(timeout, |client| {
            let (subscription, frame) = client.subscribe(filter).map_err(|_| Error::Settings)?;
            Ok((Receiver::Changes(subscription), frame))
        })
    }

    /// Start a named push stream on this child. The host pumps the pipe
    /// and chooses whether to resume after a gap.
    ///
    /// # Errors
    /// Rejects unapproved or unsupported requests and failed writes.
    pub fn watch_event(
        &self,
        request: Request<'_>,
        timing: Timing,
        timeout: Duration,
        approve: impl FnOnce(&Value, Request<'_>) -> bool,
    ) -> Result<EventWatch<'_, H>, Error> {
        self.open_watch(timeout, |client| {
            let (feed, frame) = client
                .event_stream(request, timing, Instant::now(), approve)
                .map_err(|error| {
                    if error.code == "denied" {
                        Error::Denied
                    } else {
                        Error::Settings
                    }
                })?;
            Ok((Receiver::Push(Box::new(feed)), frame))
        })
        .map(EventWatch)
    }

    fn open_watch(
        &self,
        timeout: Duration,
        prepare: impl FnOnce(
            &mut super::super::pool::Session<Stdio<H>>,
        ) -> Result<(Receiver, Value), Error>,
    ) -> Result<Watch<'_, H>, Error> {
        if timeout.is_zero() {
            return Err(Error::Settings);
        }
        let result = self.with_client(|client| {
            if client.channel().0.channel.streams.full() {
                return Err(Error::Busy);
            }
            let (receiver, frame) = prepare(client)?;
            let id = frame["id"].as_u64().ok_or(Error::Settings)?;
            let channel = &mut client.channel().0.channel;
            let inbox = Arc::new(Mutex::new(Inbox {
                receiver,
                events: VecDeque::new(),
            }));
            channel
                .transfer(timeout, Some(frame), None)
                .map_err(|_| Error::Delivery)?;
            channel.streams.0.insert(id, Arc::downgrade(&inbox));
            Ok(Watch {
                lease: self,
                inbox,
                id,
            })
        })?;
        if matches!(result, Err(Error::Delivery)) {
            self.revoke();
        }
        result
    }
}

impl<H: Host> Watch<'_, H> {
    /// Take an event collected during another call without reading the pipe.
    ///
    /// # Errors
    /// Refuses inactive leases and subscriptions.
    pub fn queued(&self) -> Result<Option<Event>, Error> {
        self.pop()?.map(Item::change).transpose()
    }

    fn pop(&self) -> Result<Option<Item>, Error> {
        if self.lease.is_closed() {
            return Err(Error::Closed);
        }
        let mut slot = self.inbox.lock().map_err(|_| Error::Closed)?;
        if let Some(event) = slot.events.pop_front() {
            return Ok(Some(event));
        }
        if slot.receiver.closed() {
            return Err(Error::Closed);
        }
        if let Receiver::Push(feed) = &slot.receiver
            && feed.remaining(Instant::now()).is_zero()
        {
            return Err(Error::Event(events::Error::Silence));
        }
        Ok(None)
    }

    /// Flush cancellations for dropped watches immediately. An overlapping
    /// exchange leaves cleanup to the next operation.
    ///
    /// # Errors
    /// A failed write retires the child. Never retry a partial write.
    pub fn cancel(self, timeout: Duration) -> Result<(), Error> {
        let lease = self.lease;
        drop(self);
        if timeout.is_zero() {
            return Err(Error::Settings);
        }
        let result = lease.with_client(|client| {
            client
                .channel()
                .0
                .channel
                .transfer(timeout, None, None)
                .map(|_| ())
                .map_err(|_| Error::Delivery)
        })?;
        if result.is_err() {
            lease.revoke();
        }
        result
    }

    /// Wait for an event while this child is idle. Ordinary replies and
    /// events from other streams cannot satisfy the wait.
    ///
    /// # Errors
    /// Refuses overlap. A read timeout retires the child because a partial
    /// line may already have been consumed. Use `queued` for polling.
    pub fn receive(&mut self, timeout: Duration) -> Result<Event, Error> {
        self.next(timeout)?.change()
    }

    fn next(&mut self, timeout: Duration) -> Result<Item, Error> {
        if let Some(event) = self.pop()? {
            return Ok(event);
        }
        if timeout.is_zero() {
            return Err(Error::Settings);
        }
        let result = self.lease.with_client(|client| {
            if let Some(event) = self.pop()? {
                return Ok(event);
            }
            let timeout = match &self.inbox.lock().map_err(|_| Error::Closed)?.receiver {
                Receiver::Changes(_) => timeout,
                Receiver::Push(feed) => timeout.min(feed.remaining(Instant::now())),
            };
            if timeout.is_zero() {
                return Err(Error::Event(events::Error::Silence));
            }
            let channel = &mut client.channel().0.channel;
            let (_, notices) = channel
                .transfer(timeout, None, Some(self.id))
                .map_err(|_| Error::Delivery)?;
            for frame in notices {
                if let Some(method) = frame["method"].as_str() {
                    client.notify(method);
                }
            }
            self.pop()?.ok_or(Error::Delivery)
        })?;
        if matches!(result, Err(Error::Delivery)) {
            self.lease.revoke();
        }
        result
    }
}

impl Item {
    fn change(self) -> Result<Event, Error> {
        match self {
            Self::Change(change) => Ok(change),
            Self::Push(_) => Err(Error::Delivery),
        }
    }
    fn notice(self) -> Result<Notice, Error> {
        match self {
            Self::Push(result) => result.map_err(Error::Event),
            Self::Change(_) => Err(Error::Delivery),
        }
    }
}

/// A named event stream. Drop to defer cancellation to the next exchange.
pub struct EventWatch<'a, H: Host>(Watch<'a, H>);

impl<H: Host> EventWatch<'_, H> {
    /// Drain a notice received during another operation.
    ///
    /// # Errors
    /// Returns a stream refusal, expiry or closed lease.
    pub fn queued(&self) -> Result<Option<Notice>, Error> {
        self.0.pop()?.map(Item::notice).transpose()
    }
    /// Pump the child until the next notice, respecting heartbeat limits.
    ///
    /// # Errors
    /// Refuses overlapping reads. A partial read or timeout during a
    /// transfer retires the child.
    pub fn receive(&mut self, timeout: Duration) -> Result<Notice, Error> {
        self.0.next(timeout)?.notice()
    }
    /// Flush cancellation immediately if idle.
    ///
    /// # Errors
    /// Returns a channel error on busy or failed delivery.
    pub fn cancel(self, timeout: Duration) -> Result<(), Error> {
        self.0.cancel(timeout)
    }
}
