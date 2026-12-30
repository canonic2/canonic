//! Read and compare session state without appending messages.
use super::super::checked::exchange;
use super::browse::include;
use super::{Error, Request, Response, Session, Value, identifier, operation};
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub enum ContextView {
    Usage { top: Option<u8> },
    Raw,
}

#[derive(Clone, Copy)]
pub enum Disclosure {
    Metadata,
    Prompt,
}

/// Patches for one user turn or a range of user turns. Omit context to
/// request full-file patches. The host sets its own response size budget.
#[derive(Default)]
pub struct Diff<'a> {
    pub from: Option<&'a str>,
    pub to: Option<&'a str>,
    pub context: Option<usize>,
}

fn rows(data: Value, key: &str) -> Result<Vec<Value>, Error> {
    let Value::Array(values) = data else {
        return Err(Error::Response);
    };
    let mut seen = BTreeSet::new();
    for value in &values {
        let id = value[key].as_str().ok_or(Error::Response)?;
        if id.is_empty() || !seen.insert(id) {
            return Err(Error::Response);
        }
    }
    Ok(values)
}

fn no_text(items: &Value) -> Result<(), Error> {
    for item in items.as_array().ok_or(Error::Response)? {
        if item.get("text").is_some() {
            return Err(Error::Response);
        }
    }
    Ok(())
}

impl ContextView {
    /// Validate an unwrapped SDK or HTTP report for the selected session.
    /// The returned sequence is the comparison point for other reports.
    /// Keep even metadata private. A title can include a message excerpt.
    ///
    /// # Errors
    /// Rejects a different session, missing sequence, unexpected prompt
    /// text or embedded message bodies in the raw index.
    pub fn check(self, session: &str, disclosure: Disclosure, info: &Value) -> Result<u64, Error> {
        if identifier(&info["sessionID"], "ses")? != session {
            return Err(Error::Response);
        }
        let text = matches!(disclosure, Disclosure::Prompt);
        match self {
            Self::Usage { .. } if !text => {
                no_text(&info["prompt"]["system"])?;
                no_text(&info["prompt"]["tools"])?;
            }
            Self::Raw => {
                for part in info["parts"].as_array().ok_or(Error::Response)? {
                    if part.get("text").is_some()
                        && (!text || !matches!(part["slot"].as_str(), Some("system" | "tools")))
                    {
                        return Err(Error::Response);
                    }
                }
            }
            Self::Usage { .. } => {}
        }
        info["throughSeq"].as_u64().ok_or(Error::Response)
    }
}

impl Session<'_> {
    fn inspect(
        &self,
        op: &str,
        extra: &[(&str, &str)],
        query: Vec<(String, String)>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let request = self.request(op, extra, query, None)?;
        exchange(self.api, op, operation(request, "GET")?, send)
    }

    /// Load the active epoch, in server order, after the latest compaction.
    ///
    /// # Errors
    /// Rejects repeated or invalid message identities.
    pub fn context(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let messages = rows(self.inspect("session.context", &[], vec![], send)?, "id")?;
        for message in &messages {
            identifier(&message["id"], "msg_")?;
        }
        Ok(messages)
    }

    /// Fetch an individual message body for an authorized lazy reference.
    ///
    /// # Errors
    /// Rejects a reply for any other message.
    pub fn message(
        &self,
        id: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        if !id.starts_with("msg_") {
            return Err(Error::Parameters);
        }
        let value = self.inspect("session.message.get", &[("messageID", id)], vec![], send)?;
        if identifier(&value["id"], "msg_")? != id {
            return Err(Error::Response);
        }
        Ok(value)
    }

    /// Inspect bucket and step usage, or the wire-ordered index. Request
    /// prompt text only after reviewing the intended recipient. Compare
    /// `throughSeq` before combining this result with another snapshot.
    ///
    /// # Errors
    /// Rejects invalid item budgets, cross-session results and unrequested
    /// prompt bodies. Message bodies are always separate from the index.
    pub fn context_report(
        &self,
        view: ContextView,
        disclosure: Disclosure,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let mut query = Vec::new();
        let (op, field) = match view {
            ContextView::Usage { top } => {
                if top.is_some_and(|n| !(1..=50).contains(&n)) {
                    return Err(Error::Parameters);
                }
                include(&mut query, "topItems", top);
                ("experimental.session.contextUsage", "includeText")
            }
            ContextView::Raw => ("experimental.session.contextRaw", "includePrompt"),
        };
        let text = matches!(disclosure, Disclosure::Prompt);
        include(&mut query, field, Some(text));
        let info = self.inspect(op, &[], query, send)?;
        view.check(self.id(), disclosure, &info)?;
        Ok(info)
    }

    /// Compare one or more turns. A file with `more` is incomplete.
    ///
    /// # Errors
    /// Rejects invalid requests and duplicate file entries.
    pub fn diff(
        &self,
        range: &Diff<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let mut query = Vec::new();
        include(&mut query, "from", range.from);
        include(&mut query, "to", range.to);
        include(&mut query, "context", range.context);
        rows(self.inspect("session.diff", &[], query, send)?, "file")
    }

    /// Retrieve attached instruction entries in their original order. The
    /// application decides whether to display or reuse any entry.
    ///
    /// # Errors
    /// Rejects duplicate keys and invalid responses.
    pub fn instructions(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        rows(
            self.inspect(
                "experimental.session.instructions.entry.list",
                &[],
                vec![],
                send,
            )?,
            "key",
        )
    }

    /// Request transient text against the current context. Review the exact
    /// prompt, files and skills before authorizing this potentially billable
    /// request. Retain returned usage and cost, even for empty text.
    ///
    /// # Errors
    /// Refuses denied input and malformed results. Do not replay an
    /// ambiguous request. The operation does not append to the transcript.
    pub fn generate_text(
        &self,
        body: Value,
        approve: impl FnOnce(&Self, &Value) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        if !body["prompt"].is_string() || !approve(self, &body) {
            return Err(Error::Parameters);
        }
        let op = "session.generate";
        let request = self.request(op, &[], vec![], Some(body))?;
        let result = exchange(self.api, op, operation(request, "POST")?, send)?;
        if !result["text"].is_string()
            || !result["tokens"].is_object()
            || !result["cost"].is_number()
        {
            return Err(Error::Response);
        }
        Ok(result)
    }
}
