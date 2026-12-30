use super::{Api, Error, Pty, Request, Response, Scope, Terminals, Value};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::num::NonZeroU16;

/// The server's text, display cursor and private terminal checkpoint.
pub struct Snapshot {
    pub text: String,
    pub cursor: Value,
    pub checkpoint: Vec<u8>,
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    value[key]
        .as_str()
        .filter(|v| !v.trim().is_empty() && !v.chars().any(char::is_control))
        .ok_or(Error::Response)
}

fn expiry(value: &Value) -> Result<u64, Error> {
    value["expiresAt"]
        .as_u64()
        .filter(|&v| v > 0 && v <= 9_007_199_254_740_991)
        .ok_or(Error::Response)
}

/// Install one private terminal handoff in an embedded SDK options object.
/// Supply Unix time in milliseconds just before launch. Check the service
/// directory and instance ID against the host's trusted registration in
/// `approve`. Keep the options private, discard them after use and verify
/// the recovered terminals. The SDK can fall back to a fresh daemon.
///
/// # Errors
/// Rejects malformed, expired or unapproved handoffs and conflicting
/// options. Failure leaves the options unchanged.
pub fn prepare_restart(
    options: &mut Value,
    mut handoff: Value,
    now_ms: u64,
    approve: impl FnOnce(&str, &str) -> bool,
) -> Result<(), Error> {
    let destination = options.as_object_mut().ok_or(Error::Parameters)?;
    if destination
        .get("pty")
        .is_some_and(|p| !p.is_object() || p.get("handoff").is_some())
    {
        return Err(Error::Parameters);
    }
    let directory = field(&handoff, "directory")?;
    let instance = field(&handoff, "instanceID")?;
    field(&handoff, "ticket")?;
    let until = expiry(&handoff)?;
    if until <= now_ms || !approve(directory, instance) {
        return Err(Error::Parameters);
    }
    handoff
        .as_object_mut()
        .ok_or(Error::Response)?
        .retain(|key, _| {
            matches!(
                key.as_str(),
                "directory" | "instanceID" | "ticket" | "expiresAt"
            )
        });
    destination
        .entry("pty")
        .or_insert_with(|| serde_json::json!({}))["handoff"] = handoff;
    Ok(())
}

impl<'a> Api<'a> {
    /// Bind persistent operations to one session. The host verifies the
    /// server and session before sharing or using terminal IDs.
    #[must_use]
    pub fn persistent_terminals(&'a self, session: &str) -> Terminals<'a> {
        Terminals {
            api: self,
            scope: Scope::Session(session.into()),
        }
    }

    /// Request a private handoff for the whole terminal service. The host
    /// must explicitly authorize this server-wide action. Verify the target,
    /// directory, instance and expiry before using the ticket.
    ///
    /// # Errors
    /// Refuses unexpected responses. Never retry automatically.
    pub fn terminal_handoff(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Value>, Error> {
        let operation = "experimental.persistentPty.handoff";
        let request = self.prepare(operation, &[], vec![], None)?;
        if request.method != "POST" {
            return Err(Error::Catalog);
        }
        let mut reply = self.contract(operation)?.exchange(request, send)?.json()?;
        let handoff = reply
            .as_object_mut()
            .and_then(|o| o.remove("handoff"))
            .ok_or(Error::Response)?;
        if handoff.is_null() {
            return Ok(None);
        }
        for key in ["ticket", "instanceID", "directory"] {
            field(&handoff, key)?;
        }
        expiry(&handoff)?;
        Ok(Some(handoff))
    }

    /// Shut down the entire persistent terminal service. Call only after
    /// authorizing interruption of every affected server session.
    ///
    /// # Errors
    /// Refuses missing contracts and failed acknowledgments.
    pub fn shutdown_terminals(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let operation = "experimental.persistentPty.shutdown";
        let request = self.prepare(operation, &[], vec![], None)?;
        if request.method != "POST" {
            return Err(Error::Catalog);
        }
        let reply = self.contract(operation)?.exchange(request, send)?;
        if reply.status != 204 || reply.body.is_some() {
            return Err(Error::Response);
        }
        Ok(())
    }
}

impl Terminals<'_> {
    /// Read the session's most recently controlled terminal. The server may
    /// return no terminal. Check the returned ID before displaying content.
    ///
    /// # Errors
    /// Refuses a location-only collection or an invalid read.
    pub fn recent(
        &self,
        lines: Option<NonZeroU16>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Value>, Error> {
        if !matches!(self.scope, Scope::Session(_)) {
            return Err(Error::Parameters);
        }
        let operation = "experimental.persistentPty.read";
        let query = lines
            .into_iter()
            .map(|n| ("lines".into(), n.to_string()))
            .collect();
        let request = self.request("GET", operation, None, query, None)?;
        let result = self.exchange(operation, request, send)?;
        Ok((!result.is_null()).then_some(result))
    }
}

impl Pty<'_> {
    /// Read a persistent checkpoint. Commit metadata only after decoding
    /// succeeds. The transport must also cap the encoded response.
    ///
    /// # Errors
    /// Refuses local terminals, unrelated snapshots and large checkpoints.
    pub fn snapshot(
        &mut self,
        max_bytes: usize,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Snapshot, Error> {
        let group = &self.terminals;
        if !matches!(group.scope, Scope::Session(_)) {
            return Err(Error::Parameters);
        }
        let operation = "experimental.persistentPty.snapshot";
        let request = group.request("GET", operation, Some(&self.id), vec![], None)?;
        let result = group.exchange(operation, request, send)?;
        group.verify(&result["info"], Some(&self.id))?;
        let (info, snapshot) = Snapshot::decode(result, max_bytes)?;
        self.info = info;
        Ok(snapshot)
    }
}

impl Snapshot {
    pub(super) fn decode(mut result: Value, max_bytes: usize) -> Result<(Value, Self), Error> {
        if ["x", "y"]
            .iter()
            .any(|&key| !result["cursor"][key].is_u64())
        {
            return Err(Error::Response);
        }
        let payload = result["checkpoint"].as_str().ok_or(Error::Response)?;
        if payload.len() > max_bytes.div_ceil(3).saturating_mul(4) {
            return Err(Error::Response);
        }
        let checkpoint = STANDARD.decode(payload).map_err(|_| Error::Response)?;
        if checkpoint.len() > max_bytes {
            return Err(Error::Response);
        }
        let Value::String(text) = result["text"].take() else {
            return Err(Error::Response);
        };
        Ok((
            result["info"].take(),
            Self {
                text,
                cursor: result["cursor"].take(),
                checkpoint,
            },
        ))
    }
}
