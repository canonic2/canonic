//! Separate wire contracts for private TLS tunnels and HTTP delivery.

use http::{HeaderMap, HeaderName, HeaderValue, header, uri::PathAndQuery};
use serde::{Deserialize, Serialize};

/// The connector authenticates over this separate TLS protocol before the edge
/// can pair its stream with a public TLS connection. No HTTP fallback.
pub const TUNNEL_ALPN: &[u8] = b"hub-tunnel-v2";
pub const MAX_INTRO: usize = 2048;
pub const TUNNEL_READY: u8 = 1;
pub const TUNNEL_START: u8 = 2;
pub const TUNNEL_IDLE: u8 = 3;
pub const TUNNEL_BUSY: u8 = 4;
pub const TUNNEL_DENIED: u8 = 5;

/// Big-endian u16 length followed by JSON. Never include HTTP routing rules
/// or the local server's certificate or key. Never log this message.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tunnel {
    pub attachment: Attachment,
    pub hostname: String,
    pub service: String,
    pub token: String,
}

pub const POLL_PATH: &str = "/v1/connector/poll";
pub const COMPLETE_PATH: &str = "/v1/connector/complete";
/// Relay-owned metadata added independently on the two HTTP hops.
pub const DELIVERY_ID_HEADER: &str = "x-hub-proxy-delivery-id";
pub const MAX_BODY: usize = 2 * 1024 * 1024;
pub const MAX_MESSAGE: usize = 3 * 1024 * 1024;
const MAX_HEADERS: usize = 16 * 1024;
const MAX_TARGET: usize = 8192;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub project_id: String,
    pub workspace_id: String,
    pub grant_id: String,
    pub session_id: String,
}

/// A connector poll includes the named routes Hub currently reports as live.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Poll {
    pub project_id: String,
    pub workspace_id: String,
    pub grant_id: String,
    pub session_id: String,
    #[serde(default)]
    pub ready_services: Option<Vec<String>>,
}

impl Poll {
    #[must_use]
    pub fn new(attachment: &Attachment, ready_services: Vec<String>) -> Self {
        Self {
            project_id: attachment.project_id.clone(),
            workspace_id: attachment.workspace_id.clone(),
            grant_id: attachment.grant_id.clone(),
            session_id: attachment.session_id.clone(),
            ready_services: Some(ready_services),
        }
    }

    #[must_use]
    pub fn into_attachment(self) -> (Attachment, Option<Vec<String>>) {
        (
            Attachment {
                project_id: self.project_id,
                workspace_id: self.workspace_id,
                grant_id: self.grant_id,
                session_id: self.session_id,
            },
            self.ready_services,
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    pub id: String,
    pub service: String,
    pub request: Request,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub method: String,
    pub target: String,
    pub headers: Headers,
    pub body: Bytes,
}

impl Request {
    #[must_use]
    pub fn valid(&self) -> bool {
        self.validated_headers().is_some()
    }

    /// Validates the delivery and returns its decoded end-to-end headers.
    #[must_use]
    pub fn validated_headers(&self) -> Option<HeaderMap> {
        if matches!(
            self.method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
        ) && self.target.len() <= MAX_TARGET
            && self.target.starts_with('/')
            && !self.target.starts_with("//")
            && self
                .target
                .parse::<PathAndQuery>()
                .is_ok_and(|target| target.as_str() == self.target)
            && self.body.0.len() <= MAX_BODY
        {
            return self.headers.decode();
        }
        None
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub attachment: Attachment,
    pub id: String,
    pub outcome: Outcome,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum Outcome {
    Response {
        status: u16,
        headers: Headers,
        body: Bytes,
    },
    Offline,
    Timeout,
    UpstreamFailure,
}

#[derive(Deserialize, Serialize)]
#[serde(transparent)]
pub struct Headers(Vec<(String, Bytes)>);

impl Headers {
    #[must_use]
    pub fn capture(headers: &HeaderMap) -> Self {
        Self(
            headers
                .iter()
                .filter(|(name, _)| end_to_end(headers, name))
                .map(|(name, value)| (name.to_string(), Bytes(value.as_bytes().to_vec())))
                .collect(),
        )
    }

    #[must_use]
    pub fn decode(&self) -> Option<HeaderMap> {
        let mut bytes = 0;
        let mut headers = HeaderMap::new();
        for (name, value) in &self.0 {
            bytes += name.len() + value.0.len() + 4;
            if bytes > MAX_HEADERS {
                return None;
            }
            headers.append(
                name.parse::<HeaderName>().ok()?,
                HeaderValue::from_bytes(&value.0).ok()?,
            );
        }
        let mut end_to_end_headers = HeaderMap::new();
        for (name, value) in &headers {
            if end_to_end(&headers, name) {
                end_to_end_headers.append(name.clone(), value.clone());
            }
        }
        Some(end_to_end_headers)
    }
}

fn end_to_end(headers: &HeaderMap, name: &HeaderName) -> bool {
    !matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
            | "expect"
            | "forwarded"
            | DELIVERY_ID_HEADER
    ) && !name.as_str().starts_with("x-forwarded-")
        && !headers.get_all(header::CONNECTION).iter().any(|value| {
            value.to_str().is_ok_and(|value| {
                value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case(name.as_str()))
            })
        })
}

#[derive(Deserialize, Serialize)]
#[serde(transparent)]
pub struct Bytes(#[serde(with = "base64_bytes")] pub Vec<u8>);

mod base64_bytes {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(de::Error::custom)
    }
}
