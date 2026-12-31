//! Thread-scoped Codex MCP startup diagnostics.
use crate::relay::{Result, error};
use serde_json::Value;

/// The most recent failed start for a registration. Native error text
/// and sign-in commands stay private to the host that read the record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub thread: String,
    pub server: String,
    pub environment: Option<String>,
    /// A provider hint only. Check connection status before offering login.
    pub needs_sign_in: bool,
}

#[derive(Default)]
pub struct Startup(Vec<Failure>);

impl Startup {
    pub fn bind(&mut self, thread: &str) {
        self.0.retain(|entry| entry.thread == thread);
    }

    #[must_use]
    pub fn failures(&self) -> &[Failure] {
        &self.0
    }

    /// # Errors
    /// Rejects malformed or excessive status reports for the bound thread.
    pub fn observe(&mut self, bound: Option<&str>, params: &Value) -> Result<()> {
        let Some(thread) = params["threadId"].as_str() else {
            return Ok(());
        };
        if bound.is_some_and(|id| id != thread) {
            return Ok(());
        }
        let invalid = || error("codex_mcp_startup", "Invalid or excessive Codex MCP status");
        let valid =
            |s: &str| !s.trim().is_empty() && s.len() <= 512 && !s.contains(char::is_control);
        let server = params["name"].as_str().ok_or_else(invalid)?;
        let environment = match &params["environmentId"] {
            Value::Null => None,
            Value::String(id) if valid(id) => Some(id.as_str()),
            _ => return Err(invalid()),
        };
        if !valid(server) || !valid(thread) {
            return Err(invalid());
        }
        let failed = match params["status"].as_str() {
            Some("failed") => true,
            Some("starting" | "ready" | "cancelled") => false,
            _ => return Ok(()),
        };
        self.0.retain(|entry| {
            entry.thread != thread
                || entry.server != server
                || entry.environment.as_deref() != environment
        });
        if failed {
            if self.0.len() >= 128 {
                return Err(invalid());
            }
            let needs_sign_in = params["failureReason"] == "reauthenticationRequired"
                || (params["failureReason"].is_null()
                    && params["error"].as_str().is_some_and(|msg| {
                        msg.contains("MCP server is not logged in")
                            && msg.contains("codex mcp login ")
                    }));
            self.0.push(Failure {
                thread: thread.into(),
                server: server.into(),
                environment: environment.map(str::to_owned),
                needs_sign_in,
            });
        }
        Ok(())
    }
}
