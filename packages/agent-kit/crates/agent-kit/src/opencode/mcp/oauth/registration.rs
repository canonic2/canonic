use super::{Error, Provider, Url, Value, address, field, usable};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// A client metadata document published by the embedding application.
pub struct Document<'a> {
    pub url: &'a str,
    pub contents: &'a Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Configured,
    Document,
    Reused,
    Dynamic,
}

/// Private cache entry for a public dynamic client. Keep separate account
/// stores and invalidate this record when changing trust domains.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registered {
    principal: String,
    server: String,
    resource: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audience: Option<String>,
    issuer: String,
    endpoint: String,
    redirect: String,
    id: String,
}

pub struct Client<'a> {
    pub(super) provider: &'a Provider<'a>,
    pub(super) id: String,
    pub(super) redirect: String,
    method: Method,
}

impl Client<'_> {
    #[must_use]
    pub fn method(&self) -> Method {
        self.method
    }

    pub(super) fn matches_registration(&self, entry: &Registered) -> bool {
        matches!(self.method, Method::Dynamic | Method::Reused)
            && self.provider.matches(entry)
            && self.redirect == entry.redirect
            && self.id == entry.id
    }

    /// Store only after successful dynamic registration.
    #[must_use]
    pub fn registration(&self) -> Option<Registered> {
        if self.method != Method::Dynamic {
            return None;
        }
        Some(Registered {
            principal: self.provider.principal.into(),
            server: self.provider.name.into(),
            resource: self.provider.resource.into(),
            audience: self.provider.audience.map(str::to_owned),
            issuer: self.provider.issuer.clone(),
            endpoint: self.provider.metadata["registration_endpoint"]
                .as_str()?
                .into(),
            redirect: self.redirect.clone(),
            id: self.id.clone(),
        })
    }
}

impl Provider<'_> {
    /// The reviewed resource indicator for authorization and token forms.
    /// Application requests still use the exact configured MCP endpoint.
    #[must_use]
    pub fn indicator(&self) -> &str {
        self.audience.unwrap_or(self.resource)
    }

    fn matches(&self, entry: &Registered) -> bool {
        self.principal == entry.principal
            && self.name == entry.server
            && self.resource == entry.resource
            && self.audience == entry.audience.as_deref()
            && self.issuer == entry.issuer
            && self.metadata["registration_endpoint"] == entry.endpoint
            && usable(&entry.id)
    }

    /// Preferred loopback port. None means the app can request any free port.
    #[must_use]
    pub fn preferred_port(&self, cached: Option<&Registered>) -> Option<u16> {
        self.port.or_else(|| {
            let entry = cached.filter(|cache| self.matches(cache))?;
            Url::parse(&entry.redirect).ok()?.port()
        })
    }

    fn redirect(&self, bound_port: u16) -> Result<Url, Error> {
        if bound_port == 0 || self.port.is_some_and(|port| port != bound_port) {
            return Err(Error::Settings);
        }
        let mut redirect = match &self.callback {
            Some(url) => url.clone(),
            None => address("http://127.0.0.1/callback")?,
        };
        redirect
            .set_port(Some(bound_port))
            .map_err(|()| Error::Settings)?;
        Ok(redirect)
    }

    fn document_id(doc: &Document<'_>, callback: &Url) -> Result<String, Error> {
        let id = address(doc.url)?;
        let mut any_port = callback.clone();
        any_port.set_port(None).map_err(|()| Error::Settings)?;
        if id.scheme() != "https"
            || id.path() == "/"
            || doc.contents["client_id"] != doc.url
            || doc.contents["token_endpoint_auth_method"] != "none"
            || !doc.contents["redirect_uris"]
                .as_array()
                .is_some_and(|list| {
                    list.iter()
                        .any(|item| item == callback.as_str() || item == any_port.as_str())
                })
        {
            return Err(Error::Registration);
        }
        Ok(doc.url.to_owned())
    }

    /// Supply the actual bound loopback port and an optional, verified
    /// metadata document. Review dynamic registration before sending its
    /// JSON body. The host checks HTTP status and bounds the response.
    ///
    /// # Errors
    /// Refuses mismatched redirects, unusable metadata, ambiguous registration
    /// results or a public registration that solicits a client secret.
    pub fn client(
        &self,
        bound_port: u16,
        app_name: &str,
        document: Option<&Document<'_>>,
        cached: Option<&Registered>,
        register: impl FnOnce(&Url, &Value) -> Result<Value, Error>,
    ) -> Result<Client<'_>, Error> {
        self.plan.remote_login()?;
        let redirect = self.redirect(bound_port)?;
        let (method, id) = if let Some(id) = field(self.oauth, "client_id")? {
            (Method::Configured, id.into())
        } else if self.callback.is_none()
            && self.metadata["client_id_metadata_document_supported"] == true
            && let Some(document) = document
        {
            (Method::Document, Self::document_id(document, &redirect)?)
        } else if let Some(entry) =
            cached.filter(|e| self.matches(e) && e.redirect == redirect.as_str())
        {
            (Method::Reused, entry.id.clone())
        } else {
            if !usable(app_name) {
                return Err(Error::Settings);
            }
            let endpoint = address(
                field(self.metadata, "registration_endpoint")?.ok_or(Error::Registration)?,
            )?;
            let mut body = json!({
                "client_name":app_name,"redirect_uris":[redirect.as_str()],
                "grant_types":["authorization_code","refresh_token"],"response_types":["code"],
                "token_endpoint_auth_method":"none",
            });
            if !self.scope.is_empty() {
                body["scope"] = Value::String(self.scope.clone());
            }
            let result = register(&endpoint, &body)?;
            self.plan.remote_login()?;
            if result.get("client_secret").is_some()
                || result
                    .get("token_endpoint_auth_method")
                    .is_some_and(|v| v != "none")
                || result
                    .get("redirect_uris")
                    .is_some_and(|v| v != &body["redirect_uris"])
            {
                return Err(Error::Registration);
            }
            (
                Method::Dynamic,
                field(&result, "client_id")?
                    .ok_or(Error::Registration)?
                    .to_owned(),
            )
        };
        Ok(Client {
            provider: self,
            redirect: redirect.into(),
            method,
            id,
        })
    }
}
