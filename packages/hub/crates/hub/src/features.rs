//! Project-level features: the project configuration (`hub.yml`), the workspace
//! task, agents working in workspaces and workflow plugins.
pub(crate) mod agents;
pub(crate) mod configuration;
pub(crate) mod lint;
pub(crate) mod pagination;
pub(crate) mod plugins;
pub(crate) mod reporting;
pub(crate) mod task;
pub(crate) mod tracing;
