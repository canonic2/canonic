//! Explicit connection attempts and credential metadata for an authorized
//! `OpenCode` server. The application owns transport, credentials and approval.
use super::{Api, Error, Request, Response};
use crate::opencode::policy::{Action, Policies};
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod login;
pub use login::{Login, Pending, Start};

#[cfg(feature = "relay")]
impl super::Location<'_> {
    /// Discover and persist a reviewed integration source at this location.
    /// Authorize its exact URL and any destination reached by the server.
    /// Refresh discovery after a successful write.
    ///
    /// # Errors
    /// Refuses a denied destination, stale location or missing acknowledgement.
    pub fn add_integration_source(
        &self,
        url: &str,
        approve: impl FnOnce(&Self, &str) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let op = "experimental.integration.wellknown.add";
        self.check()?;
        if url.trim().is_empty() || url.chars().any(char::is_control) || !approve(self, url) {
            return Err(Error::Parameters);
        }
        let request = self.request("POST", op, &[], vec![], Some(json!({"url":url})))?;
        super::checked::confirm(self.api, op, request, send)?;
        self.check()
    }
}

/// One authorized integration at a single location. Use the same transport
/// and account throughout. Location names are opaque server-side paths.
#[derive(Clone, Copy)]
pub struct Integration<'a> {
    pub id: &'a str,
    pub directory: Option<&'a str>,
}

/// A server-hosted connection procedure. An OAuth attempt may request a
/// code, complete automatically, or accept a redirect URL for manual paste.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Flow {
    OAuth,
    Command,
}

/// Status is always available for reconciliation. A request that could
/// have been applied is never resubmitted automatically.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Pending,
    Submitted,
    Cancelled,
    Uncertain,
    Complete,
    Expired,
    Failed,
}

/// A server attempt bound to a specific location, integration and method.
/// The initial response can include private authorization instructions.
pub struct Attempt<'a, 'server> {
    api: &'server Api<'server>,
    login: Login<'a>,
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str, Error> {
    value[name]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Response)
}

fn require(request: Request, verb: &str) -> Result<Request, Error> {
    if request.method == verb {
        Ok(request)
    } else {
        Err(Error::Catalog)
    }
}

fn acknowledged(response: &Response) -> Result<(), Error> {
    if response.status == 204 && response.body.is_none() {
        Ok(())
    } else {
        Err(Error::Response)
    }
}

impl<'a> Integration<'a> {
    fn request(
        &self,
        api: &Api<'_>,
        operation: &str,
        attempt: Option<&str>,
        body: Option<Value>,
    ) -> Result<Request, Error> {
        if self.directory.is_some_and(str::is_empty) {
            return Err(Error::Parameters);
        }
        let mut ids = vec![("integrationID", self.id)];
        if let Some(id) = attempt {
            ids.push(("attemptID", id));
        }
        let query = self
            .directory
            .into_iter()
            .map(|s| ("location[directory]".into(), s.into()))
            .collect();
        api.prepare(operation, &ids, query, body)
    }

    /// Prepare a key or external-reference connection after the host has
    /// selected the method and obtained any required consent.
    ///
    /// # Errors
    /// Refuse incompatible routes, denied integrations and malformed bodies.
    pub fn connect(
        &self,
        api: &Api<'_>,
        policies: &Policies,
        method: Direct,
        input: Value,
    ) -> Result<Request, Error> {
        let (operation, key) = method.fields();
        self.permit(policies, &input, key)?;
        require(self.request(api, operation, None, Some(input))?, "POST")
    }

    /// Start one reviewed flow. The server may run a configured command.
    /// Check its definition before starting. The application decides how to
    /// present the returned instructions and whether to open a URL.
    ///
    /// # Errors
    /// Refuses denied integrations, missing lifecycle operations, invalid
    /// responses and transport failures. Reconcile ambiguous starts before
    /// attempting another connection.
    pub fn begin<'server>(
        self,
        api: &'server Api<'server>,
        policies: &Policies,
        flow: Flow,
        input: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Attempt<'a, 'server>, Error> {
        self.permit(policies, &input, "methodID")?;
        for (action, verb) in [("status", "GET"), ("cancel", "DELETE")] {
            require(
                self.request(api, &flow.operation(action), Some("attempt"), None)?,
                verb,
            )?;
        }
        if flow == Flow::OAuth {
            require(
                self.request(
                    api,
                    &flow.operation("complete"),
                    Some("attempt"),
                    Some(json!({})),
                )?,
                "POST",
            )?;
        }
        let request = self.request(api, &flow.operation("connect"), None, Some(input))?;
        let login = Login::bind(self, flow, send(require(request, "POST")?)?.json()?)?;
        login
            .scope()
            .request(api, &flow.operation("status"), Some(login.id()), None)
            .map_err(|_| Error::Response)?;
        Ok(Attempt { api, login })
    }
}

#[derive(Clone, Copy)]
pub enum Direct {
    Key,
    External,
}

impl Flow {
    fn operation(self, action: &str) -> String {
        let procedure = match self {
            Self::OAuth => "oauth",
            Self::Command => "command",
        };
        format!("integration.{procedure}.{action}")
    }
}

impl Attempt<'_, '_> {
    #[must_use]
    pub fn instructions(&self) -> &Value {
        self.login.instructions()
    }

    #[must_use]
    pub fn phase(&self) -> Phase {
        self.login.phase()
    }

    /// Poll exactly once. Terminal status prevents any further writes.
    /// Apply your own polling interval and time budget.
    ///
    /// # Errors
    /// Refuses malformed and cross-attempt responses.
    pub fn status(
        &mut self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let request = self.login.scope().request(
            self.api,
            &self.login.flow.operation("status"),
            Some(self.login.id()),
            None,
        )?;
        self.login.update(send(require(request, "GET")?)?.json()?)
    }

    /// Submit a code or a requested pasted redirect exactly once. A return
    /// receipt is not proof of successful authentication. Query status.
    ///
    /// # Errors
    /// Refuses command attempts, unrequested codes, changed policy and retries.
    pub fn submit(
        &mut self,
        policies: &Policies,
        code: String,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        self.login.submit(policies, code)?.send(self.api, send)
    }

    /// Cancel one pending or submitted attempt and release server resources.
    ///
    /// # Errors
    /// An unconfirmed write leaves only status polling available.
    pub fn cancel(
        &mut self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        self.login.cancel()?.send(self.api, send)
    }
}

/// Metadata projection. Raw values and metadata never enter this structure.
pub struct Credential {
    pub id: String,
    pub integration: String,
    pub label: String,
    pub active: bool,
}

impl Credential {
    /// Create an approved credential and retain only the returned metadata.
    /// A conflict returns `None`. Reconcile it against a fresh list before
    /// acting. The server may activate the first account automatically.
    ///
    /// # Errors
    /// Rejects invalid or denied requests, failed exchanges and mismatched
    /// receipts. Never replay an uncertain creation automatically.
    pub fn register(
        api: &Api<'_>,
        policies: &Policies,
        input: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Self>, Error> {
        let request = Self::create(api, policies, input)?;
        let body = request.body.as_ref().ok_or(Error::Parameters)?;
        let integration = field(body, "integrationID")?.to_owned();
        let requested = body["id"].as_str().map(str::to_owned);
        let response = send(request)?;
        if response.status == 409 {
            return Ok(None);
        }
        let result = response.json()?;
        Self::created(&result["data"], &integration, requested.as_deref()).map(Some)
    }

    /// Prepare a credential creation request without executing it. The server
    /// may make the first credential active even when activation is false.
    /// Never log the request or its raw response.
    ///
    /// # Errors
    /// Refuses unsupported credential shapes and denied integration policies.
    pub fn create(api: &Api<'_>, policies: &Policies, input: Value) -> Result<Request, Error> {
        let input = Self::create_input(policies, input)?;
        require(
            api.prepare("credential.create", &[], vec![], Some(input))?,
            "POST",
        )
    }

    /// Validate the private input for `credential.create` before SDK dispatch.
    /// The application chooses a credential source and authorizes the write.
    ///
    /// # Errors
    /// Refuses invalid credential values, malformed options and denied integrations.
    pub fn create_input(policies: &Policies, input: Value) -> Result<Value, Error> {
        let integration = field(&input, "integrationID").map_err(|_| Error::Parameters)?;
        let value = &input["value"];
        let valid = match value["type"].as_str() {
            Some("external") => field(value, "methodID").is_ok(),
            Some("key") => field(value, "key").is_ok(),
            Some("oauth") => {
                ["methodID", "access", "refresh"]
                    .iter()
                    .all(|k| field(value, k).is_ok())
                    && value["expires"].is_i64()
            }
            _ => false,
        };
        if !valid
            || input.get("activate").is_some_and(|v| !v.is_boolean())
            || input.get("label").is_some_and(|v| !v.is_string())
            || input
                .get("id")
                .is_some_and(|_| field(&input, "id").is_err())
            || value.get("metadata").is_some_and(|v| !v.is_object())
            || policies.blocked(Action::Connect, integration)
        {
            return Err(Error::Parameters);
        }
        Ok(input)
    }

    fn metadata(entry: &Value) -> Result<Self, Error> {
        Ok(Self {
            id: field(entry, "id")?.to_owned(),
            integration: field(entry, "integrationID")?.to_owned(),
            label: entry["label"].as_str().ok_or(Error::Response)?.to_owned(),
            active: entry["active"].as_bool().ok_or(Error::Response)?,
        })
    }

    /// Check the identity on an SDK creation receipt or the `data` member
    /// of an HTTP receipt. Retains no credential material.
    ///
    /// # Errors
    /// Refuses malformed metadata or a mismatched integration or requested ID.
    pub fn created(entry: &Value, integration: &str, id: Option<&str>) -> Result<Self, Error> {
        let item = Self::metadata(entry)?;
        if item.integration != integration || id.is_some_and(|id| id != item.id) {
            return Err(Error::Response);
        }
        Ok(item)
    }

    /// Query the authorized server once and retain only account metadata.
    /// Its raw response contains secrets. Do not log HTTP bodies.
    ///
    /// # Errors
    /// Refuses malformed entries, duplicate IDs and multiple active accounts
    /// for the same integration.
    pub fn list(
        api: &Api<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Self>, Error> {
        let request = api.prepare("credential.list", &[], vec![], None)?;
        let result = send(require(request, "GET")?)?.json()?;
        Self::from_entries(&result["data"])
    }

    /// Project a generated client's `credential.list` result into metadata.
    /// The original array contains private values and should be discarded.
    ///
    /// # Errors
    /// As for [`Self::list`], including duplicate identities and active accounts.
    pub fn from_entries(entries: &Value) -> Result<Vec<Self>, Error> {
        let items = entries
            .as_array()
            .ok_or(Error::Response)?
            .iter()
            .map(Self::metadata)
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = BTreeSet::new();
        let mut active = BTreeSet::new();
        for item in &items {
            if !seen.insert(&item.id) || (item.active && !active.insert(&item.integration)) {
                return Err(Error::Response);
            }
        }
        Ok(items)
    }
}

/// Choose one operation on a reviewed credential ID. Global account writes
/// are intentionally separate from location-specific connection attempts.
pub enum Change<'a> {
    Activate(&'a str),
    Rename(&'a str, &'a str),
    Remove(&'a str),
}

impl<'a> Change<'a> {
    /// Send a single authorized write. Refresh metadata on success or an
    /// uncertain result before issuing a new action.
    ///
    /// # Errors
    /// Refuses incompatible routes, transport failures and missing receipts.
    pub fn apply(
        self,
        api: &Api<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let (name, verb, id, body) = self.parts();
        let request = api.prepare(name, &[("credentialID", id)], vec![], body)?;
        acknowledged(&send(require(request, verb)?)?)
    }

    /// Return the generated SDK method and input for an authorized global write.
    /// A successful call has no return value. Reconcile via `credential.list`.
    ///
    /// # Errors
    /// Rejects IDs which cannot occupy a single credential route segment.
    pub fn operation(self) -> Result<(&'static str, Value), Error> {
        let (name, _, id, body) = self.parts();
        super::paths::append(&mut String::new(), "credentialID", id)?;
        let mut input = body.unwrap_or_default();
        input["credentialID"] = id.into();
        Ok((name, input))
    }

    fn parts(self) -> (&'static str, &'static str, &'a str, Option<Value>) {
        match self {
            Self::Activate(id) => ("credential.activate", "POST", id, None),
            Self::Rename(id, label) => (
                "credential.update",
                "PATCH",
                id,
                Some(json!({"label":label})),
            ),
            Self::Remove(id) => ("credential.remove", "DELETE", id, None),
        }
    }
}
