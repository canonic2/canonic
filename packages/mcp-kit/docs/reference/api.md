# API map

| You want to | Use |
| --- | --- |
| Publish tools | `Tool`, `Annotations`, `Catalog::new` |
| Expose side-effect-free dry runs separately | `tool::preview::{append, source, normalize}`; use simple object roots without composition, references or cross-property constraints, append previews before constructing the catalog, normalize validated calls before dispatch |
| Preserve a different dry-run field spelling | `tool::preview::{append_with_flag, normalize_with_flag}`, for example with `dryRun` |
| Publish interactive Apps | `AppsCatalog`, `UiResource`, `ToolUi`, `UiVisibility`, `SessionOptions::apps`; see [Apps](../guides/apps.md) |
| Request a host sandbox policy | `UiMetadata`, `UiCsp`, `UiPermissions`, `UiPermission` |
| Inspect Apps support or page another runtime's view | `Context::supports_apps`, `RequestContext::supports_apps`, `Session::supports_apps`, `apps::client_support`, `Catalog::list_page_for_client` |
| Publish bundled workflows | `SkillCatalog`, `SkillDefinition`, `SkillFile`, `SessionOptions::skills` |
| Publish generated workflows | `DynamicSkill`, `SkillCatalog::with_dynamic`; serve their files from `Request::Method`; see [generated skills](../guides/skills.md#publish-generated-skills) |
| Serve skill directory reads | `SkillCatalog::with_directory_reads`, `ReadDirectoryResult`, `resource::DIRECTORY_MIME_TYPE`, `stdio::Outcome::Directory` |
| Check generated replies in another runtime | `SkillCatalog::dynamic_document`, `SkillCatalog::check_read`, `SkillCatalog::check_directory` |
| Page application collections | `page::{Limits, Limit, Request, Scope, Position, Builder, Page, Casing}`, `page::{digest, arguments, output_properties}` |
| Publish your guides as documentation tools | `docs::build::embed` (feature `docs-build`), `include_docs!`, `docs::Bundle`, `docs::Documentation`, `docs::DocsError`, `docs::human` |
| Enable modern protocol handling | `ModernOptions`, `SessionOptions::modern`, `Session::try_new` |
| Enable optional task handles | `task::TaskOptions`, `SessionOptions::tasks`, `RequestContext::task_eligible` |
| Store and execute jobs across RPCs | `jobs::Store`, `jobs::Job`, `jobs::Answers` with `task-runtime`. Unix directory recovery with `durable-tasks` |
| Collect fields, choices or URL consent | `elicitation::Form`, `elicitation::Request`, `elicitation::Requests`, `elicitation::Response` |
| Drive rich legacy waits | `Session::request_elicitation`, `Inbound::Elicitation`, `stdio::Elicit`, `stdio::Outcome::Elicit`, `stdio::ElicitationPolicy` |
| Validate modern rounds or task input | `RequestContext::elicitation`, `RequestContext::elicitation_answers`, `task::State::RichInputRequired`, `task::Snapshot::input_answers` |
| Handle task operations | `task::TaskRequest`, `Inbound::Task`, `stdio::Request::Task`, `stdio::Outcome::Task`, `task::TaskResult` |
| Validate persisted task state | `task::Metadata`, `task::Snapshot`, `task::State`, `task::Timestamp`, `task::InputHistory` |
| Encode task replies in another runtime | `RequestContext::encode_task` |
| Inspect per-request metadata and retries | `Context::request_context`, `Session::request_context`, `RequestContext` |
| Publish custom metadata and icons | `Metadata`, `MetadataError`, `Icon`, `IconTheme`; see [metadata](../guides/metadata.md) |
| Inspect trace propagation | `RequestContext::metadata`, `RequestContext::trace_context`, `TraceContext` |
| Set cache freshness and scope | `CachePolicy`, `CacheScope`, `ModernOptions` |
| Publish resources and templates | `Resource`, `ResourceTemplate`, `ResourceCatalog::new`, `SessionOptions::resources` |
| Return resource contents | `ResourceContents`, `ReadResourceResult`, `stdio::Outcome::Resource` |
| Return tool artifacts | `Content::resource_link`, `ResourceLink`, `Content::resource`, `ResourceContents`; see [artifact results](../guides/resources.md#return-artifacts-from-tools) |
| Refuse an unknown resource | `Outcome::ResourceNotFound` for revision-aware replies; `resource::not_found` emits a legacy error |
| Run a stdio server | `stdio::serve`, `stdio::Handler`, `stdio::Options` |
| Exercise a server in memory | [`testing::Host`, `testing::HostError`](../guides/testing.md) |
| Replace implementation processes | `worker::{Frontend, Implementation, Contract, SupervisorOptions}`, `Options::worker` (feature `worker-process`); see [worker replacement](../guides/worker-replacement.md) |
| Pin a process-backed resource or producer | `Context::worker_hold`, `Context::worker_publisher`, `worker::{Hold, Publisher}` |
| Encode private implementation assignments | `worker::wire::{Assignment, Work, Call, Reply, Decoder, ProgressSink, encode, decode}`; prepare `Decoder` once, restore with `Call::restore`, encode supported outcomes with `Reply::terminal`; native channels/continuation tokens belong to the adapter |
| Keep the standard streams to the protocol | `stdio::protect`, `stdio::Protocol` |
| Run a Streamable HTTP server | `http::serve`, `http::HttpOptions`, `http::Shutdown` (feature `http-server`); see [HTTP](../guides/http.md) |
| Issue tokens from the server | `oauth::AuthorizationServer`, `oauth::Interaction`, `oauth::GrantStore`, `oauth::MemoryStore`, `oauth::ClientResolver`, `oauth::ClientRegistrar`, `HttpOptions::authorization_server` (feature `authorization-server`); see [authorization server](../guides/authorization-server.md) |
| Accept enterprise identity assertions | `AuthorizationServer::with_identity_assertions`, `oauth::TrustedIssuer`, `oauth::SigningAlgorithm`, `oauth::IdentityAssertions`, `oauth::IdentityAssertion`, `oauth::AssertionDecision`, `ClientOptions::identity_assertions`, `oauth::ENTERPRISE_MANAGED_AUTHORIZATION_EXTENSION`; see [enterprise users](../guides/authorization-server.md#enterprise-users) |
| Require bearer tokens | `http::ResourceServer`, `http::TokenVerifier`, `http::ScopePolicy`, `http::Grant`, `http::HttpAuthorization`, `Context::authorization`; see [authorization](../guides/authorization.md) |
| Serve HTTP from your own server | `http::Endpoint`, `http::EndpointOptions`, `http::RequestHead`, `http::Exchange`, `http::Admitted::check_parameters`, `http::Response`, `http::sse_event`, `http::status_for` |
| Mirror tool arguments into HTTP headers | `x-mcp-header` on an input schema property; `tool::MAX_PARAMETER_HEADERS` |
| Choose where a request runs | `Handler::admit` returning `stdio::Admission`; `stdio::Lane` |
| Release a key during a legacy question | `stdio::Options::release_key_while_waiting`; see [stdio keys and deadlines](../guides/stdio.md#keys) |
| Revoke state when stdio ends | `Handler::disconnected`; see [stdio disconnection](../guides/stdio.md#when-the-host-disconnects) |
| Return a result | `stdio::Outcome::Tool` with `ToolResult` and `Content` |
| Return audio | `Content::audio`, `AudioContent`, `ContentError`; see [audio results](../guides/audio.md) |
| Attach presentation hints | `ContentAnnotations`, `Role`, `Content::with_annotations`, `Resource::annotations`, `ResourceTemplate::annotations` |
| Reply to an extension request | `stdio::Outcome::Method`; list methods in `SessionOptions` |
| Stop work on cancellation or deadline | `stdio::Context::check`, `Context::remaining`, `Context::control_handle` |
| Report progress | `stdio::Context::progress`, `Context::progress_reporter`, `stdio::ProgressReporter` |
| Ask the host's user | `stdio::Outcome::Confirm` with `stdio::Confirm`; `Decision` |
| Ask on a modern request | `RequestContext::confirmation`, `Outcome::InputRequired`, consumer-owned state validation and `confirmation_decision` |
| Request a retry without questions | `RequestContext::state_only`, `Outcome::InputRequired`, [retry state](../guides/session.md#rules-you-take-on) |
| Let configuration choose which tools ask | `Tool::with_approval`, `ToolApproval`, `Catalog::with_approvals`, `Approval`, `ApprovalError`, `Catalog::asks`, `Catalog::driver_asks`; see [configured approvals](../guides/confirmation.md#let-configuration-choose-which-tools-ask) |
| Ask before tools on your own transport | `approval::message`, `approval::refused`, `Approvals::check`, `Approvals::continued`, `approval::Step` |
| Keep connection-owned modern questions | `pending::Store`, `pending::Call`, `pending::state`, `pending::measure` |
| Release workflow state for a discarded modern interim reply | `stdio::PendingInput::new`, `stdio::Outcome::PendingInput` for in-process handlers; see [modern confirmation retries](../guides/skills.md#modern-confirmation-retries) |
| Change invalid-argument results | `Handler::invalid_arguments` |
| Record frames for diagnostics | `stdio::Options::observer` |
| Account for request lifetimes | `stdio::observation_channel`, `Options::observations`, `Observation`, `ObservationKind`, `FrameKind`, `Stage`, `Settlement`; see [stdio diagnostics](../guides/stdio.md#diagnostics) |
| Configure lifecycle collection | `ObservationSender::with_rpc_ids`, `ObservationSender::dropped`, `ObservationError`, `MAX_OBSERVATION_BUFFER` |
| Drive the protocol from another runtime | `Session`, `Inbound`, `SessionOptions` |
| Encode modern replies in another runtime | `RequestContext::encode_success` for complete results; `RequestContext::encode_interim` for `InputRequiredResult` |
| Encode revision-checked modern errors | `RequestContext::encode_error`; low-level `rpc::encode_failure` only builds the bounded envelope |
| Publish and render prompts | `Prompt`, `PromptArgument`, `PromptCatalog`, `PromptCall`, `PromptMessage`, `GetPromptResult`; `Request::Prompt` and `Outcome::Prompt` |
| Suggest prompt/template argument values | `SessionOptions::completions`, `CompleteRequest`, `CompletionReference`, `CompletionArgument`, `CompleteResult`; `Request::Completion` and `Outcome::Completion` |
| Page tool discovery | `Catalog::list_page` with parameters and protocol revision; `Catalog::listing` and `Catalog::tools` provide the full catalog |
| Mount HTTP in Tokio or use an async callback | `http::tower::{McpService, Server, Body, AsyncHandler}` with `tower` |
| Share subscription changes across servers | `subscription::{Bus, MemoryBus, Registration, Delivery}` |
| Publish modern changes | `SubscriptionOptions`, `Change`, `Handler::connected`, `ChangeSender`, `SendChangeError`; independent runtimes use `Session::publish`, stream expiry and graceful completion |
| Register tools and handlers | `router::Route`, `router::ToolRouter`, `Route::typed` and `router::Services` with `typed-tools` enabled. See [registration](../guides/router.md) |
| Retain issued grants | `oauth::open_sqlite` with `durable-grants` enabled. See [storage](../guides/authorization-server.md#storage) |
| Select, search and load visible tools | `Catalog::select`, `tool::Visibility::set_enabled`, `Catalog::with_visibility`, `Catalog::view`, `tool::ToolView`, `Session::receive_with_grant` |
| Adapt a prompt or a fixed resource | `router::Route::prompt`, `router::Route::resource` |
| Match a resource URI | `resource::ResourceRouter`, `resource::ResourceMatch`, `resource::RouteError` |
| Read relative files and snapshot skills | `files::FileRoot::text`, `blob`, `skills` with the `files` feature |
| Wrap admitted handler calls | `middleware::Stack`, `Layer`, `Next`, `RateLimit`, `Telemetry`, `OperationSpan`. See [middleware](../guides/stdio.md#wrap-a-handler) |
| Set HTTP policy | `http::EndpointPolicy`, `PublicOperation`, `Endpoint::with_policy`, `Endpoint::verify`, `serve_with_policy` |
| Keep expiring single-use state | `http::Continuations::offer`, `take` |
| Verify JWTs and resolve pinned client metadata | `oauth::JwtVerifier`, `oauth::ClientDocuments` with `authorization-server` |
| Prepare reusable JSON Schema validation | `schema::PreparedSchema`, `schema::SchemaError`; see [schemas](../guides/schemas.md) |
| Validate JSON once | `schema::validate`, `schema::check`, `schema::ArgumentErrorKind` |
| Check a producing tool's result | `Catalog::result_schema`, `ResultSchema`, `Context::result_schema`, `RequestContext::result_schema` |
| Check durable results before commit and after restore | `ResultSchema::validate_snapshot` |
| Encode checked legacy tool results | `ResultSchema::encode_legacy` |
| Parse or encode strictly within a limit | `json::parse`, `json::encode`, `json::encode_checked`, `json::measure` |
| Build JSON-RPC frames | `rpc::success`, `rpc::failure`, `rpc::notification`, `rpc::request`, `rpc::encode_success` |
| Cancel your own work | `Control` |

Build the API reference with
`cargo doc --locked --all-features --no-deps --document-private-items` from
`packages/mcp-kit`; it opens from
`target/doc/canonic_mcp_kit/index.html`.
