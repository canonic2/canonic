use super::{Error, Location, Request};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Single-use authorization for one socket upgrade. Keep the request out of
/// logs, diagnostics, browser history and redirects. Send only to the issuer.
pub struct Ticket<'a> {
    location: Option<Location<'a>>,
    request: Request,
    started: Instant,
    lifetime: u64,
}

impl<'a> Ticket<'a> {
    pub(super) fn issue(
        location: Option<Location<'a>>,
        mut upgrade: Request,
        started: Instant,
        mut result: Value,
    ) -> Result<Self, Error> {
        let lifetime = result["expires_in"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or(Error::Response)?;
        let Some(Value::String(ticket)) = result.as_object_mut().and_then(|o| o.remove("ticket"))
        else {
            return Err(Error::Response);
        };
        if ticket.is_empty() {
            return Err(Error::Response);
        }
        upgrade.query.push(("ticket".into(), ticket));
        Ok(Self {
            location,
            request: upgrade,
            started,
            lifetime,
        })
    }

    /// Consume once. Convert the selected server's `expires_in` value to a
    /// duration, applying any stricter host deadline. The clock starts before
    /// issuance. Send immediately to the same origin and suppress URL logs.
    ///
    /// # Errors
    /// Refuses expiration and invalidated locations.
    pub fn upgrade(self, valid_for: impl FnOnce(u64) -> Duration) -> Result<Request, Error> {
        let ttl = valid_for(self.lifetime);
        if let Some(location) = self.location {
            location.check()?;
        }
        if self.started.elapsed() >= ttl {
            return Err(Error::Transport);
        }
        Ok(self.request)
    }
}
