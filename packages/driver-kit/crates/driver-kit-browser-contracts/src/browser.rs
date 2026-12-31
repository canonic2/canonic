//! Browser capabilities shared by independent hosts.
//!
//! Requests carry generation-checked references. The owning backend is
//! responsible for authorization and for declining unsupported operations.
//! Specialize [`Platform`] for native options or use [`Portable`] for
//! pass-through extensions.
use crate::{browser_reference::Reference, input, locator::Locator, page};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::fmt::Debug;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

/// Backend-specific options are carried without interpreting engine details.
pub trait Options: Clone + Debug + Serialize + DeserializeOwned {}
impl<T: Clone + Debug + Serialize + DeserializeOwned> Options for T {}

/// Native option types and defaults for a browser implementation.
pub trait Platform: Clone + Debug {
    type HttpRequestInputsOverrides: Options + Default;
    type HttpOptions: Options + Default;
    type HttpStorageStateOptions: Options + Default;
    type HttpDisposeOptions: Options + Default;
    type HttpBodyFormat: Options;
    type HttpCookieFilter: Options + Default;
    type HttpCookieUrls: Options + Default;
    type HttpFetch: Options;
    type RoutingOverrides: Options;
    type SocketRoutesMatcher: Options;
    type WebSocketDestination: Options;
    type WebSocketMessage: Options;
    type SocketRoutesCloseOptions: Options + Default;
    type SocketRoutesHandlers: Options;
    type ActivityCondition: Options;
    type StorageOptions: Options + Default;
    type StorageApplyMode: Options;
    type StorageWebKind: Options;
    type StorageWebUpdate: Options;
    type ClockAction: Options;
    type CredentialsAction: Options;
    type AuthenticationJourney: Options;
    type SettingsContextSetting: Options;
    type SettingsMediaOptions: Options;
    type SettingsThrottlingOptions: Options;
    type HttpHeader: Options;
    type ProfilingCpuQuery: Options;
    type PreviewOptions: Options + Default;
    type RecordingOptions: Options + Default;
    type RoutingHandlerAction: Options;
    type RoutingMatcher: Options;
    type HarNotFound: Options + Default;
    type NetworkRead: Options + Default;
    type HarCaptureContent: Options;
    type HarCaptureMode: Options + Default;
    type AuditsOptions: Options + Default;
    type ProfilingOptions: Options + Default;
    type PerformanceQuery: Options;
    type HeapQuery: Options;
    type DebuggingAction: Options;
    type AutomationDebuggerAction: Options;
    type TracingOptions: Options + Default;
    type AutomationDebuggerLocation: Options;
    type DiagnosticsQuery: Options + Default;
    type DiagnosticArgumentsRead: Options + Default;
    type DiagnosticsEventCondition: Options;
    type EvaluationValue: Options + Default;
    type EvaluationSelectorOptions: Options;
    type EvaluationPropertyQuery: Options + Default;
    type TransferRegistration: Options;
    type DirectoryEntry: Options;
    type ClipboardAction: Options;
    type FrameworkQuery: Options;
    type WebMcpDebugAction: Options;
    type EvidenceMarker: Options;
    type EvidencePdfOptions: Options + Default;
    type ContextOptions: Options + Default;
    type CallbackResponse: Options;
    type WebMcpDebugPageAction: Options;
    type ExtensionsAction: Options;
    type PwaAction: Options;
    type CompiledUrl: Clone + Debug + page::UrlCache<Self::RoutingMatcher>;

    /// Check a request before the host knows the owning context. Hosts
    /// with relative URLs can validate a copy against a placeholder base.
    /// # Errors
    /// Reject malformed requests before queuing any input.
    fn preflight(request: &Request<Self>) -> Result<(), &'static str> {
        request.validate_page()
    }

    /// # Errors
    /// Reject source-qualified actions unless this host can validate them.
    fn check_location(_: &Self::AutomationDebuggerLocation) -> Result<(), &'static str> {
        Err("CAPABILITY_UNAVAILABLE")
    }
    /// # Errors
    /// The host should check the key against its native layout.
    fn check_key(key: &str) -> Result<(), &'static str> {
        if key.is_empty() || key.len() > 128 {
            Err("INPUT_BOUNDS")
        } else {
            Ok(())
        }
    }
    /// # Errors
    /// Return how many native keys a chord would press.
    fn chord_len(key: &str) -> Result<usize, &'static str> {
        Self::check_key(key)?;
        Ok(key.split('+').count())
    }

    /// # Errors
    /// Reject malformed context options before opening the context.
    fn context_options<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Self::ContextOptions, D::Error> {
        Self::ContextOptions::deserialize(d)
    }
    #[must_use]
    fn default_title() -> String {
        String::new()
    }
}

fn response_read_limit() -> usize {
    64 * 1024
}
fn sdk_defaults() -> bool {
    true
}
fn default_bytes() -> usize {
    16 * 1024 * 1024
}
fn default_name_length() -> usize {
    100
}
fn default_limit() -> usize {
    50
}

/// An adapter can use this profile to implement a subset of the operations
/// without linking a specific engine or carrying a matcher compiler.
#[derive(Clone, Debug)]
pub struct Portable;
impl Platform for Portable {
    type HttpRequestInputsOverrides = Value;
    type HttpOptions = Value;
    type HttpStorageStateOptions = Value;
    type HttpDisposeOptions = Value;
    type HttpBodyFormat = Value;
    type HttpCookieFilter = Value;
    type HttpCookieUrls = Value;
    type HttpFetch = Value;
    type RoutingOverrides = Value;
    type SocketRoutesMatcher = Value;
    type WebSocketDestination = Value;
    type WebSocketMessage = Value;
    type SocketRoutesCloseOptions = Value;
    type SocketRoutesHandlers = Value;
    type ActivityCondition = Value;
    type StorageOptions = Value;
    type StorageApplyMode = Value;
    type StorageWebKind = Value;
    type StorageWebUpdate = Value;
    type ClockAction = Value;
    type CredentialsAction = Value;
    type AuthenticationJourney = Value;
    type SettingsContextSetting = Value;
    type SettingsMediaOptions = Value;
    type SettingsThrottlingOptions = Value;
    type HttpHeader = Value;
    type ProfilingCpuQuery = Value;
    type PreviewOptions = Value;
    type RecordingOptions = Value;
    type RoutingHandlerAction = Value;
    type RoutingMatcher = Value;
    type HarNotFound = Value;
    type NetworkRead = Value;
    type HarCaptureContent = Value;
    type HarCaptureMode = Value;
    type AuditsOptions = Value;
    type ProfilingOptions = Value;
    type PerformanceQuery = Value;
    type HeapQuery = Value;
    type DebuggingAction = Value;
    type AutomationDebuggerAction = Value;
    type TracingOptions = Value;
    type AutomationDebuggerLocation = Value;
    type DiagnosticsQuery = Value;
    type DiagnosticArgumentsRead = Value;
    type DiagnosticsEventCondition = Value;
    type EvaluationValue = Value;
    type EvaluationSelectorOptions = Value;
    type EvaluationPropertyQuery = Value;
    type TransferRegistration = Value;
    type DirectoryEntry = Value;
    type ClipboardAction = Value;
    type FrameworkQuery = Value;
    type WebMcpDebugAction = Value;
    type EvidenceMarker = Value;
    type EvidencePdfOptions = Value;
    type ContextOptions = Value;
    type CallbackResponse = Value;
    type WebMcpDebugPageAction = Value;
    type ExtensionsAction = Value;
    type PwaAction = Value;
    type CompiledUrl = ();
}

impl page::UrlCache<Value> for () {
    fn validate(&self, _: &Value) -> Result<(), &'static str> {
        Err("CAPABILITY_UNAVAILABLE")
    }
    fn matches(&self, _: &Value, _: &str) -> bool {
        false
    }
}

/// A typed operation against a live browser session.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
#[serde(bound(serialize = "", deserialize = ""))]
pub enum Request<P: Platform = Portable> {
    HttpRequestInputsSet {
        context: Reference,
        enabled: bool,
    },
    HttpFetchRequest {
        #[serde(rename = "httpContext")]
        http_context: Reference,
        #[serde(rename = "sourceRequestId")]
        source_request_id: Uuid,
        #[serde(default)]
        options: P::HttpRequestInputsOverrides,
    },
    HttpRequestInputRemove {
        #[serde(rename = "sourceRequestId")]
        source_request_id: Uuid,
    },
    HttpContextCreate {
        #[serde(default)]
        options: P::HttpOptions,
    },
    HttpContextList {},
    HttpContextStorageState {
        #[serde(rename = "httpContext")]
        http_context: Reference,
        #[serde(default)]
        options: P::HttpStorageStateOptions,
    },
    HttpEvidenceFinalize {
        #[serde(rename = "captureId")]
        capture_id: Uuid,
    },
    HttpContextRemove {
        #[serde(rename = "httpContext")]
        http_context: Reference,
    },
    HttpContextDispose {
        #[serde(rename = "httpContext")]
        http_context: Reference,
        #[serde(default)]
        options: P::HttpDisposeOptions,
    },
    HttpContextRead {
        #[serde(rename = "httpContext")]
        http_context: Reference,
        #[serde(default, rename = "includeReason")]
        include_reason: bool,
        #[serde(default = "response_read_limit", rename = "maxBytes")]
        max_bytes: usize,
    },
    HttpResponseBodyRead {
        #[serde(rename = "requestId")]
        request_id: Uuid,
        format: P::HttpBodyFormat,
        #[serde(default = "response_read_limit", rename = "maxBytes")]
        max_bytes: usize,
    },
    HttpResponseDispose {
        #[serde(rename = "requestId")]
        request_id: Uuid,
    },
    HttpContextCookiesClear {
        #[serde(rename = "httpContext")]
        http_context: Reference,
        #[serde(default)]
        options: P::HttpCookieFilter,
    },
    HttpContextCookiesAdd {
        #[serde(rename = "httpContext")]
        http_context: Reference,
        cookies: Vec<Value>,
    },
    HttpContextCookiesRead {
        #[serde(rename = "httpContext")]
        http_context: Reference,
        #[serde(default)]
        urls: P::HttpCookieUrls,
    },
    HttpFetch {
        #[serde(rename = "httpContext")]
        http_context: Reference,
        request: P::HttpFetch,
    },
    /// `route.fetch()`: send a pending route callback's request through an
    /// HTTP client; the callback stays pending for its own reply.
    RouteFetch {
        callback: Reference,
        #[serde(rename = "httpContext")]
        http_context: Reference,
        #[serde(default, rename = "maxRedirects")]
        max_redirects: Option<u32>,
        #[serde(default, rename = "timeoutMs")]
        timeout_ms: Option<u64>,
        #[serde(default, rename = "maxRetries")]
        max_retries: Option<u32>,
        /// Replaces the paused request's URL, method, headers or body for this fetch only.
        #[serde(default)]
        overrides: Option<P::RoutingOverrides>,
    },
    HttpResponseFinalize {
        #[serde(rename = "requestId")]
        request_id: Uuid,
    },
    HttpResponseDiscard {
        #[serde(rename = "requestId")]
        request_id: Uuid,
    },
    HttpResponseRead {
        #[serde(rename = "requestId")]
        request_id: Uuid,
        #[serde(default, rename = "includeHeadersObject")]
        include_headers_object: bool,
        #[serde(rename = "maxBytes", default = "response_read_limit")]
        max_bytes: usize,
    },
    HttpResponseRemove {
        #[serde(rename = "requestId")]
        request_id: Uuid,
    },
    HttpEvidenceList {},
    HttpEvidenceRead {
        #[serde(rename = "evidenceId")]
        evidence_id: Uuid,
        format: P::HttpBodyFormat,
        #[serde(rename = "maxBytes", default = "response_read_limit")]
        max_bytes: usize,
    },
    HttpEvidenceRemove {
        #[serde(rename = "evidenceId")]
        evidence_id: Uuid,
    },
    WebSocketRouteAdd {
        scope: Reference,
        url: String,
        #[serde(default = "sdk_defaults", rename = "sdkDefaults")]
        sdk_defaults: bool,
    },
    WebSocketRouteAddMatcher {
        scope: Reference,
        matcher: P::SocketRoutesMatcher,
        #[serde(default = "sdk_defaults", rename = "sdkDefaults")]
        sdk_defaults: bool,
    },
    WebSocketRouteList {
        scope: Reference,
    },
    WebSocketRouteSend {
        scope: Reference,
        frame: Reference,
        #[serde(rename = "routeId")]
        route_id: Uuid,
        #[serde(rename = "socketId")]
        socket_id: String,
        to: P::WebSocketDestination,
        message: P::WebSocketMessage,
    },
    WebSocketRouteClose {
        scope: Reference,
        frame: Reference,
        #[serde(rename = "routeId")]
        route_id: Uuid,
        #[serde(rename = "socketId")]
        socket_id: String,
        to: P::WebSocketDestination,
        #[serde(default)]
        options: P::SocketRoutesCloseOptions,
    },
    WebSocketRouteHandlers {
        scope: Reference,
        frame: Reference,
        #[serde(rename = "routeId")]
        route_id: Uuid,
        #[serde(rename = "socketId")]
        socket_id: String,
        handlers: P::SocketRoutesHandlers,
    },
    WebSocketRouteRemove {
        scope: Reference,
        #[serde(rename = "routeId")]
        route_id: Uuid,
    },
    BindingAdd {
        scope: Reference,
        name: String,
    },
    BindingList {
        scope: Reference,
    },
    BindingRemove {
        scope: Reference,
        #[serde(rename = "bindingId")]
        binding_id: Uuid,
    },
    BindingRead {
        callback: Reference,
    },
    EventsRead {
        context: Reference,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default = "event_limit")]
        limit: usize,
    },
    EventsWait {
        context: Reference,
        after: u64,
        conditions: Vec<P::ActivityCondition>,
    },
    StorageRegister {
        path: String,
    },
    StorageExport {
        context: Reference,
        #[serde(default)]
        options: P::StorageOptions,
    },
    StorageApply {
        context: Reference,
        snapshot: Reference,
        mode: P::StorageApplyMode,
        /// Required for a snapshot carrying virtual credentials: restoring them
        /// installs the virtual authenticator in place of real ones.
        #[serde(default, rename = "installAuthenticator")]
        install_authenticator: bool,
    },
    StorageForget {
        snapshot: Reference,
    },
    /// `BrowserContext.cookies(urls)`, one keyset page at a time.
    ContextCookiesRead {
        context: Reference,
        #[serde(default)]
        urls: P::HttpCookieUrls,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        limit: Option<u64>,
    },
    /// `BrowserContext.addCookies`.
    ContextCookiesAdd {
        context: Reference,
        cookies: Vec<Value>,
    },
    /// `BrowserContext.clearCookies`, optionally filtered.
    ContextCookiesClear {
        context: Reference,
        #[serde(default)]
        options: P::HttpCookieFilter,
    },
    /// `WebStorage` reads on a page's main frame.
    PageWebStorageRead {
        page: Reference,
        kind: P::StorageWebKind,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        limit: Option<u64>,
    },
    /// `WebStorage` `setItem`/`removeItem`/`clear` on a page's main frame.
    PageWebStorageUpdate {
        page: Reference,
        kind: P::StorageWebKind,
        update: P::StorageWebUpdate,
    },
    /// Cache Storage, an origin's caches, one cache's entries,
    /// or one entry's response.
    ContextCacheStorageRead {
        context: Reference,
        origin: String,
        #[serde(default, rename = "cacheName")]
        cache_name: Option<String>,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        limit: Option<u64>,
    },
    /// Cache Storage, delete one cache or one of its entries.
    ContextCacheStorageDelete {
        context: Reference,
        origin: String,
        #[serde(rename = "cacheName")]
        cache_name: String,
        #[serde(default)]
        url: Option<String>,
    },
    Batch {
        requests: Vec<Request<P>>,
    },
    ContextClock {
        context: Reference,
        action: P::ClockAction,
    },
    /// Virtual `WebAuthn` authenticator of an owned context.
    ContextCredentials {
        context: Reference,
        action: P::CredentialsAction,
    },
    /// Available credential brokers, without values.
    AuthBrokerList {
        #[serde(default)]
        cursor: Option<String>,
        #[serde(default)]
        limit: Option<u64>,
    },
    /// Trusted sign-in: broker values entered into the journey's origin.
    AuthSignIn {
        page: Reference,
        broker: String,
        account: String,
        journey: P::AuthenticationJourney,
        #[serde(default, rename = "expectedIdentity")]
        expected_identity: Option<String>,
    },
    /// Read-only sign-in state of the page's document.
    AuthStatus {
        page: Reference,
        journey: P::AuthenticationJourney,
        #[serde(default, rename = "expectedIdentity")]
        expected_identity: Option<String>,
    },
    ContextConfigure {
        context: Reference,
        setting: P::SettingsContextSetting,
    },
    PageEmulateMedia {
        page: Reference,
        options: P::SettingsMediaOptions,
    },
    /// Page CPU and network throttling.
    PageEmulateThrottling {
        page: Reference,
        options: P::SettingsThrottlingOptions,
    },
    PageSetExtraHttpHeaders {
        page: Reference,
        headers: Vec<P::HttpHeader>,
    },
    /// SDK `Page.requestGC()`: ask the page's JavaScript engine to collect garbage.
    PageRequestGc {
        page: Reference,
    },
    /// One page of function timings from a saved `v8-cpu-profile` report.
    ProfileQuery {
        #[serde(rename = "evidenceId")]
        evidence_id: Uuid,
        query: P::ProfilingCpuQuery,
    },
    PageInput {
        page: Reference,
        #[serde(default)]
        observation: Option<Reference>,
        actions: Vec<input::Action>,
    },
    InputRelease {},
    PageResize {
        page: Reference,
        viewport: Viewport,
    },
    PreviewStart {
        page: Reference,
        #[serde(default)]
        options: P::PreviewOptions,
    },
    PreviewStatus {
        preview: Reference,
    },
    PreviewStop {
        preview: Reference,
    },
    RecordingStart {
        page: Reference,
        #[serde(default)]
        options: P::RecordingOptions,
    },
    RecordingStatus {
        recording: Reference,
    },
    RecordingStop {
        recording: Reference,
    },
    DiagnosticsStart {
        context: Reference,
        #[serde(default, rename = "retainResponseBodies")]
        retain_response_bodies: bool,
    },
    PageRouteSet {
        page: Reference,
        url: Option<String>,
        #[serde(default, rename = "authenticationChallenges")]
        authentication_challenges: bool,
    },
    NetworkRoute {
        scope: Reference,
        action: P::RoutingHandlerAction,
    },
    ContextRouteSet {
        context: Reference,
        url: Option<String>,
        #[serde(default, rename = "authenticationChallenges")]
        authentication_challenges: bool,
    },
    PageHarSet {
        page: Reference,
        #[serde(default, rename = "urlFilter")]
        url_filter: Option<P::RoutingMatcher>,
        #[serde(rename = "archiveId")]
        archive_id: Option<Uuid>,
        #[serde(default, rename = "notFound")]
        not_found: P::HarNotFound,
    },
    ContextHarSet {
        context: Reference,
        #[serde(default, rename = "urlFilter")]
        url_filter: Option<P::RoutingMatcher>,
        #[serde(rename = "archiveId")]
        archive_id: Option<Uuid>,
        #[serde(default, rename = "notFound")]
        not_found: P::HarNotFound,
    },
    PageInitScriptAdd {
        page: Reference,
        source: String,
    },
    PageInitScriptList {
        page: Reference,
    },
    PageInitScriptRemove {
        page: Reference,
        #[serde(rename = "scriptId")]
        script_id: Uuid,
    },
    ContextInitScriptAdd {
        context: Reference,
        source: String,
    },
    ContextInitScriptList {
        context: Reference,
    },
    ContextInitScriptRemove {
        context: Reference,
        #[serde(rename = "scriptId")]
        script_id: Uuid,
    },
    ContextFrameworkPrepare {
        context: Reference,
    },
    NetworkRead {
        context: Reference,
        #[serde(rename = "requestId")]
        request_id: Uuid,
        #[serde(default)]
        options: P::NetworkRead,
    },
    NetworkEvidenceList {},
    HarRegister {
        path: String,
    },
    HarList {},
    HarCaptureStart {
        context: Reference,
        #[serde(default)]
        page: Option<Reference>,
        #[serde(default, rename = "urlFilter")]
        url_filter: Option<P::RoutingMatcher>,
        /// Omitted: `attach` for a re-record, otherwise `omit`.
        #[serde(default)]
        content: Option<P::HarCaptureContent>,
        #[serde(default)]
        mode: P::HarCaptureMode,
        /// Also write the published archive to this new private `.har`/`.zip` file.
        #[serde(default)]
        path: Option<String>,
        #[serde(default, rename = "resourcesDir")]
        resources_dir: Option<String>,
        #[serde(default, rename = "replacesArchiveId")]
        replaces_archive_id: Option<Uuid>,
    },
    HarCaptureStatus {
        context: Reference,
    },
    HarCaptureStop {
        context: Reference,
    },
    HarFinalize {
        #[serde(rename = "archiveId")]
        archive_id: Uuid,
    },
    HarRemove {
        #[serde(rename = "archiveId")]
        archive_id: Uuid,
    },
    NetworkEvidenceRemove {
        #[serde(rename = "evidenceId")]
        evidence_id: Uuid,
    },
    DeveloperOpen {
        page: Reference,
        #[serde(default)]
        panel: Option<String>,
    },
    DeveloperStatus {
        developer: Reference,
    },
    DeveloperClose {
        developer: Reference,
    },
    PageAudit {
        page: Reference,
        #[serde(default)]
        options: P::AuditsOptions,
    },
    ProfileStart {
        page: Reference,
        #[serde(default)]
        options: P::ProfilingOptions,
    },
    ProfileStatus {
        page: Reference,
    },
    ProfileStop {
        page: Reference,
    },
    ProfileTakeCoverage {
        page: Reference,
    },
    HeapCapture {
        page: Reference,
        #[serde(default = "default_bytes", rename = "maxBytes")]
        max_bytes: usize,
    },
    HeapStop {
        page: Reference,
    },
    PerformanceLoad {
        developer: Reference,
        #[serde(rename = "evidenceId")]
        evidence_id: Uuid,
    },
    PerformanceQuery {
        developer: Reference,
        #[serde(rename = "analysisId")]
        analysis_id: Uuid,
        query: P::PerformanceQuery,
    },
    PerformanceRelease {
        developer: Reference,
        #[serde(rename = "analysisId")]
        analysis_id: Uuid,
    },
    HeapImport {
        developer: Reference,
        path: String,
        #[serde(default = "default_bytes", rename = "maxBytes")]
        max_bytes: usize,
        #[serde(default, rename = "identityGroup")]
        identity_group: Option<Uuid>,
    },
    HeapLoad {
        developer: Reference,
        #[serde(rename = "evidenceId")]
        evidence_id: Uuid,
    },
    HeapQuery {
        developer: Reference,
        #[serde(rename = "snapshotId")]
        snapshot_id: Uuid,
        query: P::HeapQuery,
        #[serde(default = "default_name_length", rename = "maxNameLength")]
        max_name_length: usize,
    },
    HeapCompare {
        developer: Reference,
        #[serde(rename = "snapshotId")]
        snapshot_id: Uuid,
        #[serde(rename = "baseSnapshotId")]
        base_snapshot_id: Uuid,
        #[serde(default, rename = "classIndex")]
        class_index: Option<usize>,
        #[serde(default = "default_name_length", rename = "maxNameLength")]
        max_name_length: usize,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    HeapRelease {
        developer: Reference,
        #[serde(rename = "snapshotId")]
        snapshot_id: Uuid,
    },
    DeveloperEvidenceList {},
    DeveloperEvidenceFinalize {
        #[serde(rename = "captureId")]
        capture_id: Uuid,
    },
    PageDebugger {
        page: Reference,
        action: P::DebuggingAction,
    },
    ContextDebugger {
        context: Reference,
        action: P::AutomationDebuggerAction,
    },
    TraceStart {
        context: Reference,
        #[serde(default)]
        options: P::TracingOptions,
    },
    TraceStatus {},
    TraceStop {
        #[serde(default, rename = "filePath", skip_serializing_if = "Option::is_none")]
        file_path: Option<String>,
        #[serde(
            default,
            rename = "analysisDeveloper",
            skip_serializing_if = "Option::is_none"
        )]
        analysis_developer: Option<Reference>,
        #[serde(
            default,
            rename = "analysisPage",
            skip_serializing_if = "Option::is_none"
        )]
        analysis_page: Option<Reference>,
    },
    TraceChunkStart {
        #[serde(default = "P::default_title")]
        title: String,
        #[serde(default)]
        name: Option<String>,
    },
    TraceChunkStop {},
    TraceGroupStart {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        location: Option<P::AutomationDebuggerLocation>,
    },
    TraceGroupEnd {},
    DeveloperEvidenceRemove {
        #[serde(rename = "evidenceId")]
        evidence_id: Uuid,
    },
    DiagnosticsStop {
        context: Reference,
    },
    DiagnosticsRead {
        context: Reference,
        #[serde(default)]
        query: P::DiagnosticsQuery,
    },
    DiagnosticsArgumentsSet {
        context: Reference,
        enabled: bool,
    },
    DiagnosticsArgumentsList {
        context: Reference,
    },
    DiagnosticsArgumentsRead {
        context: Reference,
        #[serde(rename = "groupId")]
        group_id: Uuid,
        #[serde(default)]
        query: P::DiagnosticArgumentsRead,
    },
    DiagnosticsArgumentsRemove {
        context: Reference,
        #[serde(rename = "groupId")]
        group_id: Uuid,
    },
    DiagnosticsWait {
        context: Reference,
        after: u64,
        conditions: Vec<P::DiagnosticsEventCondition>,
    },
    Evaluate {
        scope: Reference,
        expression: String,
        #[serde(default, rename = "isFunction")]
        is_function: Option<bool>,
        #[serde(default)]
        argument: P::EvaluationValue,
        #[serde(default, rename = "returnHandle")]
        return_handle: bool,
    },
    SelectorEvaluate {
        scope: Reference,
        options: P::EvaluationSelectorOptions,
    },
    HandleRead {
        handle: Reference,
    },
    HandleOwnerFrame {
        handle: Reference,
    },
    HandleContentFrame {
        handle: Reference,
    },
    FrameElement {
        frame: Reference,
    },
    /// Retain a frame's identity across its document changes (SDK `Frame`).
    FrameRetain {
        frame: Reference,
    },
    FrameOwnerRelease {
        frame: Reference,
    },
    WorkerList {
        page: Reference,
    },
    ContextWorkerList {
        context: Reference,
    },
    HandleProperty {
        handle: Reference,
        name: String,
    },
    HandleProperties {
        handle: Reference,
        #[serde(default)]
        query: P::EvaluationPropertyQuery,
    },
    FixtureRegister {
        fixture: P::TransferRegistration,
    },
    DirectoryRegister {
        name: String,
        entries: Vec<P::DirectoryEntry>,
    },
    FixtureList {},
    FixtureVerify {
        fixture: Reference,
    },
    PageUpload {
        page: Reference,
        #[serde(default)]
        frame: Option<Reference>,
        locator: Locator,
        fixtures: Vec<Reference>,
    },
    ChooserResolve {
        chooser: Reference,
        fixtures: Vec<Reference>,
    },
    DownloadList {},
    DownloadStatus {
        download: Reference,
    },
    DownloadCancel {
        download: Reference,
    },
    DownloadDelete {
        download: Reference,
    },
    PageNavigate {
        page: Reference,
        navigation: page::Navigation,
    },
    PageRead {
        page: Reference,
        #[serde(default)]
        frame: Option<Reference>,
        #[serde(default)]
        locator: Option<Locator>,
        read: page::Read,
        #[serde(default = "read_limit", rename = "maxBytes")]
        max_bytes: usize,
    },
    PageAction {
        page: Reference,
        #[serde(default)]
        frame: Option<Reference>,
        locator: Locator,
        action: page::Action<P::AutomationDebuggerLocation>,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        postcondition: Option<page::Condition<P::RoutingMatcher, P::CompiledUrl>>,
    },
    PageReadUrl {
        page: Reference,
        url: String,
        #[serde(default = "read_limit", rename = "maxBytes")]
        max_bytes: usize,
    },
    PageClipboard {
        page: Reference,
        origin: String,
        action: P::ClipboardAction,
    },
    FrameworkPrepare {
        page: Reference,
    },
    FrameworkOpen {
        scope: Reference,
    },
    FrameworkQuery {
        registry: Reference,
        query: P::FrameworkQuery,
    },
    FrameworkRelease {
        registry: Reference,
    },
    DeveloperToolsDiscover {
        scope: Reference,
    },
    WebMcpDebug {
        scope: Reference,
        action: P::WebMcpDebugAction,
    },
    DeveloperToolCall {
        registry: Reference,
        #[serde(rename = "toolId")]
        tool_id: String,
        #[serde(default = "tool_parameters")]
        parameters: Value,
        #[serde(default = "tool_handle", rename = "returnHandle")]
        return_handle: bool,
    },
    DeveloperToolsRelease {
        registry: Reference,
    },
    DeveloperToolResultRead {
        handle: Reference,
    },
    PageCss {
        developer: Reference,
        page: Reference,
        #[serde(default)]
        frame: Option<Reference>,
        locator: Locator,
        #[serde(default)]
        offset: usize,
        #[serde(default = "css_limit")]
        limit: usize,
    },
    PageStyles {
        page: Reference,
        #[serde(default)]
        frame: Option<Reference>,
        locator: Locator,
        #[serde(default)]
        properties: Vec<String>,
        #[serde(default = "read_limit", rename = "maxBytes")]
        max_bytes: usize,
    },
    PageWait {
        page: Reference,
        #[serde(default)]
        frame: Option<Reference>,
        #[serde(default)]
        locator: Option<Locator>,
        condition: page::Condition<P::RoutingMatcher, P::CompiledUrl>,
    },
    FrameEnter {
        page: Reference,
        #[serde(default)]
        frame: Option<Reference>,
        locator: Locator,
    },
    PageScreenshot {
        page: Reference,
        #[serde(default)]
        capture: page::Screenshot,
    },
    CaptureCompare {
        baseline: Uuid,
        actual: Uuid,
        #[serde(default)]
        threshold: u8,
        #[serde(default, rename = "maxChangedRatio")]
        max_changed_ratio: f64,
    },
    PageSnapshot {
        page: Reference,
        #[serde(default)]
        frame: Option<Reference>,
        #[serde(default)]
        locator: Option<Locator>,
    },
    PageAnnotate {
        page: Reference,
        markers: Vec<P::EvidenceMarker>,
    },
    PagePdf {
        page: Reference,
        #[serde(default)]
        options: P::EvidencePdfOptions,
    },
    ContextCreate {
        #[serde(default, deserialize_with = "P::context_options")]
        options: P::ContextOptions,
    },
    ContextList {},
    ContextSelect {
        context: Reference,
    },
    ContextClose {
        context: Reference,
    },
    PageCreate {
        context: Reference,
        #[serde(default)]
        select: bool,
    },
    PageList {},
    PageSelect {
        page: Reference,
    },
    PageClose {
        page: Reference,
    },
    HandleCreate {
        page: Reference,
        expression: String,
    },
    HandleDispose {
        handle: Reference,
    },
    CallbackResolve {
        callback: Reference,
        response: P::CallbackResponse,
    },
    WebMcp {
        scope: Reference,
        action: P::WebMcpDebugPageAction,
    },
    BrowserExtension {
        action: P::ExtensionsAction,
    },
    BrowserPwa {
        action: P::PwaAction,
    },
}

fn event_limit() -> usize {
    50
}
fn tool_parameters() -> Value {
    json!({})
}
fn tool_handle() -> bool {
    true
}
fn css_limit() -> usize {
    10
}
fn read_limit() -> usize {
    8192
}

impl<P: Platform> Request<P> {
    /// Run the platform's preflight checks before queuing this request.
    /// The portable profile checks page operations and batch bounds. The
    /// engine still checks support, authorization and live references.
    ///
    /// # Errors
    /// Returns the platform's rejection code for invalid input.
    pub fn validate(&self) -> Result<(), &'static str> {
        P::preflight(self)
    }

    /// Apply the same limits to every batch before the host queues it.
    /// # Errors
    /// Reject empty, oversized or nested batches and any unsupported step.
    pub fn validate_batch<E: From<&'static str>>(
        requests: &[Self],
        validate: impl Fn(&Self) -> Result<(), E>,
    ) -> Result<(), E> {
        if !(1..=8).contains(&requests.len()) {
            return Err("BATCH_BOUNDS".into());
        }
        for request in requests {
            if matches!(request, Self::Batch { .. } | Self::InputRelease {}) {
                return Err("INVALID_BATCH_ACTION".into());
            }
            validate(request)?;
        }
        Ok(())
    }

    /// Check the portable bounds of one page operation. The engine still
    /// validates its extensions, authority, resource freshness and support.
    /// # Errors
    /// Reject malformed selectors, input or capture parameters.
    pub fn validate_page(&self) -> Result<(), &'static str> {
        match self {
            Self::Batch { requests } => Self::validate_batch(requests, Self::validate_page),
            Self::PageUpload { fixtures, .. } | Self::ChooserResolve { fixtures, .. } => {
                if let Self::PageUpload { locator, .. } = self {
                    locator.selector()?;
                }
                if fixtures.len() > 16 {
                    return Err("FIXTURE_BOUNDS");
                }
                Ok(())
            }
            Self::PageInput {
                actions,
                observation,
                ..
            } => input::validate(actions, *observation, P::check_key, P::chord_len),
            Self::PageNavigate { navigation, .. } => navigation.validate(),
            Self::PageStyles {
                locator,
                properties,
                max_bytes,
                ..
            } => validate_styles(locator, properties, *max_bytes),
            Self::PageRead { max_bytes, .. } if !(256..=8192).contains(max_bytes) => {
                Err("READ_BOUNDS")
            }
            Self::PageRead { locator, .. }
            | Self::PageWait { locator, .. }
            | Self::PageSnapshot { locator, .. } => {
                if let Self::PageWait { condition, .. } = self {
                    condition.validate()?;
                }
                if let Some(locator) = locator {
                    locator.selector()?;
                }
                Ok(())
            }
            Self::PageAction {
                locator,
                action,
                force,
                postcondition,
                ..
            } => {
                locator.selector()?;
                if let Some(condition) = postcondition {
                    condition.validate()?;
                }
                action.validate(*force, P::check_location, |key| P::chord_len(key).map(drop))
            }
            Self::FrameEnter { locator, .. } => locator.selector().map(drop),
            Self::PageScreenshot { capture, .. } => capture.validate(),
            Self::PageCss {
                locator,
                offset,
                limit,
                ..
            } => {
                locator.selector()?;
                if *offset > 100_000 || !(1..=50).contains(limit) {
                    return Err("CSS_QUERY_BOUNDS");
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

fn validate_styles(
    locator: &Locator,
    properties: &[String],
    max_bytes: usize,
) -> Result<(), &'static str> {
    locator.selector()?;
    if !(256..=8192).contains(&max_bytes) {
        return Err("READ_BOUNDS");
    }
    if properties.len() > 64
        || properties
            .iter()
            .any(|property| property.is_empty() || property.len() > 128 || property.contains('\0'))
        || properties
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != properties.len()
    {
        return Err("INVALID_STYLE_PROPERTIES");
    }
    Ok(())
}
