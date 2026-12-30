//! JSON server pairing with explicit host consent. Use a verified origin,
//! refuse redirects, redact the request path and disable request retries.
use super::{Api, Error, Request, Response};
use crate::opencode::policy::{Action, Policies};
use serde_json::Value;
use std::time::{Duration, Instant};

/// Redacted diagnostic receipt. The local path and any snapshot contents
/// remain private to the server administrator.
pub struct Diagnostic {
    pub pid: u32,
    pub memory: Value,
}

impl Api<'_> {
    /// Validate the result of an independently authorized server diagnostic.
    /// This does not initiate collection or grant access to process memory.
    ///
    /// # Errors
    /// Rejects a failed request, invalid metrics or another process.
    pub fn diagnostic_receipt(
        &self,
        expected_pid: u32,
        reply: &Response,
    ) -> Result<Diagnostic, Error> {
        self.contract("debug.heapDump")?.response(reply)?;
        let body = reply.body.as_ref().ok_or(Error::Response)?;
        if reply.status != 200 {
            return Err(Error::Response);
        }
        Diagnostic::from_sdk(expected_pid, body)
    }
}

impl Diagnostic {
    /// Project a completed, independently authorized diagnostic onto the
    /// process ID and five memory metrics. Obtain the expected ID from
    /// the supervisor, independently of this private SDK response.
    ///
    /// # Errors
    /// Rejects an invalid or unexpected process ID or missing metrics.
    pub fn from_sdk(expected_pid: u32, body: &Value) -> Result<Self, Error> {
        if expected_pid == 0 || body["pid"] != expected_pid {
            return Err(Error::Response);
        }
        let mut memory = serde_json::Map::new();
        for key in ["rss", "heapTotal", "heapUsed", "external", "arrayBuffers"] {
            let metric = &body["memory"][key];
            if !metric.is_number()
                && !matches!(metric.as_str(), Some("Infinity" | "-Infinity" | "NaN"))
            {
                return Err(Error::Response);
            }
            memory.insert(key.into(), metric.clone());
        }
        Ok(Self {
            pid: expected_pid,
            memory: Value::Object(memory),
        })
    }
}

/// A short-lived code for an explicitly selected peer. The code and its
/// redemption URL are private. Never place them in telemetry.
pub struct Pairing<'a> {
    api: &'a Api<'a>,
    grant: Invitation,
}

/// Approval for one issuance on a host-selected, verified connection.
/// Keep the connection identity bound to the operation and reply.
pub struct Issue {
    started: Instant,
}

/// A private JSON pairing code and its monotonic deadline.
pub struct Invitation {
    code: String,
    issued: Instant,
    ttl: Duration,
}

/// A JSON pairing result. Pass the value directly to a private credential
/// store. The application owns its lifetime, scope and revocation.
pub struct Paired(String);

impl Paired {
    /// Accept a successful JSON response on the selected peer's channel.
    /// Store the result only in that peer's private credential scope.
    ///
    /// # Errors
    /// Rejects missing, blank and multiline values.
    pub fn accept(mut data: Value) -> Result<Self, Error> {
        let Some(Value::String(secret)) = data.get_mut("token").map(Value::take) else {
            return Err(Error::Response);
        };
        if secret.trim().is_empty() || secret.chars().any(char::is_control) {
            return Err(Error::Response);
        }
        Ok(Self(secret))
    }

    #[must_use]
    pub fn into_token(self) -> String {
        self.0
    }
}

impl Issue {
    /// Check server-wide and peer policies before asking for approval.
    /// Send `server.pair` without a body only after this succeeds.
    ///
    /// # Errors
    /// Rejects invalid peers, a blocked server or peer and withheld consent.
    pub fn review(
        peer: &str,
        policies: &Policies,
        consent: impl FnOnce(&str) -> bool,
    ) -> Result<Self, Error> {
        if peer.trim().is_empty()
            || peer.chars().any(char::is_control)
            || policies.blocked(Action::Pair, "*")
            || policies.blocked(Action::Pair, peer)
            || !consent(peer)
        {
            return Err(Error::Parameters);
        }
        Ok(Self {
            started: Instant::now(),
        })
    }

    /// Validate one successful response. The advertised duration is in
    /// seconds. A host may shorten it. Time spent in transit counts.
    ///
    /// # Errors
    /// Rejects invalid codes and expired invitations.
    pub fn accept(
        self,
        mut data: Value,
        valid_for: impl FnOnce(u64) -> Duration,
    ) -> Result<Invitation, Error> {
        let seconds = data["expires_in"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or(Error::Response)?;
        let Some(Value::String(code)) = data.get_mut("code").map(Value::take) else {
            return Err(Error::Response);
        };
        if code.is_empty()
            || !code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(Error::Response);
        }
        let ttl = Duration::from_secs(seconds).min(valid_for(seconds));
        let grant = Invitation {
            code,
            issued: self.started,
            ttl,
        };
        grant.code()?;
        Ok(grant)
    }
}

impl Invitation {
    /// Share only over a private channel after checking the peer again.
    ///
    /// # Errors
    /// Refuses expired codes.
    pub fn code(&self) -> Result<&str, Error> {
        if self.issued.elapsed() >= self.ttl {
            return Err(Error::Transport);
        }
        Ok(&self.code)
    }

    /// Build the input of a single `server.connect` call. Require JSON,
    /// refuse redirects and never log, persist or retry this input.
    ///
    /// # Errors
    /// Rejects expired invitations.
    pub fn into_input(self) -> Result<Value, Error> {
        self.code()?;
        Ok(serde_json::json!({"code":self.code}))
    }
}

impl<'a> Api<'a> {
    /// Inspect capabilities and version without following any reported URL.
    ///
    /// # Errors
    /// Rejects a missing or unrecognized server response.
    pub fn server_info(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let op = "server.info";
        let request = self.prepare(op, &[], vec![], None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        self.contract(op)?.exchange(request, send)?.json()
    }

    /// Issue one invitation. Check the configured pairing policy and obtain
    /// the application user's consent for the selected peer before sending.
    /// Convert the server's lifetime into a bounded local duration.
    ///
    /// # Errors
    /// Rejects a denial, incompatible endpoints or an expired invitation.
    pub fn pair(
        &'a self,
        peer: &str,
        policies: &Policies,
        consent: impl FnOnce(&str) -> bool,
        valid_for: impl FnOnce(u64) -> Duration,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Pairing<'a>, Error> {
        let approved = Issue::review(peer, policies, consent)?;
        let op = "server.pair";
        let request = self.prepare(op, &[], vec![], None)?;
        if request.method != "POST" {
            return Err(Error::Catalog);
        }
        let data = self.contract(op)?.exchange(request, send)?.json()?;
        Ok(Pairing {
            api: self,
            grant: approved.accept(data, valid_for)?,
        })
    }
}

impl Pairing<'_> {
    /// Show the invitation to the approved peer through a private channel.
    ///
    /// # Errors
    /// Refuses an expired invitation.
    pub fn code(&self) -> Result<&str, Error> {
        self.grant.code()
    }

    /// Redeem once over the approved peer's transport. The transport must
    /// send the supplied Accept header and reject redirects and cookie flows.
    /// A lost reply may have consumed the code.
    ///
    /// # Errors
    /// Refuses expiration, redirection or a missing token.
    pub fn redeem(
        self,
        send: impl FnOnce(Request, (&str, &str)) -> Result<Response, Error>,
    ) -> Result<Paired, Error> {
        let op = "server.connect";
        let request = self
            .api
            .prepare(op, &[("code", self.code()?)], vec![], None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        let data = self
            .api
            .contract(op)?
            .exchange(request, |r| {
                self.code()?;
                send(r, ("accept", "application/json"))
            })?
            .json()?;
        Paired::accept(data)
    }
}
