//! Agent configuration and MCP integrations: `.hub/` publication and skills, the
//! host catalog, `mcp setup`, managed logins, the login passthrough, Slack app creation
//! and running Shield's CLI for setup and readiness.
pub(crate) mod agent_config;
pub mod agent_setup;
pub(crate) mod app_creation;
pub(crate) mod hosts;
#[cfg(any(unix, windows))]
pub(crate) mod mcp_auth;
pub(crate) mod mcp_config;
pub mod mcp_options;
pub(crate) mod mcp_project;
pub(crate) mod native_client;
#[cfg(any(unix, windows))]
pub(crate) mod proxy;
#[cfg(unix)]
pub mod proxy_connector;
pub(crate) mod shield;
pub(crate) mod tls;
pub(crate) mod workspace_mcp;
