use super::{
    Error, Journal, Progress, Request, Response, Session, data, empty, identifier, operation,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The server stores all three kinds as inbox items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Input {
    User,
    Synthetic,
    Compaction,
}

impl Input {
    pub(super) fn wire(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Synthetic => "synthetic",
            Self::Compaction => "compaction",
        }
    }

    fn route(self) -> &'static str {
        match self {
            Self::User => "session.prompt",
            Self::Synthetic => "session.synthetic",
            Self::Compaction => "session.compact",
        }
    }

    fn checkpoint(self, session: &str, body: &Value) -> Result<Journal, Error> {
        let id = identifier(&body["id"], "msg_").map_err(|_| Error::Parameters)?;
        if (!body["delivery"].is_null() && Delivery::parse(&body["delivery"]).is_err())
            || (!body["resume"].is_null() && !body["resume"].is_boolean())
            || (self != Self::Compaction && !body["text"].is_string())
            || (self == Self::Compaction
                && (body.get("text").is_some() || body.get("resume").is_some()))
        {
            return Err(Error::Parameters);
        }
        Ok(Journal::new(session, id, self))
    }

    /// Prepare the native SDK operation after the host has reviewed the
    /// complete input. Atomically reserve the original message ID and store
    /// the initial journal in `claim`. Dispatch the returned call only once.
    /// A lost write must be reconciled from the journal, never reissued.
    ///
    /// # Errors
    /// Refuses conflicting session fields, invalid payloads and failed claims.
    pub fn admit(
        self,
        session: &str,
        mut body: Value,
        claim: impl FnOnce(&Journal) -> bool,
    ) -> Result<(&'static str, Value, Journal), Error> {
        let journal = self.checkpoint(session, &body)?;
        journal.check_identity()?;
        if body.get("sessionID").is_some() || !claim(&journal) {
            return Err(Error::Parameters);
        }
        body["sessionID"] = session.into();
        Ok((self.route(), body, journal))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Queue,
    Steer,
}

impl Delivery {
    pub(super) fn wire(self) -> &'static str {
        match self {
            Self::Queue => "queue",
            Self::Steer => "steer",
        }
    }

    pub(super) fn parse(value: &Value) -> Result<Self, Error> {
        match value.as_str() {
            Some("queue") => Ok(Self::Queue),
            Some("steer") => Ok(Self::Steer),
            _ => Err(Error::Response),
        }
    }
}

/// A one-shot request with a stable, host-chosen message ID.
pub struct Submission {
    request: Request,
    journal: Journal,
}

impl Submission {
    /// Inspect the exact request before admitting it.
    #[must_use]
    pub fn request(&self) -> &Request {
        &self.request
    }

    /// Persist the initial journal under a unique key before dispatch. The
    /// host must atomically refuse a key previously claimed on this server,
    /// including after a restart. Reconcile the saved journal on any failure
    /// after admission. Even a valid receipt can describe an earlier delivery.
    ///
    /// # Errors
    /// Refuses an unavailable claim, transport failure or mismatched receipt.
    pub fn submit(
        self,
        claim: impl FnOnce(&Journal) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(Journal, Value), Error> {
        if !claim(&self.journal) {
            return Err(Error::Parameters);
        }
        let receipt = data(send(self.request)?)?;
        self.journal.check_receipt(&receipt)?;
        Ok((self.journal, receipt))
    }
}

impl Journal {
    /// Verify an unwrapped inbox receipt without advancing the checkpoint.
    ///
    /// # Errors
    /// Rejects another session, ID or input kind, or a malformed acknowledgement.
    pub fn check_receipt(&self, receipt: &Value) -> Result<(), Error> {
        if receipt["sessionID"] != self.session()
            || receipt["id"] != self.message()
            || receipt["type"] != self.input().wire()
            || receipt["payload"].is_null()
        {
            return Err(Error::Response);
        }
        Delivery::parse(&receipt["delivery"])?;
        Ok(())
    }

    /// Change a pending SDK delivery or cancel with `None`. Confirm the
    /// result from the log. The item could already have been delivered.
    ///
    /// # Errors
    /// Refuses invalid identities and items without durable pending evidence.
    pub fn inbox_operation(
        &self,
        delivery: Option<Delivery>,
    ) -> Result<(&'static str, Value), Error> {
        self.check_identity()?;
        if !matches!(self.progress(), Progress::Pending(_)) {
            return Err(Error::Parameters);
        }
        let mut input = json!({"sessionID":self.session(),"inboxID":self.message()});
        if let Some(mode) = delivery {
            input["delivery"] = mode.wire().into();
            Ok(("session.inbox.update", input))
        } else {
            Ok(("session.inbox.cancel", input))
        }
    }
}

impl Session<'_> {
    /// Prepare exactly one user, synthetic or compaction input. Supply an
    /// explicit message ID and native body, including attachments, metadata,
    /// delivery and resume preferences. Nothing is injected.
    ///
    /// # Errors
    /// Requires a usable message ID, text where applicable and a POST binding.
    pub fn submission(&self, input: Input, body: Value) -> Result<Submission, Error> {
        let journal = input.checkpoint(self.id(), &body)?;
        let request = operation(
            self.request(input.route(), &[], vec![], Some(body))?,
            "POST",
        )?;
        Ok(Submission { request, journal })
    }

    /// Read the complete pending queue in server order, including move items.
    ///
    /// # Errors
    /// Refuses mixed sessions, unknown deliveries and duplicate item IDs.
    pub fn inbox(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let request = self.request("session.inbox.list", &[], vec![], None)?;
        let Value::Array(list) = data(send(operation(request, "GET")?)?)? else {
            return Err(Error::Response);
        };
        let mut seen = BTreeSet::new();
        for item in &list {
            let id = identifier(&item["id"], "msg_")?;
            if !seen.insert(id)
                || item["sessionID"] != self.id
                || !matches!(
                    item["type"].as_str(),
                    Some("user" | "synthetic" | "compaction" | "move")
                )
            {
                return Err(Error::Response);
            }
            Delivery::parse(&item["delivery"])?;
        }
        Ok(list)
    }

    /// Change a pending delivery or pass None to cancel. Steering can wake the
    /// session. Cancellation of an unavailable item can succeed as a no-op.
    ///
    /// # Errors
    /// A failed acknowledgement requires reconciliation using the session log.
    pub fn edit_inbox(
        &self,
        id: &str,
        delivery: Option<Delivery>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let (name, verb, body) = match delivery {
            Some(mode) => (
                "session.inbox.update",
                "PATCH",
                Some(json!({"delivery":mode.wire()})),
            ),
            None => ("session.inbox.cancel", "DELETE", None),
        };
        let request = self.request(name, &[("inboxID", id)], vec![], body)?;
        empty(&send(operation(request, verb)?)?)
    }
}
