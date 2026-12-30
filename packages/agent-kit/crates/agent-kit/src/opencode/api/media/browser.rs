//! An optional browser control connection to one verified `OpenCode` server.
//! The application owns the desktop, origin, transport and every permission.
//! Keep the attachment ID unique across concurrent and replaced controls.
use super::super::{
    Error, Location, Request, Response,
    rpc::{Call, Reply},
};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const ID: &str = "experimental.browser";
const PATH: &str = "/api/experimental/browser/tunnel";

/// Keep one handle per outstanding attach call. A replacement must use
/// a new connection ID. End the control on cancellation or lost transport.
pub struct Browser<'a> {
    location: Location<'a>,
    session: String,
    connection: String,
    live: AtomicBool,
}

/// A grant for one socket on the same control. Never cache the headers,
/// retry a consumed grant, follow redirects or forward server credentials.
pub struct Upgrade<'a> {
    owner: &'a Browser<'a>,
    ticket: String,
    issued: Instant,
    ttl: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub enum End {
    Closed,
    Replaced,
}

fn header(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|v| v.is_ascii_graphic())
}

impl<'a> Location<'a> {
    /// Prepare the v4 browser control. Start the returned RPC and keep
    /// it pending. The host must verify the session's actual location,
    /// account and server before approving a fresh connection.
    ///
    /// # Errors
    /// Refuses invalid IDs, stale locations, withheld approval and missing RPC.
    pub fn browser(
        &self,
        session: &str,
        connection: &str,
        approve: impl FnOnce(&Self, &str, &str) -> bool,
    ) -> Result<(Browser<'a>, Request), Error> {
        self.check()?;
        if !session.starts_with("ses")
            || !header(session)
            || !header(connection)
            || !approve(self, session, connection)
        {
            return Err(Error::Parameters);
        }
        let browser = Browser {
            location: self.clone(),
            session: session.into(),
            connection: connection.into(),
            live: AtomicBool::new(true),
        };
        let request = browser.request("attach", "version", 4)?;
        Ok((browser, request))
    }
}

impl Browser<'_> {
    fn check(&self) -> Result<(), Error> {
        self.location.check()?;
        if !self.live.load(Ordering::Acquire) {
            return Err(Error::Transport);
        }
        Ok(())
    }

    fn request(&self, method: &str, key: &str, version: u8) -> Result<Request, Error> {
        self.check()?;
        Call {
            id: ID,
            method,
            directory: Some(self.location.directory()),
        }
        .prepare(
            self.location.api,
            &json!({"sessionID":self.session,"connectionID":self.connection,(key):version}),
        )
    }

    /// Retire this control and outstanding grants before cancelling the
    /// attach request. The host closes any already upgraded socket.
    pub fn invalidate(&self) {
        self.live.store(false, Ordering::Release);
    }

    /// Settle the original attach call even if its reply was lost.
    ///
    /// # Errors
    /// Rejects lost or unrecognized outcomes. All outcomes retire the control.
    pub fn finish(&self, reply: Result<Response, Error>) -> Result<End, Error> {
        if !self.live.swap(false, Ordering::AcqRel) {
            return Err(Error::Transport);
        }
        match Reply::decode(reply?)? {
            Reply::Output(v) if v == "closed" => Ok(End::Closed),
            Reply::Output(v) if v == "replaced" => Ok(End::Replaced),
            _ => Err(Error::Response),
        }
    }

    /// Request a stream ticket on the authenticated control's server.
    /// `None` is the declared unavailable result, including a disabled
    /// feature or an attachment that is not ready. Do not infer consent
    /// from availability. The local limit includes request latency.
    ///
    /// # Errors
    /// Rejects a lost binding, expiration, malformed or redirected grants
    /// and transport failures. Never log the RPC response.
    pub fn ticket(
        &self,
        limit: Duration,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Upgrade<'_>>, Error> {
        if limit.is_zero() {
            return Err(Error::Parameters);
        }
        let request = self.request("tunnel.ticket", "protocol", 1)?;
        let issued = Instant::now();
        let reply = Reply::decode(send(request)?)?;
        self.check()?;
        let mut data = match reply {
            Reply::Declared { kind, .. } if kind == "unavailable" => return Ok(None),
            Reply::Output(data) => data,
            _ => return Err(Error::Response),
        };
        if data["protocol"] != 1 || data["path"] != PATH {
            return Err(Error::Response);
        }
        let duration = data["expiresIn"]
            .as_u64()
            .filter(|s| *s > 0)
            .ok_or(Error::Response)?;
        let Some(Value::String(ticket)) = data.get_mut("ticket").map(Value::take) else {
            return Err(Error::Response);
        };
        if !header(&ticket) {
            return Err(Error::Response);
        }
        let ttl = limit.min(Duration::from_secs(duration));
        if issued.elapsed() >= ttl {
            return Err(Error::Transport);
        }
        Ok(Some(Upgrade {
            owner: self,
            ticket,
            issued,
            ttl,
        }))
    }
}

impl Upgrade<'_> {
    /// Consume one v1 grant with a private binary WebSocket transport.
    /// Connect only to the same verified origin. Pass the four headers
    /// verbatim and disable diagnostics, redirects and automatic retries.
    /// The application authorizes every subsequent operation separately.
    ///
    /// # Errors
    /// Rejects a replaced control, retired location, expired grant or
    /// unexpected route before releasing the headers.
    pub fn connect<T>(
        self,
        open: impl FnOnce(Request, [(&str, &str); 4]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let owner = self.owner;
        let location = &owner.location;
        let request = location.api.prepare(
            "experimental.browser.tunnel",
            &[],
            location.query(vec![])?,
            None,
        )?;
        if request.method != "GET" || request.path != PATH {
            return Err(Error::Catalog);
        }
        owner.check()?;
        if self.issued.elapsed() >= self.ttl {
            return Err(Error::Transport);
        }
        open(
            request,
            [
                ("x-opencode-browser-session", &owner.session),
                ("x-opencode-browser-connection", &owner.connection),
                ("x-opencode-browser-protocol", "1"),
                ("x-opencode-browser-ticket", &self.ticket),
            ],
        )
    }
}
