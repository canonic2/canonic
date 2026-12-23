//! Dispatch a single granted operation. Credentials and raw remote errors
//! never become workflow outputs or failure messages.
use crate::program::mcp::Client;
use canonic_connection_kit::{Connections, Error, Operation};
use canonic_workflow_kit::{Completion, FailureKind};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn denied() -> Completion {
    Completion::Failure(
        FailureKind::Denied,
        "Test connection unavailable or operation denied".into(),
    )
}

pub(super) async fn http(
    accounts: Arc<Connections>,
    alias: String,
    method: &str,
    body: Option<Value>,
    timeout: Duration,
) -> Completion {
    let Some(method) = crate::goal::workflow::verb(method) else {
        return denied();
    };
    let deadline = std::time::Instant::now() + timeout;
    let response = tokio::task::spawn_blocking(move || {
        let grant = accounts.authorize(&alias, Operation::Http(method))?;
        grant.http(
            body.as_ref(),
            deadline.saturating_duration_since(std::time::Instant::now()),
        )
    })
    .await;
    match response {
        Ok(Ok(reply)) => Completion::Success(json!({"status":reply.status,"body":reply.body})),
        Ok(Err(Error::Unavailable)) => Completion::Failure(
            FailureKind::Transient,
            "Could not connect to the HTTP endpoint".into(),
        ),
        Ok(Err(Error::Response | Error::Transport)) | Err(_) => {
            Completion::Failure(FailureKind::Unknown, "HTTP outcome unknown".into())
        }
        Ok(Err(_)) => denied(),
    }
}

pub(super) async fn mcp(
    accounts: &Connections,
    alias: &str,
    tool: &str,
    arguments: Value,
    timeout: Duration,
) -> Completion {
    // The suite binds only a private in-memory store in workflow::bindings.
    let Ok(grant) = accounts.authorize(alias, Operation::Mcp(tool)) else {
        return denied();
    };
    let result = grant
        .mcp(async move |endpoint, name, header| {
            let headers = header
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect();
            // Only the handshake is known to precede tools/call. A lost
            // reply afterwards must never trigger a second dispatch.
            let client = Client::connect_account(endpoint, &headers, timeout)
                .await
                .map_err(|error| {
                    match error.details.as_ref().and_then(|d| d["class"].as_str()) {
                        Some("transport") => Error::Unavailable,
                        Some("auth") => Error::Denied,
                        _ => Error::Transport,
                    }
                })?;
            let result = client.call_tool(name, arguments, timeout).await;
            client.stop().await;
            result.map_err(|_| Error::Transport)
        })
        .await;
    match result {
        Ok(result) => exchange(result),
        Err(Error::Unavailable) => Completion::Failure(
            FailureKind::Transient,
            "Could not connect to the MCP endpoint".into(),
        ),
        Err(Error::Denied) => denied(),
        Err(_) => Completion::Failure(FailureKind::Unknown, "MCP outcome unknown".into()),
    }
}

pub(super) fn exchange(mut response: Value) -> Completion {
    if response["ok"] == true {
        let mut result = response["result"].take();
        if response["method"] == "tools/call"
            && let Some(data) = result.get_mut("structuredContent")
        {
            return Completion::Success(data.take());
        }
        return Completion::Success(result);
    }
    let kind = match response["errorClass"].as_str() {
        Some("tool" | "protocol") => FailureKind::Failed,
        Some("schema") => FailureKind::Invalid,
        _ => FailureKind::Unknown,
    };
    Completion::Failure(kind, "MCP request failed".into())
}
