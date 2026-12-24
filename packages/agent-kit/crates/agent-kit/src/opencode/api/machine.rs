//! Experimental machine management. Bind one API instance to one server.
//! The host authorizes targets, validates reach addresses, controls upgrades
//! and supplies all I/O. Never follow a redirect with a ticket or join string.
use super::{
    Api, Error, Request, Response,
    checked::{bind, confirm, exchange, id},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod files;
mod update;
pub use files::{FileTicket, RemotePath};
pub use update::{UpdateReceipt, UpdateRequest};

/// A single-use invitation. Keep the join string private. Review all returned
/// reach addresses before handing it to a machine.
pub struct Invite(Value);

/// Reviewed input for one `experimental.machine.add` operation.
#[must_use]
pub struct InviteRequest {
    name: String,
    input: Value,
}

fn name_allowed(name: &str) -> bool {
    (2..=63).contains(&name.len())
        && name != "local"
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn address(value: &Value) -> bool {
    value["type"] == "url" && value["url"].as_str().is_some_and(|s| !s.trim().is_empty())
}

fn destination(value: &Value) -> bool {
    if address(value) {
        return true;
    }
    let relay = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
    value["type"] == "iroh"
        && value
            .get("relays")
            .is_none_or(|v| v.as_array().is_some_and(|a| a.iter().all(relay)))
}

impl InviteRequest {
    /// Validate a worker name and have the host review replacement and
    /// every supplied address before issuing a request.
    ///
    /// # Errors
    /// Refuses an invalid target, malformed addresses or denied input.
    pub fn prepare(input: Value, approve: impl FnOnce(&Value) -> bool) -> Result<Self, Error> {
        let name = input["name"]
            .as_str()
            .filter(|s| name_allowed(s))
            .ok_or(Error::Parameters)?;
        if !input["reach"]
            .as_array()
            .is_some_and(|a| a.iter().all(address))
            || input.get("replace").is_some_and(|v| !v.is_boolean())
            || !approve(&input)
        {
            return Err(Error::Parameters);
        }
        Ok(Self {
            name: name.to_owned(),
            input,
        })
    }

    /// Send once to the reviewed server. Never replay a lost reply blindly.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }

    /// Bind the server reply to this machine. Check any additional
    /// transports and the current time in [`Invite::accept`].
    ///
    /// # Errors
    /// Rejects a different name or an incomplete invitation.
    pub fn confirm(self, data: Value) -> Result<Invite, Error> {
        if data["name"] != self.name
            || !data["reach"]
                .as_array()
                .is_some_and(|a| a.iter().all(destination))
            || data["join"].as_str().is_none_or(|s| s.trim().is_empty())
            || !data["expires"].is_u64()
        {
            return Err(Error::Response);
        }
        Ok(Invite(data))
    }
}

/// Read unwrapped `experimental.machine.list` data without losing
/// version, connection or protocol details.
///
/// # Errors
/// Rejects missing or duplicate identities and unexpected status records.
pub fn inventory(data: Value) -> Result<Vec<Value>, Error> {
    let Value::Array(rows) = data else {
        return Err(Error::Response);
    };
    let mut seen = BTreeSet::new();
    for row in &rows {
        let key = id(row)?;
        if !seen.insert(key) {
            return Err(Error::Response);
        }
        let status = &row["status"];
        let valid = match status["type"].as_str() {
            Some("unpaired" | "offline") => true,
            Some("online") => {
                status["os"].is_string()
                    && status["arch"].is_string()
                    && status.get("version").is_none_or(Value::is_string)
            }
            Some("incompatible") => match status["reason"]["type"].as_str() {
                Some("protocol-error") => true,
                Some("protocol-mismatch") => {
                    status["reason"]["worker"].is_number() && status["reason"]["server"].is_number()
                }
                _ => false,
            },
            _ => false,
        };
        if !valid {
            return Err(Error::Response);
        }
    }
    Ok(rows)
}

/// Drain active work before restart, or explicitly authorize interruption.
#[derive(Clone, Copy)]
pub enum Update {
    Drain,
    Force,
}

impl Invite {
    /// Inspect the server's reach addresses, including any relay choices.
    #[must_use]
    pub fn reach(&self) -> &Value {
        &self.0["reach"]
    }

    /// Release the invite only once, checking the issuer's expiry in Unix
    /// milliseconds and reviewing both the target and actual destinations.
    ///
    /// # Errors
    /// Rejects expired or unapproved invitations.
    pub fn accept(
        self,
        now: u64,
        approve: impl FnOnce(&str, &Value) -> bool,
    ) -> Result<Value, Error> {
        let name = self.0["name"].as_str().ok_or(Error::Response)?;
        if self.0["expires"].as_u64().is_none_or(|v| now >= v) || !approve(name, self.reach()) {
            return Err(Error::Parameters);
        }
        Ok(self.0)
    }
}

impl Api<'_> {
    /// Read current machine states, including version, protocol refusals,
    /// active transport and route details when advertised by the server.
    ///
    /// # Errors
    /// Rejects duplicate identities or an invalid response.
    pub fn machines(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let op = "experimental.machine.list";
        let request = bind(self, op, "GET", &[], vec![], None)?;
        inventory(exchange(self, op, request, send)?)
    }

    /// Create a join invitation. Review replacement and the entire supplied
    /// address list before contacting the server.
    ///
    /// # Errors
    /// Rejects denied input and invalid receipts or a different machine name.
    pub fn invite_machine(
        &self,
        body: Value,
        approve: impl FnOnce(&Value) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Invite, Error> {
        let op = "experimental.machine.add";
        let mut plan = InviteRequest::prepare(body, approve)?;
        let request = bind(self, op, "POST", &[], vec![], Some(plan.input.take()))?;
        plan.confirm(exchange(self, op, request, send)?)
    }

    /// Ask a paired worker to update. The receipt describes only the first
    /// state. Confirm the installed version by listing after reconnection.
    ///
    /// # Errors
    /// Refuses unrelated machines, wrong pinned versions and unsuccessful replies.
    pub fn update_machine(
        &self,
        name: &str,
        version: Option<&str>,
        mode: Update,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let op = "experimental.machine.update";
        let plan = UpdateRequest::prepare(name, version, mode, |_| true)?;
        let request = bind(
            self,
            op,
            "POST",
            &[("name", name)],
            vec![],
            Some(plan.payload()),
        )?;
        plan.confirm(exchange(self, op, request, send)?)
            .map(UpdateReceipt::into_data)
    }

    /// Forget the named pairing and revoke its active link.
    ///
    /// # Errors
    /// Requires the empty success response from this server.
    pub fn remove_machine(
        &self,
        name: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let op = "experimental.machine.remove";
        let request = bind(self, op, "DELETE", &[("name", name)], vec![], None)?;
        confirm(self, op, request, send)
    }

    /// Prepare a binary upgrade for a previously approved machine. Connect
    /// without server credentials. Complete the native machine handshake in
    /// the host transport before accepting application traffic.
    ///
    /// # Errors
    /// Returns an error when the machine endpoint is absent or incompatible.
    pub fn machine_link(&self) -> Result<Request, Error> {
        bind(self, "experimental.machine.link", "GET", &[], vec![], None)
    }
}

/// Check an individual binary message before forwarding to a native machine
/// protocol implementation. Refuse text frames in the transport.
///
/// # Errors
/// Rejects messages above the machine protocol's message size.
pub fn machine_message(frame: &[u8]) -> Result<&[u8], Error> {
    if frame.len() > 65_535 {
        return Err(Error::Parameters);
    }
    Ok(frame)
}
