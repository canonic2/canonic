//! Optional JSON-RPC layer for hosts with a single-flight frame transport.
use super::{Result, Transport, Value, bounded, invalid, json};
use canonic_mcp_kit::{LATEST_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS, modern, rpc};

/// Exchange one JSON-RPC object on the same authenticated channel. The host
/// owns I/O, cancellation, interleaved requests, and notification delivery.
/// Bound wire bytes before parsing. Never replay a request on error.
pub trait Wire {
    /// # Errors
    /// Return an error when delivery or receipt is uncertain.
    fn exchange(&mut self, frame: Value) -> Result<Option<Value>>;
}

/// The host explicitly selects the profile accepted on this connection.
#[derive(Clone, Copy)]
pub enum Protocol {
    Initialize,
    Discover,
}

pub struct Connection<W> {
    wire: W,
    metadata: Option<Value>,
    next: u64,
    server: Value,
    failed: bool,
}

fn implementation(info: &Value) -> bool {
    ["name", "version"]
        .iter()
        .all(|&key| info[key].as_str().is_some_and(|s| !s.trim().is_empty()))
}

impl<W: Wire> Connection<W> {
    /// Negotiate once. Pass only client information and features the host
    /// intends to disclose and implement. Server instructions are private data.
    ///
    /// # Errors
    /// Returns an error on invalid identity or capabilities, transport failure,
    /// unsupported protocol or malformed discovery.
    pub fn open(wire: W, protocol: Protocol, info: &Value, capabilities: &Value) -> Result<Self> {
        if !capabilities.is_object() || !implementation(info) {
            return Err(invalid());
        }
        let mut session = Self {
            wire,
            metadata: None,
            next: 1,
            server: Value::Null,
            failed: false,
        };
        let result = match protocol {
            Protocol::Initialize => {
                let init = session.call(
                    "initialize",
                    json!({
                        "protocolVersion": LATEST_PROTOCOL_VERSION,
                        "clientInfo": info,
                        "capabilities": capabilities
                    }),
                )?;
                let version = init["protocolVersion"].as_str().ok_or_else(invalid)?;
                if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version)
                    || !init["capabilities"].is_object()
                    || !implementation(&init["serverInfo"])
                {
                    return Err(invalid());
                }
                if session
                    .wire
                    .exchange(rpc::notification("notifications/initialized", json!({})))?
                    .is_some()
                {
                    return Err(invalid());
                }
                init
            }
            Protocol::Discover => {
                session.metadata = Some(json!({
                    modern::VERSION_KEY: modern::PROTOCOL_VERSION,
                    modern::CLIENT_KEY: info,
                    modern::CAPABILITIES_KEY: capabilities
                }));
                let discovery = session.call("server/discover", json!({}))?;
                if !discovery["supportedVersions"]
                    .as_array()
                    .is_some_and(|versions| versions.iter().any(|v| v == modern::PROTOCOL_VERSION))
                    || !discovery["capabilities"].is_object()
                {
                    return Err(invalid());
                }
                discovery
            }
        };
        session.server = result;
        Ok(session)
    }

    /// Inspect negotiated facts before selecting capabilities. No implied trust.
    #[must_use]
    pub fn server(&self) -> &Value {
        &self.server
    }

    pub fn into_inner(self) -> W {
        self.wire
    }

    fn call(&mut self, method: &str, mut params: Value) -> Result<Value> {
        if self.failed || method.trim().is_empty() || !params.is_object() {
            return Err(invalid());
        }
        if let Some(meta) = &self.metadata {
            if params.get("_meta").is_some() {
                return Err(invalid());
            }
            params["_meta"].clone_from(meta);
        }
        let sequence = self.next;
        let frame = rpc::request(json!(sequence), method, params);
        bounded(&frame)?;
        self.next = sequence.checked_add(1).ok_or_else(invalid)?;
        self.failed = true;
        let response = self.wire.exchange(frame)?.ok_or_else(invalid)?;
        bounded(&response)?;
        let rpc::Message::Response {
            id,
            outcome: Some(reply),
        } = rpc::classify(response).map_err(|_| invalid())?
        else {
            return Err(invalid());
        };
        if id != sequence {
            return Err(invalid());
        }
        self.failed = false;
        reply.map_err(|_| super::error("mcp_remote", "The MCP operation failed"))
    }
}

impl<W: Wire> Transport for Connection<W> {
    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        if matches!(method, "initialize" | "notifications/initialized") {
            return Err(invalid());
        }
        self.call(method, params)
    }
}
