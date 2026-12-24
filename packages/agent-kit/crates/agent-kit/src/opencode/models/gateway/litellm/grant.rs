//! Credentials are private even when serialized. The application owns
//! authenticated storage, account selection and atomic replacement.
use super::{
    Action, Contract, Duration, Error, NORMAL, Reply, Request, Result, SHORT, Scope, address, name,
    object, success, valid,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::form_urlencoded;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    scope: Scope,
    client: String,
    access: String,
    refresh: String,
    expires_ms: u64,
    user: Option<String>,
    team: Option<String>,
    alias: Option<String>,
}

fn identity(value: &Value, previous: Option<&String>) -> Result<Option<String>> {
    if value.is_null() {
        return Ok(previous.cloned());
    }
    let id = name(value).map_err(|_| Error::Uncertain)?;
    if previous.is_some_and(|old| old != id) {
        return Err(Error::SignInRequired);
    }
    Ok(Some(id.into()))
}

impl Contract {
    pub(super) fn issue(
        &self,
        client: &str,
        now_ms: u64,
        previous: Option<&Grant>,
        fields: &[(&str, &str)],
        send: impl FnOnce(Request<'_>) -> Result<Reply>,
    ) -> Result<Grant> {
        let mut form = form_urlencoded::Serializer::new(String::new());
        form.extend_pairs(fields.iter().copied())
            .append_pair("client_id", client)
            .append_pair("resource", &self.scope.resource);
        let body = form.finish();
        let action = if previous.is_some() {
            Action::Renew(&body)
        } else {
            Action::Exchange(&body)
        };
        let reply = send(Request {
            url: &address(&self.scope.token)?,
            action,
            timeout: NORMAL,
        })?;
        if !(200..=299).contains(&reply.status) {
            return Err(
                if matches!(reply.status, 400 | 401)
                    && object(&reply).is_ok_and(|v| v["error"] == "invalid_grant")
                {
                    Error::SignInRequired
                } else if (400..500).contains(&reply.status) {
                    Error::Refused
                } else {
                    Error::Uncertain
                },
            );
        }
        let value = object(&reply)?;
        if value.get("error").is_some() {
            return Err(Error::Uncertain);
        }
        let token = |field: &str| {
            name(&value[field])
                .map(String::from)
                .map_err(|_| Error::Uncertain)
        };
        let seconds = value["expires_in"].as_f64().ok_or(Error::Uncertain)?;
        let lifetime = Duration::try_from_secs_f64(seconds).map_err(|_| Error::Uncertain)?;
        let millis = u64::try_from(lifetime.as_millis()).map_err(|_| Error::Uncertain)?;
        let expires_ms = now_ms
            .checked_add(millis)
            .filter(|end| *end > now_ms)
            .ok_or(Error::Uncertain)?;
        Ok(Grant {
            scope: self.scope.clone(),
            client: client.into(),
            access: token("access_token")?,
            refresh: token("refresh_token")?,
            expires_ms,
            user: identity(&value["user_id"], previous.and_then(|g| g.user.as_ref()))?,
            team: identity(&value["team_id"], previous.and_then(|g| g.team.as_ref()))?,
            alias: previous.and_then(|g| g.alias.clone()),
        })
    }
}

impl Grant {
    fn check(&self, contract: &Contract) -> Result<()> {
        if self.scope != contract.scope
            || !valid(&self.client)
            || !valid(&self.access)
            || !valid(&self.refresh)
            || [&self.user, &self.team, &self.alias]
                .into_iter()
                .flatten()
                .any(|value| !valid(value))
        {
            return Err(Error::Settings);
        }
        Ok(())
    }

    /// Return a private bearer token for this exact binding only.
    #[must_use]
    pub fn access(&self, contract: &Contract, now_ms: u64) -> Option<&str> {
        (now_ms < self.expires_ms && self.check(contract).is_ok()).then_some(&self.access)
    }

    #[must_use]
    pub fn expires_ms(&self) -> u64 {
        self.expires_ms
    }

    /// Untrusted display information. Never authorize based on a label.
    #[must_use]
    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    #[must_use]
    pub fn team_id(&self) -> Option<&str> {
        self.team.as_deref()
    }

    #[must_use]
    pub fn team_name(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    /// Optional team alias lookup. A failed lookup leaves the grant intact.
    ///
    /// # Errors
    /// Rejects mismatched or expired grants and invalid responses.
    pub fn lookup_team(
        &mut self,
        contract: &Contract,
        now_ms: u64,
        send: impl FnOnce(Request<'_>) -> Result<Reply>,
    ) -> Result<()> {
        let token = self.access(contract, now_ms).ok_or(Error::Settings)?;
        let Some(team) = self.team.as_deref() else {
            return Ok(());
        };
        let mut url = address(&format!("{}/team/info", self.scope.root))?;
        url.query_pairs_mut().append_pair("team_id", team);
        let value = success(&send(Request {
            url: &url,
            action: Action::Team(token),
            timeout: SHORT,
        })?)?;
        let info = value["team_info"].as_object().ok_or(Error::Uncertain)?;
        self.alias = identity(info.get("team_alias").unwrap_or(&Value::Null), None)?;
        Ok(())
    }

    /// Rotate once under the selected contract. The caller serializes
    /// renewals and stores the replacement before authorizing new requests.
    ///
    /// # Errors
    /// Refuses changed bindings, changed accounts and incomplete replies.
    /// Never replay an old refresh token after uncertain delivery.
    pub fn renew(
        self,
        contract: &Contract,
        now_ms: u64,
        send: impl FnOnce(Request<'_>) -> Result<Reply>,
    ) -> Result<Self> {
        self.check(contract)?;
        contract.issue(
            &self.client,
            now_ms,
            Some(&self),
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &self.refresh),
            ],
            send,
        )
    }

    /// Revoke the refresh token. Remove the local grant independently.
    ///
    /// # Errors
    /// Rejects changed bindings and unsuccessful revocations.
    pub fn revoke(
        self,
        contract: &Contract,
        send: impl FnOnce(Request<'_>) -> Result<Reply>,
    ) -> Result<()> {
        self.check(contract)?;
        let mut form = form_urlencoded::Serializer::new(String::new());
        form.append_pair("token", &self.refresh)
            .append_pair("token_type_hint", "refresh_token")
            .append_pair("client_id", &self.client);
        let response = send(Request {
            url: &address(&self.scope.revoke)?,
            action: Action::Revoke(&form.finish()),
            timeout: SHORT,
        })?;
        if (200..=299).contains(&response.status) {
            Ok(())
        } else {
            Err(Error::Refused)
        }
    }
}
