//! Optional experimental side threads. Creating one on the native
//! server copies current context, inserts a server-authored notice and
//! immediately prompts its model. Use a regular fork for a custom workflow.
use super::{
    Error, Input, Journal, Request, Response, Session, Value, data, identifier, json, operation,
};
use std::collections::BTreeSet;
mod index;
mod projection;
pub use index::{Index, Lookup};
pub use projection::{Window, handoff_message, text_finished, window};

/// Recognize either built-in slash spelling. Return the user's text
/// without constructing a prompt. The caller controls availability.
#[must_use]
pub fn question(line: &str) -> Option<&str> {
    let (name, text) = line.trim_start().split_once(char::is_whitespace)?;
    let text = text.trim();
    (matches!(name, "/btw" | "/side") && !text.is_empty()).then_some(text)
}

/// Additional native side-thread restrictions. A false result still
/// requires the normal permission checks, including for shell commands.
#[must_use]
pub fn blocked(action: &str, resources: &[&str]) -> bool {
    action == "edit" || action == "subagent" && resources.iter().any(|agent| *agent != "explore")
}

/// The native single-line title, capped at 80 UTF-16 code units.
/// Stop before a split surrogate pair so the string stays valid.
#[must_use]
pub fn title(question: &str) -> String {
    let text = question.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.encode_utf16().count() <= 80 {
        return text;
    }
    let mut result = String::new();
    let mut length = 0;
    for ch in text.chars() {
        length += ch.len_utf16();
        if length > 79 {
            break;
        }
        result.push(ch);
    }
    result.push('…');
    result
}

#[derive(Clone, Copy)]
pub enum Action<'a> {
    Create(&'a str),
    List,
    Metadata,
}

impl Action<'_> {
    fn route(self) -> Result<(&'static str, Option<Value>), Error> {
        match self {
            Self::Create("") => Err(Error::Parameters),
            Self::Create(text) => Ok((
                "experimental.session.side.create",
                Some(json!({"question":text})),
            )),
            Self::List => Ok(("experimental.session.side.list", None)),
            Self::Metadata => Ok(("experimental.session.side.metadata", None)),
        }
    }
    /// Prepare the generated SDK method and input. Create starts a turn.
    ///
    /// # Errors
    /// Refuses invalid session IDs or an empty question.
    pub fn operation(self, session: &str) -> Result<(&'static str, Value), Error> {
        let (name, body) = self.route()?;
        let mut input = body.unwrap_or_else(|| json!({}));
        input["sessionID"] = session.into();
        identifier(&input["sessionID"], "ses").map_err(|_| Error::Parameters)?;
        Ok((name, input))
    }

    fn request(self, session: &Session<'_>) -> Result<Request, Error> {
        let (name, body) = self.route()?;
        let method = if body.is_some() { "POST" } else { "GET" };
        operation(session.request(name, &[], vec![], body)?, method)
    }
}

/// Validate a single create or list result against the main session.
/// Ordinary forks have the same shape. Confirm membership separately
/// through the metadata endpoint before preparing a handoff.
///
/// # Errors
/// Refuses unrelated, incomplete or self-referential forks.
pub fn validate(main: &str, info: &Value) -> Result<(), Error> {
    let id = identifier(&info["id"], "ses")?;
    let fork = &info["fork"];
    let source = identifier(&fork["sessionID"], "ses")?;
    let boundary = &fork["boundary"];
    identifier(&boundary["messageID"], "msg_")?;
    if id == main
        || source != main
        || !info["parentID"].is_null()
        || !matches!(boundary["type"].as_str(), Some("through" | "before"))
    {
        return Err(Error::Response);
    }
    Ok(())
}

/// A positive response from the trusted side metadata endpoint.
pub struct Metadata {
    main: String,
    thread: String,
    agent: Option<String>,
    model: Option<Value>,
}

impl Metadata {
    /// Bind unwrapped SDK data to a current thread snapshot. A null
    /// response means an ordinary session or an ordinary fork.
    ///
    /// # Errors
    /// Refuses mismatched ancestry, invalid selections and malformed data.
    pub fn confirm(info: &Value, value: &Value) -> Result<Option<Self>, Error> {
        if value.is_null() {
            return Ok(None);
        }
        let main = identifier(&value["mainSessionID"], "ses")?;
        validate(main, info)?;
        let agent = match &value["agent"] {
            Value::Null => None,
            Value::String(name) if !name.is_empty() => Some(name.clone()),
            _ => return Err(Error::Response),
        };
        let model = (!value["model"].is_null()).then(|| value["model"].clone());
        if let Some(model) = &model {
            super::check_model(model)?;
        }
        Ok(Some(Self {
            main: main.to_owned(),
            thread: identifier(&info["id"], "ses")?.to_owned(),
            agent,
            model,
        }))
    }

    #[must_use]
    pub fn main(&self) -> &str {
        &self.main
    }
    #[must_use]
    pub fn thread(&self) -> &str {
        &self.thread
    }
    #[must_use]
    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }
    #[must_use]
    pub fn model(&self) -> Option<&Value> {
        self.model.as_ref()
    }

    /// Collect user text after the most recent native notice from a
    /// complete, oldest-first thread transcript. Ignore inherited turns.
    ///
    /// # Errors
    /// Rejects missing boundaries, other sessions and malformed questions.
    pub fn questions<'a>(&self, session: &str, rows: &'a [Value]) -> Result<Vec<&'a str>, Error> {
        if session != self.thread
            || rows
                .iter()
                .any(|r| r.get("sessionID").is_some_and(|s| s != session))
        {
            return Err(Error::Response);
        }
        let index = rows
            .iter()
            .rposition(projection::notice)
            .ok_or(Error::Response)?;
        rows[index + 1..]
            .iter()
            .filter(|r| r["type"] == "user")
            .map(|r| r["text"].as_str().ok_or(Error::Response))
            .collect()
    }

    /// Queue a caller-composed suggestion in the main session. Review
    /// the exact body, including its provenance, with the user. Supply
    /// the original user questions separately from the model's suggestion.
    /// Claim the journal durably before sending the operation once.
    ///
    /// # Errors
    /// Refuses empty text, invalid message IDs, rejection and lost claims.
    pub fn handoff(
        &self,
        id: &str,
        text: &str,
        description: &str,
        approve: impl FnOnce(&Self, &Value) -> bool,
        claim: impl FnOnce(&Journal) -> bool,
    ) -> Result<(&'static str, Value, Journal), Error> {
        let body = json!({"id":id,"text":text,"description":description,"delivery":"queue",
            "metadata":{"source":"btw","sideID":self.thread}});
        identifier(&body["id"], "msg_").map_err(|_| Error::Parameters)?;
        if text.is_empty() || !approve(self, &body) {
            return Err(Error::Parameters);
        }
        Input::Synthetic.admit(&self.main, body, claim)
    }
}

impl Session<'_> {
    /// Ask the server to fork and enqueue one side question. Check any
    /// uncertain write against the side list before deciding how to recover.
    ///
    /// # Errors
    /// Fails on an unavailable operation, empty history, invalid question
    /// or a response outside the expected fork and project.
    pub fn create_side(
        &self,
        question: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Self, Error> {
        let request = Action::Create(question).request(self)?;
        let value = data(send(request)?)?;
        validate(self.id(), &value)?;
        if value["projectID"] != self.info()["projectID"]
            || value["location"] != self.info()["location"]
        {
            return Err(Error::Response);
        }
        Self::from_info(self.api, value, None)
    }

    /// Return the server's newest-first side threads, preserving order.
    /// Recheck each current location before resuming a thread.
    ///
    /// # Errors
    /// Fails on duplicates, unrelated threads or a malformed page.
    pub fn side_threads(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Self>, Error> {
        let Value::Array(rows) = data(send(Action::List.request(self)?)?)? else {
            return Err(Error::Response);
        };
        let mut ids = BTreeSet::new();
        rows.into_iter()
            .map(|row| {
                validate(self.id(), &row)?;
                let thread = Self::from_info(self.api, row, None)?;
                if !ids.insert(thread.id.clone()) {
                    return Err(Error::Response);
                }
                Ok(thread)
            })
            .collect()
    }

    /// Read this session's current side selection, if any.
    ///
    /// # Errors
    /// Refuses unconfirmed membership as in [`Metadata::confirm`].
    pub fn side_metadata(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Metadata>, Error> {
        let value = data(send(Action::Metadata.request(self)?)?)?;
        Metadata::confirm(self.info(), &value)
    }
}
