//! Private, application-bound Claude conversation checkpoints.
//! Never share a record between principals or configuration directories.
mod groups;
mod keys;
mod resume;
use super::Invalid;
pub use groups::{Group, Role};
pub use keys::Keys;
pub use resume::{Boundary, Decision, Fork, Kind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// SDK messages in order. Encode file bytes as base64 or a reviewed
/// absolute URL string. The marker identifies host-generated tool media.
#[derive(Clone, Copy)]
pub struct Prompt<'a> {
    pub messages: &'a [Value],
    pub media_marker: Option<&'a str>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub hash: String,
    #[serde(rename = "claudeMessageID", skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    #[serde(rename = "claudeSessionID")]
    session: String,
    #[serde(default)]
    history: Vec<Checkpoint>,
    #[serde(default)]
    interrupted: bool,
}

pub struct Record(Saved);

/// Authoritative IDs from the child. On interruption only the input
/// is checkpointed. Omit any unfinished assistant response.
#[derive(Default)]
pub struct Capture<'a> {
    pub user_id: Option<&'a str>,
    pub message_id: Option<&'a str>,
    pub tool_messages: BTreeMap<&'a str, &'a str>,
    pub reply: &'a [Value],
    pub interrupted: bool,
}

fn valid(id: &str) -> bool {
    !id.trim().is_empty() && id.len() <= 1024 && !id.chars().any(char::is_control)
}

impl Record {
    fn checked(saved: Saved) -> Result<Self, Invalid> {
        if !valid(&saved.session)
            || saved.history.len() > 4096
            || saved.history.iter().any(|row| {
                row.hash.len() != 64
                    || !row
                        .hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
                    || row.message.as_deref().is_some_and(|id| !valid(id))
            })
        {
            return Err(Invalid);
        }
        Ok(Self(saved))
    }

    /// Load only after checking the host's storage key, identity, endpoint
    /// and directory. A digest match alone never grants access.
    ///
    /// # Errors
    /// Rejects corrupt or excessive checkpoint data.
    pub fn restore(value: &Value) -> Result<Self, Invalid> {
        if value["history"].as_array().is_some_and(|v| v.len() > 4096) {
            return Err(Invalid);
        }
        Self::checked(Saved::deserialize(value).map_err(|_| Invalid)?)
    }

    #[must_use]
    pub fn snapshot(&self) -> Value {
        json!(&self.0)
    }

    #[must_use]
    pub fn session(&self) -> &str {
        &self.0.session
    }

    #[must_use]
    pub fn history(&self) -> &[Checkpoint] {
        &self.0.history
    }

    /// Produce a replacement record after a confirmed start. Reuse
    /// message IDs only on matching checkpoints within this session.
    ///
    /// # Errors
    /// Rejects an unrelated previous session, invalid IDs and messages.
    pub fn capture(
        session: &str,
        prompt: Prompt<'_>,
        previous: Option<&Self>,
        turn: &Capture<'_>,
    ) -> Result<Self, Invalid> {
        if previous.is_some_and(|record| record.session() != session) {
            return Err(Invalid);
        }
        let groups = prompt.groups(&[])?;
        let mut history = Vec::with_capacity(groups.len() + 1);
        for (i, group) in groups.iter().enumerate() {
            let mut id = previous
                .and_then(|record| record.history().get(i))
                .filter(|row| row.hash == group.hash)
                .and_then(|row| row.message.as_deref());
            if group.role == Role::Tool {
                for message in &prompt.messages[group.start..group.end] {
                    if message["role"] != "tool" {
                        continue;
                    }
                    for part in message["content"].as_array().ok_or(Invalid)? {
                        if part["type"] == "tool-result"
                            && let Some(&native) = turn
                                .tool_messages
                                .get(part["toolCallId"].as_str().ok_or(Invalid)?)
                        {
                            id = Some(native);
                        }
                    }
                }
            }
            if i + 1 == groups.len() {
                id = turn.user_id.or(id);
            }
            history.push(Checkpoint {
                hash: group.hash.clone(),
                message: id.map(str::to_owned),
            });
        }
        if !turn.interrupted && !turn.reply.is_empty() {
            let response = [json!({"role":"assistant","content":turn.reply})];
            let final_groups = Prompt {
                messages: &response,
                media_marker: None,
            }
            .groups(&[])?;
            if let Some(group) = final_groups.into_iter().next() {
                history.push(Checkpoint {
                    hash: group.hash,
                    message: turn.message_id.map(str::to_owned),
                });
            }
        }
        Self::checked(Saved {
            session: session.to_owned(),
            history,
            interrupted: turn.interrupted,
        })
    }
}
