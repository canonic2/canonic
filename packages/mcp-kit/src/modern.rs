//! Opt-in per-request protocol context, cache policy and revision-aware serialization.

use crate::{
    Decision, ServerInfo,
    control::Interrupted,
    json::{self, EncodeError},
    rpc::{self, RpcError},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;
mod envelope;
mod errors;
#[cfg(test)]
mod tests;

/// The request-metadata revision; legacy fallback constants retain their meaning.
pub const PROTOCOL_VERSION: &str = "2026-07-28";
/// Reserved protocol metadata key.
pub const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
/// Reserved per-request client capabilities key.
pub const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
/// Reserved optional client identity key.
pub const CLIENT_KEY: &str = "io.modelcontextprotocol/clientInfo";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";
const MAX_STATE_BYTES: usize = 65_536;

mod sealed {
    pub trait Payload {}
    impl Payload for serde_json::Value {}
    impl Payload for crate::ToolResult {}
    impl Payload for crate::ReadResourceResult {}
    impl Payload for crate::ReadDirectoryResult {}
    impl Payload for crate::GetPromptResult {}
    impl Payload for crate::CompleteResult {}
}

/// Supported domain payloads for modern complete-result encoding.
/// Custom method payloads use a JSON object without protocol-owned fields.
pub trait CompletePayload: Serialize + sealed::Payload {
    /// Serializes domain fields directly, excluding top-level metadata.
    #[doc(hidden)]
    fn write_fields<M: serde::ser::SerializeMap>(&self, map: &mut M) -> Result<(), M::Error>;
    /// Custom metadata merged with the protocol envelope without duplicate keys.
    #[doc(hidden)]
    fn metadata_map(&self) -> Option<&serde_json::Map<String, Value>> {
        None
    }
    /// Whether this payload is a domain object without reserved envelope fields.
    fn valid_payload(&self) -> bool;
    /// Typed tool data, used when an admitted call carries an output contract.
    #[doc(hidden)]
    fn tool_result(&self) -> Option<&crate::ToolResult> {
        None
    }
    /// Typed resource data for the resource-read result boundary.
    #[doc(hidden)]
    fn resource_result(&self) -> Option<&crate::ReadResourceResult> {
        None
    }
    /// Typed prompt messages for the prompt retrieval boundary.
    #[doc(hidden)]
    fn prompt_result(&self) -> Option<&crate::GetPromptResult> {
        None
    }
    /// Typed suggestions for the completion response boundary.
    #[doc(hidden)]
    fn completion_result(&self) -> Option<&crate::CompleteResult> {
        None
    }
}

impl CompletePayload for crate::CompleteResult {
    fn write_fields<M: serde::ser::SerializeMap>(&self, map: &mut M) -> Result<(), M::Error> {
        map.serialize_entry("completion", &self.completion)
    }
    fn metadata_map(&self) -> Option<&serde_json::Map<String, Value>> {
        self.meta.as_ref().map(crate::Metadata::as_map)
    }
    fn valid_payload(&self) -> bool {
        true
    }
    fn completion_result(&self) -> Option<&crate::CompleteResult> {
        Some(self)
    }
}

impl CompletePayload for crate::GetPromptResult {
    fn write_fields<M: serde::ser::SerializeMap>(&self, map: &mut M) -> Result<(), M::Error> {
        if let Some(description) = &self.description {
            map.serialize_entry("description", description)?;
        }
        map.serialize_entry("messages", &self.messages)
    }
    fn metadata_map(&self) -> Option<&serde_json::Map<String, Value>> {
        self.meta.as_ref().map(crate::Metadata::as_map)
    }
    fn valid_payload(&self) -> bool {
        true
    }
    fn prompt_result(&self) -> Option<&crate::GetPromptResult> {
        Some(self)
    }
}

impl CompletePayload for Value {
    fn write_fields<M: serde::ser::SerializeMap>(&self, map: &mut M) -> Result<(), M::Error> {
        if let Some(fields) = self.as_object() {
            for (key, value) in fields {
                if key != "_meta" {
                    map.serialize_entry(key, value)?;
                }
            }
        }
        Ok(())
    }
    fn metadata_map(&self) -> Option<&serde_json::Map<String, Value>> {
        self.get("_meta").and_then(Value::as_object)
    }
    fn valid_payload(&self) -> bool {
        self.is_object()
            && self.get("_meta").is_none_or(|meta| {
                crate::Metadata::validate(meta, crate::metadata::MAX_METADATA_BYTES, 16).is_ok()
            })
            && ["resultType", "ttlMs", "cacheScope"]
                .iter()
                .all(|key| self.get(*key).is_none())
    }
}
impl CompletePayload for crate::ToolResult {
    fn write_fields<M: serde::ser::SerializeMap>(&self, map: &mut M) -> Result<(), M::Error> {
        map.serialize_entry("content", &self.content)?;
        if let Some(value) = &self.structured_content {
            map.serialize_entry("structuredContent", value)?;
        }
        map.serialize_entry("isError", &self.is_error)
    }
    fn metadata_map(&self) -> Option<&serde_json::Map<String, Value>> {
        self.meta.as_ref().map(crate::Metadata::as_map)
    }
    fn valid_payload(&self) -> bool {
        true
    }
    fn tool_result(&self) -> Option<&crate::ToolResult> {
        Some(self)
    }
}
impl CompletePayload for crate::ReadResourceResult {
    fn write_fields<M: serde::ser::SerializeMap>(&self, map: &mut M) -> Result<(), M::Error> {
        map.serialize_entry("contents", &self.contents)
    }
    fn metadata_map(&self) -> Option<&serde_json::Map<String, Value>> {
        self.meta.as_ref().map(crate::Metadata::as_map)
    }
    fn valid_payload(&self) -> bool {
        true
    }
    fn resource_result(&self) -> Option<&crate::ReadResourceResult> {
        Some(self)
    }
}
impl CompletePayload for crate::ReadDirectoryResult {
    fn write_fields<M: serde::ser::SerializeMap>(&self, map: &mut M) -> Result<(), M::Error> {
        map.serialize_entry("resources", &self.resources)?;
        if let Some(cursor) = &self.next_cursor {
            map.serialize_entry("nextCursor", cursor)?;
        }
        Ok(())
    }
    fn valid_payload(&self) -> bool {
        true
    }
}

/// Which authorization contexts may share a cached result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheScope {
    /// Content may be shared publicly; the consumer must explicitly select this.
    Public,
    /// Content belongs to its authorization context.
    Private,
}

/// Validated cache hints. Defaults to immediately stale and private.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CachePolicy {
    ttl_ms: u64,
    cache_scope: CacheScope,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            ttl_ms: 0,
            cache_scope: CacheScope::Private,
        }
    }
}

impl CachePolicy {
    /// Creates policy with an interoperable nonnegative JSON integer TTL.
    ///
    /// # Errors
    /// Returns an invalid-parameters error for TTLs above the JSON safe integer bound.
    pub fn new(ttl_ms: u64, cache_scope: CacheScope) -> Result<Self, RpcError> {
        if ttl_ms > (1_u64 << 53) - 1 {
            return Err(invalid("Cache TTL exceeds safe integer range"));
        }
        Ok(Self {
            ttl_ms,
            cache_scope,
        })
    }
    pub(crate) fn merged(self, other: Self) -> Self {
        Self {
            ttl_ms: self.ttl_ms.min(other.ttl_ms),
            cache_scope: if self.cache_scope == CacheScope::Private
                || other.cache_scope == CacheScope::Private
            {
                CacheScope::Private
            } else {
                CacheScope::Public
            },
        }
    }
}

/// Explicit modern opt-in with server identity independent of legacy initialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModernOptions {
    /// Server identity and optional instructions.
    pub server: ServerInfo,
    /// Discovery cache hints.
    pub discovery_cache: CachePolicy,
    /// Tool catalog cache hints.
    pub tools_cache: CachePolicy,
    /// Prompt catalog freshness; retrieval results do not carry catalog cache hints.
    pub prompts_cache: CachePolicy,
    /// Ordinary resource/template catalog cache hints.
    pub resources_cache: CachePolicy,
    /// Skill entries, bundled skill file reads and static skill directory listings.
    pub skills_cache: CachePolicy,
    /// Default consumer-resolved resource read hints, including dynamic skill
    /// files and listings.
    pub reads_cache: CachePolicy,
}

impl ModernOptions {
    /// Enables the modern path with conservative cache defaults.
    #[must_use]
    pub fn new(server: ServerInfo) -> Self {
        Self {
            server,
            discovery_cache: CachePolicy::default(),
            tools_cache: CachePolicy::default(),
            prompts_cache: CachePolicy::default(),
            resources_cache: CachePolicy::default(),
            skills_cache: CachePolicy::default(),
            reads_cache: CachePolicy::default(),
        }
    }
}

/// Immutable context captured for one admitted modern request.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestContext {
    apps: Result<bool, RpcError>,
    metadata: crate::Metadata,
    trace: crate::TraceContext,
    /// The admitted operation, used to validate interim-result eligibility.
    pub method: String,
    /// This request's protocol revision.
    pub protocol_version: String,
    /// This request's capabilities; never an earlier client's declaration.
    pub capabilities: Value,
    /// Optional self-reported identity; grants no authority.
    pub client_info: Option<Value>,
    /// Opaque echoed continuation state. The consumer must authenticate it.
    pub request_state: Option<String>,
    /// Structurally validated input responses, if supplied.
    pub input_responses: Option<Value>,
    server: Arc<Value>,
    cache: Option<CachePolicy>,
    tasks: Option<crate::task::TaskOptions>,
    task_id: Option<String>,
    #[cfg(feature = "task-runtime")]
    pub(crate) producer: Option<String>,
    result_schema: Option<crate::ResultSchema>,
}

impl RequestContext {
    #[cfg(all(feature = "worker-process", any(unix, windows)))]
    pub(crate) fn worker_cache(&self) -> Option<CachePolicy> {
        self.cache
    }

    #[cfg(test)]
    pub(crate) fn parse(
        params: &Value,
        options: &ModernOptions,
        method: &str,
        tasks: Option<&crate::task::TaskOptions>,
        result_schema: Option<crate::ResultSchema>,
    ) -> Result<Arc<Self>, RpcError> {
        Self::parse_prepared(
            params,
            options,
            method,
            tasks,
            result_schema,
            Arc::new(options.server.identity()),
            None,
        )
    }

    pub(crate) fn parse_prepared(
        params: &Value,
        options: &ModernOptions,
        method: &str,
        tasks: Option<&crate::task::TaskOptions>,
        result_schema: Option<crate::ResultSchema>,
        server: Arc<Value>,
        cache_override: Option<CachePolicy>,
    ) -> Result<Arc<Self>, RpcError> {
        let meta = &params["_meta"];
        let capabilities = capabilities(&meta[CAPABILITIES_KEY])?;
        // An extension stays opaque when its server capability is disabled.
        // Capture the check once; the session enforces it only with Apps enabled.
        let apps = crate::apps::client_support(&meta[CAPABILITIES_KEY]);
        let metadata =
            crate::Metadata::request(meta).map_err(|error| invalid(&error.to_string()))?;
        let trace = crate::TraceContext::from_metadata(metadata.clone());
        let client_info = meta.get(CLIENT_KEY).cloned();
        if let Some(info) = &client_info
            && crate::metadata::implementation(info).is_err()
        {
            return Err(invalid("Invalid client identity"));
        }
        let request_state = params
            .get("requestState")
            .map(|state| {
                state
                    .as_str()
                    .filter(|s| s.len() <= MAX_STATE_BYTES)
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("Invalid requestState"))
            })
            .transpose()?;
        let input_responses = (method != "tasks/update")
            .then(|| params.get("inputResponses").cloned())
            .flatten();
        if let Some(responses) = &input_responses {
            validate_responses(responses)?;
        }
        let cache = match method {
            "server/discover" => Some(options.discovery_cache),
            "tools/list" => Some(options.tools_cache),
            "prompts/list" => Some(options.prompts_cache),
            "resources/list" | "resources/templates/list" => Some(options.resources_cache),
            "skills/list" | "skills/get" | "resources/directory/read" => Some(options.skills_cache),
            "resources/read" => Some(options.reads_cache),
            _ => None,
        };
        Ok(Arc::new(Self {
            apps,
            metadata,
            trace,
            method: method.into(),
            protocol_version: PROTOCOL_VERSION.into(),
            capabilities: Value::Object(capabilities.clone()),
            client_info,
            request_state,
            input_responses,
            server,
            cache: cache.map(|cache| cache_override.unwrap_or(cache)),
            tasks: tasks.cloned(),
            #[cfg(feature = "task-runtime")]
            producer: (method == "tools/call")
                .then(|| params["name"].as_str().map(str::to_owned))
                .flatten(),
            result_schema,
            task_id: crate::task::method(method)
                .then(|| params["taskId"].as_str().map(str::to_owned))
                .flatten(),
        }))
    }

    /// Returns the echoed confirmation decision after checking this request's capability.
    /// This does not validate state integrity or grant authority.
    ///
    /// # Errors
    /// Returns missing-capability or invalid-input errors; consumers validate their state first.
    pub fn confirmation_decision(&self) -> Result<Option<Decision>, RpcError> {
        let Some(responses) = &self.input_responses else {
            return Ok(None);
        };
        if responses.as_object().is_some_and(serde_json::Map::is_empty) {
            return Ok(None);
        }
        self.require_form()?;
        if responses
            .as_object()
            .is_none_or(|map| map.len() != 1 || !map.contains_key("confirmation"))
        {
            return Err(invalid("Unexpected confirmation response"));
        }
        confirmation_answer(&responses["confirmation"]).map(Some)
    }

    /// Captured tool output contract, suitable for validation before task persistence.
    #[must_use]
    pub fn result_schema(&self) -> Option<&crate::ResultSchema> {
        self.result_schema.as_ref()
    }

    /// Whether this request's client declared Apps HTML support; grants no authority.
    #[must_use]
    pub fn supports_apps(&self) -> bool {
        self.apps.as_ref().is_ok_and(|supported| *supported)
    }

    pub(crate) fn validate_apps(&self) -> Result<(), RpcError> {
        self.apps.as_ref().map(|_| ()).map_err(Clone::clone)
    }

    /// Creates a bounded yes/no interim result using this call's capabilities.
    /// The consumer supplies and later authenticates opaque workflow state.
    ///
    /// # Errors
    /// Returns a missing-capability error or a size error for excessive state/message.
    pub fn confirmation(
        &self,
        message: &str,
        state: &str,
    ) -> Result<InputRequiredResult, RpcError> {
        self.require_input_method()?;
        self.require_form()?;
        check_state(state)?;
        let value = json!({"resultType":"input_required","inputRequests":{"confirmation":{"method":"elicitation/create","params":{"mode":"form","message":message,"requestedSchema":{"type":"object","properties":{}}}}},"requestState":state});
        bounded(&value, 1024 * 1024, 32)?;
        Ok(InputRequiredResult {
            value,
            kind: InputKind::Confirmation,
        })
    }

    /// Asks the client to retry with opaque state, without requesting user input.
    /// Authenticate state that affects behavior and allow for an immediate retry.
    /// With configured approvals use a distinct state for each open call, for
    /// example one from [`crate::pending::state`].
    ///
    /// # Errors
    /// Refuses ineligible operations and state above 65,536 UTF-8 bytes.
    pub fn state_only(&self, state: &str) -> Result<InputRequiredResult, RpcError> {
        self.require_input_method()?;
        check_state(state)?;
        Ok(InputRequiredResult {
            value: json!({"resultType":"input_required","requestState":state}),
            kind: InputKind::StateOnly,
        })
    }

    /// Creates a rich interim round. The caller binds and authenticates the questions and state.
    ///
    /// # Errors
    /// Refuses ineligible operations, missing modes, excessive state or output budgets.
    pub fn elicitation(
        &self,
        requests: crate::elicitation::Requests,
        state: Option<&str>,
    ) -> Result<InputRequiredResult, RpcError> {
        self.require_input_method()?;
        requests.require_capabilities(&self.capabilities)?;
        let mut value = json!({"resultType":"input_required","inputRequests":requests.as_value()});
        if let Some(state) = state {
            check_state(state)?;
            value["requestState"] = json!(state);
        }
        bounded(&value, 1024 * 1024, 32)?;
        Ok(InputRequiredResult {
            value,
            kind: InputKind::Elicitation(requests),
        })
    }

    /// Validates retry input against consumer-authenticated, retained questions.
    /// This does not authenticate state, consume answers or grant authority.
    ///
    /// # Errors
    /// Refuses current capability or known-answer mismatches and aggregate bounds.
    pub fn elicitation_answers(
        &self,
        requests: &crate::elicitation::Requests,
    ) -> Result<std::collections::BTreeMap<String, crate::elicitation::Response>, RpcError> {
        requests.require_capabilities(&self.capabilities)?;
        requests.answers(self.input_responses.as_ref().unwrap_or(&json!({})))
    }

    fn require_input_method(&self) -> Result<(), RpcError> {
        if matches!(
            self.method.as_str(),
            "tools/call" | "resources/read" | "prompts/get"
        ) {
            Ok(())
        } else {
            Err(invalid("Operation cannot request input"))
        }
    }

    pub(crate) fn require_form(&self) -> Result<(), RpcError> {
        if self.capabilities["elicitation"]
            .as_object()
            .is_some_and(|map| map.is_empty() || map.get("form").is_some_and(Value::is_object))
        {
            return Ok(());
        }
        Err(RpcError::new(-32021, "Client lacks form elicitation")
            .with_data(json!({"requiredCapabilities":{"elicitation":{"form":{}}}})))
    }

    /// Complete immutable request metadata; extension values grant no authority.
    #[must_use]
    pub fn metadata(&self) -> &crate::Metadata {
        &self.metadata
    }
    /// Validated propagation context belonging only to this request.
    #[must_use]
    pub fn trace_context(&self) -> &crate::TraceContext {
        &self.trace
    }

    /// Whether this tool call may return a task. Check before reserving or launching work.
    #[must_use]
    pub fn task_eligible(&self) -> bool {
        self.method == "tools/call" && self.require_tasks().is_ok()
    }

    /// The explicitly configured consumer policy; absent when Tasks is disabled.
    #[must_use]
    pub fn task_options(&self) -> Option<&crate::task::TaskOptions> {
        self.tasks.as_ref()
    }

    pub(crate) fn task_request_matches(&self, request: &crate::task::TaskRequest) -> bool {
        self.method == request.method() && self.task_id.as_deref() == Some(request.id().as_str())
    }

    /// Checks this request's Tasks declaration and explicit server opt-in.
    ///
    /// # Errors
    /// Returns method-not-found when disabled, or a missing-capability error.
    pub fn require_tasks(&self) -> Result<(), RpcError> {
        if self.tasks.is_none() {
            return Err(RpcError::new(rpc::METHOD_NOT_FOUND, "Tasks disabled"));
        }
        if self.capabilities["extensions"][crate::task::EXTENSION]
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
        {
            return Ok(());
        }
        Err(RpcError::new(-32021, "Client lacks Tasks support")
            .with_data(json!({"requiredCapabilities":{"extensions":{crate::task::EXTENSION:{}}}})))
    }

    /// Encodes typed task outcomes for their exact eligible operation and record.
    /// Consumers must commit task state before returning creation/acknowledgement.
    ///
    /// # Errors
    /// Returns invalid for incompatible outcomes/capabilities, or the bounded encoder's error.
    pub fn encode_task(
        &self,
        id: &Value,
        result: &crate::task::TaskResult,
        limit: usize,
        check: &dyn Fn() -> Result<(), Interrupted>,
    ) -> Result<Vec<u8>, EncodeError> {
        self.validate_task_result(result)
            .map_err(|_| EncodeError::Invalid)?;
        self.encode_task_payload(id, result, limit, check)
    }

    pub(crate) fn encode_task_payload(
        &self,
        id: &Value,
        result: &crate::task::TaskResult,
        limit: usize,
        check: &dyn Fn() -> Result<(), Interrupted>,
    ) -> Result<Vec<u8>, EncodeError> {
        use crate::task::TaskResult;
        let mut value = match result {
            TaskResult::Created(snapshot) => {
                let mut value = snapshot.creation_value();
                value["resultType"] = json!("task");
                value
            }
            TaskResult::Snapshot(snapshot) => {
                let mut value = snapshot
                    .protocol_value()
                    .map_err(|_| EncodeError::Invalid)?;
                value["resultType"] = json!("complete");
                value
            }
            TaskResult::Updated | TaskResult::Cancelled => {
                json!({"resultType":"complete"})
            }
        };
        if value["status"] == "working"
            && self
                .task_options()
                .is_some_and(|options| options.execution_timeout.is_none())
        {
            value["ttlMs"] = Value::Null;
        }
        value["_meta"] = json!({SERVER_KEY:self.server.as_ref()});
        rpc::encode_success(id, &value, limit, check)
    }

    pub(crate) fn validate_task_result(
        &self,
        result: &crate::task::TaskResult,
    ) -> Result<(), RpcError> {
        use crate::task::TaskResult;
        self.require_tasks()?;
        let snapshot = match result {
            TaskResult::Created(snapshot) if self.method == "tools/call" => Some(snapshot),
            TaskResult::Snapshot(snapshot)
                if self.method == "tasks/get"
                    && self.task_id.as_deref() == Some(snapshot.metadata().id().as_str()) =>
            {
                Some(snapshot)
            }
            TaskResult::Updated if self.method == "tasks/update" => None,
            TaskResult::Cancelled if self.method == "tasks/cancel" => None,
            _ => {
                return Err(RpcError::new(
                    rpc::INTERNAL_ERROR,
                    "Task outcome does not match its request",
                ));
            }
        };
        if let Some(snapshot) = snapshot {
            snapshot.require_input_capabilities(self)?;
            if let Some(schema) = &self.result_schema {
                schema.validate_snapshot(snapshot).map_err(|_| {
                    RpcError::new(
                        rpc::INTERNAL_ERROR,
                        "Task result does not match its output schema",
                    )
                })?;
            }
        }
        Ok(())
    }

    /// Encodes a modern success with captured identity, result type and applicable cache hints.
    ///
    /// # Errors
    /// Returns the bounded/interruptible encoder's error without truncation.
    pub fn encode_success(
        &self,
        id: &Value,
        result: &(impl CompletePayload + ?Sized),
        limit: usize,
        check: &dyn Fn() -> Result<(), Interrupted>,
    ) -> Result<Vec<u8>, EncodeError> {
        self.encode_with_cache(id, result, None, limit, check)
    }

    pub(crate) fn encode_with_cache(
        &self,
        id: &Value,
        result: &(impl CompletePayload + ?Sized),
        cache: Option<CachePolicy>,
        limit: usize,
        check: &dyn Fn() -> Result<(), Interrupted>,
    ) -> Result<Vec<u8>, EncodeError> {
        if crate::task::method(&self.method) || !result.valid_payload() {
            return Err(EncodeError::Invalid);
        }
        if (self.method == "tools/call" && result.tool_result().is_none())
            || (self.method == "resources/read" && result.resource_result().is_none())
            || (self.method == "prompts/get" && result.prompt_result().is_none())
            || (self.method == "completion/complete" && result.completion_result().is_none())
        {
            return Err(EncodeError::Invalid);
        }
        if let Some(schema) = &self.result_schema {
            let result = result.tool_result().ok_or(EncodeError::Invalid)?;
            schema
                .validate_checked(result, true, check)
                .map_err(|error| {
                    if error.kind == crate::schema::ArgumentErrorKind::Interrupted {
                        EncodeError::Interrupted
                    } else if error.kind == crate::schema::ArgumentErrorKind::Limit {
                        EncodeError::ValidationLimit
                    } else {
                        EncodeError::Invalid
                    }
                })?;
        }
        envelope::encode(self, id, result, cache, limit, check)
    }

    /// Encodes an input-required reply with this request's server identity.
    /// This checks the operation and any required input capabilities. Workflow state
    /// integrity, authorization and revocation remain the consumer's responsibility.
    ///
    /// # Errors
    /// Returns [`EncodeError::Invalid`] if this operation or its capabilities
    /// cannot request input, and the bounded encoder's error on overflow or interruption.
    pub fn encode_interim(
        &self,
        id: &Value,
        result: &InputRequiredResult,
        limit: usize,
        check: &dyn Fn() -> Result<(), Interrupted>,
    ) -> Result<Vec<u8>, EncodeError> {
        let value = self.interim(result).map_err(|_| EncodeError::Invalid)?;
        rpc::encode_success(id, &value, limit, check)
    }

    pub(crate) fn complete_value(&self, mut result: Value) -> Value {
        result["resultType"] = json!("complete");
        if !result["_meta"].is_object() {
            result["_meta"] = json!({});
        }
        result["_meta"][SERVER_KEY] = self.server.as_ref().clone();
        if let Some(cache) = self.cache {
            result["ttlMs"] = json!(cache.ttl_ms);
            result["cacheScope"] = json!(cache.cache_scope);
        }
        result
    }

    pub(crate) fn interim(&self, result: &InputRequiredResult) -> Result<Value, RpcError> {
        self.require_input_method()?;
        match &result.kind {
            InputKind::Elicitation(requests) => {
                requests.require_capabilities(&self.capabilities)?;
            }
            InputKind::Confirmation => self.require_form()?,
            InputKind::StateOnly => {}
        }
        let mut value = result.value.clone();
        value["_meta"] = json!({SERVER_KEY:self.server.as_ref()});
        Ok(value)
    }
}

impl RequestContext {
    /// Encodes a modern error, enforcing stdio error allocations and required data.
    /// Invalid protocol codes/shapes become an internal error without their data.
    /// The exact legacy resource-not-found helper is mapped only on resource reads.
    ///
    /// # Errors
    /// Returns the bounded encoder's overflow, interruption or serialization error.
    pub fn encode_error(
        &self,
        id: &Value,
        error: &RpcError,
        limit: usize,
        check: &dyn Fn() -> Result<(), Interrupted>,
    ) -> Result<Vec<u8>, EncodeError> {
        check().map_err(|_| EncodeError::Interrupted)?;
        rpc::encode_failure(id, &errors::normalize(&self.method, error), limit, check)
    }
}

fn check_state(state: &str) -> Result<(), RpcError> {
    if state.len() > MAX_STATE_BYTES {
        return Err(invalid("Invalid requestState"));
    }
    Ok(())
}

pub(crate) fn unavailable_method(method: &str) -> bool {
    // New protocol names must also be refused by session::reserved_extension_name
    // and covered by RESERVED_EXTENSION_NAMES in session/tests.rs.
    method.starts_with("notifications/")
        || [
            "initialize",
            "ping",
            "logging/setLevel",
            "resources/subscribe",
            "resources/unsubscribe",
            "elicitation/create",
            "sampling/createMessage",
            "roots/list",
        ]
        .contains(&method)
}

pub(crate) fn removed_notification(method: &str) -> bool {
    [
        "notifications/initialized",
        "notifications/roots/list_changed",
        "notifications/elicitation/complete",
    ]
    .contains(&method)
}

/// A typed interim result. Consumer workflow state remains consumer-owned.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct InputRequiredResult {
    value: Value,
    #[serde(skip)]
    kind: InputKind,
}

#[derive(Debug, Clone, PartialEq)]
enum InputKind {
    Confirmation,
    Elicitation(crate::elicitation::Requests),
    StateOnly,
}

impl InputRequiredResult {
    /// The validated interim payload without server metadata.
    /// Use [`RequestContext::encode_interim`] for an independent runtime's reply.
    #[must_use]
    pub fn as_value(&self) -> &Value {
        &self.value
    }
}

fn validate_responses(value: &Value) -> Result<(), RpcError> {
    crate::elicitation::validate_responses(value)?;
    // Metadata has a protocol-wide shape, independently of pending-question semantics.
    if value.as_object().is_some_and(|map| {
        map.values()
            .any(|answer| answer.get("_meta").is_some_and(|meta| !meta.is_object()))
    }) {
        return Err(invalid("Invalid answer metadata"));
    }
    Ok(())
}

fn capabilities(value: &Value) -> Result<&serde_json::Map<String, Value>, RpcError> {
    let map = value
        .as_object()
        .ok_or_else(|| invalid("Missing or invalid client capabilities"))?;
    bounded(value, 65536, 32)?;
    for field in ["extensions", "experimental"] {
        if let Some(declarations) = map.get(field)
            && !declarations
                .as_object()
                .is_some_and(|map| map.values().all(Value::is_object))
        {
            return Err(invalid(&format!("Invalid {field} declarations")));
        }
    }
    if let Some(declaration) = map
        .get("extensions")
        .and_then(|extensions| extensions.get(crate::task::EXTENSION))
        && !declaration
            .as_object()
            .is_some_and(serde_json::Map::is_empty)
    {
        return Err(invalid("Invalid Tasks extension declaration"));
    }
    for (field, members) in [
        ("roots", &[][..]),
        ("sampling", &["context", "tools"][..]),
        ("elicitation", &["form", "url"][..]),
    ] {
        if let Some(capability) = map.get(field)
            && !capability.as_object().is_some_and(|map| {
                members
                    .iter()
                    .all(|member| map.get(*member).is_none_or(Value::is_object))
            })
        {
            return Err(invalid(&format!("Invalid {field} capability")));
        }
    }
    Ok(map)
}

pub(crate) fn confirmation_answer(response: &Value) -> Result<Decision, RpcError> {
    if !rpc::only(response, &["action", "content", "_meta"])
        || response.get("_meta").is_some_and(|meta| !meta.is_object())
        || !matches!(
            response["action"].as_str(),
            Some("accept" | "decline" | "cancel")
        )
        || response
            .get("content")
            .is_some_and(|v| !v.as_object().is_some_and(serde_json::Map::is_empty))
    {
        return Err(invalid("Invalid confirmation response"));
    }
    Ok(if response["action"] == "accept" {
        Decision::Accepted
    } else if response["action"] == "cancel" {
        Decision::Cancelled
    } else {
        Decision::Declined
    })
}

pub(crate) fn bounded(value: &Value, bytes: usize, depth: usize) -> Result<(), RpcError> {
    fn nested(value: &Value, depth: usize) -> bool {
        match value {
            Value::Object(map) => depth > 0 && map.values().all(|value| nested(value, depth - 1)),
            Value::Array(values) => {
                depth > 0 && values.iter().all(|value| nested(value, depth - 1))
            }
            _ => true,
        }
    }
    if !nested(value, depth) || json::measure(value, bytes, &|| Ok(())).is_err() {
        return Err(invalid("Metadata or input limit exceeded"));
    }
    Ok(())
}

pub(crate) fn invalid(message: &str) -> RpcError {
    RpcError::new(rpc::INVALID_PARAMS, message)
}
