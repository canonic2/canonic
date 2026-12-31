//! Keep a push stream off the shared client's ordinary request path.
use super::super::Lease;
use super::{
    Duration, Host, Http, Instant, Stream, Value, bounded, decode, headers, http, remaining,
};
use crate::mcp::{
    Catalog,
    events::{Error, Feed, Notice, Request, Timing},
};

/// One event response body. Drop to close it independently of other
/// leases and calls. Reconnect explicitly after reconciling a gap.
pub struct EventWatch<'a, H: Host> {
    lease: &'a Lease<Http<H>>,
    expires: Instant,
    active: Option<(Stream<H::Body>, Feed)>,
}

impl<H: Host> Lease<Http<H>> {
    /// Start an approved modern event stream. Refresh `Catalog::Events`
    /// first. The host owns deadlines, cancellation and replay policy.
    /// An opening header mismatch invalidates the list. Request a new
    /// listing and approval before making another attempt.
    ///
    /// # Errors
    /// Fails on a missing lease or event, denial, invalid input, server
    /// refusal or failed opening POST. Never retries.
    pub fn watch_event(
        &self,
        request: Request<'_>,
        timing: Timing,
        lifetime: Duration,
        approve: impl FnOnce(&Value, Request<'_>) -> bool,
    ) -> Result<EventWatch<'_, H>, Error> {
        let started = Instant::now();
        let expires = started.checked_add(lifetime).ok_or(Error::Protocol)?;
        self.with_client(|client| {
            let (mut feed, frame) = client
                .event_stream(request, timing, started, approve)
                .map_err(|error| {
                    if error.code == "denied" {
                        Error::Denied
                    } else {
                        Error::Protocol
                    }
                })?;
            let definition = client
                .catalog(Catalog::Events)
                .and_then(|entries| entries.get(request.name))
                .ok_or(Error::Protocol)?;
            let parameters = headers::event(&definition["inputSchema"], request.arguments)
                .map_err(|_| Error::Protocol)?;
            let channel = &mut client.channel().0.channel;
            let timeout = remaining(started, lifetime).map_err(|_| Error::Delivery)?;
            if feed.remaining(Instant::now()).is_zero() {
                return Err(Error::Silence);
            }
            let response = channel
                .post_with(&frame, timeout, parameters)
                .map_err(|_| Error::Delivery)?;
            let media = response.media().map_err(|_| Error::Delivery)?;
            if media.eq_ignore_ascii_case("application/json") {
                let bytes = bounded(response.body).map_err(|_| Error::Delivery)?;
                let reply = decode(&bytes).map_err(|_| Error::Protocol)?;
                let code = reply["error"]["code"]
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or(Error::Protocol)?;
                if response.status != 200 && response.status != http::status_for(code) {
                    return Err(Error::Protocol);
                }
                return Err(feed
                    .receive(reply, Instant::now())
                    .err()
                    .unwrap_or(Error::Protocol));
            }
            if response.status != 200
                || !media.eq_ignore_ascii_case("text/event-stream")
                || Instant::now() >= expires
            {
                return Err(Error::Delivery);
            }
            Ok(EventWatch {
                lease: self,
                expires,
                active: Some((Stream::new(response.body), feed)),
            })
        })
        .map_err(|_| Error::Delivery)?
    }
}

impl<H: Host> EventWatch<'_, H> {
    /// Read without holding the client lock. The HTTP host must close the
    /// body on drop and enforce the request lifetime and event deadlines.
    ///
    /// # Errors
    /// Ends the watch on revocation, silence, bad framing or failed delivery.
    pub fn receive(&mut self) -> Result<Notice, Error> {
        let (mut stream, mut feed) = self.active.take().ok_or(Error::Closed)?;
        let now = Instant::now();
        self.check(now)?;
        let wait = feed.remaining(now).min(self.expires.duration_since(now));
        if wait.is_zero() {
            return Err(Error::Silence);
        }
        H::event_deadline(stream.body(), now + wait).map_err(|_| Error::Delivery)?;
        let frame = stream.listen().map_err(|_| Error::Delivery)?;
        let now = Instant::now();
        self.check(now)?;
        let notice = feed.receive(frame, now)?;
        if feed.closed() {
            if matches!(notice, Notice::Complete) && !stream.terminal() {
                return Err(Error::Protocol);
            }
        } else {
            self.active = Some((stream, feed));
        }
        Ok(notice)
    }

    fn check(&self, now: Instant) -> Result<(), Error> {
        if self.lease.is_closed() || now >= self.expires {
            return Err(Error::Closed);
        }
        Ok(())
    }
}
