//! Dedicated subscription POSTs on the existing approved HTTP connection.
use super::super::Lease;
use super::{Duration, Error, Host, Http, Instant, Stream, remaining};
use crate::mcp::subscription::{Event, Filter, Subscription};

/// Owns the response stream independently of ordinary calls. Dropping this
/// handle cancels the subscription, including during application shutdown.
pub struct Watch<'a, H: Host> {
    lease: &'a Lease<Http<H>>,
    started: Instant,
    timeout: Duration,
    active: Option<(Stream<H::Body>, Subscription)>,
}

impl<H: Host> Lease<Http<H>> {
    /// Open one modern subscription. Only the opening POST needs exclusive
    /// client access. Pass a finite lifetime enforced by the HTTP host and
    /// send only independently approved URIs. Read the acknowledgment before
    /// relying on coverage and refresh the accepted lists after a gap.
    ///
    /// # Errors
    /// Fails on an inactive or busy lease, invalid filter, legacy peer,
    /// non-streaming response or transport failure. No automatic reconnect.
    pub fn listen(&self, filter: Filter, timeout: Duration) -> Result<Watch<'_, H>, Error> {
        if timeout.is_zero() {
            return Err(Error::Settings);
        }
        let started = Instant::now();
        self.with_client(|client| {
            let (subscription, frame) = client.subscribe(filter).map_err(|_| Error::Settings)?;
            let channel = &mut client.channel().0.channel;
            let response = channel
                .post(
                    &frame,
                    remaining(started, timeout).map_err(|_| Error::Delivery)?,
                )
                .map_err(|_| Error::Delivery)?;
            if response.status != 200
                || !response
                    .media()
                    .map_err(|_| Error::Delivery)?
                    .eq_ignore_ascii_case("text/event-stream")
                || remaining(started, timeout).is_err()
            {
                return Err(Error::Delivery);
            }
            Ok(Watch {
                lease: self,
                started,
                timeout,
                active: Some((Stream::new(response.body), subscription)),
            })
        })?
    }
}

impl<H: Host> Watch<'_, H> {
    /// Wait for one verified event without holding the client lock.
    /// Never fetches a resource or retries an interrupted request.
    ///
    /// # Errors
    /// A revoked lease, timeout, invalid event or interruption ends this
    /// watch and invalidates affected lists on the original client.
    pub fn receive(&mut self) -> Result<Event, Error> {
        let (mut stream, mut subscription) = self.active.take().ok_or(Error::Closed)?;
        self.check()?;
        let frame = stream.listen().map_err(|_| Error::Delivery)?;
        self.check()?;
        let event = subscription.receive(frame).map_err(|_| Error::Delivery)?;
        if subscription.closed() {
            if !stream.terminal() {
                return Err(Error::Delivery);
            }
        } else {
            self.active = Some((stream, subscription));
        }
        Ok(event)
    }

    fn check(&self) -> Result<(), Error> {
        if self.lease.is_closed() {
            return Err(Error::Closed);
        }
        remaining(self.started, self.timeout)
            .map(|_| ())
            .map_err(|_| Error::Delivery)
    }
}
