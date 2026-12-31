//! Session lifecycle over an application-authorized server transport.
//! Use the same server, account and tenant for a handle's entire lifetime.
use super::{Api, Error, Request, Response};
use serde_json::{Value, json};

#[cfg(feature = "relay")]
pub mod assets;
#[cfg(feature = "relay")]
pub mod browse;
pub mod command;
mod confirmation;
pub mod failure;
pub mod goals;
mod inbox;
#[cfg(feature = "relay")]
pub mod inspect;
mod journal;
mod movement;
mod native;
pub mod persistent;
mod question;
pub mod retention;
mod review;
pub mod side;
pub mod subagent;
pub mod transcript;
#[cfg(feature = "relay")]
pub mod workspace;
pub use confirmation::{ReadMarker, Relocation};
pub use inbox::{Delivery, Input, Submission};
#[cfg(feature = "sessions")]
pub use journal::Stream;
pub use journal::{Compaction, Journal, Outcome, Progress};
pub use movement::Move;
pub use native::{CheckpointRoute, NativeWindow};
pub use review::{
    Decision, Pending, Requests, Revert, RevertSnapshot, Review, ReviewSnapshot, Settlement,
};

/// A session confirmed by its server. Read current mutable state with
/// [`Session::refresh`] before making policy decisions.
pub struct Session<'a> {
    api: &'a Api<'a>,
    id: String,
    info: Value,
}

/// # Errors
/// Rejects a missing identifier, an unexpected prefix or an invalid path segment.
pub fn identifier<'a>(value: &'a Value, prefix: &str) -> Result<&'a str, Error> {
    value
        .as_str()
        .filter(|id| {
            id.starts_with(prefix) && super::paths::append(&mut String::new(), "id", id).is_ok()
        })
        .ok_or(Error::Response)
}

fn operation(request: Request, verb: &str) -> Result<Request, Error> {
    if request.method == verb {
        Ok(request)
    } else {
        Err(Error::Catalog)
    }
}

fn data(response: Response) -> Result<Value, Error> {
    let mut result = response.json()?;
    result
        .as_object_mut()
        .and_then(|o| o.remove("data"))
        .ok_or(Error::Response)
}

fn empty(response: &Response) -> Result<(), Error> {
    if response.status == 204 && response.body.is_none() {
        Ok(())
    } else {
        Err(Error::Response)
    }
}

// The server persists an omitted variant as "default". Compare all other
// fields exactly and never alter the model supplied by the caller.
#[must_use]
pub fn same_model(a: &Value, b: &Value) -> bool {
    fn explicit(value: &Value) -> Value {
        let mut selection = value.clone();
        if selection.is_object() && selection.get("variant").is_none() {
            selection["variant"] = "default".into();
        }
        selection
    }
    a == b || explicit(a) == explicit(b)
}

fn verify(
    parent: &Session<'_>,
    fresh: &Session<'_>,
    agent: &Value,
    model: &Value,
) -> Result<(), Error> {
    if ["location", "projectID", "parentID", "permissions", "revert"]
        .iter()
        .any(|key| parent.info()[*key] != fresh.info()[*key])
        || fresh.info()["time"].get("archived").is_some()
        || &fresh.info()["agent"] != agent
        || !same_model(&fresh.info()["model"], model)
    {
        return Err(Error::Response);
    }
    Ok(())
}

fn inherited(session: &Session<'_>) -> Result<Value, Error> {
    let model = &session.info()["model"];
    check_model(model)?;
    Ok(model.clone())
}

fn check_model(model: &Value) -> Result<(), Error> {
    if !model.is_null()
        && (model["providerID"].as_str().is_none_or(str::is_empty)
            || model["id"].as_str().is_none_or(str::is_empty)
            || model
                .get("variant")
                .is_some_and(|v| v.as_str().is_none_or(str::is_empty)))
    {
        return Err(Error::Response);
    }
    Ok(())
}

fn unchanged(parent: &Session<'_>, fresh: &Session<'_>) -> Result<(), Error> {
    verify(
        parent,
        fresh,
        &parent.info()["agent"],
        &parent.info()["model"],
    )
}

impl<'a> Api<'a> {
    /// Create a root or linked child. A caller-supplied ID can return an
    /// existing session unchanged. Inspect the actual agent, model, rules
    /// and location before submitting anything.
    ///
    /// # Errors
    /// Refuses invalid IDs and conflicting returned IDs, roots or parents.
    pub fn create_session(
        &'a self,
        input: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Session<'a>, Error> {
        if !input.is_object() {
            return Err(Error::Parameters);
        }
        let id = optional(&input["id"], "ses")?;
        let parent = optional(&input["parentID"], "ses")?;
        let directory = input["location"]["directory"].as_str().map(String::from);
        let request = self.prepare("session.create", &[], vec![], Some(input))?;
        let session = Session::confirmed(self, send(operation(request, "POST")?)?, id.as_deref())?;
        if session.info["parentID"].as_str() != parent.as_deref()
            || (parent.is_none()
                && directory.is_some_and(|d| session.info["location"]["directory"] != d))
        {
            return Err(Error::Response);
        }
        Ok(session)
    }

    /// Reopen a known ID without starting a turn.
    ///
    /// # Errors
    /// Rejects a response for another session.
    pub fn open_session(
        &'a self,
        id: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Session<'a>, Error> {
        if !id.starts_with("ses") {
            return Err(Error::Parameters);
        }
        let request = self.prepare("session.get", &[("sessionID", id)], vec![], None)?;
        Session::confirmed(self, send(operation(request, "GET")?)?, Some(id))
    }

    /// Import a host-reviewed transcript, including earlier export formats.
    /// Check the resulting session and its new location before use.
    ///
    /// # Errors
    /// Rejects missing messages, missing metadata and invalid session replies.
    pub fn import_session(
        &'a self,
        input: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Session<'a>, Error> {
        if !input["messages"].is_array() || !input["info"].is_object() {
            return Err(Error::Parameters);
        }
        let request = self.prepare("experimental.session.import", &[], vec![], Some(input))?;
        Session::confirmed(self, send(operation(request, "POST")?)?, None)
    }
}

fn optional(value: &Value, prefix: &str) -> Result<Option<String>, Error> {
    if value.is_null() {
        return Ok(None);
    }
    identifier(value, prefix)
        .map(|v| Some(v.to_owned()))
        .map_err(|_| Error::Parameters)
}

/// Commands acknowledged without a result. Pass the exact native body
/// where indicated. No prompt, inherited environment or permission is added.
pub enum Action<'a> {
    Update(Value),
    SwitchAgent(&'a str),
    SwitchModel(Value),
    Move(&'a str, Delivery),
    Command(Value),
    ActivateSkill(&'a str, bool),
    Shell(Value),
    ReplaceEnvironment(&'a std::collections::BTreeMap<String, String>),
    PutInstruction(&'a str, Value),
    RemoveInstruction(&'a str),
    MarkViewed(u64),
    Background,
    Wait,
}

struct Route<'a> {
    verb: &'static str,
    name: &'static str,
    body: Option<Value>,
    key: Option<&'a str>,
}

impl<'a> Action<'a> {
    /// Prepare one generated SDK call for the confirmed session. Review
    /// the action before dispatch, including any command, environment,
    /// instruction or destination. An acknowledgement is not delivery.
    ///
    /// # Errors
    /// Refuses a conflicting session, malformed arguments and invalid route keys.
    pub fn operation(self, session: &str) -> Result<(&'static str, Value), Error> {
        let route = self.route()?;
        let mut fields = route.body.unwrap_or_else(|| json!({}));
        if !fields.is_object() || fields.get("sessionID").is_some() {
            return Err(Error::Parameters);
        }
        fields["sessionID"] = session.into();
        identifier(&fields["sessionID"], "ses").map_err(|_| Error::Parameters)?;
        if let Some(key) = route.key {
            super::paths::append(&mut String::new(), "key", key)?;
            fields["key"] = key.into();
        }
        Ok((route.name, fields))
    }

    fn route(self) -> Result<Route<'a>, Error> {
        let mut key = None;
        let (verb, name, body) = match self {
            Self::Update(body) => ("PATCH", "session.update", Some(body)),
            Self::SwitchAgent(agent) => {
                ("POST", "session.switchAgent", Some(json!({"agent":agent})))
            }
            Self::SwitchModel(model) => {
                ("POST", "session.switchModel", Some(json!({"model":model})))
            }
            Self::Move(directory, delivery) => (
                "POST",
                "session.move",
                Some(json!({"directory":directory,"delivery":delivery.wire()})),
            ),
            Self::Command(body) => ("POST", "session.command", Some(body)),
            Self::ActivateSkill(id, resume) => (
                "POST",
                "experimental.session.skill",
                Some(json!({"id":id,"resume":resume})),
            ),
            Self::Shell(body) => ("POST", "session.shell", Some(body)),
            Self::ReplaceEnvironment(variables) => (
                "PUT",
                "session.environment",
                Some(json!({"variables":variables})),
            ),
            Self::MarkViewed(idle) => ("POST", "session.view", Some(json!({"idle":idle}))),
            Self::Background => ("POST", "session.background", None),
            Self::Wait => ("POST", "experimental.session.wait", None),
            Self::PutInstruction(field, value) => {
                super::super::instructions::history::entry(field, Some(&value))
                    .map_err(|_| Error::Parameters)?;
                key = Some(field);
                (
                    "PUT",
                    "experimental.session.instructions.entry.put",
                    Some(json!({"value":value})),
                )
            }
            Self::RemoveInstruction(field) => {
                super::super::instructions::history::entry(field, None)
                    .map_err(|_| Error::Parameters)?;
                key = Some(field);
                (
                    "DELETE",
                    "experimental.session.instructions.entry.remove",
                    None,
                )
            }
        };
        Ok(Route {
            verb,
            name,
            body,
            key,
        })
    }
}

impl<'a> Session<'a> {
    fn confirmed(
        api: &'a Api<'a>,
        response: Response,
        expected: Option<&str>,
    ) -> Result<Self, Error> {
        Self::from_info(api, data(response)?, expected)
    }

    /// # Errors
    /// Rejects invalid session metadata or a mismatch with the expected session.
    pub fn check_owner<'v>(info: &'v Value, expected: Option<&str>) -> Result<&'v str, Error> {
        let id = identifier(&info["id"], "ses")?;
        if expected.is_some_and(|s| s != id)
            || info["location"]["directory"]
                .as_str()
                .is_none_or(str::is_empty)
            || !info["projectID"].is_string()
            || info
                .get("parentID")
                .is_some_and(|v| identifier(v, "ses").is_err())
        {
            return Err(Error::Response);
        }
        Ok(id)
    }

    fn from_info(api: &'a Api<'a>, info: Value, expected: Option<&str>) -> Result<Self, Error> {
        let id = Self::check_owner(&info, expected)?;
        Ok(Self {
            api,
            id: id.into(),
            info,
        })
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Last confirmed snapshot. Mutations do not change this cached value.
    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Prepare any session-bound operation, including extension routes.
    /// Always bind this session, even for a nested resource.
    ///
    /// # Errors
    /// Rejects attempted scope overrides and incompatible operations.
    pub fn request(
        &self,
        name: &str,
        extra: &[(&str, &str)],
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> Result<Request, Error> {
        let mut ids = vec![("sessionID", self.id())];
        ids.extend_from_slice(extra);
        self.api.prepare(name, &ids, query, body)
    }

    /// Replace the last snapshot after successful identity checks.
    ///
    /// # Errors
    /// On failure the previous snapshot is preserved.
    pub fn refresh(
        &mut self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        self.info = self.api.open_session(self.id(), send)?.info;
        Ok(())
    }

    /// Fork before a given message, otherwise copy visible history.
    /// Refresh first and serialize competing edits. A staged revert
    /// supplies the default cutoff, including for older servers.
    ///
    /// # Errors
    /// Rejects a mismatched fork source, boundary or reused session ID.
    pub fn fork(
        &self,
        before: Option<&str>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Self, Error> {
        self.try_fork(before, send)?.ok_or(Error::Response)
    }

    /// Like [`Self::fork`], returning `None` for the server's explicit
    /// empty-history refusal. No new session or message is created locally.
    ///
    /// # Errors
    /// Other refusals and mismatched sources or boundaries are errors.
    pub fn try_fork(
        &self,
        before: Option<&str>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Self>, Error> {
        let before = match (before, self.info.get("revert")) {
            (None, Some(revert)) => Some(identifier(&revert["messageID"], "msg")?),
            (other, _) => other,
        };
        let input = before.map_or_else(|| json!({}), |id| json!({"before":id}));
        let request = self.request("session.fork", &[], vec![], Some(input))?;
        let reply = send(operation(request, "POST")?)?;
        if before.is_none()
            && reply.status == 400
            && reply.body.as_ref().is_some_and(|body| {
                body["_tag"] == "InvalidRequestError" && body["kind"] == "empty_session"
            })
        {
            return Ok(None);
        }
        let fork = Self::confirmed(self.api, reply, None)?;
        let origin = &fork.info["fork"];
        let boundary = &origin["boundary"];
        let message = identifier(&boundary["messageID"], "msg")?;
        if fork.id == self.id
            || origin["sessionID"] != self.id
            || match before {
                Some(id) => boundary["type"] != "before" || message != id,
                None => boundary["type"] != "through",
            }
        {
            return Err(Error::Response);
        }
        Ok(Some(fork))
    }

    /// Export one transcript. The host controls sanitization and disclosure.
    ///
    /// # Errors
    /// Rejects unrelated sessions or malformed exports.
    pub fn export(
        &self,
        sanitize: bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let request = self.request(
            "experimental.session.export",
            &[],
            vec![("sanitize".into(), sanitize.to_string())],
            None,
        )?;
        let result = data(send(operation(request, "GET")?)?)?;
        if result["info"]["id"] != self.id || !result["messages"].is_array() {
            return Err(Error::Response);
        }
        Ok(result)
    }

    /// Apply one host-approved action. Wait only observes process idleness.
    /// Mark viewed with the idle timestamp actually observed by the viewer.
    ///
    /// # Errors
    /// Refuses an unexpected method or acknowledgement. No automatic retry.
    pub fn apply(
        &self,
        action: Action<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let route = action.route()?;
        let extra: Vec<_> = route.key.into_iter().map(|key| ("key", key)).collect();
        let request = self.request(route.name, &extra, vec![], route.body)?;
        empty(&send(operation(request, route.verb)?)?)
    }

    /// Interrupt work in this server process. Explicitly select whether
    /// the agent should resume. False means no execution was interrupted.
    ///
    /// # Errors
    /// Rejects a missing interruption status.
    pub fn interrupt(
        &self,
        resume: bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<bool, Error> {
        let request = self.request(
            "session.interrupt",
            &[],
            vec![("resume".into(), resume.to_string())],
            None,
        )?;
        send(operation(request, "POST")?)?.json()?["interrupted"]
            .as_bool()
            .ok_or(Error::Response)
    }

    /// Delete this session and its children after host confirmation.
    ///
    /// # Errors
    /// A failed acknowledgement requires checking server state.
    pub fn remove(
        self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let request = self.request("session.remove", &[], vec![], None)?;
        empty(&send(operation(request, "DELETE")?)?)
    }
}
