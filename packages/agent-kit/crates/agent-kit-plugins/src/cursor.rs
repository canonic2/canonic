//! Local Cursor SDK sessions and checkpoint history.
//!
//! Use the same host-selected local store at creation and recovery.
//! The host owns access to the module, provider and workspace.

/// ES module source for `open(sdk, selection)` and `history(store, selection)`.
/// Pass an imported `@cursor/sdk` and a caller-managed `LocalAgentStore`.
/// Uses Node's built-in crypto and utility modules.
pub const SDK_MODULE: &str = include_str!("cursor/sdk.mjs");

/// ES module source for a read-only child task observer. Create one
/// observer per send, before the first SDK delta can arrive.
pub const TASKS_MODULE: &str = include_str!("cursor/tasks.mjs");
