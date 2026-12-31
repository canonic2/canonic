//! Safe, narrow categories for native session errors. The application
//! retains the original private error and decides whether to retry.
use super::{Event, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpFailure {
    SessionServersRefused,
    InitializationFailed,
}

impl McpFailure {
    /// Classify only session operations. Diagnostics may contain server
    /// names, account details or credentials. Never interpolate them.
    #[must_use]
    pub fn classify(method: &str, error: &Value) -> Option<Self> {
        if !matches!(
            method,
            "session/new" | "session/load" | "session/resume" | "session/fork"
        ) {
            return None;
        }
        let code = error["code"].as_i64()?;
        if !matches!(code, -32602 | -32603) {
            return None;
        }
        let details = error["data"]["details"].as_str();
        if code == -32603
            && details.is_some_and(|s| s.starts_with("MCP ") && s.contains(" initialize failed:"))
        {
            return Some(Self::InitializationFailed);
        }
        [error["message"].as_str(), details]
            .into_iter()
            .flatten()
            .any(refusal)
            .then_some(Self::SessionServersRefused)
    }

    #[must_use]
    pub fn message(self) -> &'static str {
        match self {
            Self::SessionServersRefused => {
                "The ACP agent rejected the session's MCP server list. Check its support for client-supplied servers."
            }
            Self::InitializationFailed => {
                "An MCP server failed to start. Check the agent's server configuration."
            }
        }
    }
}

impl Event {
    /// A redacted startup diagnosis, when the provider reports one.
    #[must_use]
    pub fn mcp_failure(&self) -> Option<McpFailure> {
        match self {
            Self::Reply {
                method,
                result: Err(error),
                ..
            } => McpFailure::classify(method, error),
            _ => None,
        }
    }
}

fn refusal(message: &str) -> bool {
    // Match the subject and negative verb within one short clause.
    let lower = message.to_ascii_lowercase();
    lower.split(['.', ';', ':', '\n']).any(|part| {
        let mut terms = part.split_ascii_whitespace().peekable();
        let mut position = 0;
        let mut subject = None;
        let mut negative = None;
        while let Some(word) = terms.next() {
            position += 1;
            match word {
                "mcpservers" | "mcp"
                    if word == "mcpservers" || terms.next_if_eq(&"servers").is_some() =>
                {
                    if negative.is_some_and(|index| position <= index + 4) {
                        return true;
                    }
                    subject = Some(position);
                }
                "not" if terms.next_if_eq(&"support").is_some() => negative = Some(position),
                "is" | "are"
                    if subject.is_some_and(|index| position <= index + 4)
                        && terms.next_if_eq(&"not").is_some()
                        && terms.next_if_eq(&"supported").is_some() =>
                {
                    return true;
                }
                _ => (),
            }
        }
        false
    })
}
