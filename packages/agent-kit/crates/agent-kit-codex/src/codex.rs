//! Codex app-server sessions, accounts and thread operations.
#[cfg(feature = "relay")]
pub mod accounts;
#[cfg(feature = "relay")]
pub mod approvals;
#[cfg(feature = "relay")]
pub mod history;
#[cfg(feature = "codex-mcp")]
pub use accounts::mcp;
#[cfg(feature = "relay")]
pub mod models;
#[cfg(feature = "relay")]
pub mod startup;
#[cfg(feature = "relay")]
pub mod threads;
#[cfg(any(feature = "relay", all(feature = "control", unix)))]
pub mod wire;
#[cfg(feature = "relay")]
pub mod workspace;

#[cfg(any(feature = "relay", all(feature = "control", unix)))]
use serde_json::{Value, json};

/// Parameters shared by the control socket, foreground turns and account sessions.
#[cfg(any(feature = "relay", all(feature = "control", unix)))]
#[must_use]
pub fn initialize(
    name: &str,
    version: &str,
    title: Option<&str>,
    capabilities: Option<Value>,
) -> Value {
    let mut params = json!({"clientInfo":{"name":name,"version":version}});
    if let Some(title) = title {
        params["clientInfo"]["title"] = json!(title);
    }
    if let Some(capabilities) = capabilities {
        params["capabilities"] = capabilities;
    }
    params
}
