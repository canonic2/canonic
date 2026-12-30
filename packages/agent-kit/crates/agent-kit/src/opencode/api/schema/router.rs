//! Transport-independent inbound dispatch for a reviewed subset of an
//! `OpenCode` API. The embedding application authenticates callers, limits
//! request sizes and supplies handlers, response headers and live streams.
pub mod stream;
use super::{Api, Body, Error, contract::Parameters};
use crate::opencode::api::{Operation, Route, binary::MEDIA_TYPE};
use serde_json::Value;
use std::collections::BTreeMap;

/// Supply the actual wire representation after strict decoding. A zero-byte
/// upload, a JSON null, and an absent entity have distinct meanings.
#[derive(Clone, Copy)]
pub enum Input<'r> {
    Empty,
    Json(&'r Value),
    Bytes(&'r [u8]),
    /// Only after validating the transport's upgrade handshake.
    WebSocket,
}

/// The application chooses the concrete stream or attachment handle `T`.
/// Wait for response validation before releasing it to the transport.
pub enum Output<T> {
    Empty,
    Json(Value),
    Bytes(T),
    Events(T),
    WebSocket(T),
}

pub struct Reply<T = ()> {
    pub status: u16,
    pub body: Output<T>,
}

/// Canonical path captures, ordered decoded query pairs and the private body.
/// Headers, credentials and authenticated identity stay with the application.
pub struct Incoming<'r> {
    pub route: Route<'r>,
    pub query: &'r [(String, String)],
    pub body: Input<'r>,
}

/// A single admitted request. Keep it across an asynchronous handler call.
/// The response must satisfy this same mounted operation.
pub struct Admitted<'r> {
    endpoint: &'r Endpoint,
    request: Incoming<'r>,
}

impl<'r> Admitted<'r> {
    #[must_use]
    pub fn request(&self) -> &Incoming<'r> {
        &self.request
    }

    /// Validate a declared response, including error bodies. This consumes
    /// the admission even on failure. A handler may already have committed.
    ///
    /// # Errors
    /// Rejects mismatched status codes, media and JSON payloads.
    pub fn finish<T>(self, reply: Reply<T>) -> Result<Reply<T>, Error> {
        match (self.endpoint.replies.get(&reply.status), &reply.body) {
            (Some(Media::Empty), Output::Empty)
            | (Some(Media::Bytes), Output::Bytes(_))
            | (Some(Media::Events(_)), Output::Events(_))
            | (Some(Media::WebSocket), Output::WebSocket(_)) => {}
            (Some(Media::Json(schema)), Output::Json(value)) => {
                schema.check(value).map_err(|_| Error::Response)?;
            }
            _ => return Err(Error::Response),
        }
        Ok(reply)
    }

    /// Invoke an approved local handler once and check its response.
    ///
    /// # Errors
    /// Propagates handler errors and refuses malformed replies.
    pub fn handle<T>(
        self,
        handler: impl FnOnce(&Incoming<'r>) -> Result<Reply<T>, Error>,
    ) -> Result<Reply<T>, Error> {
        let reply = handler(self.request())?;
        self.finish(reply)
    }
}

/// Empty until the host mounts individual operations. All routes in the
/// originating catalog participate in ambiguity and precedence checks.
pub struct Router<'a> {
    api: &'a Api<'a>,
    mounted: BTreeMap<&'a str, Endpoint>,
}

impl<'a> Router<'a> {
    #[must_use]
    pub fn new(api: &'a Api<'a>) -> Self {
        Self {
            api,
            mounted: BTreeMap::new(),
        }
    }

    /// Compile a single operation and all its declared replies offline.
    ///
    /// # Errors
    /// Rejects duplicates, unknown IDs and unsupported or ambiguous contracts.
    pub fn mount(&mut self, operation: &str) -> Result<(), Error> {
        let (&id, op) = self
            .api
            .operations
            .get_key_value(operation)
            .ok_or(Error::Operation)?;
        if self.mounted.contains_key(id) {
            return Err(Error::Operation);
        }
        let endpoint = Endpoint::compile(self.api, op, id)?;
        self.mounted.insert(id, endpoint);
        Ok(())
    }

    /// Bind a canonical encoded path and check the decoded request, then ask
    /// the host for authorization. Include origin, identity, session scope,
    /// ticket consumption and applicable product policy in this decision.
    ///
    /// # Errors
    /// A denial and an unmounted route both return [`Error::Operation`].
    /// Invalid input is rejected before calling the authorization hook.
    pub fn admit<'r>(
        &'r self,
        method: &str,
        path: &str,
        query: &'r [(String, String)],
        body: Input<'r>,
        authorize: impl FnOnce(&Incoming<'_>) -> bool,
    ) -> Result<Admitted<'r>, Error> {
        let route = self.api.route(method, path)?;
        let endpoint = self.mounted.get(route.operation).ok_or(Error::Operation)?;
        endpoint.parameters.check(&route, query)?;
        match (&endpoint.input, body) {
            (_, Input::Empty) if !endpoint.required => {}
            (Media::Json(schema), Input::Json(value)) => schema.check(value)?,
            (Media::Bytes, Input::Bytes(_)) | (Media::WebSocket, Input::WebSocket) => {}
            _ => return Err(Error::Parameters),
        }
        let request = Incoming { route, query, body };
        if !authorize(&request) {
            return Err(Error::Operation);
        }
        Ok(Admitted { endpoint, request })
    }
}

enum Media {
    Empty,
    Json(Body),
    Bytes,
    Events(Option<Body>),
    WebSocket,
}

impl Media {
    fn compile(api: &Api<'_>, description: &Value) -> Result<Self, Error> {
        let types = description["content"]
            .as_object()
            .filter(|map| map.len() == 1)
            .ok_or(Error::Catalog)?;
        let (kind, entry) = types.iter().next().ok_or(Error::Catalog)?;
        match kind.as_str() {
            "application/json" => Ok(Self::Json(api.compile(&entry["schema"])?)),
            MEDIA_TYPE if entry.is_object() => Ok(Self::Bytes),
            "text/event-stream" if entry.is_object() => {
                Ok(Self::Events(stream::item_schema(api, entry)?))
            }
            _ => Err(Error::Catalog),
        }
    }
}

struct Endpoint {
    parameters: Parameters,
    input: Media,
    required: bool,
    replies: BTreeMap<u16, Media>,
}

impl Endpoint {
    fn compile(api: &Api<'_>, op: &Operation<'_>, id: &str) -> Result<Self, Error> {
        let parameters = Parameters::compile(api, op)?;
        let definition = op.definition;
        let upgrade = match definition.get("x-websocket") {
            None | Some(Value::Bool(false)) => false,
            Some(Value::Bool(true)) if op.method == "GET" => true,
            _ => return Err(Error::Catalog),
        };
        let (input, required) = match (upgrade, definition.get("requestBody")) {
            (true, None) => (Media::WebSocket, true),
            (false, None) => (Media::Empty, false),
            (false, Some(body)) => {
                let media = Media::compile(api, body)?;
                if matches!(media, Media::Events(_))
                    || body.get("required").is_some_and(|v| !v.is_boolean())
                {
                    return Err(Error::Catalog);
                }
                (media, body["required"] == true)
            }
            (true, Some(_)) => return Err(Error::Catalog),
        };
        let mut replies = BTreeMap::new();
        let mut success = false;
        for (code, reply) in definition["responses"].as_object().ok_or(Error::Catalog)? {
            let status = code.parse::<u16>().map_err(|_| Error::Catalog)?;
            if !(200..600).contains(&status) || code.len() != 3 || !reply.is_object() {
                return Err(Error::Catalog);
            }
            let ok = status < 300;
            success |= ok;
            if ok && upgrade {
                // The document models these upgrades as boolean success.
                // Only an actual protocol switch can carry the live handle.
                if status != 200
                    || reply["content"]["application/json"]["schema"]["type"] != "boolean"
                {
                    return Err(Error::Catalog);
                }
                replies.insert(101, Media::WebSocket);
                continue;
            }
            let media = if status == 204 {
                if reply.get("content").is_some() {
                    return Err(Error::Catalog);
                }
                Media::Empty
            } else {
                Media::compile(api, reply)?
            };
            replies.insert(status, media);
        }
        if !success {
            return Err(Error::Catalog);
        }
        if matches!(replies.get(&200), Some(Media::Bytes)) {
            // These conditional responses are described in the operation
            // text but are absent from the generated response map.
            let ranged = matches!(
                id,
                "fs.read" | "experimental.blob.content" | "experimental.machine.file.read"
            );
            if ranged || id == "experimental.media.get" {
                replies.entry(304).or_insert(Media::Empty);
            }
            if ranged {
                replies.entry(206).or_insert(Media::Bytes);
                replies.entry(416).or_insert(Media::Empty);
            }
        }
        Ok(Self {
            parameters,
            input,
            required,
            replies,
        })
    }
}
