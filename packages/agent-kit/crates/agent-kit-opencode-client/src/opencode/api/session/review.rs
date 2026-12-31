use super::{Error, Request, Response, Session, data, empty, identifier, operation};
use serde_json::{Value, json};

/// The two independent kinds of session decisions.
#[derive(Clone, Copy)]
pub enum Requests {
    Forms,
    Permissions,
}

impl Requests {
    fn prefix(self) -> &'static str {
        match self {
            Self::Forms => "frm_",
            Self::Permissions => "per",
        }
    }

    /// # Errors
    /// Rejects malformed review items and items owned by another session.
    pub fn check<'a>(self, entry: &'a Value, session: &str) -> Result<&'a str, Error> {
        let id = identifier(&entry["id"], self.prefix())?;
        let valid = match self {
            Self::Forms => {
                entry["title"].is_string()
                    && entry["fields"]
                        .as_array()
                        .is_some_and(|fields| !fields.is_empty())
            }
            Self::Permissions => {
                entry["action"].is_string()
                    && entry["resources"]
                        .as_array()
                        .is_some_and(|items| items.iter().all(Value::is_string))
            }
        };
        if !valid || entry["sessionID"] != session {
            return Err(Error::Response);
        }
        Ok(id)
    }

    /// List the session's pending decisions in server order. Fetch a fresh
    /// detail with [`Session::pending`] before presenting a choice.
    ///
    /// # Errors
    /// Refuses duplicate IDs and entries belonging to other sessions.
    pub fn list(
        self,
        session: &Session<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let name = match self {
            Self::Forms => "session.form.list",
            Self::Permissions => "session.permission.list",
        };
        let request = session.request(name, &[], vec![], None)?;
        let Value::Array(items) = data(send(operation(request, "GET")?)?)? else {
            return Err(Error::Response);
        };
        self.check_list(&items, session.id())?;
        Ok(items)
    }

    /// # Errors
    /// Rejects invalid review items and duplicate identifiers.
    pub fn check_list(self, items: &[Value], session: &str) -> Result<(), Error> {
        let mut ids = std::collections::BTreeSet::new();
        for entry in items {
            if !ids.insert(self.check(entry, session)?) {
                return Err(Error::Response);
            }
        }
        Ok(())
    }

    /// Create a form or ask for permission using the reviewed native body.
    /// A permission returns an immediate allow, deny or ask effect. Only
    /// ask creates a pending decision. No response grants a lasting rule.
    ///
    /// # Errors
    /// Rejects mismatched IDs, unknown effects and malformed form responses.
    pub fn create(
        self,
        session: &Session<'_>,
        body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        if !body.is_object() {
            return Err(Error::Parameters);
        }
        let expected = super::optional(&body["id"], self.prefix())?;
        let name = match self {
            Self::Forms => "session.form.create",
            Self::Permissions => "session.permission.create",
        };
        let request = session.request(name, &[], vec![], Some(body))?;
        let entry = data(send(operation(request, "POST")?)?)?;
        let id = match self {
            Self::Forms => self.check(&entry, session.id())?,
            Self::Permissions => {
                if !matches!(entry["effect"].as_str(), Some("allow" | "deny" | "ask")) {
                    return Err(Error::Response);
                }
                identifier(&entry["id"], self.prefix())?
            }
        };
        if expected.is_some_and(|v| id != v) {
            return Err(Error::Response);
        }
        Ok(entry)
    }
}

/// A pending decision requested by a session.
#[derive(Clone, Copy)]
pub enum Review<'a> {
    Form(&'a str),
    Permission(&'a str),
}

/// Explicit application decision. A persistent grant is never inferred
/// from an earlier answer. Review the server's proposed save patterns.
#[derive(Clone, Copy)]
pub enum Decision<'a> {
    Answer(&'a Value),
    Cancel(Option<&'a str>),
    Once,
    Always,
    Reject(Option<&'a str>),
}

/// An exact snapshot of the form or permission that the application reviewed.
pub struct Pending<'s, 'a> {
    session: &'s Session<'a>,
    snapshot: ReviewSnapshot,
}

/// A single SDK or HTTP detail, bound to the requested session and ID.
/// Keep it in the same authorized account, server and instance.
pub struct ReviewSnapshot {
    form: bool,
    id: String,
    detail: Value,
}

impl<'a> Review<'a> {
    fn route(self) -> (&'static str, &'static str, &'a str) {
        match self {
            Self::Form(id) => ("session.form.get", "formID", id),
            Self::Permission(id) => ("session.permission.get", "requestID", id),
        }
    }

    /// Build the generated SDK detail request. Read again before replying.
    ///
    /// # Errors
    /// Rejects invalid session and decision IDs.
    pub fn operation(self, session: &str) -> Result<(&'static str, Value), Error> {
        let (name, key, id) = self.route();
        let mut input = json!({"sessionID":session});
        input[key] = id.into();
        identifier(&input["sessionID"], "ses").map_err(|_| Error::Parameters)?;
        identifier(&input[key], self.kind().prefix()).map_err(|_| Error::Parameters)?;
        Ok((name, input))
    }

    fn kind(self) -> Requests {
        match self {
            Self::Form(_) => Requests::Forms,
            Self::Permission(_) => Requests::Permissions,
        }
    }

    /// Validate the unwrapped SDK result of a detail lookup. Includes
    /// answered and cancelled forms. Use [`Self::snapshot`] before replying.
    ///
    /// # Errors
    /// Rejects invalid records, foreign requests and unknown form states.
    pub fn check_detail(self, session: &str, detail: &Value) -> Result<(), Error> {
        let (_, _, id) = self.route();
        identifier(&detail["sessionID"], "ses")?;
        if self.kind().check(detail, session)? != id
            || (matches!(self, Self::Form(_))
                && !matches!(
                    detail["state"]["status"].as_str(),
                    Some("pending" | "answered" | "cancelled")
                ))
        {
            return Err(Error::Response);
        }
        Ok(())
    }

    /// Check an unwrapped SDK detail before asking for a decision.
    ///
    /// # Errors
    /// Rejects different sessions, invalid records and settled forms.
    pub fn snapshot(self, session: &str, detail: Value) -> Result<ReviewSnapshot, Error> {
        let (_, _, id) = self.route();
        let form = matches!(self, Self::Form(_));
        self.check_detail(session, &detail)?;
        if form && detail["state"]["status"] != "pending" {
            return Err(Error::Response);
        }
        Ok(ReviewSnapshot {
            form,
            id: id.into(),
            detail,
        })
    }
}

impl<'a> Session<'a> {
    /// Read a pending form or permission before presenting it to the user.
    ///
    /// # Errors
    /// Rejects a different session, missing fields or a settled form.
    pub fn pending(
        &self,
        review: Review<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Pending<'_, 'a>, Error> {
        let (name, key, id) = review.route();
        let request = self.request(name, &[(key, id)], vec![], None)?;
        let detail = data(send(operation(request, "GET")?)?)?;
        Ok(Pending {
            session: self,
            snapshot: review.snapshot(self.id(), detail)?,
        })
    }

    /// Stage a history boundary. Applying file changes requires an explicit
    /// choice and can affect the working tree immediately.
    ///
    /// # Errors
    /// Preflights both ways to settle the boundary. A failed acknowledgement
    /// may still require reconciliation with the current session.
    pub fn stage(
        &self,
        message: &str,
        files: bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Revert<'_, 'a>, Error> {
        for mode in [Settlement::Clear, Settlement::Commit] {
            mode.request(self)?;
        }
        operation(self.request("session.get", &[], vec![], None)?, "GET")?;
        let (name, body) = RevertSnapshot::stage_body(message, files)?;
        let request = self.request(name, &[], vec![], Some(body))?;
        let detail = data(send(operation(request, "POST")?)?)?;
        if detail["messageID"] != message {
            return Err(Error::Response);
        }
        Ok(Revert {
            session: self,
            snapshot: RevertSnapshot::checked(self.id(), detail)?,
        })
    }

    /// Recover the last observed staged boundary for review after reopening.
    ///
    /// # Errors
    /// Rejects a malformed boundary.
    pub fn staged(&self) -> Result<Option<Revert<'_, 'a>>, Error> {
        Ok(
            RevertSnapshot::from_info(&self.info)?.map(|snapshot| Revert {
                session: self,
                snapshot,
            }),
        )
    }
}

impl Pending<'_, '_> {
    #[must_use]
    pub fn detail(&self) -> &Value {
        self.snapshot.detail()
    }

    /// Re-read the request and send only if its full contents still match.
    /// Serialize concurrent writes in the application. The server does not
    /// offer an atomic compare-and-reply operation.
    ///
    /// # Errors
    /// Rejects the wrong reply kind, a stale request or a failed write.
    pub fn reply(
        self,
        decision: Decision<'_>,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let (name, payload) = self.snapshot.encode(decision)?;
        let target = self.snapshot.target();
        let (_, key, id) = target.route();
        let (verb, query, body) = if let Decision::Cancel(message) = decision {
            let query = message
                .into_iter()
                .map(|s| ("message".into(), s.into()))
                .collect();
            ("DELETE", query, None)
        } else {
            ("POST", vec![], Some(payload))
        };
        let request = operation(self.session.request(name, &[(key, id)], query, body)?, verb)?;
        if self.session.pending(target, &mut send)?.detail() != self.detail() {
            return Err(Error::Response);
        }
        empty(&send(request)?)
    }
}

impl ReviewSnapshot {
    #[must_use]
    pub fn detail(&self) -> &Value {
        &self.detail
    }

    fn target(&self) -> Review<'_> {
        if self.form {
            Review::Form(&self.id)
        } else {
            Review::Permission(&self.id)
        }
    }

    /// Consume the reviewed snapshot after a fresh read. Return a generated
    /// method and input for the application to dispatch at most once.
    /// Serialize other writers. The server cannot compare and write atomically.
    ///
    /// # Errors
    /// Refuses changes to any field and decisions for the wrong kind of request.
    pub fn reply(
        self,
        current: &Value,
        decision: Decision<'_>,
    ) -> Result<(&'static str, Value), Error> {
        if self.detail != *current {
            return Err(Error::Response);
        }
        let (name, mut input) = self.encode(decision)?;
        let (_, key, id) = self.target().route();
        input["sessionID"] = current["sessionID"].clone();
        input[key] = id.into();
        Ok((name, input))
    }

    fn encode(&self, decision: Decision<'_>) -> Result<(&'static str, Value), Error> {
        Ok(match (self.form, decision) {
            (true, Decision::Answer(answer)) if answer.is_object() => {
                ("session.form.reply", json!({"answer":answer}))
            }
            (true, Decision::Cancel(message)) => (
                "session.form.cancel",
                message.map_or_else(|| json!({}), |s| json!({"message":s})),
            ),
            (false, choice) => {
                let mut body = match choice {
                    Decision::Once => json!({"decision":"once"}),
                    Decision::Always => json!({"decision":"always"}),
                    Decision::Reject(_) => json!({"decision":"reject"}),
                    _ => return Err(Error::Parameters),
                };
                if let Decision::Reject(Some(message)) = choice {
                    body["message"] = message.into();
                }
                ("session.permission.reply", body)
            }
            _ => return Err(Error::Parameters),
        })
    }
}

/// Stage settlement is separate from staging and from tool approval.
#[derive(Clone, Copy)]
pub enum Settlement {
    Clear,
    Commit,
}

impl Settlement {
    fn route(self) -> (&'static str, &'static str) {
        match self {
            Self::Clear => ("session.revert.clear", "DELETE"),
            Self::Commit => ("session.revert.commit", "POST"),
        }
    }

    fn request(self, session: &Session<'_>) -> Result<Request, Error> {
        let (name, verb) = self.route();
        operation(session.request(name, &[], vec![], None)?, verb)
    }
}

/// One private, reviewed revert boundary. A revert can affect files as
/// soon as it is staged. Serialize all changes to the session and tree.
pub struct RevertSnapshot {
    session: String,
    detail: Value,
}

impl RevertSnapshot {
    /// Prepare an SDK stage call. Check both settlement operations are
    /// available before dispatch. Reopen the session to review the result.
    ///
    /// # Errors
    /// Rejects invalid session and message identifiers.
    pub fn stage(
        session: &str,
        message: &str,
        files: bool,
    ) -> Result<(&'static str, Value), Error> {
        let (name, mut input) = Self::stage_body(message, files)?;
        input["sessionID"] = session.into();
        identifier(&input["sessionID"], "ses").map_err(|_| Error::Parameters)?;
        Ok((name, input))
    }

    fn stage_body(message: &str, files: bool) -> Result<(&'static str, Value), Error> {
        let input = json!({"messageID":message,"files":files});
        identifier(&input["messageID"], "msg_").map_err(|_| Error::Parameters)?;
        Ok(("session.revert.stage", input))
    }

    /// Read the staged boundary from a confirmed session, including
    /// after an interruption where staging may have succeeded.
    ///
    /// # Errors
    /// Rejects an invalid session or a malformed message boundary.
    pub fn from_info(info: &Value) -> Result<Option<Self>, Error> {
        let session = identifier(&info["id"], "ses")?;
        let Some(detail) = info.get("revert") else {
            return Ok(None);
        };
        Self::checked(session, detail.clone()).map(Some)
    }

    fn checked(session: &str, detail: Value) -> Result<Self, Error> {
        identifier(&detail["messageID"], "msg_")?;
        for field in ["snapshot", "partID"] {
            if detail
                .get(field)
                .is_some_and(|v| v.as_str().is_none_or(str::is_empty))
            {
                return Err(Error::Response);
            }
        }
        if let Some(files) = detail.get("files") {
            for file in files.as_array().ok_or(Error::Response)? {
                if file["file"].as_str().is_none_or(str::is_empty) {
                    return Err(Error::Response);
                }
            }
        }
        Ok(Self {
            session: session.to_owned(),
            detail,
        })
    }

    #[must_use]
    pub fn detail(&self) -> &Value {
        &self.detail
    }

    fn confirm(&self, latest: &Value) -> Result<(), Error> {
        if latest["id"] != self.session || latest["revert"] != self.detail {
            return Err(Error::Response);
        }
        Ok(())
    }

    /// Compare the entire reviewed boundary with a fresh session read
    /// from the same host, then prepare the approved SDK call once.
    ///
    /// # Errors
    /// A different session or a changed or absent boundary requires review.
    pub fn settle(self, mode: Settlement, latest: &Value) -> Result<(&'static str, Value), Error> {
        self.confirm(latest)?;
        Ok((mode.route().0, json!({"sessionID":self.session})))
    }
}

pub struct Revert<'s, 'a> {
    session: &'s Session<'a>,
    snapshot: RevertSnapshot,
}

impl Revert<'_, '_> {
    #[must_use]
    pub fn detail(&self) -> &Value {
        self.snapshot.detail()
    }

    /// Confirm the reviewed boundary is still current and settle it once.
    /// Serialize competing edits for the duration of the read and write.
    ///
    /// # Errors
    /// Refuses stale boundaries, incompatible operations and failed writes.
    pub fn settle(
        self,
        mode: Settlement,
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let request = mode.request(self.session)?;
        let current = self
            .session
            .api
            .open_session(self.session.id(), &mut send)?;
        self.snapshot.confirm(&current.info)?;
        empty(&send(request)?)
    }
}
