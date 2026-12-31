use super::{Client, Error, Url, Value, field, scopes, usable};
use crate::opencode::browser;
use serde::{Deserialize, Serialize};

pub(super) mod account;

/// A private, single-use form POST. Enforce endpoint policy, TLS, no
/// redirects, response size and transport deadlines in the application.
pub struct Post<'a> {
    pub endpoint: &'a Url,
    pub form: &'a str,
}

pub struct Response {
    pub status: u16,
    pub body: Value,
}

pub struct Attempt<'a> {
    client: &'a Client<'a>,
    url: Url,
    state: String,
    verifier: String,
}

/// Store only in a confidential account store. The host binds a principal,
/// tracks expiry and serializes use of rotating refresh credentials.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    principal: String,
    server: String,
    resource: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audience: Option<String>,
    issuer: String,
    client_id: String,
    endpoint: String,
    access_token: String,
    refresh_token: Option<String>,
    scope: String,
    expires_in: Option<u64>,
}

impl Client<'_> {
    /// Start an independent authorization code attempt with fresh state
    /// and an S256 challenge. Keep the attempt in the initiating session.
    ///
    /// # Errors
    /// Fails if the host random source is unavailable.
    pub fn begin(&self) -> Result<Attempt<'_>, Error> {
        self.begin_with(
            browser::random().ok_or(Error::Entropy)?,
            browser::random().ok_or(Error::Entropy)?,
        )
    }

    /// Supply fresh high-entropy values from a host OAuth implementation.
    /// Never reuse these values or derive them from a session identifier.
    ///
    /// # Errors
    /// Refuses an invalid verifier or missing or repeated state.
    pub fn begin_with(&self, state: String, verifier: String) -> Result<Attempt<'_>, Error> {
        self.provider.plan.remote_login()?;
        if !(43..=128).contains(&verifier.len())
            || !verifier
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._~-".contains(&c))
            || !(22..=1024).contains(&state.len())
            || !usable(&state)
            || state == verifier
        {
            return Err(Error::Settings);
        }
        let challenge = browser::challenge(&verifier);
        let mut url = self.provider.authorize.clone();
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &self.id)
                .append_pair("redirect_uri", &self.redirect)
                .append_pair("state", &state)
                .append_pair("resource", self.provider.indicator())
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
            if !self.provider.scope.is_empty() {
                query.append_pair("scope", &self.provider.scope);
            }
        }
        Ok(Attempt {
            client: self,
            state,
            verifier,
            url,
        })
    }

    fn exchange(
        &self,
        fields: &[(&str, &str)],
        granted: &str,
        previous: Option<&str>,
        send: impl FnOnce(Post<'_>) -> Result<Response, Error>,
    ) -> Result<Grant, Error> {
        let reply = self.post(fields, send)?;
        self.decode(&reply, granted, previous)
    }

    fn post(
        &self,
        fields: &[(&str, &str)],
        send: impl FnOnce(Post<'_>) -> Result<Response, Error>,
    ) -> Result<Response, Error> {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.extend_pairs(fields.iter().copied())
            .append_pair("client_id", &self.id)
            .append_pair("resource", self.provider.indicator());
        if let Some(secret) = field(self.provider.oauth, "client_secret")? {
            form.append_pair("client_secret", secret);
        }
        self.provider.plan.remote_login()?;
        let reply = send(Post {
            endpoint: &self.provider.token,
            form: &form.finish(),
        })?;
        if !self.provider.plan.current() {
            return Err(Error::Unknown);
        }
        Ok(reply)
    }

    fn decode(
        &self,
        reply: &Response,
        granted: &str,
        previous: Option<&str>,
    ) -> Result<Grant, Error> {
        if reply.status != 200 {
            return Err(if (400..500).contains(&reply.status) {
                Error::Rejected
            } else {
                Error::Unknown
            });
        }
        let body = &reply.body;
        let token = |key| field(body, key).map_err(|_| Error::Unknown);
        if body.get("error").is_some()
            || body.get("code").is_some()
            || !token("token_type")?.is_some_and(|kind| kind.eq_ignore_ascii_case("bearer"))
        {
            return Err(Error::Unknown);
        }
        let scope = match token("scope")? {
            Some(value) => scopes(Some(value)).map_err(|_| Error::Unknown)?,
            None => granted,
        };
        if previous.is_some() && !granted.is_empty() && scope != granted {
            let allowed: std::collections::BTreeSet<_> = granted.split(' ').collect();
            if !scope.split(' ').all(|item| allowed.contains(item)) {
                return Err(Error::Unknown);
            }
        }
        let expires_in = body
            .get("expires_in")
            .map(|v| v.as_u64().ok_or(Error::Unknown))
            .transpose()?;
        Ok(Grant {
            principal: self.provider.principal.into(),
            server: self.provider.name.into(),
            resource: self.provider.resource.into(),
            audience: self.provider.audience.map(str::to_owned),
            issuer: self.provider.issuer.clone(),
            endpoint: self.provider.token.to_string(),
            client_id: self.id.clone(),
            access_token: token("access_token")?.ok_or(Error::Unknown)?.into(),
            refresh_token: token("refresh_token")?.or(previous).map(str::to_owned),
            scope: scope.into(),
            expires_in,
        })
    }
}

impl Attempt<'_> {
    /// Only open this private URL with application approval.
    #[must_use]
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Accept the exact redirect from the listener or a pasted loopback
    /// callback. Consume state on every outcome. The host enforces expiry.
    ///
    /// # Errors
    /// Rejects ambiguous or foreign responses before token delivery.
    /// A lost exchange requires new authorization.
    pub fn complete(
        self,
        callback: &str,
        send: impl FnOnce(Post<'_>) -> Result<Response, Error>,
    ) -> Result<Grant, Error> {
        self.complete_with_denial(callback, |_| {}, send)
    }

    /// As [`Self::complete`], with a private denial handler for the
    /// application. Check and escape any text before showing it.
    ///
    /// # Errors
    /// A denial still returns [`Error::Callback`]. Foreign or ambiguous
    /// callbacks never reach either handler.
    pub fn complete_with_denial(
        self,
        callback: &str,
        denied: impl FnOnce(crate::opencode::BrowserDenial<'_>),
        send: impl FnOnce(Post<'_>) -> Result<Response, Error>,
    ) -> Result<Grant, Error> {
        let provider = self.client.provider;
        provider.plan.remote_login()?;
        let code = browser::code(
            callback,
            &self.client.redirect,
            &self.state,
            &provider.issuer,
            provider.metadata["authorization_response_iss_parameter_supported"] == true,
            denied,
        )
        .ok_or(Error::Callback)?;
        self.client.exchange(
            &[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("code_verifier", &self.verifier),
                ("redirect_uri", &self.client.redirect),
            ],
            &provider.scope,
            None,
            send,
        )
    }
}

impl Grant {
    /// Return the secret only for the bound server and resource. The
    /// application checks account permissions and expiry before use.
    #[must_use]
    pub fn access(&self, principal: &str, server: &str, resource: &str) -> Option<&str> {
        (self.principal == principal && self.server == server && self.resource == resource)
            .then_some(&self.access_token)
    }

    #[must_use]
    pub fn scope(&self) -> &str {
        &self.scope
    }

    #[must_use]
    pub fn expires_in(&self) -> Option<u64> {
        self.expires_in
    }

    /// Consume the old grant. Recheck account ownership before refreshing.
    /// Store the replacement atomically, including any rotated credential.
    ///
    /// # Errors
    /// Refuses mismatched accounts, providers and unavailable refresh tokens.
    /// Reauthorize on an uncertain exchange. Never retry a rotating token.
    pub fn refresh(
        self,
        client: &Client<'_>,
        send: impl FnOnce(Post<'_>) -> Result<Response, Error>,
    ) -> Result<Self, Error> {
        let (token, reply) = self.renew(client, true, send)?;
        client.decode(&reply, &self.scope, Some(token))
    }

    fn bound(&self, client: &Client<'_>) -> bool {
        self.principal == client.provider.principal
            && self.server == client.provider.name
            && self.resource == client.provider.resource
            && self.audience.as_deref() == client.provider.audience
            && self.issuer == client.provider.issuer
            && self.client_id == client.id
            && self.endpoint == client.provider.token.as_str()
    }

    fn renew(
        &self,
        client: &Client<'_>,
        scoped: bool,
        send: impl FnOnce(Post<'_>) -> Result<Response, Error>,
    ) -> Result<(&str, Response), Error> {
        if !self.bound(client) {
            return Err(Error::Settings);
        }
        let token = self
            .refresh_token
            .as_deref()
            .filter(|value| usable(value))
            .ok_or(Error::Settings)?;
        let mut fields = vec![("grant_type", "refresh_token"), ("refresh_token", token)];
        if scoped && !self.scope.is_empty() {
            fields.push(("scope", scopes(Some(&self.scope))?));
        }
        Ok((token, client.post(&fields, send)?))
    }
}
