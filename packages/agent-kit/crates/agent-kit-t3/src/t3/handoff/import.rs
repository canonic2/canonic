use super::{Conversation, Reports, Role, Window, invalid};
use crate::{relay::Result, storage};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Allocate a fresh handoff ID per move. Reuse the tuple only for the
/// exact same import on the same authenticated destination.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub environment: &'a str,
    pub thread: &'a str,
    pub handoff: &'a str,
}

fn identifier(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

impl Source<'_> {
    /// T3's deterministic receiver ID, also usable for independent readback.
    ///
    /// # Errors
    /// Rejects empty or ambiguous source identifiers and oversized handoff IDs.
    pub fn imported_thread(&self) -> Result<String> {
        if ![self.environment, self.thread, self.handoff]
            .into_iter()
            .all(identifier)
            || self.handoff.encode_utf16().count() > 128
        {
            return Err(invalid());
        }
        let key = [self.environment, self.thread, self.handoff].join("\n");
        let digest = Sha256::digest(key.as_bytes());
        Ok(format!("thread:import:{}", storage::hex(&digest[..16])))
    }
}

/// Frozen arguments for an import into a project. Save the snapshot
/// and principal before the first write. An error after
/// dispatch can still mean the receiver created the thread.
pub struct Import {
    destination: String,
    thread: String,
    arguments: Value,
}

/// The destination may have accepted this same move earlier. The absence
/// of a run ID alone never authorizes another continuation.
pub struct Receipt {
    pub created: bool,
    pub run_id: Option<String>,
}

impl Import {
    /// Provide the title, model selection and any optional placement, mode,
    /// bundle or continuation fields approved by the host. Inspect them
    /// against the destination schema. No continuation is added by default.
    ///
    /// # Errors
    /// Refuses invalid routes, missing title or model selection, conflicting
    /// workspaces, ambiguous identity and attempts to replace reserved fields.
    pub fn project(
        source: Source<'_>,
        destination: &str,
        project: &str,
        conversation: &Conversation,
        mut options: Value,
    ) -> Result<Self> {
        let fields = options.as_object_mut().ok_or_else(invalid)?;
        if ["source", "messages", "projectId"]
            .iter()
            .any(|&key| fields.contains_key(key))
        {
            return Err(invalid());
        }
        fields.insert(
            "source".into(),
            json!({
                "environmentId":source.environment,
                "threadId":source.thread,
                "handoffId":source.handoff
            }),
        );
        fields.insert("messages".into(), json!(conversation.messages()));
        fields.insert("projectId".into(), json!(project));
        Self::bind(destination, options)
    }

    /// Store privately with the principal and pending intent. Contains
    /// the entire approved disclosure and any upload references.
    #[must_use]
    pub fn snapshot(&self) -> Value {
        json!({"version":1,"destination":self.destination,"arguments":self.arguments})
    }

    /// Reopen the original arguments from a trusted private store. Recheck
    /// the principal, destination and pending intent before reusing them.
    /// Never replace saved history with the source's current contents.
    ///
    /// # Errors
    /// Rejects invalid bindings, malformed message fields and exceeded
    /// budgets instead of truncating the saved disclosure.
    pub fn restore(destination: &str, mut saved: Value) -> Result<Self> {
        if saved["version"] != 1 {
            return Err(crate::relay::error(
                "t3_handoff_version",
                "Use a compatible reader for this saved import",
            ));
        }
        if saved["destination"] != destination
            || saved.as_object().is_none_or(|fields| fields.len() != 3)
        {
            return Err(invalid());
        }
        let arguments = saved["arguments"].take();
        let messages = arguments["messages"].as_array().ok_or_else(invalid)?;
        let mut check = Window::new(Reports::default())?;
        for message in messages {
            let role = match message["role"].as_str() {
                Some("user") => Role::User,
                Some("assistant") => Role::Assistant,
                _ => return Err(invalid()),
            };
            let text = message["text"].as_str().ok_or_else(invalid)?;
            let at = message["createdAt"].as_str().ok_or_else(invalid)?;
            if message.as_object().is_none_or(|fields| fields.len() != 3)
                || !check.push(role, text, at)?
                || check.limited
            {
                return Err(invalid());
            }
        }
        Self::bind(destination, arguments)
    }

    fn bind(destination: &str, arguments: Value) -> Result<Self> {
        let origin = &arguments["source"];
        let source = Source {
            environment: origin["environmentId"].as_str().ok_or_else(invalid)?,
            thread: origin["threadId"].as_str().ok_or_else(invalid)?,
            handoff: origin["handoffId"].as_str().ok_or_else(invalid)?,
        };
        if !identifier(destination)
            || destination == source.environment
            || origin.as_object().is_none_or(|fields| fields.len() != 3)
            || !arguments["projectId"].as_str().is_some_and(identifier)
            || !arguments["title"]
                .as_str()
                .is_some_and(|title| identifier(title) && title.encode_utf16().count() <= 512)
            || !arguments["modelSelection"].is_object()
            || arguments.get("environmentId").is_some()
            || arguments.get("scratch").is_some()
            || (arguments.get("bundle").is_some() && arguments.get("worktreePath").is_some())
            || arguments.get("continuationPrompt").is_some_and(|v| {
                !v.as_str()
                    .is_some_and(|s| !s.trim().is_empty() && s.encode_utf16().count() <= 120_000)
            })
        {
            return Err(invalid());
        }
        Ok(Self {
            destination: destination.into(),
            thread: source.imported_thread()?,
            arguments,
        })
    }

    #[must_use]
    pub fn destination(&self) -> &str {
        &self.destination
    }

    #[must_use]
    pub fn thread(&self) -> &str {
        &self.thread
    }

    /// Forward only to the selected peer. The source's nested environment
    /// identifier is independent of the destination route.
    #[must_use]
    pub fn arguments(&self) -> &Value {
        &self.arguments
    }

    /// Correlate a structured import result on the authorized link.
    ///
    /// # Errors
    /// Refuses other destinations, projects and threads or malformed replies.
    pub fn confirm(&self, destination: &str, result: &Value) -> Result<Receipt> {
        if destination != self.destination
            || result["threadId"] != self.thread
            || result["projectId"] != self.arguments["projectId"]
        {
            return Err(invalid());
        }
        let run_id = match result.get("runId") {
            Some(Value::Null) => None,
            Some(Value::String(id))
                if identifier(id) && self.arguments.get("continuationPrompt").is_some() =>
            {
                Some(id.clone())
            }
            _ => return Err(invalid()),
        };
        Ok(Receipt {
            created: result["created"].as_bool().ok_or_else(invalid)?,
            run_id,
        })
    }
}
