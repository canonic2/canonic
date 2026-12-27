//! Model Context Protocol server building blocks.
//!
//! The library has two layers. The protocol core ([`Session`], [`rpc`],
//! [`tool`], [`resource`], [`skill`], [`docs`], [`task`], [`elicitation`], [`modern`], [`schema`], [`json`] and [`control`]) performs no I/O and starts
//! no threads, so any runtime can drive it. The [`stdio`] driver runs a
//! [`stdio::Handler`] over newline-delimited JSON-RPC with bounded lanes,
//! deadlines, cancellation, progress, host confirmation and disconnection
//! rules. The [`http`] exchange checks Streamable HTTP requests for protocol
//! revision `2026-07-28` and encodes their responses, without sockets or
//! threads; the `http-server` feature adds a blocking `std::net` driver for the
//! same handler. The `docs-build` feature adds a build-script helper that
//! bundles guides for [`docs`]. The `files` feature adds directory-relative
//! resource reads and skills snapshots outside the core.
//!
//! A product supplies its tool [`Catalog`], server identity and tool
//! implementations. The library never interprets tool arguments beyond their
//! input schema, never retries work and never grants authority: a host
//! confirmation only reports what the host's user chose.
//!
//! ```
//! use canonic_mcp_kit::{Catalog, Inbound, ServerInfo, Session, SessionOptions, Tool};
//! use serde_json::json;
//! use std::sync::Arc;
//!
//! let catalog = Catalog::new(vec![Tool::new(
//!     "acme_status",
//!     "Return the Acme service status.",
//!     json!({"type": "object", "additionalProperties": false}),
//! )])?;
//! let mut session = Session::new(Arc::new(catalog), SessionOptions::default());
//! let frame = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"acme-host","version":"1.0"}}}"#;
//! let Inbound::Initialize { id, client } = session.receive(frame) else { unreachable!() };
//! assert_eq!(client.name, "acme-host");
//! let reply = session.accept_initialize(id, &ServerInfo::new("acme", "1.0.0"));
//! assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");
//! # Ok::<(), canonic_mcp_kit::CatalogError>(())
//! ```

pub mod approval;
pub mod apps;
#[cfg(feature = "docs-build")]
pub mod build;
pub mod completion;
pub mod content;
pub mod control;
pub mod docs;
pub mod elicitation;
#[cfg(feature = "files")]
pub mod files;
pub mod http;
#[cfg(feature = "task-runtime")]
pub mod jobs;
pub mod json;
pub mod metadata;
pub mod middleware;
pub mod modern;
#[cfg(feature = "authorization-server")]
pub mod oauth;
pub mod page;
pub mod pending;
pub mod prompt;
pub mod resource;
pub mod router;
pub mod rpc;
pub mod schema;
mod session;
pub mod skill;
pub mod stdio;
pub mod subscription;
pub mod task;
#[cfg(test)]
mod test_work;
pub mod testing;
pub mod tool;
#[cfg(all(feature = "worker-process", any(unix, windows)))]
pub mod worker;

pub use approval::{Approval, ApprovalError, Approvals, ToolApproval};
pub use apps::{
    AppsCatalog, AppsError, ToolUi, UiCsp, UiMetadata, UiPermission, UiPermissions, UiResource,
    UiVisibility,
};
pub use completion::{
    CompleteRequest, CompleteResult, CompletionArgument, CompletionError, CompletionReference,
};
pub use content::{AudioContent, ContentAnnotations, ContentError, Role};
pub use control::{Control, Interrupted};
pub use metadata::{Icon, IconTheme, Metadata, MetadataError, TraceContext};
pub use modern::{CachePolicy, CacheScope, InputRequiredResult, ModernOptions, RequestContext};
pub use prompt::{
    GetPromptResult, Prompt, PromptArgument, PromptCall, PromptCatalog, PromptError, PromptMessage,
};
pub use resource::{
    ReadDirectoryResult, ReadResourceResult, Resource, ResourceCatalog, ResourceContents,
    ResourceError, ResourceLink, ResourceTemplate,
};
pub use rpc::RpcError;
pub use session::{
    Client, ConfigurationError, DEFAULT_MAX_MESSAGE_BYTES, Decision, Inbound,
    LATEST_PROTOCOL_VERSION, MAX_CLIENT_FIELD_BYTES, MAX_VERSION_BYTES,
    SUPPORTED_PROTOCOL_VERSIONS, ServerInfo, Session, SessionOptions,
};
pub use skill::{BundledRead, DynamicSkill, SkillCatalog, SkillDefinition, SkillError, SkillFile};
pub use subscription::{Change, SubscriptionOptions};
pub use tool::{
    Annotations, Catalog, CatalogError, Content, ResultSchema, Tool, ToolCall, ToolResult,
};
