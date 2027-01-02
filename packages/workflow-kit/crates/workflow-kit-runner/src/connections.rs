//! Dispatch a single granted operation. Credentials and raw remote errors
//! never become workflow outputs or failure messages.
use canonic_connection_kit::{Connections, Error, Method, Operation};
use canonic_driver_kit_program::mcp::Client;
use canonic_workflow_kit_engine::{Action, Completion, FailureKind};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::{sync::watch, time::Instant};

/// Parse a workflow method identically at admission and execution.
#[must_use]
pub fn method(name: &str) -> Option<Method> {
    serde_json::from_value(Value::String(name.to_owned())).ok()
}

fn remaining(deadline: Instant) -> Result<Duration, Error> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(Error::Unavailable);
    }
    Ok(left)
}

fn denied() -> Completion {
    Completion::Failure(
        FailureKind::Denied,
        "Connection unavailable or operation denied".into(),
    )
}

/// Run as owned pending work. Cancellation before the send prevents it.
/// Join an in-flight request before releasing the host resources.
pub async fn http(
    accounts: Arc<Connections>,
    alias: String,
    verb: &str,
    body: Option<Value>,
    deadline: Instant,
    cancelled: watch::Receiver<bool>,
) -> Completion {
    request(
        accounts,
        Action::Http {
            connection: alias,
            method: verb.into(),
            body,
        },
        deadline,
        cancelled,
    )
    .await
}

/// Dispatch a fixed endpoint or a named API operation with the same cancellation rules.
pub async fn request(
    accounts: Arc<Connections>,
    action: Action,
    deadline: Instant,
    cancelled: watch::Receiver<bool>,
) -> Completion {
    let response = tokio::task::spawn_blocking(move || {
        let check = || {
            if *cancelled.borrow() || cancelled.has_changed().is_err() {
                return Err(Error::Unavailable);
            }
            remaining(deadline)
        };
        check()?;
        match action {
            Action::Http {
                connection,
                method: verb,
                body,
            } => {
                let grant = accounts.authorize(
                    &connection,
                    Operation::Http(method(&verb).ok_or(Error::Denied)?),
                )?;
                grant.http(body.as_ref(), check()?)
            }
            Action::Api {
                protocol,
                connection,
                operation,
                arguments,
            } => {
                let grant = accounts.api(&connection, &protocol, &operation, arguments)?;
                grant.send(check()?)
            }
            _ => Err(Error::Denied),
        }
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

/// Connect and make one tool call using the account's scoped credential.
pub async fn mcp(
    accounts: &Connections,
    alias: &str,
    tool: &str,
    arguments: Value,
    deadline: Instant,
) -> Completion {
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
            let client = Client::connect_account(endpoint, &headers, remaining(deadline)?)
                .await
                .map_err(|error| {
                    match error.details.as_ref().and_then(|d| d["class"].as_str()) {
                        Some("transport") => Error::Unavailable,
                        Some("auth") => Error::Denied,
                        _ => Error::Transport,
                    }
                })?;
            let result = match remaining(deadline) {
                Ok(timeout) => client
                    .call_tool(name, arguments, timeout)
                    .await
                    .map_err(|_| Error::Transport),
                Err(error) => Err(error),
            };
            client.stop().await;
            result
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

/// Bind a tool or protocol request to a host-owned local MCP session.
#[must_use]
pub fn local(action: Action, timeout: Duration) -> Option<Value> {
    let mut command = match action {
        Action::Mcp {
            connection: None,
            tool,
            arguments,
        } => json!({"action":"mcp_call","tool":tool,"arguments":arguments}),
        Action::McpRequest { method, params } => {
            json!({"action":"mcp_request","method":method,"params":params})
        }
        _ => return None,
    };
    command["timeoutMs"] = json!(timeout.as_millis());
    Some(command)
}

/// Convert a Driver Kit MCP exchange, retaining structured results.
#[must_use]
pub fn exchange(mut response: Value) -> Completion {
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

/// Resolve exactly one declared process input inside the host's launch boundary.
/// Use on a blocking worker. The host owns the principal and recipient and
/// must bind the latter to the actual reviewed launch.
///
/// # Errors
/// Reject missing or mismatched aliases, login grants and expired authority.
#[cfg(feature = "credentials")]
pub fn inject<T>(
    request: &canonic_workflow_kit_engine::Dispatch,
    input: &str,
    grant: &canonic_connection_kit::credentials::Grant,
    principal: &str,
    recipient: &str,
    deadline: std::time::Instant,
    deliver: impl FnOnce(&str) -> T,
) -> Result<T, canonic_connection_kit::credentials::Error> {
    use canonic_connection_kit::credentials::{Delivery, Error as GrantError, Use};
    if request.secret_env.get(input).map(String::as_str) != Some(grant.alias())
        || !matches!(
            &request.action,
            Action::Run { .. } | Action::Script { .. } | Action::McpStart { .. }
        )
    {
        return Err(GrantError::Denied);
    }
    let purpose = Use::Inject {
        recipient: recipient.into(),
        input: input.into(),
    };
    grant.dispatch(principal, &purpose, deadline, |delivery| match delivery {
        Delivery::Value(value) => Ok(deliver(value)),
        _ => Err(GrantError::Denied),
    })?
}
