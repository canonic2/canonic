//! Behavioral checks through the Hub executable.

// Marks the whole binary as test code, so clippy.toml's allow-unwrap-in-tests
// covers its helpers too. Clippy no longer infers that from the file path now
// that the crate sits below crates/hub/ in the workspace.
#![cfg(test)]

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
#[cfg(any(unix, windows))]
mod owned_child;
#[cfg(unix)]
mod plugins;
mod setup;
#[cfg(unix)]
mod workspaces;
