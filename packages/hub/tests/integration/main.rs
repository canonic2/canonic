//! Behavioral checks through the Hub executable.

#[cfg(unix)]
mod app_creation;
mod cli;
#[cfg(test)]
mod configuration;
#[cfg(any(unix, windows))]
mod mcp_auth;
#[cfg(any(unix, windows))]
mod mcp_fixtures;
#[cfg(any(unix, windows))]
mod mcp_updates;
#[cfg(unix)]
mod owned_child;
#[cfg(unix)]
mod plugins;
mod setup;
#[cfg(unix)]
mod workspaces;
