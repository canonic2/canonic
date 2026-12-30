//! Resume decisions do not read native storage or duplicate a session.
use super::{Checkpoint, Invalid, Prompt, Record, Role, Saved, valid};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Fresh,
    Changed,
    Continue,
    CatchUp,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Decision {
    pub kind: Kind,
    pub start: usize,
}

/// Last shared group with a confirmed native message and no unresolved calls.
#[derive(Serialize)]
pub struct Boundary<'a> {
    #[serde(rename = "messageID")]
    pub message: &'a str,
    pub start: usize,
    pub role: Role,
    pub history: &'a [Checkpoint],
}

pub struct Fork {
    pub record: Record,
    pub resume_at: Option<String>,
    pub start: usize,
}

impl Boundary<'_> {
    /// Bind the result of a host-approved fork. Supply only message
    /// mappings returned by that operation in the same profile.
    ///
    /// # Errors
    /// Rejects missing boundary identity and invalid new identifiers.
    pub fn remap(
        &self,
        session: &str,
        messages: &BTreeMap<String, String>,
    ) -> Result<Fork, Invalid> {
        let endpoint = messages
            .get(self.message)
            .filter(|id| valid(id))
            .ok_or(Invalid)?;
        let history = self
            .history
            .iter()
            .map(|item| Checkpoint {
                hash: item.hash.clone(),
                message: item
                    .message
                    .as_ref()
                    .and_then(|id| messages.get(id))
                    .cloned(),
            })
            .collect();
        let record = Record::checked(Saved {
            session: session.into(),
            history,
            interrupted: false,
        })?;
        Ok(Fork {
            record,
            resume_at: (self.role != Role::Assistant).then(|| endpoint.clone()),
            start: self.start,
        })
    }
}

impl Prompt<'_> {
    /// Compare the conversation with the selected profile's private record.
    /// Verify that the native session still exists before resuming.
    ///
    /// # Errors
    /// Rejects malformed or oversized conversations.
    pub fn decide(&self, previous: Option<&Record>) -> Result<Decision, Invalid> {
        let saved = previous.map_or(&[][..], Record::history);
        let groups = self.groups(saved)?;
        let mut matched = groups
            .iter()
            .zip(saved)
            .take_while(|(a, b)| a.hash == b.hash)
            .count();
        if matched == 0 {
            return Ok(Decision {
                kind: Kind::Fresh,
                start: 0,
            });
        }
        if matched == saved.len() && previous.is_some_and(|r| r.0.interrupted) {
            while let Some(group) = groups.get(matched).filter(|g| g.role == Role::Assistant) {
                let parts = self.messages[group.start]["content"]
                    .as_array()
                    .ok_or(Invalid)?;
                if parts.iter().any(|part| part["type"] == "tool-call") {
                    break;
                }
                matched += 1;
            }
        }
        if matched < saved.len() || matched == groups.len() {
            return Ok(Decision {
                kind: Kind::Changed,
                start: 0,
            });
        }
        let remaining = &groups[matched..];
        let kind = if remaining.iter().all(|g| g.role == Role::User) {
            Kind::Continue
        } else {
            Kind::CatchUp
        };
        Ok(Decision {
            kind,
            start: remaining[0].start,
        })
    }

    /// Locate the latest safe fork point. Exclude the final user group
    /// to ensure that it is delivered to the new session.
    ///
    /// # Errors
    /// Rejects malformed input and conflicting tool identifiers.
    pub fn boundary<'r>(&self, previous: &'r Record) -> Result<Option<Boundary<'r>>, Invalid> {
        let groups = self.groups(&[])?;
        let mut found = None;
        let mut pending = BTreeSet::new();
        for (i, (group, row)) in groups.iter().zip(previous.history()).enumerate() {
            if row.hash != group.hash || (i + 1 == groups.len() && group.role == Role::User) {
                break;
            }
            for message in &self.messages[group.start..group.end] {
                for part in message["content"].as_array().ok_or(Invalid)? {
                    match part["type"].as_str() {
                        Some("tool-call") => {
                            let id = part["toolCallId"]
                                .as_str()
                                .filter(|s| valid(s))
                                .ok_or(Invalid)?;
                            if !pending.insert(id) {
                                return Err(Invalid);
                            }
                        }
                        Some("tool-result") => {
                            let id = part["toolCallId"]
                                .as_str()
                                .filter(|s| valid(s))
                                .ok_or(Invalid)?;
                            pending.remove(id);
                        }
                        _ => {}
                    }
                }
            }
            if pending.is_empty()
                && let Some(message) = row.message.as_deref()
            {
                found = Some(Boundary {
                    message,
                    role: group.role,
                    start: group.end,
                    history: &previous.history()[..=i],
                });
            }
        }
        Ok(found)
    }

    /// Split missed conversation history from trailing user messages.
    /// No instructions or role delimiters are added to either slice.
    ///
    /// # Errors
    /// Rejects invalid offsets and unsupported messages.
    pub fn split(
        &self,
        start: usize,
    ) -> Result<(&[serde_json::Value], &[serde_json::Value]), Invalid> {
        let messages = self.messages.get(start..).ok_or(Invalid)?;
        let tail = Prompt {
            messages,
            media_marker: self.media_marker,
        };
        let end = tail
            .groups(&[])?
            .iter()
            .rev()
            .find(|group| group.role != Role::User)
            .map_or(0, |group| group.end);
        Ok(messages.split_at(end))
    }
}
