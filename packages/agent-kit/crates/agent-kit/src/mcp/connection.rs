//! Optional JSON-RPC layer for hosts with a single-flight frame transport.
use super::{Result, Transport, Value, bounded, invalid, json};
use canonic_mcp_kit::{LATEST_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS, modern, rpc};
mod input;
pub use input::Questions;

/// Exchange one JSON-RPC object on the same authenticated channel. The host
/// owns I/O, cancellation, interleaved requests, and notification delivery.
/// Bound wire bytes before parsing. Never replay a request on error.
pub trait Wire {
    /// # Errors
    /// Return an error when delivery or receipt is uncertain.
    fn exchange(&mut self, frame: Value) -> Result<Option<Value>>;

    /// Drain list changes received between requests and replies.
    fn take_changes(&mut self) -> super::Changes {
        super::Changes::default()
    }

    /// Maximum elicitation rounds per operation. Zero preserves raw transport
    /// behavior. Implement `answer` and advertise the supported modes to opt in.
    fn input_limit(&self) -> u8 {
        0
    }

    /// Review validated questions on this same authenticated channel.
    ///
    /// # Errors
    /// Stop the operation if an answer cannot be obtained safely.
    fn answer(&mut self, _: Questions<'_>) -> Result<Value> {
        Err(invalid())
    }
}

/// The host explicitly selects the profile accepted on this connection.
#[derive(Clone, Copy)]
pub enum Protocol {
    Initialize,
    Discover,
}

pub struct Connection<W> {
    wire: W,
    capabilities: Value,
    metadata: Option<Value>,
    next: u64,
    server: Value,
    failed: bool,
    read_limit: usize,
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
            capabilities: capabilities.clone(),
            metadata: None,
            next: 1,
            server: Value::Null,
            failed: false,
            read_limit: super::FRAME_BYTES,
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
                let versions = discovery["supportedVersions"]
                    .as_array()
                    .ok_or_else(invalid)?;
                if versions.is_empty()
                    || !versions.iter().all(Value::is_string)
                    || !discovery["capabilities"].is_object()
                {
                    return Err(invalid());
                }
                if !versions.iter().any(|v| v == modern::PROTOCOL_VERSION) {
                    return Err(super::error(
                        "mcp_unsupported",
                        "MCP discovery version not supported",
                    ));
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

    /// Both peers opted into the modern events extension.
    #[must_use]
    pub fn supports_events(&self) -> bool {
        self.metadata.is_some()
            && [&self.capabilities, &self.server["capabilities"]]
                .iter()
                .all(|features| features["extensions"][super::events::EXTENSION].is_object())
    }

    pub fn into_inner(self) -> W {
        self.wire
    }

    /// Set an exclusive byte limit for `resources/read` responses on this
    /// transport. Account for the envelope and base64 expansion. The wire
    /// must enforce its own bound before parsing. Other calls and the
    /// generic catalog client keep their existing frame limits.
    #[must_use]
    pub fn with_read_limit(mut self, bytes: usize) -> Self {
        self.read_limit = bytes;
        self
    }

    fn call(&mut self, method: &str, mut params: Value) -> Result<Value> {
        if self.failed || method.trim().is_empty() || !params.is_object() {
            return Err(invalid());
        }
        if let Some(meta) = &self.metadata {
            if let Some(custom) = params.get_mut("_meta") {
                if method != "tools/call" {
                    return Err(invalid());
                }
                let extensions =
                    canonic_mcp_kit::Metadata::new(custom.take()).map_err(|_| invalid())?;
                super::check_extensions(&extensions)?;
                custom.clone_from(meta);
                custom
                    .as_object_mut()
                    .ok_or_else(invalid)?
                    .extend(extensions.as_map().clone());
            } else {
                params["_meta"].clone_from(meta);
            }
        }
        self.exchange(method, params)
    }
}

impl<W: Wire> Transport for Connection<W> {
    fn take_changes(&mut self) -> super::Changes {
        self.wire.take_changes()
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        if matches!(method, "initialize" | "notifications/initialized")
            || (method.starts_with("events/") && !self.supports_events())
        {
            return Err(invalid());
        }
        self.call(method, params)
    }
}

/// Each attempt requires its own approval of the listed definition and input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAttempt {
    Initial,
    Refreshed,
}

impl<W: Wire> super::Client<Connection<W>> {
    fn can_refresh(&self, first: u64, error: Option<&crate::relay::Error>) -> bool {
        !self.transport.failed
            && self.transport.metadata.is_some()
            && first.checked_add(1) == Some(self.transport.next)
            && error.is_some_and(|reason| reason.code == super::HEADER_MISMATCH)
    }

    /// Opt in to a single catalog refresh after a correlated header
    /// refusal. Review both definitions separately. A push-only change
    /// returns `None` for the host to consider opening a new stream.
    ///
    /// # Errors
    /// Stops on denial, stale or missing definitions, a repeated
    /// mismatch, invalid data or uncertain delivery.
    pub fn poll_with_refresh<'a>(
        &mut self,
        position: &super::events::Polling<'a>,
        mut approve: impl FnMut(&Value, super::events::Request<'_>) -> bool,
    ) -> Result<Option<super::events::Page<'a>>> {
        let first = self.transport.next;
        let result = position.read(self, &mut approve);
        if !self.can_refresh(first, result.as_ref().err()) {
            return result.map(Some);
        }
        self.refresh(super::Catalog::Events)?;
        let updated = self.lookup(super::Catalog::Events, position.name())?;
        if updated["delivery"].as_array().is_some_and(|modes| {
            modes.iter().any(|v| v == "push") && !modes.iter().any(|v| v == "poll")
        }) {
            return Ok(None);
        }
        position.read(self, approve).map(Some)
    }

    /// Opt in to one fresh review on a modern header mismatch. Only use
    /// for servers trusted to reject mismatched headers before execution.
    /// Inspect each definition, including the fields disclosed in headers.
    /// No other errors or input continuations trigger another call.
    ///
    /// # Errors
    /// Rejects denied calls, invalid arguments or output, failed refresh,
    /// missing tools and failed delivery. Reconcile uncertain outcomes.
    pub fn call_with_refresh(
        &mut self,
        name: &str,
        args: &Value,
        mut approve: impl FnMut(ToolAttempt, &Value, &Value) -> bool,
    ) -> Result<Value> {
        bounded(args)?;
        let mut attempt = ToolAttempt::Initial;
        loop {
            let definition = self.lookup(super::Catalog::Tools, name)?;
            let contract = super::Contract::prepare(definition)?;
            let params = contract.prepare_call(name, args.clone())?;
            if !approve(attempt, definition, args) {
                return Err(super::error("denied", "Tool request denied"));
            }
            // A subscription may have invalidated the list during review.
            self.lookup(super::Catalog::Tools, name)?;
            let first = self.transport.next;
            let result = self.invoke(params, &contract);
            // Failed exchanges never count as a correlated reply. An input
            // continuation consumes a separate sequence number.
            if attempt == ToolAttempt::Refreshed || !self.can_refresh(first, result.as_ref().err())
            {
                return result;
            }
            self.refresh(super::Catalog::Tools)?;
            attempt = ToolAttempt::Refreshed;
        }
    }

    #[cfg(feature = "opencode")]
    pub(crate) fn channel(&mut self) -> (&mut W, bool) {
        (&mut self.transport.wire, self.transport.failed)
    }

    /// Inspect only the initialization or discovery result on this connection.
    #[must_use]
    pub fn server(&self) -> &Value {
        self.transport.server()
    }
}
