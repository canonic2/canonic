//! Forward an embedded SDK's tools to the application over the existing
//! private pipe. A tool request is untrusted input, never permission to act.
use super::{Error, Host, path};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, sync::Arc};

/// One invocation. Do not log its arguments or identifiers.
pub struct Call {
    owner: Arc<()>,
    id: String,
    pub context: Context,
}

/// Values captured at invocation time, including both the SDK's tool-call
/// ID and the originating assistant message. Recheck authorization before
/// using any of these values to access application resources.
#[derive(Deserialize)]
pub struct Context {
    pub directory: String,
    pub workspace: Option<String>,
    pub session: String,
    pub agent: String,
    pub message: String,
    pub call: String,
    pub codemode: bool,
    pub automation: Option<String>,
    pub name: String,
    pub input: Value,
}

#[derive(Deserialize)]
struct Record {
    id: String,
    #[serde(flatten)]
    context: Context,
}

pub enum Reply<'a> {
    /// Publish metadata and retain the same invocation.
    Progress(&'a Value),
    /// Return an SDK tool result object with content, output or metadata.
    Complete(&'a Value),
    /// Fail without sending any application error or private explanation.
    Reject,
}

impl Host {
    /// Register one location's reviewed tool definitions for this embedded
    /// host. Pass SDK tool declarations containing name, description, input
    /// schema and any optional output schema or permission settings. The
    /// application supplies the handlers through [`Self::reply_tool`].
    /// Confirm activation with `plugin.list` before sending the first turn.
    /// An Effect host must export `fromPromise` from the matching
    /// `@opencode/core/plugin/promise` module.
    ///
    /// # Errors
    /// Rejects network clients, duplicate attachment, invalid declarations,
    /// unrepresentable directories and failed plugin registration.
    pub async fn attach_tools(
        &mut self,
        plugin: &str,
        directory: &Path,
        workspace: Option<&str>,
        tools: &[Value],
    ) -> Result<(), Error> {
        if !self.embedded
            || plugin.trim().is_empty()
            || tools.is_empty()
            || workspace.is_some_and(|id| id.trim().is_empty())
        {
            return Err(Error::Configuration);
        }
        let mut names = BTreeSet::new();
        for tool in tools {
            let name = tool["name"].as_str().ok_or(Error::Configuration)?;
            if name.trim().is_empty()
                || !names.insert(name)
                || !tool["description"].is_string()
                || !tool["input"].is_object()
                || tool.get("execute").is_some()
            {
                return Err(Error::Configuration);
            }
        }
        let bytes = self
            .limits
            .record_bytes
            .saturating_sub(128)
            .min(u64::from(u32::MAX));
        let payload = json!({
            "plugin":plugin,"directory":path(directory)?,"workspace":workspace,
            "tools":tools,"bytes":bytes,
        });
        self.exchange("tools", payload).await?;
        Ok(())
    }

    /// Claim at most one pending call. Choose a short wait and keep
    /// polling SDK operations and any pending HTTP requests.
    ///
    /// # Errors
    /// Rejects invalid waits, hosts without tools and broken responses.
    pub async fn take_tool(&mut self, wait_ms: u32) -> Result<Option<Call>, Error> {
        if i32::try_from(wait_ms).is_err() {
            return Err(Error::Request);
        }
        let data = self.exchange("tool", json!(wait_ms)).await?;
        if data.is_null() {
            return Ok(None);
        }
        let record: Record = serde_json::from_value(data).map_err(|_| Error::Response)?;
        Ok(Some(Call {
            owner: Arc::clone(&self.owner),
            id: record.id,
            context: record.context,
        }))
    }

    /// Check whether the SDK is still waiting for this call.
    ///
    /// # Errors
    /// Rejects foreign calls and failed exchanges.
    pub async fn tool_active(&mut self, call: &Call) -> Result<bool, Error> {
        self.update_tool(call, "active", &Value::Null).await
    }

    /// Deliver only to the original invocation. Returns false when the
    /// request has already completed or the SDK cancelled it.
    ///
    /// # Errors
    /// Rejects foreign calls, non-object responses and failed exchanges.
    pub async fn reply_tool(&mut self, call: &Call, reply: Reply<'_>) -> Result<bool, Error> {
        let (action, value) = match reply {
            Reply::Progress(value) if value.is_object() => ("progress", value),
            Reply::Complete(value) if value.is_object() => ("complete", value),
            Reply::Reject => ("reject", &Value::Null),
            _ => return Err(Error::Request),
        };
        self.update_tool(call, action, value).await
    }

    async fn update_tool(
        &mut self,
        call: &Call,
        action: &str,
        value: &Value,
    ) -> Result<bool, Error> {
        if !Arc::ptr_eq(&call.owner, &self.owner) {
            return Err(Error::Request);
        }
        let payload = json!({"id":call.id,"action":action,"value":value});
        self.exchange("toolReply", payload)
            .await?
            .as_bool()
            .ok_or(Error::Response)
    }
}
