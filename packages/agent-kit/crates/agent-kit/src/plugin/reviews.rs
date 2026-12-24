//! Opt-in V2 form and permission methods for [`super::Host::provide`].
//! Bind a service to one reviewed plugin, account and server. Serialize
//! relocation and competing replies through the final write.
use super::Error;
use crate::opencode::api::session::{Decision, Requests, Review, Session, identifier};
use serde_json::{Value, json};
use std::future::Future;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    ListForms,
    CreateForm,
    GetForm,
    Answer,
    Cancel,
    ListPermissions,
    GetPermission,
    Decide,
}

/// Application controls for a single plugin. Calls carry SDK operation IDs
/// with unwrapped JSON arguments. Never pass the owner record to the plugin.
pub trait Service: Send {
    /// Authorize lookup by ID first, then check the resolved owner including
    /// project, directory and parent. Deny unknown sessions and locations.
    fn allowed(&mut self, method: Method, input: &Value, owner: Option<&Value>) -> bool;

    /// Inspect the host's loaded locations without starting a service.
    fn loaded(&mut self, owner: &Value) -> impl Future<Output = Result<bool, Error>> + Send;

    /// Review the precise proposed change. Only creation has no prior detail.
    fn approve(
        &mut self,
        method: Method,
        input: &Value,
        owner: &Value,
        detail: Option<&Value>,
    ) -> impl Future<Output = bool> + Send;

    /// Bind operations and their events to the given owner. Only `session.get`
    /// has no owner and must not load the directory. Enforce the binding at
    /// dispatch. Return `None` for an acknowledged void operation only.
    fn call(
        &mut self,
        owner: Option<&Value>,
        operation: &'static str,
        input: &Value,
    ) -> impl Future<Output = Result<Option<Value>, Error>> + Send;
}

impl Method {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::ListForms => "session.form.list",
            Self::CreateForm => "session.form.create",
            Self::GetForm => "session.form.get",
            Self::Answer => "session.form.reply",
            Self::Cancel => "session.form.cancel",
            Self::ListPermissions => "permission.list",
            Self::GetPermission => "permission.get",
            Self::Decide => "permission.reply",
        }
    }

    fn fields(self) -> &'static [&'static str] {
        match self {
            Self::ListForms | Self::ListPermissions => &[],
            Self::CreateForm => &["id", "title", "metadata", "fields"],
            Self::GetForm => &["formID"],
            Self::Answer => &["formID", "answer"],
            Self::Cancel => &["formID", "message"],
            Self::GetPermission => &["requestID"],
            Self::Decide => &["requestID", "decision", "message"],
        }
    }

    async fn owner(
        self,
        service: &mut impl Service,
        input: &Value,
        session: &str,
    ) -> Result<Value, Error> {
        if !service.allowed(self, input, None) {
            return Err(Error::Request);
        }
        let info = service
            .call(None, "session.get", &json!({"sessionID":session}))
            .await?
            .ok_or(Error::Response)?;
        Session::check_owner(&info, Some(session)).map_err(|_| Error::Response)?;
        if !service.allowed(self, input, Some(&info)) {
            return Err(Error::Request);
        }
        Ok(info)
    }

    async fn confirm(
        self,
        service: &mut impl Service,
        input: &Value,
        session: &str,
        owner: &Value,
        detail: Option<&Value>,
    ) -> Result<Value, Error> {
        if !service.approve(self, input, owner, detail).await {
            return Err(Error::Request);
        }
        let current = self.owner(service, input, session).await?;
        if ["location", "projectID", "parentID", "permissions"]
            .iter()
            .any(|key| current[*key] != owner[*key])
            || current["time"]["archived"] != owner["time"]["archived"]
        {
            return Err(Error::Request);
        }
        Ok(current)
    }

    /// Route one plugin call. Pass the arguments received by the provided
    /// method. Grant each method separately. Lists of unloaded locations
    /// return an empty array without waking the session.
    ///
    /// # Errors
    /// Refuses malformed calls, foreign records, stale approvals and denied
    /// access. Reconcile uncertain writes before attempting another action.
    pub async fn invoke(
        self,
        args: &[Value],
        service: &mut impl Service,
    ) -> Result<Option<Value>, Error> {
        let input = match args {
            [value] => value,
            [value, options] if options.is_null() || options == &json!({}) => value,
            _ => return Err(Error::Request),
        };
        let session = identifier(&input["sessionID"], "ses").map_err(|_| Error::Request)?;
        let fields = self.fields();
        if input
            .as_object()
            .ok_or(Error::Request)?
            .keys()
            .any(|key| key != "sessionID" && !fields.contains(&key.as_str()))
        {
            return Err(Error::Request);
        }
        let owner = self.owner(service, input, session).await?;
        match self {
            Self::ListForms | Self::ListPermissions => {
                if !service.loaded(&owner).await? {
                    return Ok(Some(json!([])));
                }
                let (kind, name) = if self == Self::ListForms {
                    (Requests::Forms, "session.form.list")
                } else {
                    (Requests::Permissions, "session.permission.list")
                };
                let result = request_json(service, &owner, name, input).await?;
                kind.check_list(result.as_array().ok_or(Error::Response)?, session)
                    .map_err(|_| Error::Response)?;
                Ok(Some(result))
            }
            Self::CreateForm => {
                let id = input
                    .get("id")
                    .filter(|id| !id.is_null())
                    .map(|id| identifier(id, "frm_"))
                    .transpose()
                    .map_err(|_| Error::Request)?;
                if input.get("metadata").is_some_and(|v| !v.is_object())
                    || !input["title"].is_string()
                    || input["fields"].as_array().is_none_or(Vec::is_empty)
                {
                    return Err(Error::Request);
                }
                let current = self.confirm(service, input, session, &owner, None).await?;
                let result = request_json(service, &current, "session.form.create", input).await?;
                let got = Requests::Forms
                    .check(&result, session)
                    .map_err(|_| Error::Response)?;
                if id.is_some_and(|id| id != got) {
                    return Err(Error::Response);
                }
                Ok(Some(result))
            }
            _ => self.review(service, input, session, &owner).await,
        }
    }

    async fn review(
        self,
        service: &mut impl Service,
        input: &Value,
        session: &str,
        owner: &Value,
    ) -> Result<Option<Value>, Error> {
        let target = match self {
            Self::GetPermission | Self::Decide => {
                Review::Permission(input["requestID"].as_str().ok_or(Error::Request)?)
            }
            _ => Review::Form(input["formID"].as_str().ok_or(Error::Request)?),
        };
        let (name, key) = target.operation(session).map_err(|_| Error::Request)?;
        let detail = request_json(service, owner, name, &key).await?;
        if matches!(self, Self::GetPermission | Self::GetForm) {
            target
                .check_detail(session, &detail)
                .map_err(|_| Error::Response)?;
            return Ok(Some(detail));
        }
        let pending = target
            .snapshot(session, detail)
            .map_err(|_| Error::Response)?;
        let detail = pending.detail();
        let decision = self.decision(input, detail)?;
        let current = self
            .confirm(service, input, session, owner, Some(detail))
            .await?;
        let fresh = request_json(service, &current, name, &key).await?;
        let (name, mut body) = pending
            .reply(&fresh, decision)
            .map_err(|_| Error::Response)?;
        if self == Self::Decide
            && let Some(message) = input.get("message")
        {
            body["message"] = message.clone();
        }
        if service.call(Some(&current), name, &body).await?.is_some() {
            return Err(Error::Response);
        }
        Ok(None)
    }

    fn decision<'a>(self, input: &'a Value, detail: &Value) -> Result<Decision<'a>, Error> {
        let message = input
            .get("message")
            .map(|v| v.as_str().ok_or(Error::Request))
            .transpose()?;
        match self {
            Self::Answer if input["answer"].is_object() => Ok(Decision::Answer(&input["answer"])),
            Self::Cancel => Ok(Decision::Cancel(message)),
            Self::Decide => match input["decision"].as_str() {
                Some("once") => Ok(Decision::Once),
                Some("always")
                    if detail["metadata"]
                        .get("required")
                        .is_none_or(|v| v == false)
                        && detail["save"].as_array().is_some_and(|items| {
                            !items.is_empty()
                                && items
                                    .iter()
                                    .all(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                        }) =>
                {
                    Ok(Decision::Always)
                }
                Some("reject") => Ok(Decision::Reject(message)),
                _ => Err(Error::Request),
            },
            _ => Err(Error::Request),
        }
    }
}

async fn request_json(
    service: &mut impl Service,
    owner: &Value,
    name: &'static str,
    input: &Value,
) -> Result<Value, Error> {
    service
        .call(Some(owner), name, input)
        .await?
        .ok_or(Error::Response)
}
