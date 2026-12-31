//! Match the provider's visible message groups using the shared canonical
//! JSON fingerprint. This comparison does not authorize session reuse.
use super::{Checkpoint, Invalid, Prompt};
use crate::opencode::instructions::history::fingerprint;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    Tool,
}

#[derive(Serialize)]
pub struct Group {
    pub hash: String,
    pub role: Role,
    pub start: usize,
    pub end: usize,
}

fn visible(content: &[Value]) -> Result<Vec<Value>, Invalid> {
    let mut parts = Vec::new();
    let mut text = String::new();
    for part in content {
        let kind = part["type"].as_str().ok_or(Invalid)?;
        match kind {
            "reasoning" => continue,
            "text" => {
                text.push_str(part["text"].as_str().ok_or(Invalid)?);
                continue;
            }
            _ => {}
        }
        if !text.is_empty() {
            parts.push(json!({"type":"text","text":text}));
            text.clear();
        }
        let item = match kind {
            "file" => json!({"type":"file","mediaType":part["mediaType"].as_str().ok_or(Invalid)?,
                "data":part["data"].as_str().ok_or(Invalid)?}),
            "tool-call" | "tool-result" => {
                let mut item = json!({"type":kind,"id":part["toolCallId"].as_str().ok_or(Invalid)?,
                    "name":part["toolName"].as_str().ok_or(Invalid)?});
                if kind == "tool-call" {
                    item["input"] = part.get("input").ok_or(Invalid)?.clone();
                } else {
                    let mut output = part["output"].as_object().ok_or(Invalid)?.clone();
                    output.remove("providerOptions");
                    if output.get("type").and_then(Value::as_str) == Some("content") {
                        let items = output
                            .get_mut("value")
                            .and_then(Value::as_array_mut)
                            .ok_or(Invalid)?;
                        for block in items {
                            block
                                .as_object_mut()
                                .ok_or(Invalid)?
                                .remove("providerOptions");
                        }
                    }
                    item["output"] = Value::Object(output);
                }
                item
            }
            _ => return Err(Invalid),
        };
        parts.push(item);
    }
    if !text.is_empty() {
        parts.push(json!({"type":"text","text":text}));
    }
    Ok(parts)
}

fn role(message: &Value) -> Result<Role, Invalid> {
    match message["role"].as_str() {
        Some("user") => Ok(Role::User),
        Some("assistant") => Ok(Role::Assistant),
        Some("tool") => Ok(Role::Tool),
        _ => Err(Invalid),
    }
}

fn digest(role: Role, members: &[String]) -> Result<String, Invalid> {
    fingerprint(&json!({"role":role,"members":members}))
}

impl Prompt<'_> {
    fn parts(&self, index: usize) -> Result<&[Value], Invalid> {
        self.messages
            .get(index)
            .and_then(|m| m["content"].as_array())
            .map(Vec::as_slice)
            .ok_or(Invalid)
    }

    fn media(&self, index: usize) -> Result<bool, Invalid> {
        let Some(marker) = self.media_marker else {
            return Ok(false);
        };
        if self
            .messages
            .get(index)
            .is_none_or(|item| item["role"] != "user")
        {
            return Ok(false);
        }
        let items = self.parts(index)?;
        Ok(items.len() > 1
            && items[0]["type"] == "text"
            && items[0]["text"] == marker
            && items[1..].iter().all(|item| item["type"] == "file"))
    }

    /// Produce provider checkpoints. A matching prior final user group
    /// stays separate from newly appended user content.
    ///
    /// # Errors
    /// Rejects malformed messages or inputs outside the fingerprint budget.
    pub fn groups(&self, previous: &[Checkpoint]) -> Result<Vec<Group>, Invalid> {
        if self.messages.len() > 4096 {
            return Err(Invalid);
        }
        let mut groups = Vec::new();
        let mut index = 0;
        while let Some(message) = self.messages.get(index) {
            let start = index;
            index += 1;
            if message["role"] == "system" {
                continue;
            }
            let parts = visible(self.parts(start)?)?;
            if parts.is_empty() {
                continue;
            }
            let role = role(message)?;
            let mut members = vec![fingerprint(&Value::Array(parts))?];
            if role == Role::User {
                while self
                    .messages
                    .get(index)
                    .is_some_and(|m| m["role"] == "user")
                {
                    if previous.len() == groups.len() + 1
                        && digest(role, &members)? == previous[groups.len()].hash
                    {
                        break;
                    }
                    let hash = fingerprint(&Value::Array(visible(self.parts(index)?)?))?;
                    let insert = members.partition_point(|key| key < &hash);
                    members.insert(insert, hash);
                    index += 1;
                }
            } else if role == Role::Tool && self.media(index)? {
                members.push(fingerprint(&Value::Array(visible(self.parts(index)?)?))?);
                index += 1;
            }
            groups.push(Group {
                role,
                start,
                end: index,
                hash: digest(role, &members)?,
            });
        }
        Ok(groups)
    }
}
