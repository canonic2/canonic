//! Optional ACP v1 prompt translation. Inspect untrusted inputs only in
//! the correct client, project and session scope. No implicit file reads,
//! URL fetches, markup rendering or developer instructions.
use crate::opencode::{
    attachments::{Attachment, Request, Snapshot},
    tools::Error,
};
use serde_json::{Value, json};
use std::path::Path;
use url::Url;

/// One block after audience and file admission. Keep the original ACP
/// block separately for user display or replay. Treat all values as private.
pub enum Part<'a> {
    User(&'a str),
    Context(&'a str),
    Inline { uri: &'a str, text: &'a str },
    Link { uri: &'a str, name: Option<&'a str> },
    Attached(Attachment),
    Omit,
}

fn audience(block: &Value) -> Result<(bool, bool), Error> {
    let Some(value) = block.get("annotations") else {
        return Ok((true, true));
    };
    let annotations = value.as_object().ok_or(Error::Input)?;
    let Some(names) = annotations.get("audience") else {
        return Ok((true, true));
    };
    let mut user = false;
    let mut agent = false;
    for name in names.as_array().ok_or(Error::Input)? {
        match name.as_str() {
            Some("assistant") => agent = true,
            Some("user") => user = true,
            _ => return Err(Error::Input),
        }
    }
    Ok((user, agent))
}

fn uri(input: &Value) -> Result<&str, Error> {
    input["uri"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .ok_or(Error::Input)
}

/// Prepare a URI-only image for a peer that requires inline data on
/// `image` blocks but supports `resource_link`. The caller approves the
/// original URI and its disclosure to the peer, including any link
/// fallback. No local or remote data is read. Preserve annotations.
///
/// # Errors
/// Rejects hidden content, inline data, missing URIs, invalid names,
/// conflicting names and malformed MIME hints.
pub fn image_link(block: &Value, name: &str) -> Result<Value, Error> {
    if block["type"] != "image"
        || block.get("data").is_some()
        || !audience(block)?.1
        || name.trim().is_empty()
        || name.chars().any(char::is_control)
        || block.get("name").is_some_and(|n| n != name)
        || block.get("mimeType").is_some_and(|m| {
            m.as_str().is_none_or(|mime| {
                !mime.starts_with("image/")
                    || mime.len() <= 6
                    || !mime.bytes().all(|b| b.is_ascii_graphic())
            })
        })
    {
        return Err(Error::Input);
    }
    Url::parse(uri(block)?).map_err(|_| Error::Input)?;
    let mut result = block.clone();
    result["type"] = "resource_link".into();
    result["name"] = name.into();
    Ok(result)
}

fn file_url(raw: &str) -> Result<Option<String>, Error> {
    let link = Url::parse(raw).map_err(|_| Error::Input)?;
    match link.scheme() {
        "file" => Ok(Some(raw.to_owned())),
        "zed" => {
            let mut paths = link.query_pairs().filter(|(name, _)| name == "path");
            let Some((_, path)) = paths.next() else {
                return Ok(None);
            };
            if paths.next().is_some() || path.chars().any(char::is_control) {
                return Err(Error::Input);
            }
            Url::from_file_path(Path::new(path.as_ref()))
                .map(|url| Some(url.into()))
                .map_err(|()| Error::Input)
        }
        _ => Ok(None),
    }
}

fn embedded(data: &str, source: Option<&str>, limit: usize) -> Result<Attachment, Error> {
    if data.len() > limit.div_ceil(3).saturating_mul(4) {
        return Err(Error::Limit);
    }
    if data.is_empty() || data.contains('%') {
        return Err(Error::Input);
    }
    let mut item = json!({"uri":format!("data:application/octet-stream;base64,{data}")});
    if let Some(uri) = source {
        item["source"] = json!({"type":"uri","uri":uri});
    }
    Attachment::admit(&item, limit, |_, _| Err(Error::Input))
}

impl<'a> Part<'a> {
    /// Interpret a reviewed ACP block. Bound the whole message and total
    /// attachments separately. The callback receives only an absolute
    /// local file path and the byte limit. Return `Ok(None)` only when
    /// the file is unavailable and disclosing its URI is acceptable.
    /// An access denial must return `Err`. Never embed the link itself
    /// as a trusted instruction. Validate access on the opened handle. Verify bytes before decoding media.
    ///
    /// # Errors
    /// Rejects malformed and unsupported inputs, invalid paths, denied
    /// access, invalid base64 and oversized attachments.
    pub fn admit(
        block: &'a Value,
        limit: usize,
        read: impl FnOnce(&Path, usize) -> Result<Option<Snapshot>, Error>,
    ) -> Result<Self, Error> {
        let (user, agent) = audience(block)?;
        if !agent {
            return Ok(Self::Omit);
        }
        match block["type"].as_str() {
            Some("audio") => Ok(Self::Omit),
            Some("text") => {
                let text = block["text"].as_str().ok_or(Error::Input)?;
                Ok(if user {
                    Self::User(text)
                } else {
                    Self::Context(text)
                })
            }
            Some("resource") => {
                let content = &block["resource"];
                let source = uri(content)?;
                match (content.get("text"), content.get("blob")) {
                    (Some(text), None) => {
                        let text = text.as_str().ok_or(Error::Input)?;
                        if text.len() > limit {
                            return Err(Error::Limit);
                        }
                        Ok(Self::Inline { uri: source, text })
                    }
                    (None, Some(data)) => {
                        embedded(data.as_str().ok_or(Error::Input)?, Some(source), limit)
                            .map(Self::Attached)
                    }
                    _ => Err(Error::Input),
                }
            }
            Some("image") if block.get("data").is_some() => {
                let source = block.get("uri").map(|_| uri(block)).transpose()?;
                embedded(block["data"].as_str().ok_or(Error::Input)?, source, limit)
                    .map(Self::Attached)
            }
            Some("resource_link" | "image") => {
                let uri = uri(block)?;
                let name = block
                    .get("name")
                    .map(|s| s.as_str().ok_or(Error::Input))
                    .transpose()?;
                let Some(file) = file_url(uri)? else {
                    return Ok(Self::Link { uri, name });
                };
                let mut descriptor = json!({"uri":file,"source":{"type":"uri","uri":uri}});
                if let Some(name) = name {
                    descriptor["name"] = name.into();
                }
                let mut absent = false;
                let result = Attachment::admit(&descriptor, limit, |request, cap| {
                    let Request::File(path) = request else {
                        return Err(Error::Input);
                    };
                    read(path, cap)?.ok_or_else(|| {
                        absent = true;
                        Error::Target
                    })
                });
                match result {
                    Err(Error::Target) if absent => Ok(Self::Link { uri, name }),
                    other => other.map(Self::Attached),
                }
            }
            _ => Err(Error::Input),
        }
    }
}
