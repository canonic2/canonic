//! Explicit HTTP authority, browser and public-operation policy.

use super::{
    BearerToken, Endpoint, Field, MAX_ORIGINS, METHOD_HEADER, NAME_HEADER, PARAMETER_HEADER_PREFIX,
    RequestHead, Response, decode, field, is_token, plain, request_path,
};
use std::collections::HashSet;

/// An exact operation that accepts a missing token on a protected endpoint.
/// Supplied tokens must still pass verification and scope checks.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PublicOperation {
    /// `server/discover`.
    Discovery,
    /// `tools/list`. Install a catalog visibility policy for anonymous callers.
    ToolList,
    /// `tools/call` for this exact published tool name.
    Tool(String),
}

/// Independent opt-ins. The default retains POST-only, fully protected
/// behavior when a resource server is present.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EndpointPolicy {
    /// Allowed Host authorities, including any explicit port. An empty list
    /// leaves Host validation to the enclosing server.
    pub allowed_hosts: Vec<String>,
    /// Accept CORS preflight from configured origins on the MCP path.
    pub cors: bool,
    /// Operations that may omit their bearer token.
    pub public: Vec<PublicOperation>,
}

/// An endpoint policy cannot be installed.
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    /// Host syntax, count or length is invalid.
    #[error("expected up to 64 exact Host authorities, each at most 255 bytes")]
    Host,
    /// No explicit origins are configured.
    #[error("CORS requires at least one allowed origin")]
    Origins,
    /// Mixed access requires a resource server and valid exact tool names.
    #[error("public exceptions require authorization and at most 1024 valid operations")]
    Public,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Policy {
    hosts: HashSet<String>,
    pub(super) cors: bool,
    public: HashSet<PublicOperation>,
}

impl Endpoint {
    /// Validates optional policy before serving. No wildcard origins, hosts
    /// or tool names are recognized. Forwarding headers never override Host.
    ///
    /// # Errors
    /// Returns [`PolicyError`] for invalid or inconsistent options.
    pub fn with_policy(mut self, policy: EndpointPolicy) -> Result<Self, PolicyError> {
        if policy.allowed_hosts.len() > MAX_ORIGINS
            || !policy.allowed_hosts.iter().all(|h| valid_host(h))
        {
            return Err(PolicyError::Host);
        }
        if policy.cors && self.origins.is_empty() {
            return Err(PolicyError::Origins);
        }
        if (!policy.public.is_empty() && self.authorization.is_none())
            || policy.public.len() > 1024
            || policy.public.iter().any(
                |op| matches!(op, PublicOperation::Tool(name) if !crate::tool::valid_name(name)),
            )
        {
            return Err(PolicyError::Public);
        }
        self.policy = Policy {
            hosts: policy
                .allowed_hosts
                .into_iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
            cors: policy.cors,
            public: policy.public.into_iter().collect(),
        };
        Ok(self)
    }

    pub(super) fn check_host(&self, head: &RequestHead<'_>) -> Result<(), Response> {
        if self.policy.hosts.is_empty() {
            return Ok(());
        }
        let Field::One(value) = field(head.headers, "host") else {
            return Err(Response::empty(403));
        };
        let host = plain(value)
            .filter(|h| h.len() <= 255 && self.policy.hosts.contains(&h.to_ascii_lowercase()))
            .ok_or_else(|| Response::empty(403))?;
        if !head.target.starts_with('/') {
            let authority = head
                .target
                .strip_prefix("http://")
                .or_else(|| head.target.strip_prefix("https://"))
                .and_then(|rest| rest.split(['/', '?', '#']).next());
            if !authority.is_some_and(|a| a.eq_ignore_ascii_case(host)) {
                return Err(Response::empty(403));
            }
        }
        Ok(())
    }

    /// Extracts the token to verify after [`Endpoint::check_head`]. Returns
    /// `None` on an unprotected endpoint or for a permitted anonymous call.
    /// [`Endpoint::receive`] checks that the body matches those headers.
    ///
    /// # Errors
    /// Returns a challenge for a missing required token or an invalid credential.
    pub fn bearer<'a>(&self, head: &RequestHead<'a>) -> Result<Option<BearerToken<'a>>, Response> {
        let Some(server) = &self.authorization else {
            return Ok(None);
        };
        match server.bearer(head) {
            Ok(token) => Ok(Some(token)),
            Err(response) if response.status == 401 && self.policy.allows(head) => Ok(None),
            Err(response) => Err(response),
        }
    }

    /// Checks the head, verifies any token and validates its grant before
    /// reading a body. A public operation can return `Ok(None)`. Apply
    /// operation scopes to every verified grant after [`Endpoint::receive`].
    ///
    /// # Errors
    /// Returns the complete early response, including a preflight reply,
    /// method refusal or authentication challenge.
    pub fn verify(
        &self,
        head: &RequestHead<'_>,
        verifier: &dyn super::TokenVerifier,
        policy: Option<&dyn super::ScopePolicy>,
    ) -> Result<Option<super::Grant>, Response> {
        let (Some(server), Some(token)) = (self.authorization(), self.checked_bearer(head)?) else {
            return Ok(None);
        };
        server
            .check_grant(verifier.verify(token, server.resource()), policy)
            .map(Some)
            .map_err(|mut response| {
                self.apply_cors(head, &mut response);
                response
            })
    }

    /// Adds the browser headers to a runtime-produced response, including
    /// an SSE head or challenge. Immediate endpoint replies already include them.
    pub fn apply_cors(&self, head: &RequestHead<'_>, response: &mut Response) {
        self.cors(head).apply(response);
    }

    pub(super) fn cors(&self, head: &RequestHead<'_>) -> Cors {
        if self.policy.cors
            && request_path(head.target) == self.path
            && self.check_host(head).is_ok()
            && let Field::One(origin) = field(head.headers, "origin")
            && let Some(origin) = plain(origin).filter(|s| self.origins.contains(*s))
        {
            return Cors(Some(origin.to_owned()));
        }
        Cors(None)
    }

    pub(super) fn preflight(head: &RequestHead<'_>) -> Response {
        if !matches!(field(head.headers, "origin"), Field::One(_))
            || !matches!(
                field(head.headers, "access-control-request-method"),
                Field::One(b"POST")
            )
        {
            return Response::empty(403);
        }
        let mut response = Response::empty(204);
        match field(head.headers, "access-control-request-headers") {
            Field::Missing => {}
            Field::One(bytes) if bytes.len() <= 4096 => {
                let Some(text) = plain(bytes) else {
                    return Response::empty(403);
                };
                if !text.split(',').all(|name| cors_header(name.trim())) {
                    return Response::empty(403);
                }
                response
                    .headers
                    .push(("Access-Control-Allow-Headers", text.to_owned().into()));
            }
            _ => return Response::empty(403),
        }
        response
            .headers
            .push(("Access-Control-Allow-Methods", "POST".into()));
        response.headers.push((
            "Vary",
            "Access-Control-Request-Method, Access-Control-Request-Headers".into(),
        ));
        response
    }
}

impl Policy {
    fn allows(&self, head: &RequestHead<'_>) -> bool {
        if self.public.is_empty() || head.method != "POST" {
            return false;
        }
        let name = field(head.headers, NAME_HEADER);
        let operation = match (field(head.headers, METHOD_HEADER), name) {
            (Field::One(b"server/discover"), Field::Missing) => PublicOperation::Discovery,
            (Field::One(b"tools/list"), Field::Missing) => PublicOperation::ToolList,
            (Field::One(b"tools/call"), Field::One(value)) => {
                let Some(name) = decode(value) else {
                    return false;
                };
                PublicOperation::Tool(name)
            }
            _ => return false,
        };
        self.public.contains(&operation)
    }
}

pub(in crate::http) struct Cors(Option<String>);

impl Cors {
    pub(in crate::http) fn apply(&self, response: &mut Response) {
        if let Some(origin) = &self.0
            && !response
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("Access-Control-Allow-Origin"))
        {
            response
                .headers
                .push(("Access-Control-Allow-Origin", origin.clone().into()));
            response
                .headers
                .push(("Access-Control-Expose-Headers", "WWW-Authenticate".into()));
            response.headers.push(("Vary", "Origin".into()));
        }
    }
}

fn cors_header(name: &str) -> bool {
    if !is_token(name) {
        return false;
    }
    [
        "authorization",
        "content-type",
        "accept",
        METHOD_HEADER,
        NAME_HEADER,
        super::PROTOCOL_VERSION_HEADER,
    ]
    .iter()
    .any(|field| name.eq_ignore_ascii_case(field))
        || (name.len() > PARAMETER_HEADER_PREFIX.len()
            && name
                .get(..PARAMETER_HEADER_PREFIX.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PARAMETER_HEADER_PREFIX)))
}

fn valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    let port = if let Some(ip) = host.strip_prefix('[') {
        let Some((address, suffix)) = ip.split_once(']') else {
            return false;
        };
        if address.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        suffix
    } else {
        let (name, suffix) = host.split_at(host.find(':').unwrap_or(host.len()));
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        {
            return false;
        }
        suffix
    };
    port.is_empty()
        || port.strip_prefix(':').is_some_and(|s| {
            s.bytes().all(|c| c.is_ascii_digit()) && s.parse::<u16>().is_ok_and(|n| n != 0)
        })
}
