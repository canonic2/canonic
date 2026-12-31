//! Transport-independent SDK login plans. Keep one server, credential
//! context and directory for the full lifetime of a login.
use super::{Action, Direct, Error, Flow, Integration, Phase, Policies, Value, field, json};
use crate::opencode::api::paths;

fn args(scope: Integration<'_>, mut input: Value) -> Result<Value, Error> {
    if !input.is_object()
        || ["integrationID", "attemptID", "location"]
            .iter()
            .any(|k| input.get(*k).is_some())
    {
        return Err(Error::Parameters);
    }
    input["integrationID"] = scope.id.into();
    if let Some(directory) = scope.directory {
        input["location"] = json!({"directory":directory});
    }
    Ok(input)
}

impl<'a> Integration<'a> {
    /// Prepare an SDK source registration after reviewing the exact HTTPS
    /// origin, location and server-side discovery policy. Use the canonical
    /// [`crate::opencode::config::origin::Endpoint::id`] as the integration ID.
    /// Inspect the discovered method separately before starting a login.
    ///
    /// # Errors
    /// Refuses noncanonical origins, invalid directories, policy denials
    /// and registrations rejected by the host.
    pub fn register_source(
        self,
        policies: &Policies,
        approve: impl FnOnce(Self) -> bool,
    ) -> Result<(&'static str, Value), Error> {
        let origin = crate::opencode::config::origin::Endpoint::new(self.id)
            .map_err(|_| Error::Parameters)?;
        if self.id != origin.id()
            || self
                .directory
                .is_some_and(|s| s.trim().is_empty() || s.chars().any(char::is_control))
            || policies.blocked(Action::Connect, self.id)
            || !approve(self)
        {
            return Err(Error::Parameters);
        }
        let mut input = json!({"url":self.id});
        if let Some(directory) = self.directory {
            input["location"] = json!({"directory":directory});
        }
        Ok(("experimental.integration.wellknown.add", input))
    }

    pub(super) fn permit(
        &self,
        policies: &Policies,
        input: &Value,
        key: &str,
    ) -> Result<(), Error> {
        if policies.blocked(Action::Connect, self.id)
            || field(input, key).is_err()
            || self.directory.is_some_and(str::is_empty)
            || self.id.trim().is_empty()
            || self.id.chars().any(char::is_control)
        {
            return Err(Error::Parameters);
        }
        Ok(())
    }

    /// Prepare an SDK key or external connection. Dispatch once after
    /// approving this method, location and any supplied answers.
    ///
    /// # Errors
    /// Rejects denied integrations, missing fields and scope overrides.
    pub fn direct(
        &self,
        policies: &Policies,
        method: Direct,
        input: Value,
    ) -> Result<(&'static str, Value), Error> {
        let (name, key) = method.fields();
        self.permit(policies, &input, key)?;
        Ok((name, args(*self, input)?))
    }

    /// Prepare an SDK OAuth or command attempt. Review the plugin and
    /// executable before preparing a command login.
    ///
    /// # Errors
    /// Rejects denied integrations, absent methods and scope overrides.
    pub fn authorize(
        self,
        policies: &Policies,
        flow: Flow,
        input: Value,
    ) -> Result<Start<'a>, Error> {
        self.permit(policies, &input, "methodID")?;
        Ok(Start {
            scope: self,
            flow,
            input: args(self, input)?,
        })
    }
}

impl Direct {
    pub(super) fn fields(self) -> (&'static str, &'static str) {
        match self {
            Self::Key => ("integration.connect.key", "key"),
            Self::External => ("integration.connect.external", "methodID"),
        }
    }
}

/// A reviewed start request. Reconcile an uncertain start before retrying.
#[must_use]
pub struct Start<'a> {
    scope: Integration<'a>,
    flow: Flow,
    input: Value,
}

impl<'a> Start<'a> {
    #[must_use]
    pub fn operation(&self) -> (String, &Value) {
        (self.flow.operation("connect"), &self.input)
    }

    /// Bind the SDK's location and attempt to this request.
    ///
    /// # Errors
    /// Rejects an unrelated directory or malformed instructions.
    pub fn accept(self, result: Value) -> Result<Login<'a>, Error> {
        Login::bind(self.scope, self.flow, result)
    }
}

/// A live command or OAuth attempt. Instructions and status can contain
/// private URLs, command output or provider messages.
pub struct Login<'a> {
    integration: &'a str,
    directory: String,
    pub(super) flow: Flow,
    id: String,
    phase: Phase,
    initial: Value,
}

impl<'a> Login<'a> {
    pub(super) fn bind(
        scope: Integration<'a>,
        flow: Flow,
        mut result: Value,
    ) -> Result<Self, Error> {
        let directory = field(&result["location"], "directory")?.to_owned();
        if scope.directory.is_some_and(|d| d != directory) {
            return Err(Error::Response);
        }
        let initial = result.get_mut("data").ok_or(Error::Response)?.take();
        let id = field(&initial, "attemptID")?.to_owned();
        paths::append(&mut String::new(), "attemptID", &id).map_err(|_| Error::Response)?;
        if !initial["time"]["created"].is_u64()
            || !initial["time"]["expires"].is_u64()
            || (flow == Flow::OAuth
                && (!matches!(initial["mode"].as_str(), Some("auto" | "code"))
                    || !initial["instructions"].is_string()
                    || !initial["url"].is_string()))
        {
            return Err(Error::Response);
        }
        Ok(Self {
            integration: scope.id,
            directory,
            flow,
            id,
            phase: Phase::Pending,
            initial,
        })
    }
    pub(super) fn scope(&self) -> Integration<'_> {
        Integration {
            id: self.integration,
            directory: Some(&self.directory),
        }
    }
    pub(super) fn id(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.phase
    }
    #[must_use]
    pub fn instructions(&self) -> &Value {
        &self.initial
    }

    fn request(&self, action: &str, body: Value) -> (String, Value) {
        let mut input = body;
        input["integrationID"] = self.integration.into();
        input["location"] = json!({"directory":self.directory});
        input["attemptID"] = self.id.clone().into();
        (self.flow.operation(action), input)
    }

    /// Poll once on the same host, even after an uncertain submission.
    #[must_use]
    pub fn status(&self) -> (String, Value) {
        self.request("status", json!({}))
    }

    /// Apply the SDK result of the current attempt's status request.
    ///
    /// # Errors
    /// Rejects mismatched location, identity, lifetime or status.
    pub fn update(&mut self, mut result: Value) -> Result<Value, Error> {
        let data = result.get_mut("data").ok_or(Error::Response)?.take();
        if result["location"]["directory"] != self.directory
            || data["time"] != self.initial["time"]
            || data.get("attemptID").is_some_and(|v| v != self.id.as_str())
        {
            return Err(Error::Response);
        }
        self.phase = match data["status"].as_str() {
            Some("pending") => self.phase,
            Some("complete") => Phase::Complete,
            Some("failed") if data["message"].is_string() => Phase::Failed,
            Some("expired") => Phase::Expired,
            _ => return Err(Error::Response),
        };
        Ok(data)
    }

    /// Prepare one OAuth code or requested paste. Authorize the destination
    /// and apply the host deadline before releasing any sensitive value.
    ///
    /// # Errors
    /// Refuses unrequested codes, denied integrations and retries.
    pub fn submit(&mut self, policies: &Policies, code: String) -> Result<Pending<'_, 'a>, Error> {
        if self.phase != Phase::Pending
            || self.flow != Flow::OAuth
            || (self.initial["mode"] != "code" && self.initial["paste"] != true)
            || policies.blocked(Action::Connect, self.integration)
            || code.is_empty()
        {
            return Err(Error::Parameters);
        }
        let mut payload = json!({});
        payload["code"] = code.into();
        Ok(self.pending("complete", Some(payload), Phase::Submitted))
    }

    /// Prepare a cancellation of this exact login.
    ///
    /// # Errors
    /// Refuses a terminal state or a write with an unknown outcome.
    pub fn cancel(&mut self) -> Result<Pending<'_, 'a>, Error> {
        if !matches!(self.phase, Phase::Pending | Phase::Submitted) {
            return Err(Error::Parameters);
        }
        Ok(self.pending("cancel", None, Phase::Cancelled))
    }

    fn pending(
        &mut self,
        action: &'static str,
        body: Option<Value>,
        phase: Phase,
    ) -> Pending<'_, 'a> {
        self.phase = Phase::Uncertain;
        Pending {
            login: self,
            action,
            body,
            phase,
        }
    }
}

/// An in-flight write. Drop on failure, then poll to reconcile. The
/// attempt stays uncertain until the host can establish a terminal status.
#[must_use]
pub struct Pending<'s, 'a> {
    login: &'s mut Login<'a>,
    action: &'static str,
    body: Option<Value>,
    phase: Phase,
}

impl Pending<'_, '_> {
    /// Issue these SDK arguments once before consuming the receipt.
    #[must_use]
    pub fn operation(&self) -> (String, Value) {
        self.login
            .request(self.action, self.body.clone().unwrap_or_else(|| json!({})))
    }
    /// Confirm an empty success response. Poll after a submission.
    pub fn confirm(self) {
        self.login.phase = self.phase;
    }

    pub(super) fn send(
        mut self,
        api: &super::Api<'_>,
        send: impl FnOnce(super::Request) -> Result<super::Response, Error>,
    ) -> Result<(), Error> {
        let verb = if self.body.is_some() {
            "POST"
        } else {
            "DELETE"
        };
        let login = &*self.login;
        let request = login.scope().request(
            api,
            &login.flow.operation(self.action),
            Some(login.id()),
            self.body.take(),
        )?;
        super::acknowledged(&send(super::require(request, verb)?)?)?;
        self.confirm();
        Ok(())
    }
}
