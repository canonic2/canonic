//! Build file inputs for a slash command without opening a file.
//! The paths refer to the selected server's filesystem.
use super::Error;
use crate::opencode::mentions;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// UTF-16 offsets in the final command arguments.
#[derive(Clone, Deserialize, Serialize)]
pub struct Mention {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Caller-selected reference. MIME and name are presentation hints.
#[derive(Clone, Deserialize, Serialize)]
pub struct PathAttachment {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<Mention>,
}

const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn drive(value: &str) -> bool {
    matches!(value.as_bytes(), [letter,b':',..] if letter.is_ascii_alphabetic())
}

fn absolute(path: &str) -> bool {
    path.starts_with('/') || (drive(path) && path[2..].starts_with('/'))
}

fn uri(directory: &str, path: &str) -> Result<String, Error> {
    if path.is_empty() || path.chars().any(char::is_control) {
        return Err(Error::Input);
    }
    let mut resolved = path.replace('\\', "/");
    if !absolute(&resolved) {
        let root = directory.replace('\\', "/");
        if drive(&resolved) || !absolute(&root) || root.chars().any(char::is_control) {
            return Err(Error::Input);
        }
        resolved = format!("{}/{resolved}", root.trim_end_matches('/'));
    }
    let mut result = String::from("file://");
    let mut tail = resolved.as_str();
    if let Some(share) = resolved.strip_prefix("//") {
        let (host, rest) = share.split_once('/').ok_or(Error::Input)?;
        if host.is_empty() || host.contains(['%', '@']) || rest.starts_with('/') || rest.is_empty()
        {
            return Err(Error::Input);
        }
        let host = url::Host::parse(host).map_err(|_| Error::Input)?;
        if matches!(&host,url::Host::Domain(name) if name=="."||name=="..") {
            return Err(Error::Input);
        }
        result.push_str(&host.to_string());
        tail = rest;
    } else {
        tail = tail.strip_prefix('/').unwrap_or(tail);
        if drive(tail) && tail[2..].starts_with('/') {
            result.push('/');
            result.push_str(&tail[..2]);
            tail = &tail[3..];
        }
    }
    for part in tail.split('/') {
        result.push('/');
        result.extend(utf8_percent_encode(part, COMPONENT));
    }
    Ok(result)
}

pub(crate) fn validate_group(group: &str, values: &Value) -> Result<(), Error> {
    let key = match group {
        "files" => "uri",
        "agents" => "name",
        "skills" => "id",
        _ => return Err(Error::Input),
    };
    for item in values.as_array().ok_or(Error::Input)? {
        if item[key]
            .as_str()
            .is_none_or(|s| s.trim().is_empty() || s.contains('\0'))
        {
            return Err(Error::Input);
        }
    }
    Ok(())
}

/// The command body can include existing inline files, agents and skills.
/// Keep quote and prompt-only metadata separately in the editor.
pub struct Draft {
    pub body: Value,
    pub paths: Vec<PathAttachment>,
}

/// Retain until the command is acknowledged or definitively rejected.
pub struct Pending {
    scope: String,
    draft: Draft,
    body: Value,
}

impl Draft {
    /// Convert paths to file inputs in selection order. One occurrence
    /// per mention, or one unmarked occurrence. Review the resulting
    /// URIs in the context of the real server before dispatch.
    ///
    /// # Errors
    /// Fails for a malformed draft, invalid paths or inconsistent offsets.
    pub fn command(&self, directory: &str) -> Result<Value, Error> {
        let mut body = self.body.clone();
        let fields = body.as_object_mut().ok_or(Error::Input)?;
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "name" | "text" | "delivery" | "files" | "agents" | "skills"
            )
        }) || fields
            .get("name")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            return Err(Error::Input);
        }
        if fields
            .get("delivery")
            .is_some_and(|v| !matches!(v.as_str(), Some("queue" | "steer")))
        {
            return Err(Error::Input);
        }
        for group in ["files", "agents", "skills"] {
            if let Some(items) = fields.get(group) {
                validate_group(group, items)?;
            }
        }
        if !self.paths.is_empty() {
            let files = fields
                .entry("files")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or(Error::Input)?;
            for item in &self.paths {
                let mut input = json!({"uri":uri(directory,&item.path)?,"name":item.name});
                if !item.mime.is_empty() {
                    input["mime"] = item.mime.clone().into();
                }
                if item.mentions.is_empty() {
                    files.push(input);
                } else {
                    for mention in &item.mentions {
                        input["mention"] = json!(mention);
                        files.push(input.clone());
                    }
                }
            }
        }
        mentions::check_attachments(&mut body).map_err(|_| Error::Input)?;
        Ok(body)
    }
}

impl Pending {
    /// Move a reviewed draft out of its slot. Supply a host binding
    /// specific to the account, server, directory and destination.
    ///
    /// # Errors
    /// A missing, invalid or declined draft leaves the slot unchanged.
    pub fn take(
        slot: &mut Option<Draft>,
        scope: &str,
        directory: &str,
        approve: impl FnOnce(&Value) -> bool,
    ) -> Result<Self, Error> {
        if scope.trim().is_empty() {
            return Err(Error::Input);
        }
        let body = slot.as_ref().ok_or(Error::Input)?.command(directory)?;
        if !approve(&body) {
            return Err(Error::Target);
        }
        Ok(Self {
            scope: scope.to_owned(),
            draft: slot.take().ok_or(Error::Input)?,
            body,
        })
    }

    /// Supply this exact value to the native session command action.
    #[must_use]
    pub fn body(&self) -> &Value {
        &self.body
    }

    /// Restore only on confirmed rejection. Reconcile uncertain delivery
    /// separately. The caller can park a returned draft for later review.
    ///
    /// # Errors
    /// Returns the original draft if the destination changed or is occupied.
    pub fn restore(self, scope: &str, slot: &mut Option<Draft>) -> Result<(), Draft> {
        if self.scope != scope || slot.is_some() {
            return Err(self.draft);
        }
        *slot = Some(self.draft);
        Ok(())
    }
}
