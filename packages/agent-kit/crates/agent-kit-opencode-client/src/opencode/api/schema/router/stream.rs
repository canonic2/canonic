//! Bounded, host-driven SSE for live notifications and durable session reads.
//! Use a distinct sink per authorized connection. Supply only events the
//! principal is allowed to see. Type filters confer no permission.
use super::{Admitted, Api, Body, Error, Media, Output, Reply};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const LIMIT: usize = 1024 * 1024;
const MAX_SEQ: u64 = 9_007_199_254_740_991;

pub(super) fn item_schema(api: &Api<'_>, media: &Value) -> Result<Option<Body>, Error> {
    let data = &media["schema"]["properties"]["data"];
    let encoded = match data.get("$ref") {
        Some(reference) => {
            let name = reference
                .as_str()
                .and_then(|text| text.strip_prefix("#/components/schemas/"))
                .filter(|s| crate::opencode::api::segment(s))
                .ok_or(Error::Catalog)?;
            api.components.get(name).ok_or(Error::Catalog)?
        }
        None => data,
    };
    if encoded["contentMediaType"] != "application/json" {
        return Ok(None);
    }
    api.compile(&encoded["contentSchema"]).map(Some)
}

struct Sink {
    body: Body,
    closed: bool,
}

impl Sink {
    fn send(&mut self, item: &Value, write: impl FnOnce(&[u8]) -> bool) -> Result<(), Error> {
        if self.closed {
            return Err(Error::Transport);
        }
        self.body.check(item).map_err(|_| Error::Response)?;
        let mut frame = b"data: ".to_vec();
        serde_json::to_writer(&mut frame, item).map_err(|_| Error::Response)?;
        frame.extend_from_slice(b"\n\n");
        if frame.len() > LIMIT || !write(&frame) {
            self.closed = true;
            return Err(Error::Transport);
        }
        Ok(())
    }
}

impl Admitted<'_> {
    fn sink(&self, operation: &str) -> Result<Sink, Error> {
        if self.request.route.operation != operation {
            return Err(Error::Operation);
        }
        match self.endpoint.replies.get(&200) {
            Some(Media::Events(Some(body))) => Ok(Sink {
                body: body.clone(),
                closed: false,
            }),
            _ => Err(Error::Catalog),
        }
    }

    /// Open a volatile event stream for the requested types. Send a new
    /// connection marker before any business event.
    ///
    /// # Errors
    /// Refuses other operations and untyped streams.
    pub fn subscribe(self) -> Result<Reply<Live>, Error> {
        let sink = self.sink("event.subscribe")?;
        let types = self
            .request
            .query
            .iter()
            .filter(|(name, _)| name == "types")
            .map(|(_, value)| value.clone())
            .collect();
        self.finish(Reply {
            status: 200,
            body: Output::Events(Live {
                sink,
                types,
                connected: false,
            }),
        })
    }

    /// Capture the highest stored sequence for this session, or `None` for
    /// an empty log. Read committed events after the exclusive query cursor.
    ///
    /// # Errors
    /// Refuses unknown operations, untyped streams, invalid query values,
    /// or a cursor beyond the captured watermark.
    pub fn session_log(self, through: Option<u64>) -> Result<Reply<Log>, Error> {
        let sink = self.sink("experimental.session.log")?;
        let session = self
            .request
            .route
            .ids
            .get("sessionID")
            .ok_or(Error::Catalog)?
            .clone();
        let mut after = None;
        let mut follow = false;
        for (key, value) in self.request.query {
            match (key.as_str(), value.as_str()) {
                ("follow", "true") => follow = true,
                ("follow", "false") => follow = false,
                ("after", n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                    after = Some(n.parse::<u64>().map_err(|_| Error::Parameters)?);
                }
                _ => return Err(Error::Parameters),
            }
        }
        if through.is_some_and(|n| n > MAX_SEQ) || after > through {
            return Err(Error::Parameters);
        }
        self.finish(Reply {
            status: 200,
            body: Output::Events(Log {
                sink,
                session,
                through,
                after,
                follow,
                synced: false,
            }),
        })
    }
}

pub struct Live {
    sink: Sink,
    types: BTreeSet<String>,
    connected: bool,
}

impl Live {
    /// Publish the caller's private envelope. Return false for a filtered
    /// notification. Every subscriber receives the connection marker.
    ///
    /// # Errors
    /// Rejects malformed and out-of-order messages. Discard the connection
    /// on overflow or a failed write. There is no replay buffer.
    pub fn publish(
        &mut self,
        event: &Value,
        write: impl FnOnce(&[u8]) -> bool,
    ) -> Result<bool, Error> {
        if self.sink.closed {
            return Err(Error::Transport);
        }
        let kind = event["type"].as_str().ok_or(Error::Response)?;
        let marker = kind == "server.connected";
        if marker == self.connected {
            return Err(Error::Response);
        }
        if !marker && !self.types.is_empty() && !self.types.contains(kind) {
            return Ok(false);
        }
        self.sink.send(event, write)?;
        self.connected = true;
        Ok(true)
    }
}

/// Replay across a captured high-water mark, followed by optional live data.
pub struct Log {
    sink: Sink,
    session: String,
    through: Option<u64>,
    after: Option<u64>,
    follow: bool,
    synced: bool,
}

impl Log {
    /// Exclusive starting point for the next storage read. A successful
    /// local write does not establish that a remote peer persisted it.
    #[must_use]
    pub fn after(&self) -> Option<u64> {
        self.after
    }

    /// Publish exactly the next committed event. Stop replay at the captured
    /// watermark, call `sync`, then continue only if following.
    ///
    /// # Errors
    /// Rejects another session, duplicates, gaps and invalid payloads.
    /// Discard the connection after any transport failure.
    pub fn publish(
        &mut self,
        event: &Value,
        write: impl FnOnce(&[u8]) -> bool,
    ) -> Result<(), Error> {
        let stamp = &event["durable"];
        let seq = stamp["seq"].as_u64().ok_or(Error::Response)?;
        if stamp["aggregateID"] != self.session
            || event["data"]["sessionID"] != self.session
            || seq > MAX_SEQ
            || self.after.map_or(seq > 1, |previous| previous + 1 != seq)
            || (!self.synced && Some(seq) > self.through)
            || (self.synced && !self.follow)
        {
            return Err(Error::Response);
        }
        self.sink.send(event, write)?;
        self.after = Some(seq);
        Ok(())
    }

    /// Send the single sync barrier. Return true when the client requested
    /// live events after replay. Otherwise finish the response now.
    ///
    /// # Errors
    /// Rejects early or repeated barriers and failed writes.
    pub fn sync(&mut self, write: impl FnOnce(&[u8]) -> bool) -> Result<bool, Error> {
        if self.synced || self.through != self.after {
            return Err(Error::Response);
        }
        let mut item = json!({"type":"log.synced","aggregateID":self.session});
        if let Some(seq) = self.after {
            item["seq"] = seq.into();
        }
        self.sink.send(&item, write)?;
        self.synced = true;
        Ok(self.follow)
    }
}
