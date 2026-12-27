//! The I/O-free connection state machine: lifecycle, routing, outstanding
//! request IDs and server-initiated confirmation requests.

use crate::{
    json::{self, ParseError},
    rpc::{self, Message, RpcError},
    schema::ArgumentError,
    tool::{Catalog, ToolCall},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

mod completion;
mod prompts;
#[cfg(test)]
mod scaling;
mod subscriptions;
#[cfg(test)]
mod tests;

/// The protocol version offered when a client requests an unsupported one.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
/// Protocol versions accepted as requested.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", LATEST_PROTOCOL_VERSION];
/// The longest accepted client name or version, in bytes.
pub const MAX_CLIENT_FIELD_BYTES: usize = 4096;
/// The longest accepted requested protocol version, in bytes.
pub const MAX_VERSION_BYTES: usize = 64;
/// The default message size limit, in bytes.
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// Connection limits and product extension methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOptions {
    /// Optional immutable MCP Apps documents and typed tool UI integration.
    pub apps: Option<Arc<crate::AppsCatalog>>,
    /// Cache policy for modern immutable UI reads.
    pub apps_cache: crate::CachePolicy,
    /// Enable both initialization-based revisions; disabling requires modern support.
    /// The HTTP driver always disables legacy protocols in its session.
    pub legacy_protocols: bool,
    /// Optional bounded modern change streams; requires modern opt-in.
    pub subscriptions: Option<crate::SubscriptionOptions>,
    /// Explicit modern protocol opt-in; absent preserves legacy behavior.
    pub modern: Option<crate::ModernOptions>,
    /// Optional consumer task policy; requires modern opt-in. Allocates no store.
    pub tasks: Option<crate::task::TaskOptions>,
    /// Immutable bundled and dynamic skills; requires modern opt-in at construction.
    pub skills: Option<Arc<crate::SkillCatalog>>,
    /// Optional immutable resource catalog; `None` disables resource methods.
    pub resources: Option<Arc<crate::resource::ResourceCatalog>>,
    /// Optional immutable prompt catalog; `None` disables prompt methods.
    pub prompts: Option<Arc<crate::PromptCatalog>>,
    /// Explicit completion capability; consumers supply suggestions for published targets.
    pub completions: bool,
    /// Extensions the consumer implements, advertised in `server/discover`
    /// under `capabilities.extensions`: identifier to settings object. Requires
    /// modern opt-in; Skills and Tasks are declared by their own options.
    pub extensions: serde_json::Map<String, Value>,
    /// The longest accepted message, in bytes, excluding the line break.
    pub max_message_bytes: usize,
    /// Messages accepted before the connection ends; `None` for no limit.
    pub max_messages: Option<u64>,
    /// Product request methods, such as `acme/task_end`, routed as [`Inbound::Method`].
    /// Protocol-owned names and `notifications/*` are refused at construction.
    pub extension_methods: Vec<String>,
    /// Product notification methods routed as [`Inbound::Notification`].
    /// Protocol-owned names are refused at construction, even for disabled capabilities.
    pub extension_notifications: Vec<String>,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            apps: None,
            apps_cache: crate::CachePolicy::default(),
            legacy_protocols: true,
            subscriptions: None,
            modern: None,
            tasks: None,
            skills: None,
            resources: None,
            prompts: None,
            completions: false,
            extensions: serde_json::Map::new(),
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
            max_messages: None,
            extension_methods: Vec::new(),
            extension_notifications: Vec::new(),
        }
    }
}

/// The server identity returned from initialization.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    /// Optional implementation description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional absolute HTTP/HTTPS website address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub website_url: Option<String>,
    /// Optional validated display icons.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub icons: Vec<crate::Icon>,
    /// A stable server name.
    pub name: String,
    /// The server version.
    pub version: String,
    /// A display title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A few sentences on when and how to use the server.
    #[serde(skip)]
    pub instructions: Option<String>,
}

impl ServerInfo {
    /// An identity without a title or instructions.
    #[must_use]
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            description: None,
            website_url: None,
            icons: vec![],
            name: name.into(),
            version: version.into(),
            title: None,
            instructions: None,
        }
    }

    /// Sets the display title.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the instructions.
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
    pub(crate) fn identity(&self) -> Value {
        // Only strings and validated icon descriptors are serialized.
        serde_json::to_value(self).expect("server identity serialization is infallible")
    }

    fn validate(&self) -> Result<(), crate::MetadataError> {
        use crate::MetadataError;
        if [&self.name, &self.version]
            .iter()
            .any(|s| s.is_empty() || s.len() > MAX_CLIENT_FIELD_BYTES || s.contains('\0'))
        {
            return Err(MetadataError::Field("implementation identity"));
        }
        if [
            &self.title,
            &self.description,
            &self.website_url,
            &self.instructions,
        ]
        .into_iter()
        .flatten()
        .any(|s| s.len() > 16384 || s.contains('\0'))
        {
            return Err(MetadataError::Field("implementation display"));
        }
        if self
            .website_url
            .as_deref()
            .is_some_and(|url| !crate::metadata::website_url(url))
        {
            return Err(MetadataError::Field("websiteUrl"));
        }
        crate::metadata::validate_icons(&self.icons)?;
        json::measure(self, 128 * 1024, &|| Ok(()))
            .map_err(|_| MetadataError::Limit("implementation"))?;
        Ok(())
    }
}

/// What the client declared during initialization. It is self-reported and
/// identifies no user.
#[derive(Debug, Clone, PartialEq)]
pub struct Client {
    /// Complete validated self-reported identity, including unknown fields.
    pub info: Value,
    /// `clientInfo.name`.
    pub name: String,
    /// `clientInfo.version`.
    pub version: String,
    /// The protocol version this session uses.
    pub protocol_version: String,
    /// The client's capabilities object.
    pub capabilities: Value,
    /// Whether the client accepts form `elicitation/create` requests.
    pub form_elicitation: bool,
}

/// How a confirmation request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// The host reported that its user accepted.
    Accepted,
    /// The host reported that its user explicitly declined the form.
    Declined,
    /// The host reported that its user dismissed the form without a decision.
    Cancelled,
    /// No confirmation could be obtained: the client lacks form elicitation,
    /// another confirmation is pending, the client answered with an error, or
    /// the connection closed.
    Unavailable,
}

/// What a received message requires of the caller.
#[derive(Debug, Clone, PartialEq)]
pub enum Inbound {
    /// Send this acknowledgement before delivering changes. The RPC remains open.
    Subscription {
        /// Original listen request ID.
        id: Value,
        /// First notification for this subscription.
        acknowledged: Value,
    },
    /// Supply suggestions for a catalog-checked target and finish its RPC normally.
    Completion {
        /// Request ID.
        id: Value,
        /// Checked reference, active argument and contextual fields.
        request: crate::CompleteRequest,
    },
    /// Render a validated prompt and finish its request ID normally.
    Prompt {
        /// Request ID.
        id: Value,
        /// Known prompt and checked string arguments.
        call: crate::PromptCall,
    },
    /// A response to a connection-bound rich question, validated against its issued definition.
    Elicitation {
        /// Server request ID, separate from the originating client RPC.
        id: Value,
        /// Reported answer, invalid response or unavailable host.
        answer: crate::elicitation::Answer,
    },
    /// Dispatch a validated task-management call; settle through [`Session::finish`].
    Task {
        /// Independent RPC request ID, not the task ID.
        id: Value,
        /// Operation and opaque record identity; consumers check access scope.
        request: crate::task::TaskRequest,
    },
    /// Schedule this immutable library-owned file read and finish its ID normally.
    BundledResource {
        /// Request ID.
        id: Value,
        /// Prepared content; consumers cannot replace the byte source.
        read: crate::BundledRead,
        /// Validated progress token supplied for this read.
        progress_token: Option<Value>,
    },
    /// Write this reply.
    Reply(Value),
    /// Write this reply, then end the connection.
    Fatal {
        /// The final reply.
        reply: Value,
        /// Why the connection ends.
        reason: &'static str,
    },
    /// Answer with [`Session::accept_initialize`] or [`Session::reject_initialize`].
    Initialize {
        /// The request ID.
        id: Value,
        /// The client's declaration.
        client: Client,
    },
    /// Run a tool call whose name and arguments are valid; reply through [`Session::finish`].
    Tool {
        /// The request ID.
        id: Value,
        /// The call.
        call: ToolCall,
    },
    /// Reply with a failed tool result describing `error`; nothing runs.
    /// The ID remains outstanding: call [`Session::finish`] with it and send
    /// the reply only if that returns `true`, releasing the ID for reuse.
    InvalidArguments {
        /// The request ID.
        id: Value,
        /// The call.
        call: ToolCall,
        /// Why the arguments do not match the tool's input schema.
        error: ArgumentError,
    },
    /// Run a resource read or product extension request; reply through [`Session::finish`].
    Method {
        /// The request ID.
        id: Value,
        /// The method.
        method: String,
        /// Its parameters.
        params: Value,
    },
    /// Run a product extension notification; it has no reply.
    Notification {
        /// The method.
        method: String,
        /// Its parameters.
        params: Value,
    },
    /// The client cancelled an outstanding request. Stop it and send no reply.
    Cancel {
        /// The cancelled request's ID.
        id: Value,
    },
    /// The client answered a confirmation request.
    Confirmation {
        /// The ID returned by [`Session::request_confirmation`].
        id: Value,
        /// The answer.
        decision: Decision,
    },
    /// Nothing to do.
    Ignored,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    New,
    Initializing { id: Value, client: Client },
    Negotiated,
    Ready,
}

/// One MCP connection's protocol state, without I/O.
///
/// Feed each received frame to [`Session::receive`] and act on the returned
/// [`Inbound`]. Send every reply to an [`Inbound::Tool`],
/// [`Inbound::InvalidArguments`], [`Inbound::Task`] or [`Inbound::Method`] only after
/// [`Session::finish`] returns `true`: it returns `false` once the client
/// has cancelled that request.
#[derive(Debug)]
pub struct Session {
    identity: Arc<Value>,
    subscriptions: HashMap<String, subscriptions::Stream>,
    catalog: Arc<Catalog>,
    options: SessionOptions,
    phase: Phase,
    client: Option<Client>,
    legacy_apps: bool,
    received: u64,
    outstanding: HashSet<String>,
    confirmation: Option<Value>,
    rich_question: Option<crate::elicitation::Request>,
    confirmations: u64,
    closed: bool,
    contexts: HashMap<String, Arc<crate::RequestContext>>,
    configuration_error: Option<ConfigurationError>,
}

/// Invalid protocol options or catalog composition.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid MCP session configuration: {0}")]
pub struct ConfigurationError(pub String);

impl Session {
    fn supported_versions(&self) -> Vec<&'static str> {
        let mut versions = if self.options.legacy_protocols {
            SUPPORTED_PROTOCOL_VERSIONS.to_vec()
        } else {
            Vec::new()
        };
        if self.options.modern.is_some() {
            versions.push(crate::modern::PROTOCOL_VERSION);
        }
        versions
    }

    /// A new connection serving `catalog`.
    ///
    /// Configuration errors are stored rather than returned. If modern identity
    /// or Skills composition is invalid, [`Self::receive_value`] returns
    /// [`Inbound::Fatal`] with an internal-error reply. Sessions with modern
    /// support omit the ID. Legacy-only sessions include a null ID.
    /// Use [`Self::try_new`] to report configuration errors before accepting input.
    #[must_use]
    pub fn new(catalog: Arc<Catalog>, mut options: SessionOptions) -> Self {
        let configuration_error = configure(&mut options)
            .and_then(|()| crate::apps::validate_configuration(&catalog, options.apps.as_deref()))
            .err();
        let identity = Arc::new(
            options
                .modern
                .as_ref()
                .map_or(Value::Null, |options| options.server.identity()),
        );
        Self {
            identity,
            subscriptions: HashMap::new(),
            catalog,
            options,
            phase: Phase::New,
            client: None,
            legacy_apps: false,
            received: 0,
            outstanding: HashSet::new(),
            confirmation: None,
            rich_question: None,
            confirmations: 0,
            closed: false,
            contexts: HashMap::new(),
            configuration_error,
        }
    }

    /// Constructs a session after validating modern identity and catalog composition.
    ///
    /// # Errors
    /// Returns [`ConfigurationError`] before accepting any request for invalid options.
    pub fn try_new(
        catalog: Arc<Catalog>,
        options: SessionOptions,
    ) -> Result<Self, ConfigurationError> {
        let session = Self::new(catalog, options);
        if let Some(error) = &session.configuration_error {
            return Err(error.clone());
        }
        Ok(session)
    }

    /// The immutable context of an outstanding modern request; legacy calls return None.
    #[must_use]
    pub fn request_context(&self, id: &Value) -> Option<Arc<crate::RequestContext>> {
        self.contexts.get(&id.to_string()).cloned()
    }

    /// The catalog this session serves.
    #[must_use]
    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    /// The initialized client, once initialization succeeded.
    #[must_use]
    pub fn client(&self) -> Option<&Client> {
        self.client.as_ref()
    }

    /// Whether an admitted RPC's client declared Apps support. This grants no authority.
    /// Modern calls use their captured context; legacy calls use the negotiated client.
    #[must_use]
    pub fn supports_apps(&self, id: Option<&Value>) -> bool {
        id.and_then(|id| self.request_context(id))
            .map_or_else(|| self.legacy_apps(), |context| context.supports_apps())
    }

    fn legacy_apps(&self) -> bool {
        self.legacy_apps
    }

    /// Whether the client sent `notifications/initialized` after initialization.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.phase == Phase::Ready
    }

    /// Requests awaiting a reply or cancellation.
    #[must_use]
    pub fn outstanding(&self) -> usize {
        self.outstanding.len()
    }

    /// Processes one frame, with or without its trailing line break.
    pub fn receive(&mut self, frame: &[u8]) -> Inbound {
        self.receive_inspected(frame, |_| {})
    }

    pub(crate) fn frame_error(&self, id: Option<Value>, error: &RpcError) -> Value {
        if self.options.modern.is_some() {
            rpc::request_failure(id, error)
        } else {
            rpc::failure(Value::Null, error)
        }
    }

    /// Lets the driver bind identity and hold an observation guard through validation.
    pub(crate) fn receive_inspected<T>(
        &mut self,
        frame: &[u8],
        inspect: impl FnOnce(&Value) -> T,
    ) -> Inbound {
        self.received += 1;
        if self
            .options
            .max_messages
            .is_some_and(|limit| self.received > limit)
        {
            return Inbound::Fatal {
                reply: self.frame_error(
                    None,
                    &RpcError::new(rpc::SERVER_ERROR, "Session message limit reached"),
                ),
                reason: "session message limit reached",
            };
        }
        let frame = frame.strip_suffix(b"\n").unwrap_or(frame);
        match json::parse(frame, self.options.max_message_bytes) {
            Ok(value) => {
                let _validation = inspect(&value);
                self.receive_value(value)
            }
            Err(ParseError::TooLarge { .. }) => Inbound::Fatal {
                reply: self.frame_error(
                    None,
                    &RpcError::new(rpc::PARSE_ERROR, "Message exceeds size limit"),
                ),
                reason: "message exceeds size limit",
            },
            Err(ParseError::Syntax | ParseError::Trailing) => Inbound::Reply(self.frame_error(
                None,
                &RpcError::new(rpc::PARSE_ERROR, "Invalid JSON message"),
            )),
        }
    }

    /// Processes one parsed message. [`Session::receive`] parses frames strictly first.
    pub fn receive_value(&mut self, value: Value) -> Inbound {
        self.receive_with_grant(value, None)
    }

    /// Processes one parsed message with the verified grant for this request's
    /// tool visibility. An independent HTTP runtime must still authenticate
    /// the request and enforce operation scopes and grant expiry itself.
    /// The session retains no grant between messages.
    pub fn receive_with_grant(
        &mut self,
        value: Value,
        grant: Option<&crate::http::Grant>,
    ) -> Inbound {
        if self.configuration_error.is_some() {
            return Inbound::Fatal {
                reply: self.frame_error(
                    None,
                    &RpcError::new(rpc::INTERNAL_ERROR, "Invalid session configuration"),
                ),
                reason: "invalid session configuration",
            };
        }
        match rpc::classify_with_id(value) {
            Err((Some(id), _))
                if self.options.modern.is_some() && self.outstanding.contains(&id.to_string()) =>
            {
                Self::duplicate_id(id)
            }
            Err((id, error)) => Inbound::Reply(self.frame_error(id, &error)),
            Ok(Message::Response { id, outcome }) => self.response(id, outcome),
            Ok(Message::Notification { method, params }) => self.notification(method, params),
            Ok(Message::Request { id, method, params }) => self.request(id, &method, params, grant),
        }
    }

    /// Completes initialization and returns its reply.
    ///
    /// Call this only for the ID of the pending [`Inbound::Initialize`]; any
    /// other call returns an [`rpc::INVALID_REQUEST`] error reply without
    /// changing the session state.
    pub fn accept_initialize(&mut self, id: Value, info: &ServerInfo) -> Value {
        let client = match &self.phase {
            Phase::Initializing {
                id: pending,
                client,
            } if pending == &id => client.clone(),
            _ => {
                return rpc::failure(
                    id,
                    &RpcError::new(
                        rpc::INVALID_REQUEST,
                        "No matching initialization is pending",
                    ),
                );
            }
        };
        if info.validate().is_err() {
            return self.reject_initialize(
                id,
                &RpcError::new(rpc::INTERNAL_ERROR, "Invalid server identity"),
            );
        }
        let server = info.identity();
        let mut result = json!({
            "protocolVersion": client.protocol_version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": server,
        });
        if let Some(instructions) = &info.instructions {
            result["instructions"] = json!(instructions);
        }
        if self.options.resources.is_some() {
            result["capabilities"]["resources"] = json!({});
        }
        if self.options.prompts.is_some() {
            result["capabilities"]["prompts"] = json!({"listChanged":false});
        }
        if self.options.completions {
            result["capabilities"]["completions"] = json!({});
        }
        if self.options.apps.is_some() && client.protocol_version == LATEST_PROTOCOL_VERSION {
            result["capabilities"]["extensions"] = json!({crate::apps::EXTENSION:{}});
        }
        self.phase = Phase::Negotiated;
        self.legacy_apps = client.protocol_version == LATEST_PROTOCOL_VERSION
            && crate::apps::client_support(&client.capabilities).unwrap_or(false);
        self.client = Some(client);
        rpc::success(id, result)
    }

    /// Refuses initialization; the client may initialize again.
    pub fn reject_initialize(&mut self, id: Value, error: &RpcError) -> Value {
        self.phase = Phase::New;
        rpc::failure(id, error)
    }

    /// Releases an outstanding request ID. Returns whether to send its reply.
    pub fn finish(&mut self, id: &Value) -> bool {
        self.subscriptions.remove(&id.to_string());
        self.contexts.remove(&id.to_string());
        self.outstanding.remove(&id.to_string())
    }

    /// Returns the server request ID occupying the legacy human-input slot.
    /// Independent runtimes can distinguish a busy slot from unsupported input
    /// before requesting another confirmation or elicitation.
    #[must_use]
    pub fn pending_question(&self) -> Option<&Value> {
        self.confirmation.as_ref()
    }

    /// Starts a form confirmation that shows `message` to the host's user.
    ///
    /// Returns the request's ID and the request to send. Its answer arrives as
    /// [`Inbound::Confirmation`].
    ///
    /// # Errors
    ///
    /// Returns [`Decision::Unavailable`] when the client lacks form
    /// elicitation, another confirmation is pending or the session is closed.
    pub fn request_confirmation(&mut self, message: &str) -> Result<(Value, Value), Decision> {
        let Some(client) = &self.client else {
            return Err(Decision::Unavailable);
        };
        if self.closed || !client.form_elicitation || self.confirmation.is_some() {
            return Err(Decision::Unavailable);
        }
        self.confirmations += 1;
        let id = json!(format!("confirmation-{}", self.confirmations));
        let mut params = json!({
            "message": message,
            "requestedSchema": {"type": "object", "properties": {}},
        });
        if client.protocol_version == LATEST_PROTOCOL_VERSION {
            params["mode"] = json!("form");
        }
        self.confirmation = Some(id.clone());
        let request = rpc::request(id.clone(), "elicitation/create", params);
        Ok((id, request))
    }

    /// Starts a rich legacy question in the shared confirmation slot.
    /// Answers arrive as [`Inbound::Elicitation`]. The caller owns continuation lifetime.
    ///
    /// # Errors
    /// Returns unavailable if closed, busy, unsupported or not representable in this revision.
    pub fn request_elicitation(
        &mut self,
        question: crate::elicitation::Request,
    ) -> Result<(Value, Value), crate::elicitation::Answer> {
        let client = self
            .client
            .as_ref()
            .ok_or(crate::elicitation::Answer::Unavailable)?;
        if self.closed || self.confirmation.is_some() {
            return Err(crate::elicitation::Answer::Unavailable);
        }
        let params = question
            .legacy_params(&client.protocol_version, &client.capabilities)
            .map_err(|_| crate::elicitation::Answer::Unavailable)?;
        self.confirmations += 1;
        let id = json!(format!("confirmation-{}", self.confirmations));
        self.confirmation = Some(id.clone());
        self.rich_question = Some(question);
        Ok((id.clone(), rpc::request(id, "elicitation/create", params)))
    }

    /// Withdraws a pending confirmation or rich question. Returns the cancellation notice to send.
    pub fn cancel_confirmation(&mut self, id: &Value) -> Option<Value> {
        if self.confirmation.as_ref() != Some(id) {
            return None;
        }
        self.confirmation = None;
        self.rich_question = None;
        Some(rpc::notification(
            "notifications/cancelled",
            json!({"requestId": id, "reason": "The confirmation request ended"}),
        ))
    }

    /// Marks the connection closed. Later confirmations are unavailable.
    /// Returns the cancellation notice for a pending confirmation.
    pub fn close(&mut self) -> Option<Value> {
        self.closed = true;
        for id in self.subscriptions.keys().cloned().collect::<Vec<_>>() {
            self.contexts.remove(&id);
            self.outstanding.remove(&id);
        }
        self.subscriptions.clear();
        let pending = self.confirmation.clone()?;
        self.cancel_confirmation(&pending)
    }

    fn response(&mut self, id: Value, outcome: Option<Result<Value, Value>>) -> Inbound {
        if self.confirmation.as_ref() != Some(&id) {
            return Inbound::Ignored;
        }
        self.confirmation = None;
        if let Some(question) = self.rich_question.take() {
            let answer = match outcome {
                Some(Ok(value)) => question.answer(&value).map_or(
                    crate::elicitation::Answer::Invalid,
                    crate::elicitation::Answer::Response,
                ),
                Some(Err(error))
                    if rpc::only(&error, &["code", "message", "data"])
                        && error["code"].as_i64().is_some()
                        && error["message"].is_string() =>
                {
                    crate::elicitation::Answer::Unavailable
                }
                Some(Err(_)) | None => crate::elicitation::Answer::Invalid,
            };
            return Inbound::Elicitation { id, answer };
        }
        let decision = match outcome {
            Some(Ok(result)) if result["action"] == "accept" => Decision::Accepted,
            Some(Ok(result)) if result["action"] == "cancel" => Decision::Cancelled,
            Some(Ok(result)) if result["action"] == "decline" => Decision::Declined,
            Some(Ok(_) | Err(_)) | None => Decision::Unavailable,
        };
        Inbound::Confirmation { id, decision }
    }

    fn notification(&mut self, method: String, params: Value) -> Inbound {
        // New protocol notifications also belong in reserved_extension_name and
        // the independent RESERVED_EXTENSION_NAMES cases in session/tests.rs.
        // Cancellation identifies the active request by ID. Its metadata is optional.
        let version = params["_meta"].get(crate::modern::VERSION_KEY);
        let modern = self.options.modern.is_some()
            && version.is_some_and(|v| v == crate::modern::PROTOCOL_VERSION);
        let cancel = method == "notifications/cancelled"
            && version.is_none()
            && params.get("_meta").is_none_or(Value::is_object);
        if !(self.options.legacy_protocols || modern || cancel) {
            return Inbound::Ignored;
        }
        if modern && crate::modern::removed_notification(&method) {
            return Inbound::Ignored;
        }
        match method.as_str() {
            "notifications/initialized" => {
                if self.phase == Phase::Negotiated && rpc::only(&params, &["_meta"]) {
                    self.phase = Phase::Ready;
                }
                Inbound::Ignored
            }
            "notifications/cancelled" => {
                let id = &params["requestId"];
                if rpc::only(&params, &["requestId", "reason", "_meta"])
                    && rpc::valid_id(id)
                    && params.get("reason").is_none_or(Value::is_string)
                    && self.finish(id)
                {
                    Inbound::Cancel { id: id.clone() }
                } else {
                    Inbound::Ignored
                }
            }
            _ if (self.ready() || modern)
                && self.options.extension_notifications.contains(&method) =>
            {
                Inbound::Notification { method, params }
            }
            _ => Inbound::Ignored,
        }
    }

    fn duplicate_id(id: Value) -> Inbound {
        Inbound::Fatal {
            reply: rpc::failure(
                id,
                &RpcError::new(rpc::INVALID_REQUEST, "Duplicate outstanding request ID"),
            ),
            reason: "duplicate outstanding request ID",
        }
    }

    fn request(
        &mut self,
        id: Value,
        method: &str,
        params: Value,
        grant: Option<&crate::http::Grant>,
    ) -> Inbound {
        // Keep protocol routes/prefixes in sync with reserved_extension_name and
        // the independent RESERVED_EXTENSION_NAMES cases in session/tests.rs.
        if self.outstanding.contains(&id.to_string()) {
            return Self::duplicate_id(id);
        }
        if method == "server/discover" && self.options.modern.is_none() {
            let error = if self.ready() {
                RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found")
            } else {
                RpcError::new(rpc::SERVER_ERROR, "Server not initialized")
            };
            return Inbound::Reply(rpc::failure(id, &error));
        }
        let meta = &params["_meta"];
        if [
            crate::modern::VERSION_KEY,
            crate::modern::CAPABILITIES_KEY,
            crate::modern::CLIENT_KEY,
        ]
        .iter()
        .any(|key| meta.get(*key).is_some())
        {
            return self.metadata_request(id, method, params, grant);
        }
        if !self.options.legacy_protocols {
            return Inbound::Reply(rpc::failure(
                id,
                &crate::modern::invalid("Protocol metadata is required"),
            ));
        }
        let reply = |error: RpcError| Inbound::Reply(rpc::failure(id.clone(), &error));
        match method {
            "ping" if rpc::only(&params, &["_meta"]) => Inbound::Reply(rpc::success(id, json!({}))),
            "ping" => reply(RpcError::new(
                rpc::INVALID_PARAMS,
                "Invalid ping parameters",
            )),
            "initialize" => match self.phase {
                Phase::New => match client(&params, self.options.apps.is_some()) {
                    Ok(client) => {
                        self.phase = Phase::Initializing {
                            id: id.clone(),
                            client: client.clone(),
                        };
                        Inbound::Initialize { id, client }
                    }
                    Err(error) => reply(error),
                },
                _ => reply(RpcError::new(
                    rpc::INVALID_REQUEST,
                    "Server already initialized",
                )),
            },
            _ if !self.ready() => reply(RpcError::new(rpc::SERVER_ERROR, "Server not initialized")),
            _ if method.starts_with("subscriptions/")
                || method.starts_with("skills/")
                || method.starts_with("tasks/")
                || ["resources/directory/read", "server/discover"].contains(&method) =>
            {
                reply(RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found"))
            }
            "tools/list" => {
                let Some(client) = &self.client else {
                    return reply(RpcError::new(rpc::SERVER_ERROR, "Server not initialized"));
                };
                match self
                    .catalog
                    .view(&client.protocol_version, self.legacy_apps(), grant)
                    .and_then(|view| view.list_page(&params))
                {
                    Ok(result) => Inbound::Reply(rpc::success(id, result)),
                    Err(error) => reply(error),
                }
            }
            "tools/call" => self.tool_call(id, &params, false, self.legacy_apps(), grant),
            _ if method.starts_with("completion/") => self.completion_request(id, method, &params),
            _ if method.starts_with("prompts/") => self.prompt_request(id, method, &params),
            "resources/list" | "resources/templates/list" | "resources/read" => {
                self.resource_request(id, method, params)
            }
            _ if self
                .options
                .extension_methods
                .iter()
                .any(|name| name == method) =>
            {
                self.outstanding.insert(id.to_string());
                Inbound::Method {
                    id,
                    method: method.to_owned(),
                    params,
                }
            }
            _ => reply(RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found")),
        }
    }

    fn tool_call(
        &mut self,
        id: Value,
        params: &Value,
        modern: bool,
        apps: bool,
        grant: Option<&crate::http::Grant>,
    ) -> Inbound {
        let call = match ToolCall::from_params(params) {
            Ok(call) => call,
            Err(error) => return Inbound::Reply(rpc::failure(id, &error)),
        };
        let version = if modern {
            crate::modern::PROTOCOL_VERSION
        } else {
            self.client
                .as_ref()
                .map_or("", |client| client.protocol_version.as_str())
        };
        let visible = self
            .catalog
            .view(version, apps, grant)
            .is_ok_and(|view| view.get(&call.name).is_some());
        if !visible {
            return Inbound::Reply(rpc::failure(
                id,
                &RpcError::new(rpc::INVALID_PARAMS, "Unknown tool"),
            ));
        }
        let validation = self.catalog.validate_arguments(&call.name, &call.arguments);
        self.outstanding.insert(id.to_string());
        match validation {
            Ok(()) => Inbound::Tool { id, call },
            Err(error) => Inbound::InvalidArguments { id, call, error },
        }
    }

    fn resource_request(&mut self, id: Value, method: &str, params: Value) -> Inbound {
        let Some(catalog) = &self.options.resources else {
            return Inbound::Reply(rpc::failure(
                id,
                &RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found"),
            ));
        };
        if method != "resources/read" {
            return Inbound::Reply(
                match catalog.listing(&params, method == "resources/templates/list") {
                    Ok(result) => rpc::success(id, result),
                    Err(error) => rpc::failure(id, &error),
                },
            );
        }
        if let Err(error) = crate::resource::read_params(&params) {
            return Inbound::Reply(rpc::failure(id, &error));
        }
        let uri = params["uri"].as_str().unwrap_or_default();
        if let Some(apps) = &self.options.apps
            && crate::apps::is_ui(uri)
        {
            return match apps.read(uri) {
                Some(read) => {
                    self.outstanding.insert(id.to_string());
                    Inbound::BundledResource {
                        id,
                        read,
                        progress_token: params["_meta"].get("progressToken").cloned(),
                    }
                }
                None => Inbound::Reply(rpc::failure(id, &crate::resource::not_found(uri))),
            };
        }
        match self
            .options
            .skills
            .as_ref()
            .and_then(|skills| skills.route(uri))
        {
            Some(crate::skill::Route::Bundled(read)) => {
                self.outstanding.insert(id.to_string());
                return Inbound::BundledResource {
                    id,
                    read,
                    progress_token: params["_meta"].get("progressToken").cloned(),
                };
            }
            Some(crate::skill::Route::Missing) => {
                return Inbound::Reply(rpc::failure(id, &crate::resource::not_found(uri)));
            }
            Some(crate::skill::Route::Consumer) | None => {}
        }
        self.outstanding.insert(id.to_string());
        Inbound::Method {
            id,
            method: method.to_owned(),
            params,
        }
    }

    fn directory_request(&mut self, id: Value, method: &str, params: Value) -> Inbound {
        let Some(skills) = self
            .options
            .skills
            .as_ref()
            .filter(|skills| skills.directory_reads())
        else {
            return Inbound::Reply(rpc::failure(
                id,
                &RpcError::new(rpc::METHOD_NOT_FOUND, "Directory reads disabled"),
            ));
        };
        match skills.directory(&params) {
            Ok(crate::skill::DirectoryRoute::Page(page)) => Inbound::Reply(rpc::success(id, page)),
            Ok(crate::skill::DirectoryRoute::Consumer) => {
                self.outstanding.insert(id.to_string());
                Inbound::Method {
                    id,
                    method: method.to_owned(),
                    params,
                }
            }
            Err(error) => Inbound::Reply(rpc::failure(id, &error)),
        }
    }

    fn skills_query(&self, id: Value, method: &str, params: &Value) -> Value {
        let result = match &self.options.skills {
            _ if !["skills/list", "skills/get"].contains(&method) => {
                Err(RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found"))
            }
            None => Err(RpcError::new(rpc::METHOD_NOT_FOUND, "Skills disabled")),
            Some(skills) => skills.query(method, params),
        };
        match result {
            Ok(result) => rpc::success(id, result),
            Err(error) => rpc::failure(id, &error),
        }
    }

    /// The catalog that checks dynamic skill replies, when Skills are enabled.
    pub(crate) fn skills(&self) -> Option<&Arc<crate::SkillCatalog>> {
        self.options.skills.as_ref()
    }

    fn cache_override(
        &self,
        method: &str,
        uri: &str,
        options: &crate::ModernOptions,
    ) -> Option<crate::CachePolicy> {
        // Bundled skill content uses the Skills policy; generated content is a
        // consumer read, as for any handler-served resource.
        let skills = self.options.skills.as_ref();
        let generated = skills.is_some_and(|skills| skills.dynamic_namespace(uri));
        match method {
            "tools/list" if self.catalog.restricted() => Some(crate::CachePolicy::default()),
            "resources/read" if self.options.apps.is_some() && crate::apps::is_ui(uri) => {
                Some(self.options.apps_cache)
            }
            "resources/list" if skills.is_some() => {
                Some(options.resources_cache.merged(options.skills_cache))
            }
            "resources/read" if skills.is_some_and(|skills| skills.owns(uri)) && !generated => {
                Some(options.skills_cache)
            }
            "resources/directory/read" if generated => Some(options.reads_cache),
            _ => None,
        }
    }

    fn metadata_request(
        &mut self,
        id: Value,
        method: &str,
        params: Value,
        grant: Option<&crate::http::Grant>,
    ) -> Inbound {
        let failure = |error: RpcError| Inbound::Reply(rpc::failure(id.clone(), &error));
        let Some(version) = params["_meta"][crate::modern::VERSION_KEY]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= MAX_VERSION_BYTES && !v.contains('\0'))
        else {
            return failure(crate::modern::invalid(
                "Missing or invalid protocol version",
            ));
        };
        if self.options.legacy_protocols && SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
            if self
                .client
                .as_ref()
                .is_none_or(|client| client.protocol_version != version)
            {
                return failure(crate::modern::invalid(
                    "Protocol version does not match legacy handshake",
                ));
            }
            let mut legacy = params;
            if let Some(meta) = legacy["_meta"].as_object_mut() {
                for key in [
                    crate::modern::VERSION_KEY,
                    crate::modern::CAPABILITIES_KEY,
                    crate::modern::CLIENT_KEY,
                ] {
                    meta.remove(key);
                }
            }
            return self.request(id, method, legacy, grant);
        }
        let Some(options) = self
            .options
            .modern
            .as_ref()
            .filter(|_| version == crate::modern::PROTOCOL_VERSION)
        else {
            return failure(
                RpcError::new(-32022, "Unsupported protocol version")
                    .with_data(json!({"requested":version,"supported":self.supported_versions()})),
            );
        };
        let uri = params["uri"].as_str().unwrap_or_default();
        let context = match crate::RequestContext::parse_prepared(
            &params,
            options,
            method,
            self.options.tasks.as_ref(),
            (method == "tools/call")
                .then(|| {
                    params["name"]
                        .as_str()
                        .and_then(|name| self.catalog.result_schema(name))
                })
                .flatten(),
            self.identity.clone(),
            self.cache_override(method, uri, options),
        ) {
            Ok(context) => context,
            Err(error) => return failure(error),
        };
        if self.options.apps.is_some()
            && let Err(error) = context.validate_apps()
        {
            return failure(error);
        }
        let event = if method.starts_with("subscriptions/") {
            self.listen(id.clone(), method, &params)
        } else {
            self.modern_request(id.clone(), method, params, &context, grant)
        };
        match event {
            Inbound::Reply(mut reply) => {
                if reply.get("result").is_some() {
                    reply["result"] = context.complete_value(reply["result"].take());
                }
                Inbound::Reply(reply)
            }
            event => {
                if self.outstanding.contains(&id.to_string()) {
                    self.contexts.insert(id.to_string(), context);
                }
                event
            }
        }
    }

    fn modern_request(
        &mut self,
        id: Value,
        method: &str,
        mut params: Value,
        context: &Arc<crate::RequestContext>,
        grant: Option<&crate::http::Grant>,
    ) -> Inbound {
        let failure = |error: RpcError| Inbound::Reply(rpc::failure(id.clone(), &error));
        // New modern routes/prefixes also belong in reserved_extension_name and
        // the independent RESERVED_EXTENSION_NAMES cases in session/tests.rs.
        if method.starts_with("tasks/") {
            return self.task_request(id, method, &params, context);
        }
        if method == "server/discover" {
            if !rpc::only(&params, &["_meta"]) {
                return failure(crate::modern::invalid("Invalid discovery parameters"));
            }
            return Inbound::Reply(rpc::success(id, self.discovery()));
        }
        if method == "resources/directory/read" {
            return self.directory_request(id, method, params);
        }
        if method.starts_with("skills/") {
            return Inbound::Reply(self.skills_query(id, method, &params));
        }
        if method.starts_with("completion/") {
            return self.completion_request(id, method, &params);
        }
        if crate::modern::unavailable_method(method) {
            return failure(RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found"));
        }
        if method.starts_with("prompts/") {
            return self.modern_prompt_request(id, method, params);
        }
        if method == "tools/call" || method == "resources/read" {
            if !rpc::only(
                &params,
                &[
                    "name",
                    "arguments",
                    "uri",
                    "_meta",
                    "inputResponses",
                    "requestState",
                ],
            ) {
                return failure(crate::modern::invalid("Invalid operation parameters"));
            }
            // Bundled files never ask for input; dynamic skill files are consumer reads.
            if method == "resources/read"
                && ((self.options.apps.is_some()
                    && crate::apps::is_ui(params["uri"].as_str().unwrap_or_default()))
                    || self.options.skills.as_ref().is_some_and(|skills| {
                        let uri = params["uri"].as_str().unwrap_or_default();
                        skills.owns(uri) && !skills.dynamic_namespace(uri)
                    }))
                && (context.request_state.is_some() || context.input_responses.is_some())
            {
                return failure(crate::modern::invalid(
                    "Bundled reads do not accept retry inputs",
                ));
            }
            if let Some(object) = params.as_object_mut() {
                object.remove("inputResponses");
                object.remove("requestState");
            }
        }
        match method {
            "tools/list" => match self
                .catalog
                .view(
                    crate::modern::PROTOCOL_VERSION,
                    context.supports_apps(),
                    grant,
                )
                .and_then(|view| view.list_page(&params))
            {
                Ok(result) => Inbound::Reply(rpc::success(id, result)),
                Err(error) => failure(error),
            },
            "tools/call" => self.tool_call(id, &params, true, context.supports_apps(), grant),
            "resources/list" | "resources/templates/list" | "resources/read" => {
                let event = self.resource_request(id, method, params);
                match event {
                    Inbound::Reply(mut reply)
                        if reply["error"]["code"] == rpc::RESOURCE_NOT_FOUND =>
                    {
                        reply["error"]["code"] = json!(rpc::INVALID_PARAMS);
                        Inbound::Reply(reply)
                    }
                    event => event,
                }
            }
            _ if self
                .options
                .extension_methods
                .iter()
                .any(|name| name == method) =>
            {
                self.outstanding.insert(id.to_string());
                Inbound::Method {
                    id,
                    method: method.into(),
                    params,
                }
            }
            _ => failure(RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found")),
        }
    }
}

impl Session {
    fn task_request(
        &mut self,
        id: Value,
        method: &str,
        params: &Value,
        context: &crate::RequestContext,
    ) -> Inbound {
        let failure = |error: RpcError| Inbound::Reply(rpc::failure(id.clone(), &error));
        if !crate::task::method(method) || self.options.tasks.is_none() {
            return failure(RpcError::new(rpc::METHOD_NOT_FOUND, "Method not found"));
        }
        if let Err(error) = context.require_tasks() {
            return failure(error);
        }
        match crate::task::TaskRequest::parse(method, params) {
            Ok(request) => {
                self.outstanding.insert(id.to_string());
                Inbound::Task { id, request }
            }
            Err(error) => failure(error),
        }
    }

    fn discovery(&self) -> Value {
        let versions = self.supported_versions();
        let mut result = json!({"supportedVersions":versions,"capabilities":{"tools":{}}});
        if self.options.completions {
            result["capabilities"]["completions"] = json!({});
        }
        if self.options.prompts.is_some() {
            result["capabilities"]["prompts"] = json!({});
        }
        if self.options.resources.is_some() {
            result["capabilities"]["resources"] = json!({});
        }
        if let Some(policy) = &self.options.subscriptions {
            result["capabilities"]["tools"]["listChanged"] = json!(true);
            if self.options.prompts.is_some() {
                result["capabilities"]["prompts"]["listChanged"] = json!(true);
            }
            if self.options.resources.is_some() {
                result["capabilities"]["resources"] =
                    json!({"listChanged":true,"subscribe":!policy.resource_uris.is_empty()});
            }
        }
        let mut extensions = self.options.extensions.clone();
        if self.options.apps.is_some() {
            extensions.insert(crate::apps::EXTENSION.into(), json!({}));
        }
        if let Some(skills) = &self.options.skills {
            extensions.insert(
                crate::skill::EXTENSION.into(),
                if skills.directory_reads() {
                    json!({"directoryRead":true})
                } else {
                    json!({})
                },
            );
        }
        if self.options.tasks.is_some() {
            extensions.insert(crate::task::EXTENSION.into(), json!({}));
        }
        if !extensions.is_empty() {
            result["capabilities"]["extensions"] = Value::Object(extensions);
        }
        if let Some(instructions) = self
            .options
            .modern
            .as_ref()
            .and_then(|options| options.server.instructions.as_ref())
        {
            result["instructions"] = json!(instructions);
        }
        result
    }
}

/// Protocol routes cannot be supplied by product extension registration.
/// Keep in sync with request/notification routing and the independent
/// `RESERVED_EXTENSION_NAMES` cases in session/tests.rs.
fn reserved_extension_name(method: &str) -> bool {
    [
        "skills/",
        "tasks/",
        "subscriptions/",
        "prompts/",
        "completion/",
        "ui/",
    ]
    .iter()
    .any(|prefix| method.starts_with(prefix))
        || crate::modern::removed_notification(method)
        || [
            "initialize",
            "ping",
            "server/discover",
            "tools/list",
            "tools/call",
            "resources/list",
            "resources/templates/list",
            "resources/read",
            "resources/directory/read",
            "resources/subscribe",
            "resources/unsubscribe",
            "logging/setLevel",
            "roots/list",
            "sampling/createMessage",
            "elicitation/create",
            "notifications/cancelled",
            "notifications/progress",
            "notifications/message",
            "notifications/tools/list_changed",
            "notifications/prompts/list_changed",
            "notifications/resources/list_changed",
            "notifications/resources/updated",
            "notifications/subscriptions/acknowledged",
            "notifications/tasks",
            crate::task::EXTENSION,
        ]
        .contains(&method)
}

pub(crate) fn configure(options: &mut SessionOptions) -> Result<(), ConfigurationError> {
    if !options.legacy_protocols && options.modern.is_none() {
        return Err(ConfigurationError(
            "disabling legacy protocols requires modern protocol support".into(),
        ));
    }
    if let Some(policy) = &options.subscriptions {
        if options.modern.is_none() {
            return Err(ConfigurationError(
                "subscriptions require modern protocol support".into(),
            ));
        }
        policy.validate()?;
        if !policy.resource_uris.is_empty() && options.resources.is_none() {
            return Err(ConfigurationError(
                "resource subscriptions require a resource catalog".into(),
            ));
        }
    }
    if let Some(tasks) = &options.tasks {
        if options.modern.is_none() {
            return Err(ConfigurationError(
                "Tasks require modern protocol support".into(),
            ));
        }
        tasks
            .validate()
            .map_err(|error| ConfigurationError(error.to_string()))?;
    }
    if let Some(method) = options
        .extension_methods
        .iter()
        .find(|method| method.starts_with("notifications/") || reserved_extension_name(method))
        .or_else(|| {
            options
                .extension_notifications
                .iter()
                .find(|method| reserved_extension_name(method))
        })
    {
        return Err(ConfigurationError(format!(
            "extension registration uses reserved protocol name {method:?}"
        )));
    }
    if !options.extensions.is_empty() {
        if options.modern.is_none() {
            return Err(ConfigurationError(
                "extensions require modern protocol support".into(),
            ));
        }
        let invalid = options.extensions.iter().any(|(identifier, settings)| {
            !crate::metadata::extension_identifier(identifier)
                || identifier == crate::skill::EXTENSION
                || identifier == crate::task::EXTENSION
                || identifier == crate::apps::EXTENSION
                || !settings.is_object()
        });
        let declarations = Value::Object(options.extensions.clone());
        if invalid
            || crate::modern::bounded(&declarations, crate::metadata::MAX_METADATA_BYTES, 16)
                .is_err()
        {
            return Err(ConfigurationError(
                "extensions need valid identifiers other than Skills, Tasks and Apps, with bounded settings objects".into(),
            ));
        }
    }
    if let Some(modern) = &options.modern
        && modern.server.validate().is_err()
    {
        return Err(ConfigurationError(
            "modern server metadata is invalid or exceeds its budget".into(),
        ));
    }
    crate::apps::configure(options)?;
    if let Some(skills) = &options.skills {
        if options.modern.is_none() {
            return Err(ConfigurationError(
                "skills require modern protocol support".into(),
            ));
        }
        options.resources = Some(Arc::new(
            skills
                .compose(options.resources.as_deref())
                .map_err(|error| ConfigurationError(error.to_string()))?,
        ));
    }
    Ok(())
}

fn client(params: &Value, apps: bool) -> Result<Client, RpcError> {
    let invalid = || RpcError::new(rpc::INVALID_PARAMS, "Invalid initialization parameters");
    if !rpc::only(
        params,
        &["protocolVersion", "capabilities", "clientInfo", "_meta"],
    ) {
        return Err(invalid());
    }
    let requested = params["protocolVersion"]
        .as_str()
        .filter(|version| {
            !version.is_empty() && version.len() <= MAX_VERSION_BYTES && !version.contains('\0')
        })
        .ok_or_else(invalid)?;
    let capabilities = &params["capabilities"];
    let info = &params["clientInfo"];
    crate::metadata::implementation(info).map_err(|_| invalid())?;
    let (Some(name), Some(version)) = (info["name"].as_str(), info["version"].as_str()) else {
        return Err(invalid());
    };
    if !capabilities.is_object() || !info.is_object() {
        return Err(invalid());
    }
    if name.len() > MAX_CLIENT_FIELD_BYTES || version.len() > MAX_CLIENT_FIELD_BYTES {
        return Err(RpcError::new(
            rpc::INVALID_PARAMS,
            "Client metadata exceeds limit",
        ));
    }
    let protocol_version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
        requested
    } else {
        LATEST_PROTOCOL_VERSION
    };
    if apps && protocol_version == LATEST_PROTOCOL_VERSION {
        crate::apps::client_support(capabilities)?;
    }
    let form_elicitation = capabilities["elicitation"]
        .as_object()
        .is_some_and(|elicitation| {
            elicitation.is_empty() || elicitation.get("form").is_some_and(Value::is_object)
        });
    Ok(Client {
        info: info.clone(),
        name: name.to_owned(),
        version: version.to_owned(),
        protocol_version: protocol_version.to_owned(),
        capabilities: capabilities.clone(),
        form_elicitation,
    })
}
