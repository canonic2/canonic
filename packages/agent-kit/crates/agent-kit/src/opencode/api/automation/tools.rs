//! Project-scoped automation tools for a local host. The application owns
//! tool availability, authorization, descriptions and prompt templates.
use super::{Change, Error, Filter, Snapshot, Value, id, json, remote_action};
use crate::opencode::api::session::Session;
use canonic_mcp_kit::schema::PreparedSchema;
mod schema;
mod view;
pub(super) use schema::valid_result;
pub use view::Receipt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Create,
    Update,
    List,
    Pause,
    Resume,
    Delete,
}

/// The trusted session is separate from tool arguments. Keep any
/// authenticated tool call identity in the host for permission checks.
pub struct Call<'a> {
    tool: Tool,
    session: &'a Value,
    input: Value,
    previous: Option<Snapshot>,
}

impl<'a> Call<'a> {
    /// Bind one direct or Code Mode request to a locally enabled session.
    /// The lookup must enforce project ownership and read permissions.
    ///
    /// # Errors
    /// Rejects disabled callers, invalid arguments and foreign records.
    pub fn bind(
        caller: &str,
        session: &'a Value,
        name: &str,
        mut input: Value,
        enabled: bool,
        get: impl FnOnce(&str, &str) -> Result<Value, Error>,
    ) -> Result<Self, Error> {
        if !enabled {
            return Err(Error::Parameters);
        }
        Session::check_owner(session, Some(caller))?;
        let project = session["projectID"]
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or(Error::Response)?;
        let tool = Tool::ALL
            .into_iter()
            .find(|t| t.path() == name || t.direct() == name)
            .ok_or(Error::Parameters)?;
        PreparedSchema::new(&tool.schema())
            .map_err(|_| Error::Catalog)?
            .validate(&input)
            .map_err(|_| Error::Parameters)?;
        let previous = match tool {
            Tool::Create => {
                input["sessionID"] = caller.into();
                None
            }
            Tool::List => None,
            _ => {
                let key = id(&input)?;
                let info = get(project, key)?;
                if info["projectID"] != project {
                    return Err(Error::Response);
                }
                Some(Filter::default().snapshot(key, info)?)
            }
        };
        Ok(Self {
            tool,
            session,
            input,
            previous,
        })
    }

    #[must_use]
    pub fn tool(&self) -> Tool {
        self.tool
    }

    #[must_use]
    pub fn session(&self) -> &Value {
        self.session
    }

    /// The create input includes the authenticated session ID.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }

    #[must_use]
    pub fn previous(&self) -> Option<&Value> {
        self.previous.as_ref().map(Snapshot::info)
    }

    /// A paused automation whose saved folder is missing can still
    /// accept edits preserving its effective trigger and action. Never
    /// use this to override a disabled setting or an authorization error.
    #[must_use]
    pub fn allows_missing_directory(&self) -> bool {
        let Some(previous) = self.previous() else {
            return false;
        };
        if self.tool != Tool::Update
            || previous["status"] != "paused"
            || self
                .input
                .get("trigger")
                .is_some_and(|trigger| *trigger != previous["trigger"])
        {
            return false;
        }
        let Some(mut action) = self.input.get("action").cloned() else {
            return true;
        };
        if action["type"] == "prompt" && action.get("to").is_none() {
            let Some(owner) = previous["sessionID"].as_str() else {
                return false;
            };
            action["to"] = json!({"session":owner});
        }
        action == previous["action"]
    }

    /// Recheck the session, target and availability under the host's
    /// write lock after policy approval. Hold the lock through submission.
    ///
    /// # Errors
    /// Refuses changed records or a disabled host.
    pub fn confirm(
        &self,
        session: &Value,
        latest: Option<&Value>,
        enabled: bool,
    ) -> Result<(), Error> {
        if !enabled || session != self.session || latest != self.previous() {
            return Err(Error::Response);
        }
        Ok(())
    }

    /// Select a timer SDK mutation after approval. Use a local host for
    /// authenticated event watches and project-scoped lists. The SDK list
    /// accepts only a session or directory filter.
    ///
    /// # Errors
    /// Refuses list calls, event watches and stale reviews.
    pub fn sdk(
        &self,
        session: &Value,
        latest: Option<&Value>,
        enabled: bool,
    ) -> Result<(&'static str, Value), Error> {
        self.confirm(session, latest, enabled)?;
        remote_action(&self.input)?;
        if let Some(record) = latest {
            remote_action(record)?;
        }
        if self.tool == Tool::Create {
            return Ok(("experimental.automation.create", self.input.clone()));
        }
        let info = latest.ok_or(Error::Parameters)?;
        let change = match self.tool {
            Tool::Update => {
                let mut body = self.input.clone();
                body.as_object_mut().ok_or(Error::Parameters)?.remove("id");
                Change::Edit(body)
            }
            Tool::Pause => Change::Pause,
            Tool::Resume => Change::Resume,
            Tool::Delete => {
                return Ok((
                    "experimental.automation.delete",
                    json!({"automationID":id(info)?}),
                ));
            }
            Tool::Create | Tool::List => return Err(Error::Parameters),
        };
        change.operation(info)
    }
}

/// A local host scoped to one authenticated principal. Reject inaccessible
/// sessions and projects before returning any data. Keep the final read and
/// submission serialized with other changes. Authorize any new prompt
/// target, code, event source and unattended tools in the resulting plan.
pub trait Host {
    /// # Errors
    /// Reject an unavailable caller. Return its current local enabled flag.
    fn caller(&mut self, id: &str) -> Result<(Value, bool), Error>;
    /// # Errors
    /// Reject missing or unauthorized records.
    fn get(&mut self, project: &str, id: &str) -> Result<Value, Error>;
    /// # Errors
    /// Fail closed if the operation or any part of its scope is unapproved.
    fn approve(&mut self, call: &Call<'_>) -> Result<(), Error>;
    /// # Errors
    /// Reject a failed or uncertain operation. For lists return only
    /// approved records of this project and an ISO UTC timestamp.
    fn invoke(&mut self, call: &Call<'_>) -> Result<Receipt, Error>;
}

/// Execute a reviewed tool and return its structured private output.
/// Do not retry on error without reconciling the original request.
///
/// # Errors
/// Rejects a stale caller or record and propagates host and receipt errors.
pub fn run(
    host: &mut impl Host,
    caller: &str,
    name: &str,
    input: Value,
    local: impl FnMut(&str, i64) -> Result<String, Error>,
) -> Result<Value, Error> {
    let (session, enabled) = host.caller(caller)?;
    let call = Call::bind(caller, &session, name, input, enabled, |project, key| {
        host.get(project, key)
    })?;
    host.approve(&call)?;
    let (current, active) = host.caller(caller)?;
    if !active || session != current {
        return Err(Error::Response);
    }
    let latest = call
        .previous()
        .map(|row| {
            host.get(
                session["projectID"].as_str().ok_or(Error::Response)?,
                id(row)?,
            )
        })
        .transpose()?;
    call.confirm(&current, latest.as_ref(), active)?;
    let receipt = host.invoke(&call)?;
    call.output(receipt, local)
}
