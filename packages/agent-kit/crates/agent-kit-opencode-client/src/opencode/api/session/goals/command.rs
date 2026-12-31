use super::{Error, Location, Request, Response, Tracker, json};
use crate::opencode::api::{
    remote::Directory,
    session::{empty, identifier, operation},
};
use std::sync::{Arc, Weak};

/// Mutations only. To inspect a goal, use [`Tracker::read`].
#[derive(Clone, Copy)]
pub enum Command<'a> {
    Set(&'a str),
    Pause,
    Resume,
    Clear,
}

/// An unsent native command. Persist the history boundary before submission.
/// It helps with reconciliation but cannot identify the command's author.
pub struct Prepared<'a> {
    pub before: Option<String>,
    pub previous: Option<String>,
    revision: Weak<()>,
    request: Request,
    receipt: Receipt<'a>,
}

/// A single command reply, independent of execution and goal freshness.
pub struct Receipt<'a> {
    location: &'a Location<'a>,
    allow_missing: bool,
}

impl<'a> Tracker<'a> {
    /// Resolve the current command inventory and newest message. Only GETs
    /// go to `fetch`. Hold the host's exclusive session lease throughout.
    /// Preparing a mutation invalidates previous goal evidence.
    ///
    /// # Errors
    /// Refuses reserved objectives, an unavailable command, a bad route
    /// or an ambiguous history boundary. No prompt fallback.
    pub fn prepare(
        &mut self,
        command: Command<'_>,
        mut fetch: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<Prepared<'a>, Error> {
        let text = match command {
            Command::Set(text) => {
                if matches!(
                    text.trim().to_ascii_lowercase().as_str(),
                    "" | "pause" | "resume" | "clear"
                ) {
                    return Err(Error::Parameters);
                }
                text
            }
            Command::Pause => "pause",
            Command::Resume => "resume",
            Command::Clear => "clear",
        };
        let name = "session.command";
        let body = json!({"name":"goal","text":text});
        let request = operation(self.session.request(name, &[], vec![], Some(body))?, "POST")?;
        self.session.api.contract(name)?.request(&request)?;
        let messages = operation(
            self.session.request(
                "session.message.list",
                &[],
                vec![
                    ("order".into(), "desc".into()),
                    ("limit".into(), "1".into()),
                ],
                None,
            )?,
            "GET",
        )?;
        let inventory = self.location.records(Directory::Commands, &mut fetch)?;
        if !inventory.iter().any(|row| row["name"] == "goal") {
            return Err(Error::Operation);
        }
        let page = fetch(messages)?.json()?;
        self.location.check()?;
        let before = match page["data"].as_array().map(Vec::as_slice) {
            Some([]) => None,
            Some([row])
                if row
                    .get("sessionID")
                    .is_none_or(|id| id == self.session.id()) =>
            {
                Some(identifier(&row["id"], "msg_")?.to_owned())
            }
            _ => return Err(Error::Response),
        };
        let cursor = page.get("cursor").filter(|v| !v.is_null());
        if cursor.is_some_and(|c| !c.is_object()) {
            return Err(Error::Response);
        }
        let previous = cursor
            .and_then(|c| c.get("previous"))
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 65536)
                    .map(String::from)
                    .ok_or(Error::Response)
            })
            .transpose()?;
        self.invalidate();
        Ok(Prepared {
            before,
            previous,
            request,
            revision: Arc::downgrade(&self.prepared),
            receipt: Receipt {
                location: self.location,
                allow_missing: matches!(command, Command::Pause | Command::Clear),
            },
        })
    }
}

impl<'a> Prepared<'a> {
    /// Release the request to the host once. Continue pumping questions,
    /// approvals and events while the server executes it.
    ///
    /// # Errors
    /// Rejects a retired location, another read, an intervening update
    /// or a superseded plan.
    pub fn submit(self) -> Result<(Request, Receipt<'a>), Error> {
        self.receipt.location.check()?;
        if self.revision.upgrade().is_none() {
            return Err(Error::Parameters);
        }
        Ok((self.request, self.receipt))
    }
}

impl Receipt<'_> {
    /// True for acknowledgement. False for a redundant pause or clear.
    /// Refresh separately before making another goal decision.
    ///
    /// # Errors
    /// Rejects all other replies. Reconcile uncertain writes before retrying.
    pub fn finish(self, reply: &Response) -> Result<bool, Error> {
        self.location.check()?;
        if self.allow_missing
            && reply.status == 500
            && reply.body.as_ref().is_some_and(|body| {
                body["_tag"] == "CommandExecutionError"
                    && body["command"] == "goal"
                    && body["message"] == "No goal is set."
            })
        {
            return Ok(false);
        }
        empty(reply)?;
        Ok(true)
    }
}
