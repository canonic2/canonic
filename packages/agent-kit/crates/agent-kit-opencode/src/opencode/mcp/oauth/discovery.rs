//! Issuer and resource discovery for a single reviewed MCP plan.
//! The application authenticates hosts and controls every HTTP request.
use super::{Error, Plan, Provider, Url, Value, address, field, scopes};

/// Parameters from this resource's Bearer challenge, parsed by the host
/// HTTP stack. Preserve the values exactly.
#[derive(Clone, Copy, Default)]
pub struct Challenge<'a> {
    pub resource_metadata: Option<&'a str>,
    pub scope: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentKind {
    Configured,
    ProtectedResource,
    OAuth,
    OpenId,
}

/// The embedding product approves the resource indicator and chooses
/// an issuer. A missing list offers only the resource origin. A configured
/// metadata override offers the issuer declared in that document.
pub struct Candidates<'a> {
    pub endpoint: &'a str,
    pub resource: &'a str,
    pub issuers: &'a [String],
}

/// Keep the discovery result with its original remote plan. The app
/// controls freshness and whether to cache this confidential data.
pub struct Discovery<'a> {
    plan: &'a Plan,
    scope: Option<String>,
    resource: String,
    issuer: String,
    metadata: Value,
}

impl Discovery<'_> {
    /// Inspect the endpoints and registration capabilities before use.
    #[must_use]
    pub fn metadata(&self) -> &Value {
        &self.metadata
    }

    /// Bind this result to an application-selected principal.
    ///
    /// # Errors
    /// Rejects an incompatible document, callback or OAuth configuration.
    pub fn provider<'a>(&'a self, principal: &'a str) -> Result<Provider<'a>, Error> {
        let mut provider = self.plan.provider(
            principal,
            &self.issuer,
            &self.metadata,
            self.scope.as_deref(),
        )?;
        if provider.resource != self.resource {
            provider.audience = Some(&self.resource);
        }
        Ok(provider)
    }
}

fn well_known(base: &Url, name: &str, suffix: &str) -> Url {
    let mut url = base.clone();
    url.set_path(&format!("/.well-known/{name}{suffix}"));
    url
}

fn authorization(
    issuer: &str,
    get: &mut impl FnMut(DocumentKind, &Url) -> Result<Option<Value>, Error>,
) -> Result<Value, Error> {
    let base = address(issuer)?;
    if base.query().is_some() {
        return Err(Error::Provider);
    }
    let suffix = base.path().strip_suffix('/').unwrap_or(base.path());
    let mut urls = vec![
        (
            DocumentKind::OAuth,
            well_known(&base, "oauth-authorization-server", suffix),
        ),
        (
            DocumentKind::OpenId,
            well_known(&base, "openid-configuration", suffix),
        ),
    ];
    if !suffix.is_empty() {
        let mut url = base.clone();
        url.set_path(&format!("{suffix}/.well-known/openid-configuration"));
        urls.push((DocumentKind::OpenId, url));
    }
    for (kind, url) in urls {
        if let Some(metadata) = get(kind, &url)? {
            if metadata["issuer"] != issuer {
                return Err(Error::Provider);
            }
            return Ok(metadata);
        }
    }
    Err(Error::Provider)
}

fn protected(
    endpoint: &str,
    base: &Url,
    challenge: Option<&str>,
    get: &mut impl FnMut(DocumentKind, &Url) -> Result<Option<Value>, Error>,
) -> Result<(String, Option<Value>), Error> {
    let mut request = |url: &Url| get(DocumentKind::ProtectedResource, url);
    if let Some(value) = challenge {
        let doc = request(&address(value)?)?.ok_or(Error::Provider)?;
        return Ok((endpoint.to_owned(), Some(doc)));
    }
    let path = base.path().strip_suffix('/').unwrap_or(base.path());
    let url = well_known(base, "oauth-protected-resource", path);
    if let Some(doc) = request(&url)? {
        return Ok((endpoint.to_owned(), Some(doc)));
    }
    if !path.is_empty() {
        let mut root = well_known(base, "oauth-protected-resource", "");
        root.set_query(None);
        if let Some(doc) = request(&root)? {
            return Ok((base.origin().ascii_serialization(), Some(doc)));
        }
    }
    Ok((endpoint.to_owned(), None))
}

fn issuers(document: Option<&Value>, resource: &str, base: &Url) -> Result<Vec<String>, Error> {
    let origin = base.origin().ascii_serialization();
    let mut issuers = Vec::new();
    if let Some(doc) = document {
        let declared = field(doc, "resource")?.ok_or(Error::Provider)?;
        if declared != resource && !(resource == origin && declared == format!("{origin}/")) {
            return Err(Error::Provider);
        }
        if let Some(list) = doc.get("authorization_servers") {
            let values = list.as_array().ok_or(Error::Provider)?;
            for value in values {
                let issuer = value.as_str().ok_or(Error::Provider)?;
                if address(issuer)?.query().is_some() {
                    return Err(Error::Provider);
                }
                issuers.push(issuer.to_owned());
            }
        }
    }
    if issuers.is_empty() {
        issuers.push(origin);
    }
    Ok(issuers)
}

impl Plan {
    /// Look up protected-resource and issuer metadata in order. A configured
    /// override takes precedence over challenge and well-known addresses.
    /// Choose an index only after reviewing the resource and issuer. Inspect
    /// the result's endpoints before registration, consent and token exchange.
    ///
    /// The callback reviews each destination before an anonymous GET. It
    /// supplies the protocol version and enforces HTTP policy, response size
    /// and deadlines. Never forward credentials or follow redirects. Return
    /// `Ok(None)` only for an absent document where fallback is approved.
    ///
    /// # Errors
    /// Stops on refusal, transport errors, a mismatched resource or issuer,
    /// malformed metadata or exhausted discovery.
    pub fn discover_oauth(
        &self,
        challenge: Challenge<'_>,
        mut get: impl FnMut(DocumentKind, &Url) -> Result<Option<Value>, Error>,
        choose: impl FnOnce(Candidates<'_>) -> Option<usize>,
    ) -> Result<Discovery<'_>, Error> {
        let (endpoint, _) = self.remote_login()?;
        let mut get = |kind, url: &Url| -> Result<Option<Value>, Error> {
            self.remote_login()?;
            let result = get(kind, url)?;
            self.remote_login()?;
            Ok(result)
        };
        let base = address(endpoint)?;
        scopes(challenge.scope)?;
        let (resource, options, configured) = if let Some(url) = self.metadata_override()? {
            let metadata = get(DocumentKind::Configured, &url)?.ok_or(Error::Provider)?;
            let issuer = field(&metadata, "issuer")?.ok_or(Error::Provider)?;
            if address(issuer)?.query().is_some() {
                return Err(Error::Provider);
            }
            (endpoint.to_owned(), vec![issuer.to_owned()], Some(metadata))
        } else {
            let (expected, doc) =
                protected(endpoint, &base, challenge.resource_metadata, &mut get)?;
            let options = issuers(doc.as_ref(), &expected, &base)?;
            let resource = doc
                .as_ref()
                .and_then(|v| v["resource"].as_str())
                .unwrap_or(endpoint)
                .to_owned();
            (resource, options, None)
        };
        let index = choose(Candidates {
            endpoint,
            resource: &resource,
            issuers: &options,
        })
        .ok_or(Error::Provider)?;
        let issuer = options.get(index).ok_or(Error::Provider)?.clone();
        self.remote_login()?;
        let metadata = match configured {
            Some(value) => value,
            None => authorization(&issuer, &mut get)?,
        };
        Ok(Discovery {
            plan: self,
            scope: challenge.scope.map(str::to_owned),
            resource,
            issuer,
            metadata,
        })
    }
}
